use std::cmp::Ordering;

use crate::error::WalError;

/// Number of bytes used by the sequence/kind trailer.
const TRAILER_SIZE: usize = 8;

/// Highest sequence number that fits alongside the 8-bit value kind.
pub const MAX_SEQUENCE: u64 = (1 << 56) - 1;

/// Whether an internal record stores a value or marks the key as deleted.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
#[repr(u8)]
pub enum ValueKind {
    Delete = 0,
    Put = 1,
}

/// A user key paired with the sequence number and kind of one write.
///
/// Internal keys sort by user key ascending, then by sequence descending, so
/// the newest version of a key is encountered first during a scan.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InternalKey {
    user_key: Vec<u8>,
    sequence: u64,
    kind: ValueKind,
}

impl InternalKey {
    pub fn new(user_key: Vec<u8>, sequence: u64, kind: ValueKind) -> Self {
        Self {
            user_key,
            sequence,
            kind,
        }
    }

    pub fn user_key(&self) -> &[u8] {
        &self.user_key
    }

    pub fn sequence(&self) -> u64 {
        self.sequence
    }

    pub fn kind(&self) -> ValueKind {
        self.kind
    }

    /// Encodes `user_key || trailer`, where the trailer is
    /// `(sequence << 8) | kind` in little-endian order.
    pub fn encode(&self) -> Result<Vec<u8>, WalError> {
        if self.sequence > MAX_SEQUENCE {
            return Err(WalError::InvalidRecord(format!(
                "sequence {} exceeds maximum {}",
                self.sequence, MAX_SEQUENCE
            )));
        }

        let trailer = (self.sequence << 8) | u64::from(self.kind as u8);
        let mut encoded = Vec::with_capacity(self.user_key.len() + TRAILER_SIZE);

        encoded.extend_from_slice(&self.user_key);
        encoded.extend_from_slice(&trailer.to_le_bytes());

        Ok(encoded)
    }

    /// Decodes the format produced by [`InternalKey::encode`].
    pub fn decode(data: &[u8]) -> Result<Self, WalError> {
        if data.len() < TRAILER_SIZE {
            return Err(WalError::InvalidRecord(
                "internal key is shorter than its trailer".to_string(),
            ));
        }

        let split = data.len() - TRAILER_SIZE;
        let trailer_bytes: [u8; TRAILER_SIZE] = data[split..]
            .try_into()
            .map_err(|_| WalError::InvalidRecord("invalid internal key trailer".to_string()))?;
        let trailer = u64::from_le_bytes(trailer_bytes);
        let sequence = trailer >> 8;
        let kind = match trailer & 0xFF {
            0 => ValueKind::Delete,
            1 => ValueKind::Put,
            other => {
                return Err(WalError::InvalidRecord(format!(
                    "invalid value kind {other}"
                )));
            }
        };

        Ok(Self {
            user_key: data[..split].to_vec(),
            sequence,
            kind,
        })
    }
}

impl Ord for InternalKey {
    fn cmp(&self, other: &Self) -> Ordering {
        self.user_key
            .cmp(&other.user_key)
            .then_with(|| other.sequence.cmp(&self.sequence))
            .then_with(|| other.kind.cmp(&self.kind))
    }
}

impl PartialOrd for InternalKey {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}
