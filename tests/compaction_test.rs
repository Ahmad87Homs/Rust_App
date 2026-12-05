use mini_lsm::db::Db;
use mini_lsm::wal::record::WalRecord;

use std::fs;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

static NEXT_DIR_ID: AtomicU64 = AtomicU64::new(0);

fn temp_db_dir() -> std::path::PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let sequence = NEXT_DIR_ID.fetch_add(1, Ordering::Relaxed);

    let dir = std::env::temp_dir().join(format!(
        "mini-lsm-compact-{}-{nanos}-{sequence}",
        std::process::id()
    ));

    fs::create_dir_all(&dir).unwrap();

    dir
}

fn wal_path(dir: &Path) -> std::path::PathBuf {
    dir.join("000001.log")
}

fn cleanup(dir: &Path) {
    fs::remove_dir_all(dir).unwrap();
}

fn encoded_size(key: &[u8], value: &[u8]) -> u64 {
    WalRecord::new(0, key.to_vec(), value.to_vec())
        .encode()
        .unwrap()
        .len() as u64
}

#[test]
fn compact_keeps_latest_values_and_shrinks_wal() {
    let dir = temp_db_dir();

    {
        let mut db = Db::open(&dir).unwrap();

        db.insert(b"a", b"1").unwrap();
        db.insert(b"a", b"2").unwrap();
        db.insert(b"a", b"3").unwrap();
        db.insert(b"b", b"x").unwrap();
    }

    let path = wal_path(&dir);
    let before = fs::metadata(&path).unwrap().len();

    {
        let mut db = Db::open(&dir).unwrap().compact().unwrap();

        assert_eq!(db.read(b"a").unwrap(), Some(b"3".to_vec()));
        assert_eq!(db.read(b"b").unwrap(), Some(b"x".to_vec()));
    }

    let after = fs::metadata(&path).unwrap().len();
    assert!(after < before, "compaction should shrink the WAL");

    {
        let mut db = Db::open(&dir).unwrap();

        assert_eq!(db.read(b"a").unwrap(), Some(b"3".to_vec()));
        assert_eq!(db.read(b"b").unwrap(), Some(b"x".to_vec()));
    }

    cleanup(&dir);
}

#[test]
fn compact_removes_all_obsolete_records() {
    let dir = temp_db_dir();

    {
        let mut db = Db::open(&dir).unwrap();

        for value in 1..=5 {
            db.insert(b"a", value.to_string().as_bytes()).unwrap();
        }
    }

    let expected = encoded_size(b"a", b"5");

    {
        let db = Db::open(&dir).unwrap().compact().unwrap();
        drop(db);
    }

    assert_eq!(fs::metadata(wal_path(&dir)).unwrap().len(), expected);

    cleanup(&dir);
}

#[test]
fn compact_empty_database_is_safe() {
    let dir = temp_db_dir();

    {
        let mut db = Db::open(&dir).unwrap().compact().unwrap();

        assert_eq!(db.read(b"missing").unwrap(), None);
    }

    assert_eq!(fs::metadata(wal_path(&dir)).unwrap().len(), 0);

    cleanup(&dir);
}

#[test]
fn open_recovers_interrupted_compaction() {
    let dir = temp_db_dir();

    {
        let mut db = Db::open(&dir).unwrap();

        db.insert(b"a", b"1").unwrap();
        db.insert(b"b", b"2").unwrap();
    }

    let path = wal_path(&dir);
    let old = dir.join("000001.log.old");
    let tmp = dir.join("000001.log.compact");

    // Crash after the old log was moved aside but before the new one landed.
    fs::rename(&path, &old).unwrap();
    fs::write(&tmp, b"incomplete compaction output").unwrap();

    {
        let mut db = Db::open(&dir).unwrap();

        assert_eq!(db.read(b"a").unwrap(), Some(b"1".to_vec()));
        assert_eq!(db.read(b"b").unwrap(), Some(b"2".to_vec()));
    }

    assert!(path.exists());
    assert!(!old.exists());
    assert!(!tmp.exists());

    cleanup(&dir);
}
