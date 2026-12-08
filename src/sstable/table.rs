use std::cmp::Ordering;
use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};

use crate::error::WalError;
use crate::memtable::{InternalKey, MAX_SEQUENCE, ValueKind};

use super::block::{Block, BlockBuilder};

const BLOCK_SIZE: usize = 4096;
const FOOTER_SIZE: usize = 32;
const MAGIC: u64 = 0x4d4c_534d_5f53_5354;

#[derive(Debug, Clone, Copy)]
struct BlockHandle {
    offset: u64,
    size: u64,
}

impl BlockHandle {
    fn encode(self) -> [u8; 16] {
        let mut encoded = [0_u8; 16];
        encoded[..8].copy_from_slice(&self.offset.to_le_bytes());
        encoded[8..].copy_from_slice(&self.size.to_le_bytes());

        encoded
    }

    fn decode(data: &[u8]) -> Result<Self, WalError> {
        if data.len() != 16 {
            return Err(WalError::Corruption(
                "block handle must be 16 bytes".to_string(),
            ));
        }

        let offset = u64::from_le_bytes(
            data[..8]
                .try_into()
                .map_err(|_| WalError::Corruption("invalid block handle offset".to_string()))?,
        );
        let size = u64::from_le_bytes(
            data[8..]
                .try_into()
                .map_err(|_| WalError::Corruption("invalid block handle size".to_string()))?,
        );

        Ok(Self { offset, size })
    }
}

/// Writes a sorted sequence of internal records into an SSTable file.
pub struct SSTableWriter {
    file: File,
    offset: u64,
    data_block: BlockBuilder,
    index_block: BlockBuilder,
    last_key: Option<InternalKey>,
    max_sequence: u64,
}

impl SSTableWriter {
    pub fn create(path: impl AsRef<Path>) -> Result<Self, WalError> {
        let file = File::create(path)?;

        Ok(Self {
            file,
            offset: 0,
            data_block: BlockBuilder::new(),
            index_block: BlockBuilder::new(),
            last_key: None,
            max_sequence: 0,
        })
    }

    pub fn add(&mut self, key: &InternalKey, value: &[u8]) -> Result<(), WalError> {
        if self
            .last_key
            .as_ref()
            .is_some_and(|last| key.cmp(last) != Ordering::Greater)
        {
            return Err(WalError::InvalidRecord(format!(
                "SSTable keys must be strictly increasing (user key {:?})",
                key.user_key()
            )));
        }

        self.data_block.add(key, value)?;
        self.max_sequence = self.max_sequence.max(key.sequence());
        self.last_key = Some(key.clone());

        if self.data_block.estimated_size() >= BLOCK_SIZE {
            self.flush_data_block()?;
        }

        Ok(())
    }

    pub fn finish(mut self) -> Result<(), WalError> {
        self.flush_data_block()?;

        let index_block = std::mem::take(&mut self.index_block).finish()?;
        let index_offset = self.offset;
        let index_size = u64::try_from(index_block.len())
            .map_err(|_| WalError::InvalidRecord("index block is too large".to_string()))?;

        self.file.write_all(&index_block)?;
        self.offset += index_size;

        let mut footer = [0_u8; FOOTER_SIZE];
        footer[..8].copy_from_slice(&index_offset.to_le_bytes());
        footer[8..16].copy_from_slice(&index_size.to_le_bytes());
        footer[16..24].copy_from_slice(&self.max_sequence.to_le_bytes());
        footer[24..32].copy_from_slice(&MAGIC.to_le_bytes());

        self.file.write_all(&footer)?;
        self.file.sync_all()?;

        Ok(())
    }

    fn flush_data_block(&mut self) -> Result<(), WalError> {
        if self.data_block.is_empty() {
            return Ok(());
        }

        let block = std::mem::take(&mut self.data_block).finish()?;
        let offset = self.offset;
        let size = u64::try_from(block.len())
            .map_err(|_| WalError::InvalidRecord("data block is too large".to_string()))?;

        self.file.write_all(&block)?;
        self.offset += size;

        let last_key = self
            .last_key
            .as_ref()
            .ok_or_else(|| WalError::Corruption("data block has no last key".to_string()))?;
        let handle = BlockHandle { offset, size };

        self.index_block.add(last_key, &handle.encode())?;

        Ok(())
    }
}

/// A memory-resident view of an SSTable file.
///
/// The file is read completely into memory when opened. That keeps the first
/// implementation simple and portable; a block cache and positional reads can
/// replace it later without changing the on-disk format.
pub struct SSTableReader {
    path: PathBuf,
    data: Vec<u8>,
    index: Vec<(InternalKey, BlockHandle)>,
    max_sequence: u64,
}

impl SSTableReader {
    pub fn open(path: impl AsRef<Path>) -> Result<Self, WalError> {
        let path = path.as_ref().to_path_buf();
        let data = fs::read(&path)?;

        if data.len() < FOOTER_SIZE {
            return Err(WalError::Corruption(
                "SSTable is shorter than its footer".to_string(),
            ));
        }

        let footer_start = data.len() - FOOTER_SIZE;
        let footer = &data[footer_start..];
        let index_offset = u64::from_le_bytes(
            footer[..8]
                .try_into()
                .map_err(|_| WalError::Corruption("invalid index offset".to_string()))?,
        );
        let index_size = u64::from_le_bytes(
            footer[8..16]
                .try_into()
                .map_err(|_| WalError::Corruption("invalid index size".to_string()))?,
        );
        let max_sequence = u64::from_le_bytes(
            footer[16..24]
                .try_into()
                .map_err(|_| WalError::Corruption("invalid max sequence".to_string()))?,
        );
        let magic = u64::from_le_bytes(
            footer[24..32]
                .try_into()
                .map_err(|_| WalError::Corruption("invalid footer magic".to_string()))?,
        );

        if magic != MAGIC {
            return Err(WalError::Corruption(format!(
                "SSTable magic mismatch: {magic:#x}"
            )));
        }
        if max_sequence > MAX_SEQUENCE {
            return Err(WalError::Corruption(
                "SSTable sequence exceeds the maximum".to_string(),
            ));
        }

        let index_start = usize::try_from(index_offset)
            .map_err(|_| WalError::Corruption("SSTable index offset is too large".to_string()))?;
        let index_size = usize::try_from(index_size)
            .map_err(|_| WalError::Corruption("SSTable index size is too large".to_string()))?;
        let index_end = index_start
            .checked_add(index_size)
            .ok_or_else(|| WalError::Corruption("SSTable index range overflows".to_string()))?;

        if index_end > footer_start {
            return Err(WalError::Corruption(
                "SSTable index extends into the footer".to_string(),
            ));
        }

        let index_block = Block::decode(data[index_start..index_end].to_vec())?;
        let mut index = Vec::new();

        for (key, handle_bytes) in index_block.entries()? {
            let handle = BlockHandle::decode(&handle_bytes)?;
            let block_start = usize::try_from(handle.offset).map_err(|_| {
                WalError::Corruption("SSTable data block offset is too large".to_string())
            })?;
            let block_size = usize::try_from(handle.size).map_err(|_| {
                WalError::Corruption("SSTable data block size is too large".to_string())
            })?;
            let block_end = block_start.checked_add(block_size).ok_or_else(|| {
                WalError::Corruption("SSTable data block range overflows".to_string())
            })?;

            if block_end > index_start {
                return Err(WalError::Corruption(
                    "SSTable data block extends into the index".to_string(),
                ));
            }
            if index
                .last()
                .is_some_and(|(last, _): &(InternalKey, BlockHandle)| {
                    last.cmp(&key) != Ordering::Less
                })
            {
                return Err(WalError::Corruption(
                    "SSTable index keys are not strictly increasing".to_string(),
                ));
            }

            index.push((key, handle));
        }

        Ok(Self {
            path,
            data,
            index,
            max_sequence,
        })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn max_sequence(&self) -> u64 {
        self.max_sequence
    }

    pub fn block_count(&self) -> usize {
        self.index.len()
    }

    /// Looks up the newest version of `user_key` visible at `snapshot`.
    ///
    /// `None` means this table has no visible version. `Some(None)` means the
    /// newest visible version is a deletion tombstone.
    pub fn get(&self, user_key: &[u8], snapshot: u64) -> Result<Option<Option<Vec<u8>>>, WalError> {
        if self.index.is_empty() {
            return Ok(None);
        }

        let target = InternalKey::new(
            user_key.to_vec(),
            snapshot.min(MAX_SEQUENCE),
            ValueKind::Put,
        );
        let position = self
            .index
            .partition_point(|(last_key, _)| last_key.cmp(&target) == Ordering::Less);

        let Some((_, handle)) = self.index.get(position) else {
            return Ok(None);
        };

        let block = self.read_block(handle)?;
        let Some((found_key, value)) = block.seek(&target)? else {
            return Ok(None);
        };

        if found_key.user_key() != user_key {
            return Ok(None);
        }
        if found_key.sequence() > snapshot {
            return Ok(None);
        }

        match found_key.kind() {
            ValueKind::Put => Ok(Some(Some(value))),
            ValueKind::Delete => Ok(Some(None)),
        }
    }

    pub fn entries(&self) -> Result<Vec<(InternalKey, Vec<u8>)>, WalError> {
        let mut entries = Vec::new();

        for (_, handle) in &self.index {
            let block = self.read_block(handle)?;
            entries.extend(block.entries()?);
        }

        Ok(entries)
    }

    fn read_block(&self, handle: &BlockHandle) -> Result<Block, WalError> {
        let start = usize::try_from(handle.offset)
            .map_err(|_| WalError::Corruption("data block offset is too large".to_string()))?;
        let size = usize::try_from(handle.size)
            .map_err(|_| WalError::Corruption("data block size is too large".to_string()))?;
        let end = start
            .checked_add(size)
            .ok_or_else(|| WalError::Corruption("data block range overflows".to_string()))?;

        if end > self.data.len() {
            return Err(WalError::Corruption(
                "data block is outside the SSTable".to_string(),
            ));
        }

        Block::decode(self.data[start..end].to_vec())
    }
}
