use std::collections::BTreeSet;
use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::Path;

use crate::error::WalError;
use crate::fs_util::sync_dir;
use crate::time::unix_millis;
use crate::wal::reader::WalReader;
use crate::wal::record::WalRecord;
use crate::wal::writer::WalWriter;

use super::FileMeta;

const CURRENT_FILE_NAME: &str = "CURRENT";
const CURRENT_TMP_FILE_NAME: &str = "CURRENT.tmp";
const MANIFEST_FILE_NAME: &str = "MANIFEST-000001";
const MANIFEST_RECORD_KEY: &[u8] = b"version";
const FORMAT_VERSION: u32 = 1;

/// Append-only metadata log describing the SSTables in the current version.
///
/// Each record contains a complete file set. Recovery uses the last complete
/// record, so a crash while appending either leaves the previous version
/// intact or installs the whole new one.
pub struct Manifest {
    writer: WalWriter,
    current: Vec<FileMeta>,
}

impl Manifest {
    pub fn open(dir: &Path) -> Result<Self, WalError> {
        fs::create_dir_all(dir)?;

        let current_path = dir.join(CURRENT_FILE_NAME);

        // A leftover temporary CURRENT is never authoritative.
        let _ = fs::remove_file(dir.join(CURRENT_TMP_FILE_NAME));

        if current_path.exists() {
            let name = fs::read_to_string(&current_path)?;
            let name = name.trim();

            if !is_manifest_name(name) {
                return Err(WalError::Corruption(format!(
                    "invalid CURRENT manifest name {name:?}"
                )));
            }

            let manifest_path = dir.join(name);

            if !manifest_path.exists() {
                return Err(WalError::Corruption(format!(
                    "CURRENT points to missing manifest {name}"
                )));
            }

            let (current, writer) = load_manifest(&manifest_path)?;

            return Ok(Self { writer, current });
        }

        // No CURRENT: either a new database or an older table-only layout.
        // Reference every existing table so its data remains visible.
        let current = existing_tables(dir)?;
        let manifest_path = dir.join(MANIFEST_FILE_NAME);

        if manifest_path.exists() {
            fs::remove_file(&manifest_path)?;
        }

        let mut writer = WalWriter::open(&manifest_path)?;

        write_edit(&mut writer, &VersionEdit::new(current.clone()))?;
        write_current(dir, MANIFEST_FILE_NAME)?;

        Ok(Self { writer, current })
    }

    pub fn current(&self) -> &[FileMeta] {
        &self.current
    }

    pub fn commit(&mut self, metas: &[FileMeta]) -> Result<(), WalError> {
        let edit = VersionEdit::new(metas.to_vec());

        write_edit(&mut self.writer, &edit)?;
        self.current = metas.to_vec();

        Ok(())
    }
}

fn load_manifest(path: &Path) -> Result<(Vec<FileMeta>, WalWriter), WalError> {
    let mut reader = WalReader::open(path)?;
    let scan = reader.scan()?;
    let mut current = Vec::new();

    for entry in &scan.entries {
        if entry.record.key() != MANIFEST_RECORD_KEY {
            return Err(WalError::Corruption(
                "manifest record has an unexpected key".to_string(),
            ));
        }

        current = VersionEdit::decode(entry.record.value())?.metas;
    }

    if scan.valid_len < scan.file_len {
        let file = OpenOptions::new().write(true).open(path)?;
        file.set_len(scan.valid_len)?;
        file.sync_all()?;
    }

    let writer = WalWriter::open(path)?;

    Ok((current, writer))
}

fn write_edit(writer: &mut WalWriter, edit: &VersionEdit) -> Result<(), WalError> {
    let payload = edit.encode()?;
    let record = WalRecord::new(unix_millis()?, MANIFEST_RECORD_KEY.to_vec(), payload);

    writer.append(&record)?;

    Ok(())
}

fn write_current(dir: &Path, name: &str) -> Result<(), WalError> {
    let tmp_path = dir.join(CURRENT_TMP_FILE_NAME);
    let current_path = dir.join(CURRENT_FILE_NAME);
    let mut file = File::create(&tmp_path)?;

    file.write_all(name.as_bytes())?;
    file.write_all(b"\n")?;
    file.sync_all()?;

    fs::rename(&tmp_path, &current_path)?;
    sync_dir(dir)?;

    Ok(())
}

fn is_manifest_name(name: &str) -> bool {
    name.strip_prefix("MANIFEST-").is_some_and(|suffix| {
        !suffix.is_empty() && suffix.chars().all(|character| character.is_ascii_digit())
    })
}

fn existing_tables(dir: &Path) -> Result<Vec<FileMeta>, WalError> {
    let mut numbers = Vec::new();

    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();

        if path.extension().and_then(|value| value.to_str()) != Some("sst") {
            continue;
        }

        let Some(stem) = path.file_stem().and_then(|value| value.to_str()) else {
            continue;
        };
        let Ok(number) = stem.parse::<u64>() else {
            continue;
        };

        numbers.push(number);
    }

    numbers.sort_unstable_by(|left, right| right.cmp(left));

    Ok(numbers
        .into_iter()
        .map(|number| FileMeta { number, level: 0 })
        .collect())
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct VersionEdit {
    metas: Vec<FileMeta>,
}

impl VersionEdit {
    fn new(metas: Vec<FileMeta>) -> Self {
        Self { metas }
    }

    fn encode(&self) -> Result<Vec<u8>, WalError> {
        let count = u32::try_from(self.metas.len())
            .map_err(|_| WalError::InvalidRecord("too many manifest files".to_string()))?;
        let mut data = Vec::with_capacity(8 + self.metas.len() * 12);

        data.extend_from_slice(&FORMAT_VERSION.to_le_bytes());
        data.extend_from_slice(&count.to_le_bytes());

        for meta in &self.metas {
            data.extend_from_slice(&meta.number.to_le_bytes());
            data.extend_from_slice(&u32::from(meta.level).to_le_bytes());
        }

        Ok(data)
    }

    fn decode(data: &[u8]) -> Result<Self, WalError> {
        if data.len() < 8 {
            return Err(WalError::Corruption(
                "manifest edit is shorter than its header".to_string(),
            ));
        }

        let format = u32::from_le_bytes(
            data[..4]
                .try_into()
                .map_err(|_| WalError::Corruption("invalid manifest format".to_string()))?,
        );

        if format != FORMAT_VERSION {
            return Err(WalError::Corruption(format!(
                "unsupported manifest format {format}"
            )));
        }

        let count = u32::from_le_bytes(
            data[4..8]
                .try_into()
                .map_err(|_| WalError::Corruption("invalid manifest file count".to_string()))?,
        ) as usize;

        let expected = count
            .checked_mul(12)
            .and_then(|bytes| bytes.checked_add(8))
            .ok_or_else(|| WalError::Corruption("manifest edit size overflows".to_string()))?;

        if data.len() != expected {
            return Err(WalError::Corruption(
                "manifest edit length does not match its file count".to_string(),
            ));
        }

        let mut metas = Vec::with_capacity(count);
        let mut seen = BTreeSet::new();
        let mut offset = 8;

        for _ in 0..count {
            let number = u64::from_le_bytes(
                data[offset..offset + 8]
                    .try_into()
                    .map_err(|_| WalError::Corruption("invalid file number".to_string()))?,
            );
            let level = u32::from_le_bytes(
                data[offset + 8..offset + 12]
                    .try_into()
                    .map_err(|_| WalError::Corruption("invalid file level".to_string()))?,
            );
            let level = u8::try_from(level).map_err(|_| {
                WalError::Corruption(format!("manifest file level {level} is too large"))
            })?;

            if !seen.insert(number) {
                return Err(WalError::Corruption(format!(
                    "duplicate file number {number} in manifest"
                )));
            }

            metas.push(FileMeta { number, level });
            offset += 12;
        }

        Ok(Self { metas })
    }
}
