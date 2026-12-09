use std::sync::Arc;

use crate::error::WalError;
use crate::memtable::{Memtable, ValueKind};
use crate::version::Version;

/// One live user key and its value returned by a range scan.
pub type ScanEntry = (Vec<u8>, Vec<u8>);

/// The result of scanning a snapshot or the live database.
pub type ScanResult = Result<Vec<ScanEntry>, WalError>;

/// A stable, point-in-time view of the database.
///
/// The snapshot owns a copy of the memtable and a reference-counted version.
/// Flushes and compactions can therefore remove files from the live database
/// without invalidating snapshots: old readers stay alive as long as the
/// snapshot does.
#[derive(Clone)]
pub struct Snapshot {
    memtable: Memtable,
    version: Arc<Version>,
    sequence: u64,
}

impl Snapshot {
    pub(crate) fn new(memtable: Memtable, version: Arc<Version>, sequence: u64) -> Self {
        Self {
            memtable,
            version,
            sequence,
        }
    }

    /// The highest sequence number visible in this snapshot.
    pub fn sequence(&self) -> u64 {
        self.sequence
    }

    pub fn get(&self, key: &[u8]) -> Result<Option<Vec<u8>>, WalError> {
        if let Some(visible) = self.memtable.get(key, self.sequence) {
            return Ok(visible.map(|value| value.to_vec()));
        }

        if let Some(visible) = self.version.get(key, self.sequence)? {
            return Ok(visible);
        }

        Ok(None)
    }

    /// Returns live key/value pairs in ascending key order.
    ///
    /// `start` is inclusive and `end` is exclusive; either may be unbounded.
    pub fn scan(&self, start: Option<&[u8]>, end: Option<&[u8]>) -> ScanResult {
        let mut entries = self.memtable.entries();
        entries.extend(self.version.entries()?);
        entries.sort_by(|(left, _), (right, _)| left.cmp(right));

        let mut result = Vec::new();
        let mut current_user_key: Option<Vec<u8>> = None;

        for (key, value) in entries {
            if key.sequence() > self.sequence {
                continue;
            }

            let user_key = key.user_key();

            if start.is_some_and(|start| user_key < start) {
                continue;
            }
            if end.is_some_and(|end| user_key >= end) {
                // Entries are sorted by user key, so no later key can be in range.
                break;
            }

            // The first visible internal key for a user key is the newest one.
            if current_user_key.as_deref() == Some(user_key) {
                continue;
            }
            current_user_key = Some(user_key.to_vec());

            if key.kind() == ValueKind::Put {
                result.push((user_key.to_vec(), value));
            }
        }

        Ok(result)
    }
}
