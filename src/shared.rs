use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, RwLock};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use crate::error::WalError;
use crate::lsm::LsmDb;
use crate::options::Options;
use crate::snapshot::{ScanResult, Snapshot};
use crate::write_batch::WriteBatch;

/// A point-in-time snapshot of database counters.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct DbStats {
    pub memtable_len: usize,
    pub sstable_count: usize,
    pub l0_count: usize,
}

/// Background maintenance cadence and thresholds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MaintenanceConfig {
    /// How often the maintenance thread wakes up.
    pub interval: Duration,
    /// Flush once the memtable reaches this many entries.
    pub flush_threshold: usize,
    /// Compact once level 0 reaches this many tables.
    pub l0_trigger: usize,
}

impl Default for MaintenanceConfig {
    fn default() -> Self {
        Self {
            interval: Duration::from_millis(100),
            flush_threshold: 1024,
            l0_trigger: 4,
        }
    }
}

/// A cloneable, thread-safe handle to one [`LsmDb`].
#[derive(Clone)]
pub struct SharedDb {
    inner: Arc<RwLock<LsmDb>>,
}

impl SharedDb {
    pub fn open(path: impl AsRef<std::path::Path>) -> Result<Self, WalError> {
        Self::open_with_options(path, Options::default())
    }

    pub fn open_with_options(
        path: impl AsRef<std::path::Path>,
        options: Options,
    ) -> Result<Self, WalError> {
        let db = LsmDb::open_with_options(path, options)?;

        Ok(Self {
            inner: Arc::new(RwLock::new(db)),
        })
    }

    pub fn put(&self, key: &[u8], value: &[u8]) -> Result<(), WalError> {
        self.write_db().put(key, value)
    }

    pub fn delete(&self, key: &[u8]) -> Result<(), WalError> {
        self.write_db().delete(key)
    }

    pub fn write(&self, batch: WriteBatch) -> Result<(), WalError> {
        self.write_db().write(batch)
    }

    pub fn get(&self, key: &[u8]) -> Result<Option<Vec<u8>>, WalError> {
        self.read_db().get(key)
    }

    pub fn scan(&self, start: Option<&[u8]>, end: Option<&[u8]>) -> ScanResult {
        self.read_db().scan(start, end)
    }

    pub fn snapshot(&self) -> Snapshot {
        self.read_db().snapshot()
    }

    pub fn flush(&self) -> Result<bool, WalError> {
        self.write_db().flush()
    }

    pub fn compact(&self) -> Result<bool, WalError> {
        self.write_db().compact()
    }

    pub fn stats(&self) -> DbStats {
        let db = self.read_db();

        DbStats {
            memtable_len: db.memtable_len(),
            sstable_count: db.sstable_count(),
            l0_count: db.l0_count(),
        }
    }

    pub fn level_count(&self, level: usize) -> usize {
        self.read_db().level_count(level)
    }

    /// Starts a worker that periodically flushes and compacts.
    ///
    /// The returned handle must be kept alive for the worker to run. Dropping
    /// it stops and joins the worker.
    pub fn start_maintenance(&self, config: MaintenanceConfig) -> MaintenanceHandle {
        let db = Arc::clone(&self.inner);
        let stop = Arc::new(AtomicBool::new(false));
        let worker_stop = Arc::clone(&stop);
        let interval = config.interval.max(Duration::from_millis(1));

        let worker = thread::Builder::new()
            .name("lsm-maintenance".to_string())
            .spawn(move || {
                while !worker_stop.load(Ordering::Relaxed) {
                    thread::sleep(interval);

                    if worker_stop.load(Ordering::Relaxed) {
                        break;
                    }

                    let mut db = db.write().unwrap_or_else(|poisoned| poisoned.into_inner());

                    if db.memtable_len() >= config.flush_threshold
                        && let Err(error) = db.flush()
                    {
                        eprintln!("background LSM flush failed: {error}");
                    }

                    if db.l0_count() >= config.l0_trigger
                        && let Err(error) = db.compact()
                    {
                        eprintln!("background LSM compaction failed: {error}");
                    }
                }
            })
            .expect("failed to spawn LSM maintenance thread");

        MaintenanceHandle {
            stop,
            worker: Some(worker),
        }
    }

    fn read_db(&self) -> std::sync::RwLockReadGuard<'_, LsmDb> {
        self.inner
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn write_db(&self) -> std::sync::RwLockWriteGuard<'_, LsmDb> {
        self.inner
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

/// Owns the background maintenance worker and stops it when dropped.
pub struct MaintenanceHandle {
    stop: Arc<AtomicBool>,
    worker: Option<JoinHandle<()>>,
}

impl MaintenanceHandle {
    pub fn stop(mut self) {
        self.stop_and_join();
    }

    fn stop_and_join(&mut self) {
        self.stop.store(true, Ordering::Relaxed);

        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

impl Drop for MaintenanceHandle {
    fn drop(&mut self) {
        self.stop_and_join();
    }
}
