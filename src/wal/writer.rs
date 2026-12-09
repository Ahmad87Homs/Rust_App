use std::fs::{File, OpenOptions};
use std::io::{Seek, SeekFrom, Write};
use std::path::Path;

use crate::error::WalError;
use crate::index::WalLocation;
use crate::wal::record::WalRecord;

/// Appends records to the write-ahead log and synchronizes them to durable
/// storage.
pub struct WalWriter {
    file: File,
    current_offset: u64,
    poisoned: bool,
}

impl WalWriter {
    /// Opens the WAL for appending, creating it if necessary.
    ///
    /// The writer starts at the end of the existing file, so records appended
    /// after a restart follow the records that were already there.
    pub fn open(path: impl AsRef<Path>) -> Result<Self, WalError> {
        let path = path.as_ref();

        let (mut file, created) = match OpenOptions::new().write(true).create_new(true).open(path) {
            Ok(file) => (file, true),

            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                let file = OpenOptions::new().write(true).open(path)?;

                (file, false)
            }

            Err(error) => return Err(error.into()),
        };

        // Synchronizing the file's contents does not make a newly created
        // directory entry durable; the parent directory must be synced too.
        if created {
            sync_parent_dir(path)?;
        }

        let current_offset = file.seek(SeekFrom::End(0))?;

        Ok(Self {
            file,
            current_offset,
            poisoned: false,
        })
    }

    /// Encodes and appends one record, then synchronizes it to disk.
    ///
    /// The returned location is only produced after `sync_data` succeeds. If
    /// either the write or the synchronization fails, the writer is poisoned
    /// because its position may no longer be a record boundary.
    pub fn append(&mut self, record: &WalRecord) -> Result<WalLocation, WalError> {
        self.append_with_sync(record, true)
    }

    /// Appends one record and optionally synchronizes it to disk.
    ///
    /// With `sync = false`, the bytes are handed to the operating system but
    /// are not forced to stable storage before the call returns. A later
    /// [`WalWriter::reset`] (which uses `sync_all`) or file close still makes
    /// the data durable according to the platform's normal rules.
    pub fn append_with_sync(
        &mut self,
        record: &WalRecord,
        sync: bool,
    ) -> Result<WalLocation, WalError> {
        if self.poisoned {
            return Err(WalError::WriterPoisoned);
        }

        // Encoding errors happen before the file is modified.
        let encoded = record.encode()?;

        let record_size = u32::try_from(encoded.len())
            .map_err(|_| WalError::InvalidRecord("record is too large".to_string()))?;

        let offset = self.current_offset;

        let next_offset = offset
            .checked_add(u64::from(record_size))
            .ok_or_else(|| WalError::InvalidRecord("WAL offset overflow".to_string()))?;

        if let Err(error) = self.file.write_all(&encoded) {
            self.poisoned = true;

            return Err(error.into());
        }

        if sync {
            if let Err(error) = self.file.sync_data() {
                self.poisoned = true;

                return Err(error.into());
            }
        } else if let Err(error) = self.file.flush() {
            // `File` is not user-space buffered, but flushing keeps the
            // contract explicit and surfaces an I/O error before the record
            // is acknowledged.
            self.poisoned = true;

            return Err(error.into());
        }

        // Publish the new offset only after the write has been accepted.
        self.current_offset = next_offset;

        Ok(WalLocation {
            offset,
            record_size,
        })
    }

    /// Truncates the log to zero bytes and rewinds the writer.
    ///
    /// This is used after a memtable has been made durable in an SSTable. The
    /// truncation is synchronized so a restart sees an empty log rather than
    /// stale records. If the truncation fails, the writer is poisoned because
    /// its position may no longer match the file contents.
    pub fn reset(&mut self) -> Result<(), WalError> {
        if self.poisoned {
            return Err(WalError::WriterPoisoned);
        }

        if let Err(error) = self.file.set_len(0) {
            self.poisoned = true;

            return Err(error.into());
        }

        if let Err(error) = self.file.seek(SeekFrom::Start(0)) {
            self.poisoned = true;

            return Err(error.into());
        }

        if let Err(error) = self.file.sync_all() {
            self.poisoned = true;

            return Err(error.into());
        }

        self.current_offset = 0;

        Ok(())
    }
}

#[cfg(unix)]
fn sync_parent_dir(path: &Path) -> Result<(), WalError> {
    let parent = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));

    File::open(parent)?.sync_all()?;

    Ok(())
}

#[cfg(not(unix))]
fn sync_parent_dir(_path: &Path) -> Result<(), WalError> {
    // `std` cannot open a directory as a file on Windows. The project targets
    // Linux first, where this call makes the new directory entry durable.
    Ok(())
}
