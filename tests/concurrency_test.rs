use mini_lsm::{MaintenanceConfig, SharedDb};

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

static NEXT_DIR_ID: AtomicU64 = AtomicU64::new(0);

fn temp_dir(prefix: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let sequence = NEXT_DIR_ID.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "mini-lsm-shared-{prefix}-{}-{nanos}-{sequence}",
        std::process::id()
    ));

    fs::create_dir_all(&dir).unwrap();

    dir
}

fn cleanup(dir: &Path) {
    fs::remove_dir_all(dir).unwrap();
}

fn wait_until(db: &SharedDb, description: &str, predicate: impl Fn(&SharedDb) -> bool) {
    let deadline = Instant::now() + Duration::from_secs(5);

    loop {
        if predicate(db) {
            return;
        }

        if Instant::now() >= deadline {
            let stats = db.stats();

            panic!(
                "timed out waiting for {description}: memtable={} sstables={} l0={}",
                stats.memtable_len, stats.sstable_count, stats.l0_count
            );
        }

        thread::sleep(Duration::from_millis(2));
    }
}

#[test]
fn concurrent_writers_do_not_lose_acknowledged_puts() {
    let dir = temp_dir("writers");
    let db = Arc::new(SharedDb::open(&dir).unwrap());
    let mut workers = Vec::new();

    for thread_id in 0..4 {
        let db = Arc::clone(&db);

        workers.push(thread::spawn(move || {
            for index in 0..25 {
                let key = format!("t{thread_id}-k{index:03}");
                let value = format!("v{thread_id}-{index:03}");

                db.put(key.as_bytes(), value.as_bytes()).unwrap();
            }
        }));
    }

    for worker in workers {
        worker.join().unwrap();
    }

    for thread_id in 0..4 {
        for index in 0..25 {
            let key = format!("t{thread_id}-k{index:03}");
            let value = format!("v{thread_id}-{index:03}");

            assert_eq!(
                db.get(key.as_bytes()).unwrap(),
                Some(value.into_bytes()),
                "missing {key}"
            );
        }
    }

    drop(db);

    let reopened = SharedDb::open(&dir).unwrap();

    for thread_id in 0..4 {
        for index in 0..25 {
            let key = format!("t{thread_id}-k{index:03}");
            let value = format!("v{thread_id}-{index:03}");

            assert_eq!(
                reopened.get(key.as_bytes()).unwrap(),
                Some(value.into_bytes()),
                "missing {key} after reopen"
            );
        }
    }

    cleanup(&dir);
}

#[test]
fn background_maintenance_flushes_and_compacts() {
    let dir = temp_dir("maintenance");
    let db = SharedDb::open(&dir).unwrap();
    let maintenance = db.start_maintenance(MaintenanceConfig {
        interval: Duration::from_millis(2),
        flush_threshold: 1,
        l0_trigger: 2,
    });

    for index in 0..4 {
        let key = format!("k{index}");
        let value = format!("v{index}");

        db.put(key.as_bytes(), value.as_bytes()).unwrap();

        wait_until(&db, "memtable flush", |db| db.stats().memtable_len == 0);
    }

    wait_until(&db, "background compaction", |db| {
        let stats = db.stats();

        stats.memtable_len == 0 && stats.l0_count == 0 && stats.sstable_count == 1
    });

    maintenance.stop();

    let stats = db.stats();
    assert_eq!(stats.memtable_len, 0);
    assert_eq!(stats.sstable_count, 1);
    assert_eq!(stats.l0_count, 0);
    assert_eq!(db.level_count(1), 1);

    for index in 0..4 {
        let key = format!("k{index}");
        let value = format!("v{index}");

        assert_eq!(db.get(key.as_bytes()).unwrap(), Some(value.into_bytes()));
    }

    cleanup(&dir);
}

#[test]
fn maintenance_handle_stop_is_idempotent_through_drop() {
    let dir = temp_dir("stop");
    let db = SharedDb::open(&dir).unwrap();

    let maintenance = db.start_maintenance(MaintenanceConfig {
        interval: Duration::from_millis(2),
        ..MaintenanceConfig::default()
    });

    maintenance.stop();

    db.put(b"a", b"1").unwrap();
    assert_eq!(db.get(b"a").unwrap(), Some(b"1".to_vec()));

    cleanup(&dir);
}
