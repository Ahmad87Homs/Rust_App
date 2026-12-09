use mini_lsm::lsm::LsmDb;

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

static NEXT_DIR_ID: AtomicU64 = AtomicU64::new(0);

fn temp_dir(prefix: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let sequence = NEXT_DIR_ID.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "mini-lsm-snapshot-{prefix}-{}-{nanos}-{sequence}",
        std::process::id()
    ));

    fs::create_dir_all(&dir).unwrap();

    dir
}

fn cleanup(dir: &Path) {
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn snapshot_is_stable_across_writes_and_compaction() {
    let dir = temp_dir("memtable");
    let mut db = LsmDb::open(&dir).unwrap();

    db.put(b"a", b"1").unwrap();

    let snapshot = db.snapshot();

    assert_eq!(snapshot.sequence(), 1);

    db.put(b"a", b"2").unwrap();
    db.flush().unwrap();
    db.compact().unwrap();

    assert_eq!(snapshot.get(b"a").unwrap(), Some(b"1".to_vec()));
    assert_eq!(db.get(b"a").unwrap(), Some(b"2".to_vec()));

    cleanup(&dir);
}

#[test]
fn snapshot_pins_sstables_across_compaction() {
    let dir = temp_dir("sstable");
    let mut db = LsmDb::open(&dir).unwrap();

    db.put(b"a", b"1").unwrap();
    db.flush().unwrap();

    let snapshot = db.snapshot();

    db.put(b"a", b"2").unwrap();
    db.put(b"b", b"3").unwrap();
    db.flush().unwrap();
    db.compact().unwrap();

    assert_eq!(snapshot.get(b"a").unwrap(), Some(b"1".to_vec()));
    assert_eq!(snapshot.get(b"b").unwrap(), None);
    assert_eq!(db.get(b"a").unwrap(), Some(b"2".to_vec()));
    assert_eq!(db.get(b"b").unwrap(), Some(b"3".to_vec()));

    cleanup(&dir);
}

#[test]
fn snapshot_scan_is_stable_across_tombstones_and_compaction() {
    let dir = temp_dir("scan");
    let mut db = LsmDb::open(&dir).unwrap();

    db.put(b"a", b"1").unwrap();
    db.put(b"b", b"2").unwrap();
    db.flush().unwrap();

    let snapshot = db.snapshot();

    db.put(b"a", b"3").unwrap();
    db.delete(b"b").unwrap();
    db.flush().unwrap();
    db.compact().unwrap();

    assert_eq!(
        snapshot.scan(None, None).unwrap(),
        vec![
            (b"a".to_vec(), b"1".to_vec()),
            (b"b".to_vec(), b"2".to_vec())
        ]
    );

    cleanup(&dir);
}
