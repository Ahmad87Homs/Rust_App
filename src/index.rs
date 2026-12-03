use std::collections::HashMap;

/// Location of an encoded record inside the WAL file.
#[derive(Debug, Clone, Copy)]
pub struct WalLocation {
    /// Byte offset at which the record starts.
    pub offset: u64,
    /// Total encoded size of the record, in bytes.
    pub record_size: u32,
}

/// Maps a key to the location of its latest record in the WAL.
pub struct Index {
    entries: HashMap<Vec<u8>, WalLocation>,
}

impl Index {
    pub fn new() -> Self {
        Self {
            entries: HashMap::new(),
        }
    }

    pub fn insert(&mut self, key: Vec<u8>, location: WalLocation) {
        self.entries.insert(key, location);
    }

    pub fn get(&self, key: &[u8]) -> Option<&WalLocation> {
        self.entries.get(key)
    }
}

impl Default for Index {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::{Index, WalLocation};

    fn location(offset: u64, record_size: u32) -> WalLocation {
        WalLocation {
            offset,
            record_size,
        }
    }

    #[test]
    fn insert_then_get_returns_location() {
        let mut index = Index::new();
        index.insert(b"name".to_vec(), location(0, 35));

        let found = index.get(b"name").expect("key should be present");

        assert_eq!(found.offset, 0);
        assert_eq!(found.record_size, 35);
    }

    #[test]
    fn get_missing_key_returns_none() {
        let index = Index::new();

        assert!(index.get(b"missing").is_none());
    }

    #[test]
    fn duplicate_key_returns_latest_location() {
        let mut index = Index::new();
        index.insert(b"name".to_vec(), location(0, 35));
        index.insert(b"name".to_vec(), location(35, 32));

        let found = index.get(b"name").expect("key should be present");

        assert_eq!(found.offset, 35);
        assert_eq!(found.record_size, 32);
    }

    #[test]
    fn keys_with_different_bytes_are_independent() {
        let mut index = Index::new();
        index.insert(b"name".to_vec(), location(0, 35));
        index.insert(b"names".to_vec(), location(35, 36));
        index.insert(b"name\0".to_vec(), location(71, 37));

        assert_eq!(index.get(b"name").expect("name").offset, 0);
        assert_eq!(index.get(b"names").expect("names").offset, 35);
        assert_eq!(index.get(b"name\0").expect("name\\0").offset, 71);
    }
}
