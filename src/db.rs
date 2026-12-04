use std::collections::HashMap;
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::error::WalError;
use crate::index::Index;
use crate::wal::reader::WalReader;
use crate::wal::record::WalRecord;
use crate::wal::writer::WalWriter;

/// Name of the single append-only log inside the database directory.
const WAL_FILE_NAME: &str = "000001.log";

/// Temporary output of an in-progress compaction.
const COMPACT_TMP_FILE_NAME: &str = "000001.log.compact";

/// The previous log while a compacted log is being swapped in.
const COMPACT_OLD_FILE_NAME: &str = "000001.log.old";

/// A small, single-process, append-only key-value database.
///
/// The index only stores where each key's latest record lives in the WAL; the
/// values themselves are always read back from disk.
pub struct Db {
    index: Index,
    writer: WalWriter,
    reader: WalReader,
    dir: PathBuf,
}

impl Db {
    /// Opens (or creates) the database in `path`.
    ///
    /// `path` is the database directory; the WAL lives at
    /// `<path>/000001.log`. Opening rebuilds the index by scanning the WAL,
    /// truncates an incomplete final record, and rolls back an interrupted
    /// compaction.
    pub fn open(path: impl AsRef<Path>) -> Result<Self, WalError> {
        let dir = path.as_ref();

        fs::create_dir_all(dir)?;
        recover_compaction_artifacts(dir)?;

        let wal_path = dir.join(WAL_FILE_NAME);
        let mut index = Index::new();

        if wal_path.exists() {
            let mut scan_reader = WalReader::open(&wal_path)?;
            let scan = scan_reader.scan()?;

            for entry in scan.entries {
                index.insert(entry.record.key().to_vec(), entry.location);
            }

            // Remove a torn tail before accepting new writes, so the writer
            // starts at a valid record boundary.
            if scan.valid_len < scan.file_len {
                let file = OpenOptions::new().write(true).open(&wal_path)?;

                file.set_len(scan.valid_len)?;
                file.sync_all()?;
            }
        }

        // Creates the WAL (and syncs its directory entry) when it is missing.
        let writer = WalWriter::open(&wal_path)?;
        let reader = WalReader::open(&wal_path)?;

        Ok(Self {
            index,
            writer,
            reader,
            dir: dir.to_path_buf(),
        })
    }

    /// Appends a record and publishes its location in the index.
    ///
    /// The index is updated only after the WAL append has been synchronized,
    /// so a successful insert is always recoverable.
    pub fn insert(&mut self, key: &[u8], value: &[u8]) -> Result<(), WalError> {
        let timestamp = unix_millis()?;
        let record = WalRecord::new(timestamp, key.to_vec(), value.to_vec());

        let location = self.writer.append(&record)?;

        self.index.insert(key.to_vec(), location);

        Ok(())
    }

    /// Reads the latest value for `key`, or `None` if it does not exist.
    pub fn read(&mut self, key: &[u8]) -> Result<Option<Vec<u8>>, WalError> {
        let Some(location) = self.index.get(key).copied() else {
            return Ok(None);
        };

        let record = self.reader.read_record(location)?;

        // Defend against a wrong index entry or a corrupted location.
        if record.key() != key {
            return Err(WalError::Corruption(format!(
                "index entry for key points at a different record (offset {})",
                location.offset
            )));
        }

        Ok(Some(record.value().to_vec()))
    }

    /// Rewrites the WAL with only the latest record per key.
    ///
    /// This consumes the database because all file handles must be closed
    /// before the compacted file can replace the old one. A new `Db` is
    /// returned on success.
    pub fn compact(self) -> Result<Self, WalError> {
        // Destructuring closes the writer and reader handles, which matters on
        // platforms that refuse to rename files that are still open.
        let Db { dir, .. } = self;

        let wal_path = dir.join(WAL_FILE_NAME);
        if !wal_path.exists() {
            return Self::open(&dir);
        }

        let tmp_path = dir.join(COMPACT_TMP_FILE_NAME);
        let old_path = dir.join(COMPACT_OLD_FILE_NAME);

        write_compacted_wal(&wal_path, &tmp_path)?;
        replace_wal(&dir, &wal_path, &tmp_path, &old_path)?;

        Self::open(&dir)
    }
}

/// Cleans up artifacts left by a crash during compaction.
///
/// If the log was moved aside but the compacted file never landed, the old log
/// is restored. Any partial output is discarded.
fn recover_compaction_artifacts(dir: &Path) -> Result<(), WalError> {
    let wal_path = dir.join(WAL_FILE_NAME);
    let tmp_path = dir.join(COMPACT_TMP_FILE_NAME);
    let old_path = dir.join(COMPACT_OLD_FILE_NAME);

    if !wal_path.exists() && old_path.exists() {
        fs::rename(&old_path, &wal_path)?;
        sync_dir(dir)?;
    }

    if tmp_path.exists() {
        fs::remove_file(&tmp_path)?;
    }

    if old_path.exists() {
        fs::remove_file(&old_path)?;
    }

    sync_dir(dir)?;

    Ok(())
}

/// Writes only the latest record for each key to `tmp_path`.
fn write_compacted_wal(wal_path: &Path, tmp_path: &Path) -> Result<(), WalError> {
    let mut reader = WalReader::open(wal_path)?;
    let scan = reader.scan()?;

    let mut latest = HashMap::new();
    for (index, entry) in scan.entries.iter().enumerate() {
        latest.insert(entry.record.key().to_vec(), index);
    }

    let mut file = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .open(tmp_path)?;

    for (index, entry) in scan.entries.iter().enumerate() {
        if latest.get(entry.record.key()).copied() == Some(index) {
            file.write_all(&entry.record.encode()?)?;
        }
    }

    file.sync_all()?;

    Ok(())
}

/// Swaps the compacted log into place, keeping the old one until it succeeds.
fn replace_wal(
    dir: &Path,
    wal_path: &Path,
    tmp_path: &Path,
    old_path: &Path,
) -> Result<(), WalError> {
    if old_path.exists() {
        fs::remove_file(old_path)?;
    }

    fs::rename(wal_path, old_path)?;

    if let Err(error) = fs::rename(tmp_path, wal_path) {
        // Best-effort rollback to the pre-compaction log.
        let _ = fs::rename(old_path, wal_path);

        return Err(error.into());
    }

    fs::remove_file(old_path)?;
    sync_dir(dir)?;

    Ok(())
}

#[cfg(unix)]
fn sync_dir(dir: &Path) -> Result<(), WalError> {
    use std::fs::File;

    File::open(dir)?.sync_all()?;

    Ok(())
}

#[cfg(not(unix))]
fn sync_dir(_dir: &Path) -> Result<(), WalError> {
    // `std` cannot open a directory as a file on Windows. The project targets
    // Linux first, where this call makes the rename durable.
    Ok(())
}

fn unix_millis() -> Result<u64, WalError> {
    let millis = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(io::Error::other)?
        .as_millis();

    u64::try_from(millis).map_err(|_| WalError::InvalidRecord("timestamp overflow".to_string()))
}
