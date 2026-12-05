use mini_lsm::db::Db;
use mini_lsm::error::WalError;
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
        "mini-lsm-db-{}-{nanos}-{sequence}",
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
    let record = WalRecord::new(0, key.to_vec(), value.to_vec());

    record.encode().unwrap().len() as u64
}

#[test]
fn insert_and_read_round_trip() {
    let dir = temp_db_dir();

    {
        let mut db = Db::open(&dir).unwrap();

        db.insert(b"name", b"Ahmad").unwrap();

        assert_eq!(db.read(b"name").unwrap(), Some(b"Ahmad".to_vec()));
    }

    cleanup(&dir);
}

#[test]
fn read_missing_key_returns_none() {
    let dir = temp_db_dir();

    {
        let mut db = Db::open(&dir).unwrap();

        assert_eq!(db.read(b"missing").unwrap(), None);
    }

    cleanup(&dir);
}

#[test]
fn duplicate_key_returns_latest_value() {
    let dir = temp_db_dir();

    {
        let mut db = Db::open(&dir).unwrap();

        db.insert(b"name", b"Ahmad").unwrap();
        db.insert(b"name", b"Ali").unwrap();

        assert_eq!(db.read(b"name").unwrap(), Some(b"Ali".to_vec()));
    }

    cleanup(&dir);
}

#[test]
fn reopen_recovers_all_keys() {
    let dir = temp_db_dir();

    {
        let mut db = Db::open(&dir).unwrap();

        db.insert(b"a", b"1").unwrap();
        db.insert(b"b", b"2").unwrap();
    }

    {
        let mut db = Db::open(&dir).unwrap();

        assert_eq!(db.read(b"a").unwrap(), Some(b"1".to_vec()));
        assert_eq!(db.read(b"b").unwrap(), Some(b"2".to_vec()));
    }

    cleanup(&dir);
}

#[test]
fn reopen_keeps_latest_version_of_duplicate_key() {
    let dir = temp_db_dir();

    {
        let mut db = Db::open(&dir).unwrap();

        db.insert(b"name", b"Ahmad").unwrap();
        db.insert(b"name", b"Ali").unwrap();
    }

    {
        let mut db = Db::open(&dir).unwrap();

        assert_eq!(db.read(b"name").unwrap(), Some(b"Ali".to_vec()));
    }

    cleanup(&dir);
}

#[test]
fn empty_key_and_value_are_allowed() {
    let dir = temp_db_dir();

    {
        let mut db = Db::open(&dir).unwrap();

        db.insert(b"", b"").unwrap();

        assert_eq!(db.read(b"").unwrap(), Some(Vec::new()));
    }

    cleanup(&dir);
}

#[test]
fn torn_tail_is_truncated_on_open() {
    let dir = temp_db_dir();

    {
        let mut db = Db::open(&dir).unwrap();

        db.insert(b"a", b"1").unwrap();
        db.insert(b"b", b"2").unwrap();
    }

    let path = wal_path(&dir);
    let full_len = fs::metadata(&path).unwrap().len();
    let first_record_len = encoded_size(b"a", b"1");

    // Simulate a torn write: cut the final record short.
    fs::OpenOptions::new()
        .write(true)
        .open(&path)
        .unwrap()
        .set_len(full_len - 3)
        .unwrap();

    {
        let mut db = Db::open(&dir).unwrap();

        assert_eq!(db.read(b"a").unwrap(), Some(b"1".to_vec()));
        assert_eq!(db.read(b"b").unwrap(), None);
    }

    // Recovery must have removed the incomplete tail before accepting writes.
    assert_eq!(fs::metadata(&path).unwrap().len(), first_record_len);

    {
        let mut db = Db::open(&dir).unwrap();

        db.insert(b"b", b"2").unwrap();
    }

    {
        let mut db = Db::open(&dir).unwrap();

        assert_eq!(db.read(b"b").unwrap(), Some(b"2".to_vec()));
    }

    cleanup(&dir);
}

#[test]
fn corrupt_complete_record_fails_open() {
    let dir = temp_db_dir();

    {
        let mut db = Db::open(&dir).unwrap();

        db.insert(b"key1", b"value1").unwrap();
        db.insert(b"key2", b"value2").unwrap();
    }

    let path = wal_path(&dir);
    let first_record_len = encoded_size(b"key1", b"value1");
    let mut bytes = fs::read(&path).unwrap();

    // Corrupt the last byte of the first record's value. The record is
    // complete, so this is corruption, not a torn tail.
    bytes[first_record_len as usize - 1] ^= 0x01;
    fs::write(&path, &bytes).unwrap();

    let error = match Db::open(&dir) {
        Ok(_) => panic!("expected corruption to be reported"),
        Err(error) => error,
    };

    assert!(matches!(error, WalError::Corruption(_)));

    cleanup(&dir);
}
