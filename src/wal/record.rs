use crc32fast::hash;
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

pub fn encode(&self) -> Result<Vec<u8>, String> {
    let key_len = u32::try_from(self.key.len())
        .map_err(|_| "Key is too large".to_string())?;

    let value_len = u32::try_from(self.value.len())
        .map_err(|_| "Value is too large".to_string())?;

    let record_size = 4usize
        .checked_add(4) // CRC32
        .and_then(|n| n.checked_add(8))
        .and_then(|n| n.checked_add(4))
        .and_then(|n| n.checked_add(self.key.len()))
        .and_then(|n| n.checked_add(4))
        .and_then(|n| n.checked_add(self.value.len()))
        .ok_or("Record size overflow")?;

    let record_size = u32::try_from(record_size)
        .map_err(|_| "Record is too large".to_string())?;

    let mut data = Vec::with_capacity(record_size as usize);

    // Reserve CRC32.
    data.extend_from_slice(&0u32.to_le_bytes());

    // Encode record fields.
    data.extend_from_slice(&record_size.to_le_bytes());
    data.extend_from_slice(&self.timestamp.to_le_bytes());
    data.extend_from_slice(&key_len.to_le_bytes());
    data.extend_from_slice(&self.key);
    data.extend_from_slice(&value_len.to_le_bytes());
    data.extend_from_slice(&self.value);

    // Calculate CRC32, excluding the checksum itself.
    let checksum = crc32fast::hash(&data[4..]);

    // Replace the reserved checksum.
    data[0..4].copy_from_slice(&checksum.to_le_bytes());

    Ok(data)
    }

// Minimum record size:
// CRC(4) + Size(4) + Timestamp(8)
// + Key length(4) + Value length(4)
if data.len() < 24 {
    return Err("Incomplete record".to_string());
}

// Read stored checksum.
let stored_crc = u32::from_le_bytes(
    data[0..4].try_into()
        .map_err(|_| "Invalid checksum field")?
);

// Calculate checksum.
let calculated_crc = crc32fast::hash(&data[4..]);

if stored_crc != calculated_crc {
    return Err("CRC32 checksum mismatch".to_string());
}
}

fn read_u32(data: &[u8], offset: &mut usize) -> Result<u32, String> {
    let end = offset.checked_add(4).ok_or("Offset overflow")?;

    let bytes = data.get(*offset..end).ok_or("Unexpected end of record")?;

    let value = u32::from_le_bytes(bytes.try_into().map_err(|_| "Invalid u32")?);

    *offset = end;

    Ok(value)
}

fn read_u64(data: &[u8], offset: &mut usize) -> Result<u64, String> {
    let end = offset.checked_add(8).ok_or("Offset overflow")?;

    let bytes = data.get(*offset..end).ok_or("Unexpected end of record")?;

    let value = u64::from_le_bytes(bytes.try_into().map_err(|_| "Invalid u64")?);

    *offset = end;

    Ok(value)
}
