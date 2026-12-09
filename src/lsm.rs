use std::collections::BTreeSet;
use std::fs::{self, OpenOptions};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::error::WalError;
use crate::fs_util::sync_dir;
use crate::memtable::{InternalKey, MAX_SEQUENCE, Memtable, ValueKind};
use crate::snapshot::{ScanResult, Snapshot};
use crate::sstable::{SSTableReader, SSTableWriter};
use crate::time::unix_millis;
use crate::version::{FileMeta, Manifest, Version};
use crate::wal::reader::WalReader;
use crate::wal::record::WalRecord;
use crate::wal::writer::WalWriter;

/// Write-ahead log for unflushed memtable writes.
const WAL_FILE_NAME: &str = "000001.wal";

/// One byte of kind plus an eight-byte sequence number.
const WAL_PAYLOAD_HEADER_LEN: usize = 9;

/// A small LSM database: a mutable memtable plus immutable SSTables.
///
/// Every write is appended to a write-ahead log and synchronized before it is
/// applied to the memtable, so an acknowledged write survives a process exit
/// even without an explicit [`LsmDb::flush`]. A flush moves the memtable into
/// an SSTable and then truncates the log. File lifecycle changes are published
/// through an append-only manifest.
pub struct LsmDb {
    dir: PathBuf,
    memtable: Memtable,
    version: Arc<Version>,
    manifest: Manifest,
    wal_writer: WalWriter,
    /// Whether the WAL may contain records not yet represented by an SSTable.
    wal_dirty: bool,
    next_sequence: u64,
    next_file_number: u64,
}

impl LsmDb {
    pub fn open(path: impl AsRef<Path>) -> Result<Self, WalError> {
        let dir = path.as_ref().to_path_buf();
        fs::create_dir_all(&dir)?;

        let manifest = Manifest::open(&dir)?;
        let version = Arc::new(Version::from_metas(&dir, manifest.current())?);

        let wal_path = dir.join(WAL_FILE_NAME);
        let mut memtable = Memtable::new();
        let max_wal_sequence = replay_wal(&wal_path, &mut memtable)?;
        let max_sequence = version.max_sequence().max(max_wal_sequence);

        // Compute the next number before orphan cleanup so a deleted orphan's
        // number is never reused.
        let max_file_number = max_on_disk_file_number(&dir)?;
        let wal_writer = WalWriter::open(&wal_path)?;

        let db = Self {
            dir,
            memtable,
            version,
            manifest,
            wal_writer,
            wal_dirty: max_wal_sequence > 0,
            next_sequence: max_sequence.saturating_add(1),
            next_file_number: max_file_number.saturating_add(1),
        };

        db.cleanup_unreferenced_files()?;

        Ok(db)
    }

    pub fn put(&mut self, key: &[u8], value: &[u8]) -> Result<(), WalError> {
        let sequence = self.allocate_sequence()?;
        let payload = encode_wal_payload(sequence, ValueKind::Put, value);
        let record = WalRecord::new(unix_millis()?, key.to_vec(), payload);

        self.wal_writer.append(&record)?;
        self.wal_dirty = true;
        self.memtable.put(sequence, key.to_vec(), value.to_vec());

        Ok(())
    }

    pub fn delete(&mut self, key: &[u8]) -> Result<(), WalError> {
        let sequence = self.allocate_sequence()?;
        let payload = encode_wal_payload(sequence, ValueKind::Delete, &[]);
        let record = WalRecord::new(unix_millis()?, key.to_vec(), payload);

        self.wal_writer.append(&record)?;
        self.wal_dirty = true;
        self.memtable.delete(sequence, key.to_vec());

        Ok(())
    }

    pub fn get(&self, key: &[u8]) -> Result<Option<Vec<u8>>, WalError> {
        self.get_at(key, self.next_sequence.saturating_sub(1))
    }

    pub fn get_at(&self, key: &[u8], snapshot: u64) -> Result<Option<Vec<u8>>, WalError> {
        if let Some(visible) = self.memtable.get(key, snapshot) {
            return Ok(visible.map(|value| value.to_vec()));
        }

        if let Some(visible) = self.version.get(key, snapshot)? {
            return Ok(visible);
        }

        Ok(None)
    }

    /// Captures a stable view of the current memtable and SSTables.
    pub fn snapshot(&self) -> Snapshot {
        Snapshot::new(
            self.memtable.clone(),
            Arc::clone(&self.version),
            self.next_sequence.saturating_sub(1),
        )
    }

    /// Returns live key/value pairs in ascending key order.
    ///
    /// `start` is inclusive and `end` is exclusive; either may be unbounded.
    pub fn scan(&self, start: Option<&[u8]>, end: Option<&[u8]>) -> ScanResult {
        self.snapshot().scan(start, end)
    }

    /// Writes the current memtable to a new level-0 SSTable.
    ///
    /// Returns `false` when the memtable was already empty.
    pub fn flush(&mut self) -> Result<bool, WalError> {
        if self.memtable.is_empty() {
            // A previous flush may have installed its SSTable but failed to
            // truncate the log. Retrying should still make progress.
            if self.wal_dirty {
                self.wal_writer.reset()?;
                self.wal_dirty = false;
            }

            return Ok(false);
        }

        let entries = self.memtable.take_entries();
        let number = self.next_file_number;
        self.next_file_number = number.saturating_add(1);

        let final_path = self.dir.join(format!("{number:06}.sst"));
        let tmp_path = self.dir.join(format!("{number:06}.sst.tmp"));

        let write_result = write_sstable(&tmp_path, &entries)
            .and_then(|()| {
                fs::rename(&tmp_path, &final_path)?;
                Ok(())
            })
            .and_then(|()| sync_dir(&self.dir))
            .and_then(|()| SSTableReader::open(&final_path).map(Arc::new));

        let reader = match write_result {
            Ok(reader) => reader,
            Err(error) => {
                let _ = fs::remove_file(&tmp_path);
                let _ = fs::remove_file(&final_path);
                self.memtable.restore_entries(entries);
                return Err(error);
            }
        };

        let meta = FileMeta { number, level: 0 };
        let new_version = self.version.with_file(meta, Arc::clone(&reader));
        let metas = new_version.metas();

        if let Err(error) = self.manifest.commit(&metas) {
            // A failed manifest append may or may not have reached the disk.
            // Leave the table in place and restore the memtable: recovery can
            // either use the table or discard it as an orphan.
            self.memtable.restore_entries(entries);
            return Err(error);
        }

        self.version = Arc::new(new_version);

        // The SSTable is durable and installed, so the log records it covers
        // can be discarded. A crash between these two steps merely replays
        // records that are already in the table; duplicate versions are safe.
        self.wal_writer.reset()?;
        self.wal_dirty = false;

        Ok(true)
    }

    /// Merges every SSTable into one level-1 file.
    ///
    /// Because all files are merged into the bottom level in one version
    /// install, tombstones and older versions can be dropped safely. A held
    /// snapshot keeps its own in-memory readers, so deleting the old files does
    /// not invalidate it.
    ///
    /// Returns `false` when there was nothing to compact.
    pub fn compact(&mut self) -> Result<bool, WalError> {
        self.flush()?;

        let old_version = Arc::clone(&self.version);

        if old_version.file_count() == 0 {
            return Ok(false);
        }
        if old_version.l0_count() == 0 && old_version.file_count() == 1 {
            return Ok(false);
        }

        let mut entries = old_version.entries()?;
        entries.sort_by(|(left, _), (right, _)| left.cmp(right));

        let mut live = Vec::new();
        let mut last_user_key: Option<Vec<u8>> = None;

        for (key, value) in entries {
            if last_user_key.as_deref() == Some(key.user_key()) {
                continue;
            }

            last_user_key = Some(key.user_key().to_vec());

            if key.kind() == ValueKind::Put {
                live.push((key, value));
            }
        }

        let number = self.next_file_number;
        self.next_file_number = number.saturating_add(1);

        if live.is_empty() {
            self.manifest.commit(&[])?;
            self.version = Arc::new(Version::empty());
            remove_old_files(&self.dir, &old_version, number)?;
            sync_dir(&self.dir)?;

            return Ok(true);
        }

        let final_path = self.dir.join(format!("{number:06}.sst"));
        let tmp_path = self.dir.join(format!("{number:06}.sst.tmp"));

        let write_result = write_sstable(&tmp_path, &live)
            .and_then(|()| {
                fs::rename(&tmp_path, &final_path)?;
                Ok(())
            })
            .and_then(|()| sync_dir(&self.dir))
            .and_then(|()| SSTableReader::open(&final_path).map(Arc::new));

        let reader = match write_result {
            Ok(reader) => reader,
            Err(error) => {
                let _ = fs::remove_file(&tmp_path);
                let _ = fs::remove_file(&final_path);
                return Err(error);
            }
        };

        let new_version = Version::from_files(vec![(FileMeta { number, level: 1 }, reader)]);
        let metas = new_version.metas();

        // On failure the new table stays on disk for recovery while this
        // handle continues serving the old version.
        self.manifest.commit(&metas)?;

        self.version = Arc::new(new_version);

        remove_old_files(&self.dir, &old_version, number)?;
        sync_dir(&self.dir)?;

        Ok(true)
    }

    pub fn memtable_len(&self) -> usize {
        self.memtable.len()
    }

    pub fn sstable_count(&self) -> usize {
        self.version.file_count()
    }

    pub fn l0_count(&self) -> usize {
        self.version.l0_count()
    }

    pub fn level_count(&self, level: usize) -> usize {
        self.version.level_count(level)
    }

    /// The sequence number that the next write will use.
    pub fn next_sequence(&self) -> u64 {
        self.next_sequence
    }

    fn allocate_sequence(&mut self) -> Result<u64, WalError> {
        if self.next_sequence > MAX_SEQUENCE {
            return Err(WalError::InvalidRecord(
                "sequence number space is exhausted".to_string(),
            ));
        }

        let sequence = self.next_sequence;
        self.next_sequence += 1;

        Ok(sequence)
    }

    fn cleanup_unreferenced_files(&self) -> Result<(), WalError> {
        let referenced = self
            .version
            .metas()
            .into_iter()
            .map(|meta| meta.number)
            .collect::<BTreeSet<_>>();

        for entry in fs::read_dir(&self.dir)? {
            let entry = entry?;
            let path = entry.path();
            let extension = path.extension().and_then(|value| value.to_str());

            if extension == Some("tmp") {
                let _ = fs::remove_file(&path);
                continue;
            }

            if extension != Some("sst") {
                continue;
            }

            let Some(stem) = path.file_stem().and_then(|value| value.to_str()) else {
                continue;
            };
            let Ok(number) = stem.parse::<u64>() else {
                continue;
            };

            if !referenced.contains(&number) {
                fs::remove_file(&path)?;
            }
        }

        sync_dir(&self.dir)?;

        Ok(())
    }
}

fn max_on_disk_file_number(dir: &Path) -> Result<u64, WalError> {
    let mut max_number = 0;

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

        max_number = max_number.max(number);
    }

    Ok(max_number)
}

fn remove_old_files(dir: &Path, version: &Version, new_number: u64) -> Result<(), WalError> {
    for meta in version.metas() {
        if meta.number == new_number {
            continue;
        }

        let path = dir.join(format!("{:06}.sst", meta.number));
        let _ = fs::remove_file(path);
    }

    Ok(())
}

/// Encodes one LSM operation as `kind || sequence || value`.
///
/// The WAL record's key is the user key. Keeping the kind and sequence in the
/// value lets the generic WAL layer stay unaware of LSM-specific metadata.
fn encode_wal_payload(sequence: u64, kind: ValueKind, value: &[u8]) -> Vec<u8> {
    let mut payload = Vec::with_capacity(WAL_PAYLOAD_HEADER_LEN + value.len());

    payload.push(kind as u8);
    payload.extend_from_slice(&sequence.to_le_bytes());
    payload.extend_from_slice(value);

    payload
}

fn decode_wal_payload(payload: &[u8]) -> Result<(u64, ValueKind, &[u8]), WalError> {
    if payload.len() < WAL_PAYLOAD_HEADER_LEN {
        return Err(WalError::Corruption(
            "LSM WAL payload is shorter than its header".to_string(),
        ));
    }

    let kind = match payload[0] {
        0 => ValueKind::Delete,
        1 => ValueKind::Put,
        other => {
            return Err(WalError::Corruption(format!(
                "invalid LSM WAL value kind {other}"
            )));
        }
    };

    let sequence_bytes: [u8; 8] = payload[1..WAL_PAYLOAD_HEADER_LEN]
        .try_into()
        .map_err(|_| WalError::Corruption("invalid LSM WAL sequence".to_string()))?;
    let sequence = u64::from_le_bytes(sequence_bytes);

    if sequence == 0 || sequence > MAX_SEQUENCE {
        return Err(WalError::Corruption(format!(
            "LSM WAL sequence {sequence} is out of range"
        )));
    }

    Ok((sequence, kind, &payload[WAL_PAYLOAD_HEADER_LEN..]))
}

/// Replays the WAL into `memtable` and truncates an incomplete final record.
///
/// Returns the highest sequence number found in the log, or zero when the log
/// is missing or empty.
fn replay_wal(path: &Path, memtable: &mut Memtable) -> Result<u64, WalError> {
    if !path.exists() {
        return Ok(0);
    }

    let mut reader = WalReader::open(path)?;
    let scan = reader.scan()?;
    let mut max_sequence = 0;

    for entry in &scan.entries {
        let (sequence, kind, value) = decode_wal_payload(entry.record.value())?;

        match kind {
            ValueKind::Put => {
                memtable.put(sequence, entry.record.key().to_vec(), value.to_vec());
            }

            ValueKind::Delete => {
                memtable.delete(sequence, entry.record.key().to_vec());
            }
        }

        max_sequence = max_sequence.max(sequence);
    }

    // A torn final record was never acknowledged, so discarding it is safe.
    if scan.valid_len < scan.file_len {
        let file = OpenOptions::new().write(true).open(path)?;
        file.set_len(scan.valid_len)?;
        file.sync_all()?;
    }

    Ok(max_sequence)
}

fn write_sstable(path: &Path, entries: &[(InternalKey, Vec<u8>)]) -> Result<(), WalError> {
    let mut writer = SSTableWriter::create(path)?;

    for (key, value) in entries {
        writer.add(key, value)?;
    }

    writer.finish()
}
