use std::collections::BTreeMap;

use super::internal_key::{InternalKey, MAX_SEQUENCE, ValueKind};

/// An in-memory sorted table of internal records.
#[derive(Debug, Clone, Default)]
pub struct Memtable {
    entries: BTreeMap<InternalKey, Vec<u8>>,
}

impl Memtable {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn put(&mut self, sequence: u64, key: Vec<u8>, value: Vec<u8>) {
        self.entries
            .insert(InternalKey::new(key, sequence, ValueKind::Put), value);
    }

    pub fn delete(&mut self, sequence: u64, key: Vec<u8>) {
        self.entries.insert(
            InternalKey::new(key, sequence, ValueKind::Delete),
            Vec::new(),
        );
    }

    /// Looks up the newest version of `key` visible at `snapshot`.
    ///
    /// `None` means no visible version exists. `Some(None)` means the newest
    /// visible version is a deletion tombstone. `Some(Some(value))` is a live
    /// value.
    pub fn get(&self, key: &[u8], snapshot: u64) -> Option<Option<&[u8]>> {
        let start = InternalKey::new(key.to_vec(), snapshot.min(MAX_SEQUENCE), ValueKind::Put);

        let (internal_key, value) = self.entries.range(start..).next()?;

        if internal_key.user_key() != key {
            return None;
        }

        match internal_key.kind() {
            ValueKind::Put => Some(Some(value.as_slice())),
            ValueKind::Delete => Some(None),
        }
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Returns a copy of every entry in internal-key order.
    pub fn entries(&self) -> Vec<(InternalKey, Vec<u8>)> {
        self.entries
            .iter()
            .map(|(key, value)| (key.clone(), value.clone()))
            .collect()
    }

    /// Removes and returns every entry in internal-key order.
    pub fn take_entries(&mut self) -> Vec<(InternalKey, Vec<u8>)> {
        std::mem::take(&mut self.entries).into_iter().collect()
    }

    /// Re-inserts entries previously removed by [`Memtable::take_entries`].
    pub fn restore_entries(&mut self, entries: Vec<(InternalKey, Vec<u8>)>) {
        self.entries.extend(entries);
    }
}
