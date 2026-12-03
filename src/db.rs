use std::fs::{self, OpenOptions};
use std::io;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use crate::error::WalError;
use crate::index::Index;
use crate::wal::reader::WalReader;
use crate::wal::record::WalRecord;
use crate::wal::writer::WalWriter;

/// Name of the single append-only log inside the database directory.
const WAL_FILE_NAME: &str = "000001.log";

/// A small, single-process, append-only key-value database.
///
/// The index only stores where each key's latest record lives in the WAL; the
/// values themselves are always read back from disk.
pub struct Db {
    index: Index,
    writer: WalWriter,
    reader: WalReader,
}

impl Db {
    /// Opens (or creates) the database in `path`.
    ///
    /// `path` is the database directory; the WAL lives at
    /// `<path>/000001.log`. Opening rebuilds the index by scanning the WAL and
    /// truncates an incomplete final record.
    pub fn open(path: impl AsRef<Path>) -> Result<Self, WalError> {
        let dir = path.as_ref();

        fs::create_dir_all(dir)?;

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
}

fn unix_millis() -> Result<u64, WalError> {
    let millis = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(io::Error::other)?
        .as_millis();

    u64::try_from(millis).map_err(|_| WalError::InvalidRecord("timestamp overflow".to_string()))
}
