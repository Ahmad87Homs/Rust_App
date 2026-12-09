use mini_lsm::lsm::LsmDb;

use std::fs;
use std::io::Write;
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
        "mini-lsm-{prefix}-{}-{nanos}-{sequence}",
        std::process::id()
    ));

    fs::create_dir_all(&dir).unwrap();

    dir
}

fn cleanup(dir: &Path) {
    fs::remove_dir_all(dir).unwrap();
}

fn count_sstables(dir: &Path) -> usize {
    count_files_with_extension(dir, "sst")
}

fn count_temp_files(dir: &Path) -> usize {
    count_files_with_extension(dir, "tmp")
}

fn count_files_with_extension(dir: &Path, extension: &str) -> usize {
    fs::read_dir(dir)
        .unwrap()
        .filter_map(|entry| entry.ok())
        .filter(|entry| {
            entry.path().extension().and_then(|value| value.to_str()) == Some(extension)
        })
        .count()
}

fn wal_path(dir: &Path) -> PathBuf {
    dir.join("000001.wal")
}

#[test]
fn put_get_flush_and_reopen() {
    let dir = temp_dir("lsm-basic");

    {
        let mut db = LsmDb::open(&dir).unwrap();

        db.put(b"a", b"1").unwrap();
        db.put(b"b", b"2").unwrap();

        assert_eq!(db.get(b"a").unwrap(), Some(b"1".to_vec()));
        assert_eq!(db.get(b"b").unwrap(), Some(b"2".to_vec()));
        assert_eq!(db.get(b"missing").unwrap(), None);

        assert!(db.flush().unwrap());
        assert!(!db.flush().unwrap());
        assert_eq!(db.memtable_len(), 0);
        assert_eq!(db.sstable_count(), 1);
    }

    {
        let db = LsmDb::open(&dir).unwrap();

        assert_eq!(db.get(b"a").unwrap(), Some(b"1".to_vec()));
        assert_eq!(db.get(b"b").unwrap(), Some(b"2".to_vec()));
        assert_eq!(db.get(b"missing").unwrap(), None);
    }

    cleanup(&dir);
}

#[test]
fn overwrite_and_delete_are_persistent() {
    let dir = temp_dir("lsm-delete");

    {
        let mut db = LsmDb::open(&dir).unwrap();

        db.put(b"a", b"1").unwrap();
        db.put(b"a", b"2").unwrap();
        assert_eq!(db.get(b"a").unwrap(), Some(b"2".to_vec()));

        db.delete(b"a").unwrap();
        assert_eq!(db.get(b"a").unwrap(), None);

        db.flush().unwrap();
        assert_eq!(db.get(b"a").unwrap(), None);
    }

    {
        let db = LsmDb::open(&dir).unwrap();
        assert_eq!(db.get(b"a").unwrap(), None);
    }

    cleanup(&dir);
}

#[test]
fn newest_table_wins_without_compaction() {
    let dir = temp_dir("lsm-newest");

    {
        let mut db = LsmDb::open(&dir).unwrap();

        db.put(b"a", b"1").unwrap();
        db.flush().unwrap();

        db.put(b"a", b"2").unwrap();
        db.flush().unwrap();

        assert_eq!(db.sstable_count(), 2);
        assert_eq!(db.get(b"a").unwrap(), Some(b"2".to_vec()));
    }

    {
        let db = LsmDb::open(&dir).unwrap();
        assert_eq!(db.get(b"a").unwrap(), Some(b"2".to_vec()));
    }

    cleanup(&dir);
}

#[test]
fn compaction_merges_tables_and_keeps_latest_values() {
    let dir = temp_dir("lsm-compact");

    {
        let mut db = LsmDb::open(&dir).unwrap();

        db.put(b"a", b"1").unwrap();
        db.put(b"b", b"1").unwrap();
        db.flush().unwrap();

        db.put(b"a", b"2").unwrap();
        db.put(b"c", b"3").unwrap();
        db.flush().unwrap();

        assert_eq!(db.sstable_count(), 2);

        assert!(db.compact().unwrap());

        assert_eq!(db.sstable_count(), 1);
        assert_eq!(db.memtable_len(), 0);
        assert_eq!(db.get(b"a").unwrap(), Some(b"2".to_vec()));
        assert_eq!(db.get(b"b").unwrap(), Some(b"1".to_vec()));
        assert_eq!(db.get(b"c").unwrap(), Some(b"3".to_vec()));
    }

    assert_eq!(count_sstables(&dir), 1);
    assert_eq!(count_temp_files(&dir), 0);

    {
        let db = LsmDb::open(&dir).unwrap();

        assert_eq!(db.get(b"a").unwrap(), Some(b"2".to_vec()));
        assert_eq!(db.get(b"b").unwrap(), Some(b"1".to_vec()));
        assert_eq!(db.get(b"c").unwrap(), Some(b"3".to_vec()));
    }

    cleanup(&dir);
}

#[test]
fn compaction_flushes_the_memtable_first() {
    let dir = temp_dir("lsm-compact-memtable");

    let mut db = LsmDb::open(&dir).unwrap();

    db.put(b"a", b"1").unwrap();
    db.flush().unwrap();
    db.put(b"a", b"2").unwrap();

    assert_eq!(db.memtable_len(), 1);

    db.compact().unwrap();

    assert_eq!(db.memtable_len(), 0);
    assert_eq!(db.sstable_count(), 1);
    assert_eq!(db.get(b"a").unwrap(), Some(b"2".to_vec()));

    cleanup(&dir);
}

#[test]
fn compaction_drops_a_tombstone_safely_across_reopen() {
    let dir = temp_dir("lsm-compact-tombstone");

    {
        let mut db = LsmDb::open(&dir).unwrap();

        db.put(b"a", b"1").unwrap();
        db.flush().unwrap();

        db.delete(b"a").unwrap();
        db.flush().unwrap();

        db.compact().unwrap();

        assert_eq!(db.sstable_count(), 0);
        assert_eq!(db.get(b"a").unwrap(), None);
    }

    assert_eq!(count_sstables(&dir), 0);

    {
        let db = LsmDb::open(&dir).unwrap();
        assert_eq!(db.get(b"a").unwrap(), None);
    }

    cleanup(&dir);
}

#[test]
fn sequence_numbers_continue_after_reopen() {
    let dir = temp_dir("lsm-sequence");

    {
        let mut db = LsmDb::open(&dir).unwrap();

        db.put(b"a", b"1").unwrap();
        db.flush().unwrap();
    }

    {
        let mut db = LsmDb::open(&dir).unwrap();

        assert_eq!(db.next_sequence(), 2);

        db.put(b"a", b"2").unwrap();
        db.put(b"a", b"3").unwrap();

        assert_eq!(db.next_sequence(), 4);
        assert_eq!(db.get_at(b"a", 1).unwrap(), Some(b"1".to_vec()));
        assert_eq!(db.get_at(b"a", 2).unwrap(), Some(b"2".to_vec()));
        assert_eq!(db.get_at(b"a", 3).unwrap(), Some(b"3".to_vec()));
        assert_eq!(db.get_at(b"a", 0).unwrap(), None);
    }

    cleanup(&dir);
}

#[test]
fn empty_compaction_is_safe() {
    let dir = temp_dir("lsm-empty");

    let mut db = LsmDb::open(&dir).unwrap();

    assert!(!db.compact().unwrap());
    assert_eq!(db.sstable_count(), 0);
    assert_eq!(count_sstables(&dir), 0);

    cleanup(&dir);
}

#[test]
fn deleting_a_missing_key_is_safe() {
    let dir = temp_dir("lsm-delete-missing");

    let mut db = LsmDb::open(&dir).unwrap();

    db.delete(b"missing").unwrap();
    assert_eq!(db.get(b"missing").unwrap(), None);

    db.flush().unwrap();
    assert_eq!(db.get(b"missing").unwrap(), None);

    cleanup(&dir);
}

#[test]
fn unflushed_put_survives_reopen() {
    let dir = temp_dir("lsm-wal-put");

    {
        let mut db = LsmDb::open(&dir).unwrap();
        db.put(b"a", b"1").unwrap();
        // No flush: the write must come back from the WAL.
    }

    {
        let db = LsmDb::open(&dir).unwrap();

        assert_eq!(db.memtable_len(), 1);
        assert_eq!(db.get(b"a").unwrap(), Some(b"1".to_vec()));
    }

    cleanup(&dir);
}

#[test]
fn unflushed_overwrite_after_flush_survives_reopen() {
    let dir = temp_dir("lsm-wal-overwrite");

    {
        let mut db = LsmDb::open(&dir).unwrap();

        db.put(b"a", b"1").unwrap();
        db.flush().unwrap();
        db.put(b"a", b"2").unwrap();
    }

    {
        let db = LsmDb::open(&dir).unwrap();

        assert_eq!(db.memtable_len(), 1);
        assert_eq!(db.get(b"a").unwrap(), Some(b"2".to_vec()));
    }

    cleanup(&dir);
}

#[test]
fn unflushed_delete_survives_reopen() {
    let dir = temp_dir("lsm-wal-delete");

    {
        let mut db = LsmDb::open(&dir).unwrap();

        db.put(b"a", b"1").unwrap();
        db.flush().unwrap();
        db.delete(b"a").unwrap();
        // No flush after the delete: the tombstone lives only in the WAL.
    }

    {
        let db = LsmDb::open(&dir).unwrap();

        assert_eq!(db.memtable_len(), 1);
        assert_eq!(db.get(b"a").unwrap(), None);
    }

    cleanup(&dir);
}

#[test]
fn flush_truncates_the_wal() {
    let dir = temp_dir("lsm-wal-reset");

    let mut db = LsmDb::open(&dir).unwrap();

    db.put(b"a", b"1").unwrap();

    let before = fs::metadata(wal_path(&dir)).unwrap().len();
    assert!(before > 0);

    db.flush().unwrap();

    assert_eq!(fs::metadata(wal_path(&dir)).unwrap().len(), 0);

    cleanup(&dir);
}

#[test]
fn torn_wal_tail_is_truncated_on_open() {
    let dir = temp_dir("lsm-wal-torn");

    {
        let mut db = LsmDb::open(&dir).unwrap();
        db.put(b"a", b"1").unwrap();
    }

    let path = wal_path(&dir);
    let valid_len = fs::metadata(&path).unwrap().len();

    {
        let mut file = fs::OpenOptions::new().append(true).open(&path).unwrap();
        file.write_all(&[0xde, 0xad, 0xbe]).unwrap();
        file.sync_all().unwrap();
    }

    {
        let db = LsmDb::open(&dir).unwrap();
        assert_eq!(db.get(b"a").unwrap(), Some(b"1".to_vec()));
    }

    assert_eq!(fs::metadata(&path).unwrap().len(), valid_len);

    cleanup(&dir);
}

#[test]
fn corrupt_wal_record_fails_open() {
    let dir = temp_dir("lsm-wal-corrupt");

    {
        let mut db = LsmDb::open(&dir).unwrap();
        db.put(b"a", b"1").unwrap();
    }

    let path = wal_path(&dir);
    let mut data = fs::read(&path).unwrap();
    let last = data.len() - 1;
    data[last] ^= 0xff;
    fs::write(&path, &data).unwrap();

    assert!(LsmDb::open(&dir).is_err());

    cleanup(&dir);
}

#[test]
fn sequence_numbers_recover_from_the_wal() {
    let dir = temp_dir("lsm-wal-sequence");

    {
        let mut db = LsmDb::open(&dir).unwrap();
        db.put(b"a", b"1").unwrap();
        // No flush: sequence 1 exists only in the WAL.
    }

    {
        let mut db = LsmDb::open(&dir).unwrap();

        assert_eq!(db.next_sequence(), 2);

        db.put(b"a", b"2").unwrap();

        assert_eq!(db.next_sequence(), 3);
        assert_eq!(db.get_at(b"a", 1).unwrap(), Some(b"1".to_vec()));
        assert_eq!(db.get_at(b"a", 2).unwrap(), Some(b"2".to_vec()));
    }

    cleanup(&dir);
}
