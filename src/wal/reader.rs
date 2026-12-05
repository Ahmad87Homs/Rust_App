use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

use crate::error::WalError;
use crate::index::WalLocation;
use crate::wal::record::WalRecord;

const MIN_RECORD_SIZE: u32 = 24;
const MAX_RECORD_SIZE: u32 = 64 * 1024 * 1024;
const HEADER_SIZE: u64 = 8;

/// A record found while scanning the WAL, together with its location.
pub struct WalEntry {
    pub location: WalLocation,
    pub record: WalRecord,
}

/// Outcome of a sequential WAL scan during recovery.
pub struct ScanResult {
    /// Every complete, valid record found, in WAL order.
    pub entries: Vec<WalEntry>,
    /// Byte offset of the end of the last valid record.
    pub valid_len: u64,
    /// Total size of the file when it was scanned.
    pub file_len: u64,
}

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

    /// Scans the WAL from offset zero and returns every complete record.
    ///
    /// An incomplete final record is treated as a torn write: scanning stops
    /// at the last valid boundary and reports it through [`ScanResult::valid_len`].
    /// A complete record with a bad checksum is reported as corruption.
    pub fn scan(&mut self) -> Result<ScanResult, WalError> {
        let file_len = self.file.metadata()?.len();
        let mut entries = Vec::new();
        let mut offset = 0u64;

        self.file.seek(SeekFrom::Start(0))?;

        while offset < file_len {
            let remaining = file_len - offset;

            // A partial header cannot describe a record: torn tail.
            if remaining < HEADER_SIZE {
                break;
            }

            let mut header = [0u8; HEADER_SIZE as usize];
            self.file.read_exact(&mut header)?;

            let size = u32::from_le_bytes(
                header[4..8]
                    .try_into()
                    .map_err(|_| WalError::Corruption("invalid record size field".to_string()))?,
            );

            if !(MIN_RECORD_SIZE..=MAX_RECORD_SIZE).contains(&size) {
                return Err(WalError::Corruption(format!(
                    "invalid record size {size} at offset {offset}"
                )));
            }

            let size_u64 = u64::from(size);

            // The header claims more bytes than remain: torn tail.
            if size_u64 > remaining {
                break;
            }

            let mut buffer = vec![0u8; size as usize];
            buffer[..HEADER_SIZE as usize].copy_from_slice(&header);
            self.file.read_exact(&mut buffer[HEADER_SIZE as usize..])?;

            let record = WalRecord::decode(&buffer)?;

            entries.push(WalEntry {
                location: WalLocation {
                    offset,
                    record_size: size,
                },
                record,
            });

            offset += size_u64;
        }

        Ok(ScanResult {
            entries,
            valid_len: offset,
            file_len,
        })
    }
}
