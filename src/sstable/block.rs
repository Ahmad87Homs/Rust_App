use std::cmp::Ordering;

use crate::error::WalError;
use crate::memtable::InternalKey;

/// Number of entries between restart points.
const RESTART_INTERVAL: usize = 16;

/// Builds a prefix-compressed block of internal-key entries.
///
/// Keys must be added in strictly increasing [`InternalKey`] order. The block
/// stores encoded internal keys, but all ordering comparisons use
/// [`InternalKey`] itself so that user keys which are byte prefixes of one
/// another still sort correctly.
#[derive(Debug, Default)]
pub struct BlockBuilder {
    buffer: Vec<u8>,
    restarts: Vec<u32>,
    counter: usize,
    last_key: Option<InternalKey>,
    last_encoded_key: Vec<u8>,
}

impl BlockBuilder {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn add(&mut self, key: &InternalKey, value: &[u8]) -> Result<(), WalError> {
        let encoded = key.encode()?;

        if self
            .last_key
            .as_ref()
            .is_some_and(|last| key.cmp(last) != Ordering::Greater)
        {
            return Err(WalError::InvalidRecord(format!(
                "block keys must be strictly increasing (user key {:?})",
                key.user_key()
            )));
        }

        let shared = if self.counter.is_multiple_of(RESTART_INTERVAL) {
            self.restarts.push(
                u32::try_from(self.buffer.len()).map_err(|_| {
                    WalError::InvalidRecord("block is larger than 4 GiB".to_string())
                })?,
            );
            0
        } else {
            common_prefix(&self.last_encoded_key, &encoded)
        };

        let unshared = encoded.len() - shared;

        put_varint(shared as u64, &mut self.buffer);
        put_varint(unshared as u64, &mut self.buffer);
        put_varint(value.len() as u64, &mut self.buffer);
        self.buffer.extend_from_slice(&encoded[shared..]);
        self.buffer.extend_from_slice(value);

        self.last_key = Some(key.clone());
        self.last_encoded_key = encoded;
        self.counter += 1;

        Ok(())
    }

    pub fn estimated_size(&self) -> usize {
        self.buffer.len() + self.restarts.len() * 4 + 4
    }

    pub fn is_empty(&self) -> bool {
        self.counter == 0
    }

    pub fn finish(mut self) -> Result<Vec<u8>, WalError> {
        let restarts = std::mem::take(&mut self.restarts);
        let count = u32::try_from(restarts.len())
            .map_err(|_| WalError::InvalidRecord("too many restart points".to_string()))?;

        for restart in restarts {
            self.buffer.extend_from_slice(&restart.to_le_bytes());
        }

        self.buffer.extend_from_slice(&count.to_le_bytes());

        Ok(self.buffer)
    }
}

/// A decoded block that supports ordered seeks by internal key.
#[derive(Debug)]
pub struct Block {
    data: Vec<u8>,
    restart_count: usize,
    data_end: usize,
}

impl Block {
    pub fn decode(data: Vec<u8>) -> Result<Self, WalError> {
        if data.len() < 4 {
            return Err(WalError::Corruption(
                "block is shorter than its footer".to_string(),
            ));
        }

        let count_position = data.len() - 4;
        let restart_count = u32::from_le_bytes(
            data[count_position..]
                .try_into()
                .map_err(|_| WalError::Corruption("invalid block footer".to_string()))?,
        ) as usize;

        let restart_bytes = restart_count
            .checked_mul(4)
            .ok_or_else(|| WalError::Corruption("block restart table is too large".to_string()))?;
        let data_end = count_position.checked_sub(restart_bytes).ok_or_else(|| {
            WalError::Corruption("block restart table overruns the block".to_string())
        })?;

        if restart_count == 0 && data_end != 0 {
            return Err(WalError::Corruption(
                "non-empty block has no restart points".to_string(),
            ));
        }

        if restart_count > 0 {
            let mut previous = 0_usize;

            for index in 0..restart_count {
                let offset = restart_offset_from(&data, data_end, index)?;

                if offset >= data_end {
                    return Err(WalError::Corruption(format!(
                        "restart offset {offset} is outside the block data"
                    )));
                }
                if index == 0 && offset != 0 {
                    return Err(WalError::Corruption(
                        "the first restart offset must be zero".to_string(),
                    ));
                }
                if index > 0 && offset <= previous {
                    return Err(WalError::Corruption(
                        "restart offsets must be strictly increasing".to_string(),
                    ));
                }

                previous = offset;
            }
        }

        Ok(Self {
            data,
            restart_count,
            data_end,
        })
    }

    pub fn is_empty(&self) -> bool {
        self.data_end == 0
    }

    pub fn entries(&self) -> Result<Vec<(InternalKey, Vec<u8>)>, WalError> {
        let mut result = Vec::new();
        let mut position = 0;
        let mut previous_key = Vec::new();

        while position < self.data_end {
            let (encoded_key, value, next) = self.decode_entry(position, &previous_key)?;
            let key = InternalKey::decode(&encoded_key)?;

            previous_key = encoded_key;
            result.push((key, value));
            position = next;
        }

        Ok(result)
    }

    /// Returns the first entry whose internal key is greater than or equal to
    /// `target`.
    pub fn seek(&self, target: &InternalKey) -> Result<Option<(InternalKey, Vec<u8>)>, WalError> {
        if self.is_empty() {
            return Ok(None);
        }

        let mut position = self.find_restart(target)?;
        let mut previous_key = Vec::new();

        while position < self.data_end {
            let (encoded_key, value, next) = self.decode_entry(position, &previous_key)?;
            let key = InternalKey::decode(&encoded_key)?;

            if key.cmp(target) != Ordering::Less {
                return Ok(Some((key, value)));
            }

            previous_key = encoded_key;
            position = next;
        }

        Ok(None)
    }

    fn find_restart(&self, target: &InternalKey) -> Result<usize, WalError> {
        let mut low = 0;
        let mut high = self.restart_count;

        while low < high {
            let middle = (low + high) / 2;
            let offset = restart_offset_from(&self.data, self.data_end, middle)?;
            let key = self.key_at(offset)?;

            if key.cmp(target) != Ordering::Greater {
                low = middle + 1;
            } else {
                high = middle;
            }
        }

        if low == 0 {
            Ok(0)
        } else {
            restart_offset_from(&self.data, self.data_end, low - 1)
        }
    }

    fn key_at(&self, offset: usize) -> Result<InternalKey, WalError> {
        let (encoded_key, _, _) = self.decode_entry(offset, &[])?;
        InternalKey::decode(&encoded_key)
    }

    /// Decodes one entry. `previous_key` holds the encoded bytes of the entry
    /// immediately before this one, or is empty at a restart point.
    fn decode_entry(
        &self,
        position: usize,
        previous_key: &[u8],
    ) -> Result<(Vec<u8>, Vec<u8>, usize), WalError> {
        let entry_data = &self.data[..self.data_end];
        let mut cursor = position;

        let shared = usize::try_from(get_varint(entry_data, &mut cursor)?).map_err(|_| {
            WalError::Corruption("block key prefix length is too large".to_string())
        })?;
        let unshared = usize::try_from(get_varint(entry_data, &mut cursor)?).map_err(|_| {
            WalError::Corruption("block key suffix length is too large".to_string())
        })?;
        let value_length = usize::try_from(get_varint(entry_data, &mut cursor)?)
            .map_err(|_| WalError::Corruption("block value length is too large".to_string()))?;

        if shared > previous_key.len() {
            return Err(WalError::Corruption(
                "block entry shares more bytes than the previous key".to_string(),
            ));
        }

        let key_start = cursor;
        let key_end = key_start
            .checked_add(unshared)
            .ok_or_else(|| WalError::Corruption("block key length overflows".to_string()))?;
        let value_end = key_end
            .checked_add(value_length)
            .ok_or_else(|| WalError::Corruption("block value length overflows".to_string()))?;

        if value_end > self.data_end {
            return Err(WalError::Corruption(
                "block entry extends past the block data".to_string(),
            ));
        }

        let mut encoded_key = Vec::with_capacity(shared + unshared);
        encoded_key.extend_from_slice(&previous_key[..shared]);
        encoded_key.extend_from_slice(&self.data[key_start..key_end]);
        let value = self.data[key_end..value_end].to_vec();

        Ok((encoded_key, value, value_end))
    }
}

fn common_prefix(left: &[u8], right: &[u8]) -> usize {
    left.iter()
        .zip(right)
        .take_while(|(left_byte, right_byte)| left_byte == right_byte)
        .count()
}

fn restart_offset_from(data: &[u8], data_end: usize, index: usize) -> Result<usize, WalError> {
    let start = index
        .checked_mul(4)
        .and_then(|offset| data_end.checked_add(offset))
        .ok_or_else(|| WalError::Corruption("block restart offset overflows".to_string()))?;
    let end = start
        .checked_add(4)
        .ok_or_else(|| WalError::Corruption("block restart offset overflows".to_string()))?;
    let bytes: [u8; 4] = data
        .get(start..end)
        .ok_or_else(|| WalError::Corruption("block restart table is truncated".to_string()))?
        .try_into()
        .map_err(|_| WalError::Corruption("invalid block restart entry".to_string()))?;

    Ok(u32::from_le_bytes(bytes) as usize)
}

fn put_varint(mut value: u64, buffer: &mut Vec<u8>) {
    while value >= 0x80 {
        buffer.push((value as u8) | 0x80);
        value >>= 7;
    }

    buffer.push(value as u8);
}

fn get_varint(data: &[u8], position: &mut usize) -> Result<u64, WalError> {
    let mut value = 0_u64;
    let mut shift = 0_u32;

    loop {
        let byte = *data
            .get(*position)
            .ok_or_else(|| WalError::Corruption("truncated varint in block".to_string()))?;
        *position += 1;

        if shift >= 64 {
            return Err(WalError::Corruption("varint is too long".to_string()));
        }

        value |= u64::from(byte & 0x7F) << shift;

        if byte & 0x80 == 0 {
            return Ok(value);
        }

        shift += 7;
    }
}
