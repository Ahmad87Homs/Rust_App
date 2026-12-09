/// Controls whether each write is synchronized before it is acknowledged.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SyncMode {
    /// Synchronize the WAL after every write. This is the default.
    #[default]
    Always,
    /// Write to the operating system but skip the per-write `sync_data` call.
    Never,
}

/// Configuration for an [`crate::lsm::LsmDb`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Options {
    /// Durability policy for WAL appends.
    pub sync: SyncMode,
    /// Memtable size at which background maintenance should flush.
    pub flush_threshold: usize,
    /// Number of level-0 tables that should trigger background compaction.
    pub l0_compaction_trigger: usize,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            sync: SyncMode::Always,
            flush_threshold: 1024,
            l0_compaction_trigger: 4,
        }
    }
}
