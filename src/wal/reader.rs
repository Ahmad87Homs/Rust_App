use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

use crate::error::WalError;
use crate::index::WalLocation;
use crate::wal::record::WalRecord;

const MIN_RECORD_SIZE: u32 = 24;
const MAX_RECORD_SIZE: u32 = 64 * 1024 * 1024;

/// Reads records back from the write-ahead log by their indexed location.
pub struct WalReader {
    file: File,
}

impl WalReader {
    pub fn open(path: impl AsRef<Path>) -> Result<Self, WalError> {
        let file = File::open(path)?;

        Ok(Self { file })
    }

    /// Reads and decodes the single record at `location`.
    ///
    /// The index supplies the exact byte range, so this performs one seek and
    /// one fixed-size read instead of scanning the log.
    pub fn read_record(&mut self, location: WalLocation) -> Result<WalRecord, WalError> {
        let size = location.record_size;

        if !(MIN_RECORD_SIZE..=MAX_RECORD_SIZE).contains(&size) {
            return Err(WalError::Corruption(
                "invalid record size in index".to_string(),
            ));
        }

        self.file.seek(SeekFrom::Start(location.offset))?;

        let mut buffer = vec![0u8; size as usize];

        self.file.read_exact(&mut buffer)?;

        // Decoding validates the size field and the CRC32 checksum.
        WalRecord::decode(&buffer)
    }
}
