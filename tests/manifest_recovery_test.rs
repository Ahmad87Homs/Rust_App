use mini_lsm::lsm::LsmDb;
use mini_lsm::memtable::{InternalKey, ValueKind};
use mini_lsm::sstable::{SSTableReader, SSTableWriter};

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
        "mini-lsm-manifest-{prefix}-{}-{nanos}-{sequence}",
        std::process::id()
    ));

    fs::create_dir_all(&dir).unwrap();

    dir
}

fn cleanup(dir: &Path) {
    fs::remove_dir_all(dir).unwrap();
}

fn only_sstable(dir: &Path) -> PathBuf {
    let mut files = fs::read_dir(dir)
        .unwrap()
        .filter_map(|entry| entry.ok())
        .map(|entry| entry.path())
        .filter(|path| path.extension().and_then(|value| value.to_str()) == Some("sst"))
        .collect::<Vec<_>>();

    assert_eq!(files.len(), 1, "expected exactly one SSTable");

    files.remove(0)
}

#[test]
fn orphan_sstable_is_removed_and_does_not_resurrect_data() {
    let dir = temp_dir("orphan");

    {
        let mut db = LsmDb::open(&dir).unwrap();

        db.put(b"a", b"1").unwrap();
        db.flush().unwrap();
    }

    let orphan_path = dir.join("000999.sst");
    let mut writer = SSTableWriter::create(&orphan_path).unwrap();

    writer
        .add(&InternalKey::new(b"b".to_vec(), 1, ValueKind::Put), b"2")
        .unwrap();
    writer.finish().unwrap();

    {
        let db = LsmDb::open(&dir).unwrap();

        assert_eq!(db.sstable_count(), 1);
        assert_eq!(db.get(b"a").unwrap(), Some(b"1".to_vec()));
        assert_eq!(db.get(b"b").unwrap(), None);
    }

    assert!(!orphan_path.exists());

    cleanup(&dir);
}

#[test]
fn compaction_drops_tombstones_safely() {
    let dir = temp_dir("tombstone");

    {
        let mut db = LsmDb::open(&dir).unwrap();

        db.put(b"a", b"1").unwrap();
        db.put(b"b", b"2").unwrap();
        db.flush().unwrap();

        db.delete(b"a").unwrap();
        db.flush().unwrap();

        assert!(db.compact().unwrap());
        assert_eq!(db.sstable_count(), 1);
        assert_eq!(db.get(b"a").unwrap(), None);
        assert_eq!(db.get(b"b").unwrap(), Some(b"2".to_vec()));
    }

    let reader = SSTableReader::open(only_sstable(&dir)).unwrap();
    let entries = reader.entries().unwrap();

    assert!(entries.iter().all(|(key, _)| key.user_key() != b"a"));
    assert!(entries.iter().any(|(key, _)| key.user_key() == b"b"));

    cleanup(&dir);
}

#[test]
fn missing_manifest_referenced_table_fails_open() {
    let dir = temp_dir("missing-table");

    {
        let mut db = LsmDb::open(&dir).unwrap();

        db.put(b"a", b"1").unwrap();
        db.flush().unwrap();
    }

    fs::remove_file(only_sstable(&dir)).unwrap();

    assert!(LsmDb::open(&dir).is_err());

    cleanup(&dir);
}
