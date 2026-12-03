use crate::error::WalError;
use crc32fast::hash;

/// Smallest possible encoded record: CRC + size + timestamp + key length
/// + value length, with empty key and value.
const MIN_RECORD_SIZE: usize = 24;

/// Upper bound on an encoded record, to reject absurd lengths read from a
/// corrupted size field.
const MAX_RECORD_SIZE: usize = 64 * 1024 * 1024;

#[derive(Debug, PartialEq)]
pub struct WalRecord {
    timestamp: u64,
    key: Vec<u8>,
    value: Vec<u8>,
}

impl WalRecord {
    pub fn new(timestamp: u64, key: Vec<u8>, value: Vec<u8>) -> Self {
        Self {
            timestamp,
            key,
            value,
        }
    }

    pub fn timestamp(&self) -> u64 {
        self.timestamp
    }

    pub fn key(&self) -> &[u8] {
        &self.key
    }

    pub fn value(&self) -> &[u8] {
        &self.value
    }

    pub fn encode(&self) -> Result<Vec<u8>, WalError> {
        let key_len = u32::try_from(self.key.len())
            .map_err(|_| WalError::InvalidRecord("key is too large".to_string()))?;

        let value_len = u32::try_from(self.value.len())
            .map_err(|_| WalError::InvalidRecord("value is too large".to_string()))?;

        let record_size = MIN_RECORD_SIZE
            .checked_add(self.key.len())
            .and_then(|size| size.checked_add(self.value.len()))
            .ok_or_else(|| WalError::InvalidRecord("record size overflow".to_string()))?;

        if record_size > MAX_RECORD_SIZE {
            return Err(WalError::InvalidRecord(format!(
                "record size {record_size} exceeds maximum of {MAX_RECORD_SIZE}"
            )));
        }

        let record_size = u32::try_from(record_size)
            .map_err(|_| WalError::InvalidRecord("record is too large".to_string()))?;

        let mut data = Vec::with_capacity(record_size as usize);

        // Reserve the checksum; it is filled in once the rest is encoded.
        data.extend_from_slice(&0u32.to_le_bytes());
        data.extend_from_slice(&record_size.to_le_bytes());
        data.extend_from_slice(&self.timestamp.to_le_bytes());
        data.extend_from_slice(&key_len.to_le_bytes());
        data.extend_from_slice(&self.key);
        data.extend_from_slice(&value_len.to_le_bytes());
        data.extend_from_slice(&self.value);

        // The checksum covers every byte after the CRC field itself.
        let checksum = hash(&data[4..]);
        data[0..4].copy_from_slice(&checksum.to_le_bytes());

        Ok(data)
    }

    pub fn decode(data: &[u8]) -> Result<Self, WalError> {
        if data.len() < MIN_RECORD_SIZE {
            return Err(WalError::InvalidRecord(format!(
                "incomplete record: {} bytes is below minimum of {MIN_RECORD_SIZE}",
                data.len()
            )));
        }

        let stored_crc = u32::from_le_bytes(
            data[0..4]
                .try_into()
                .map_err(|_| WalError::InvalidRecord("invalid checksum field".to_string()))?,
        );

        let calculated_crc = hash(&data[4..]);
        if stored_crc != calculated_crc {
            return Err(WalError::Corruption("CRC32 checksum mismatch".to_string()));
        }

        let mut offset = 4;

        let record_size = read_u32(data, &mut offset)?;
        if record_size as usize != data.len() {
            return Err(WalError::Corruption(format!(
                "record size {record_size} does not match buffer length {}",
                data.len()
            )));
        }

        let timestamp = read_u64(data, &mut offset)?;

        let key_len = read_u32(data, &mut offset)? as usize;
        let key = read_bytes(data, &mut offset, key_len)?.to_vec();

        let value_len = read_u32(data, &mut offset)? as usize;
        let value = read_bytes(data, &mut offset, value_len)?.to_vec();

        if offset != data.len() {
            return Err(WalError::Corruption(format!(
                "{} trailing bytes after record",
                data.len() - offset
            )));
        }

        Ok(Self {
            timestamp,
            key,
            value,
        })
    }
}

fn read_bytes<'a>(data: &'a [u8], offset: &mut usize, len: usize) -> Result<&'a [u8], WalError> {
    let end = offset
        .checked_add(len)
        .ok_or_else(|| WalError::InvalidRecord("offset overflow".to_string()))?;

    let bytes = data
        .get(*offset..end)
        .ok_or_else(|| WalError::InvalidRecord("unexpected end of record".to_string()))?;

    *offset = end;

    Ok(bytes)
}

fn read_u32(data: &[u8], offset: &mut usize) -> Result<u32, WalError> {
    let bytes = read_bytes(data, offset, 4)?;

    let value = u32::from_le_bytes(
        bytes
            .try_into()
            .map_err(|_| WalError::InvalidRecord("invalid u32 field".to_string()))?,
    );

    Ok(value)
}

fn read_u64(data: &[u8], offset: &mut usize) -> Result<u64, WalError> {
    let bytes = read_bytes(data, offset, 8)?;

    let value = u64::from_le_bytes(
        bytes
            .try_into()
            .map_err(|_| WalError::InvalidRecord("invalid u64 field".to_string()))?,
    );

    Ok(value)
}
