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
        "mini-lsm-scan-{prefix}-{}-{nanos}-{sequence}",
        std::process::id()
    ));

    fs::create_dir_all(&dir).unwrap();

    dir
}

fn cleanup(dir: &Path) {
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn scan_merges_memtable_and_sstables_in_key_order() {
    let dir = temp_dir("merge");
    let mut db = LsmDb::open(&dir).unwrap();

    db.put(b"a", b"1").unwrap();
    db.put(b"c", b"3").unwrap();
    db.flush().unwrap();

    db.put(b"b", b"2").unwrap();
    db.put(b"d", b"4").unwrap();

    assert_eq!(
        db.scan(None, None).unwrap(),
        vec![
            (b"a".to_vec(), b"1".to_vec()),
            (b"b".to_vec(), b"2".to_vec()),
            (b"c".to_vec(), b"3".to_vec()),
            (b"d".to_vec(), b"4".to_vec()),
        ]
    );

    cleanup(&dir);
}

#[test]
fn scan_applies_tombstones_and_range_bounds() {
    let dir = temp_dir("bounds");
    let mut db = LsmDb::open(&dir).unwrap();

    db.put(b"a", b"1").unwrap();
    db.put(b"b", b"2").unwrap();
    db.put(b"c", b"3").unwrap();
    db.flush().unwrap();

    db.delete(b"b").unwrap();

    assert_eq!(
        db.scan(Some(b"a"), Some(b"c")).unwrap(),
        vec![(b"a".to_vec(), b"1".to_vec())]
    );
    assert_eq!(
        db.scan(None, None).unwrap(),
        vec![
            (b"a".to_vec(), b"1".to_vec()),
            (b"c".to_vec(), b"3".to_vec()),
        ]
    );

    cleanup(&dir);
}

#[test]
fn scan_returns_newest_visible_value_for_duplicate_keys() {
    let dir = temp_dir("duplicates");
    let mut db = LsmDb::open(&dir).unwrap();

    db.put(b"a", b"old").unwrap();
    db.flush().unwrap();

    db.put(b"a", b"new").unwrap();

    assert_eq!(
        db.scan(None, None).unwrap(),
        vec![(b"a".to_vec(), b"new".to_vec())]
    );

    cleanup(&dir);
}
