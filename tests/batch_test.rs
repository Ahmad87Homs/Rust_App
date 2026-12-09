use mini_lsm::lsm::LsmDb;
use mini_lsm::wal::record::WalRecord;
use mini_lsm::wal::writer::WalWriter;
use mini_lsm::{Options, SyncMode, WriteBatch};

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
        "mini-lsm-batch-{prefix}-{}-{nanos}-{sequence}",
        std::process::id()
    ));

    fs::create_dir_all(&dir).unwrap();

    dir
}

fn cleanup(dir: &Path) {
    fs::remove_dir_all(dir).unwrap();
}

fn wal_path(dir: &Path) -> PathBuf {
    dir.join("000001.wal")
}

#[test]
fn batch_round_trips_as_one_atomic_unit() {
    let dir = temp_dir("round-trip");

    {
        let mut db = LsmDb::open(&dir).unwrap();
        let mut batch = WriteBatch::new();

        batch.put(b"a", b"1").put(b"b", b"2");

        assert_eq!(batch.len(), 2);
        assert!(!batch.is_empty());

        db.write(batch).unwrap();
    }

    {
        let db = LsmDb::open(&dir).unwrap();

        assert_eq!(db.memtable_len(), 2);
        assert_eq!(db.get(b"a").unwrap(), Some(b"1".to_vec()));
        assert_eq!(db.get(b"b").unwrap(), Some(b"2".to_vec()));
    }

    cleanup(&dir);
}

#[test]
fn batch_sequences_are_contiguous() {
    let dir = temp_dir("sequences");
    let mut db = LsmDb::open(&dir).unwrap();
    let mut batch = WriteBatch::new();

    batch.put(b"a", b"1").put(b"b", b"2").put(b"c", b"3");
    db.write(batch).unwrap();

    assert_eq!(db.next_sequence(), 4);
    assert_eq!(db.get_at(b"a", 1).unwrap(), Some(b"1".to_vec()));
    assert_eq!(db.get_at(b"b", 1).unwrap(), None);
    assert_eq!(db.get_at(b"b", 2).unwrap(), Some(b"2".to_vec()));
    assert_eq!(db.get_at(b"c", 3).unwrap(), Some(b"3".to_vec()));

    cleanup(&dir);
}

#[test]
fn put_then_delete_in_one_batch_deletes_the_key() {
    let dir = temp_dir("delete-in-batch");
    let mut db = LsmDb::open(&dir).unwrap();
    let mut batch = WriteBatch::new();

    batch.put(b"a", b"1").delete(b"a");
    db.write(batch).unwrap();

    assert_eq!(db.next_sequence(), 3);
    assert_eq!(db.get(b"a").unwrap(), None);

    cleanup(&dir);
}

#[test]
fn empty_batch_is_a_noop() {
    let dir = temp_dir("empty");
    let mut db = LsmDb::open(&dir).unwrap();

    db.write(WriteBatch::new()).unwrap();

    assert_eq!(db.next_sequence(), 1);
    assert_eq!(db.memtable_len(), 0);
    assert_eq!(fs::metadata(wal_path(&dir)).unwrap().len(), 0);

    cleanup(&dir);
}

#[test]
fn batch_deletes_survive_reopen() {
    let dir = temp_dir("delete-recovery");

    {
        let mut db = LsmDb::open(&dir).unwrap();

        db.put(b"a", b"1").unwrap();
        db.flush().unwrap();

        let mut batch = WriteBatch::new();
        batch.delete(b"a").put(b"b", b"2");
        db.write(batch).unwrap();
    }

    {
        let db = LsmDb::open(&dir).unwrap();

        assert_eq!(db.get(b"a").unwrap(), None);
        assert_eq!(db.get(b"b").unwrap(), Some(b"2".to_vec()));
    }

    cleanup(&dir);
}

#[test]
fn large_batch_survives_reopen() {
    let dir = temp_dir("large");

    {
        let mut db = LsmDb::open(&dir).unwrap();
        let mut batch = WriteBatch::new();

        for index in 0..100 {
            batch.put(format!("key-{index:03}"), format!("value-{index:03}"));
        }

        db.write(batch).unwrap();
    }

    {
        let db = LsmDb::open(&dir).unwrap();

        for index in 0..100 {
            assert_eq!(
                db.get(format!("key-{index:03}").as_bytes()).unwrap(),
                Some(format!("value-{index:03}").into_bytes())
            );
        }
    }

    cleanup(&dir);
}

#[test]
fn torn_batch_tail_is_truncated_on_open() {
    let dir = temp_dir("torn");

    {
        let mut db = LsmDb::open(&dir).unwrap();
        let mut batch = WriteBatch::new();

        batch.put(b"a", b"1").put(b"b", b"2");
        db.write(batch).unwrap();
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
        assert_eq!(db.get(b"b").unwrap(), Some(b"2".to_vec()));
    }

    assert_eq!(fs::metadata(&path).unwrap().len(), valid_len);

    cleanup(&dir);
}

#[test]
fn sync_mode_never_still_replays_from_the_wal() {
    let dir = temp_dir("sync-never");
    let options = Options {
        sync: SyncMode::Never,
        ..Options::default()
    };

    {
        let mut db = LsmDb::open_with_options(&dir, options).unwrap();

        assert_eq!(db.options().sync, SyncMode::Never);
        db.put(b"a", b"1").unwrap();
    }

    {
        let db = LsmDb::open(&dir).unwrap();
        assert_eq!(db.get(b"a").unwrap(), Some(b"1".to_vec()));
    }

    cleanup(&dir);
}

#[test]
fn legacy_single_operation_wal_record_is_replayed() {
    let dir = temp_dir("legacy");

    {
        let _db = LsmDb::open(&dir).unwrap();
    }

    let mut payload = vec![1];
    payload.extend_from_slice(&1_u64.to_le_bytes());
    payload.extend_from_slice(b"1");

    let record = WalRecord::new(0, b"a".to_vec(), payload);

    {
        let mut writer = WalWriter::open(wal_path(&dir)).unwrap();
        writer.append(&record).unwrap();
    }

    let db = LsmDb::open(&dir).unwrap();

    assert_eq!(db.get(b"a").unwrap(), Some(b"1".to_vec()));
    assert_eq!(db.next_sequence(), 2);

    cleanup(&dir);
}

#[test]
fn corrupt_batch_fails_open_without_partial_apply() {
    let dir = temp_dir("corrupt");

    {
        let _db = LsmDb::open(&dir).unwrap();
    }

    let mut payload = vec![2];
    payload.extend_from_slice(&1_u64.to_le_bytes());
    payload.extend_from_slice(&2_u32.to_le_bytes());

    // Complete first operation: put a = 1.
    payload.push(1);
    payload.extend_from_slice(&1_u32.to_le_bytes());
    payload.extend_from_slice(b"a");
    payload.extend_from_slice(&1_u32.to_le_bytes());
    payload.extend_from_slice(b"1");

    // Second operation claims a value but is truncated.
    payload.push(1);
    payload.extend_from_slice(&1_u32.to_le_bytes());
    payload.extend_from_slice(b"b");
    payload.extend_from_slice(&1_u32.to_le_bytes());

    let record = WalRecord::new(0, Vec::new(), payload);

    {
        let mut writer = WalWriter::open(wal_path(&dir)).unwrap();
        writer.append(&record).unwrap();
    }

    assert!(LsmDb::open(&dir).is_err());

    cleanup(&dir);
}

#[test]
fn options_default_to_synchronous_writes() {
    let options = Options::default();

    assert_eq!(options.sync, SyncMode::Always);
    assert_eq!(options.flush_threshold, 1024);
    assert_eq!(options.l0_compaction_trigger, 4);
    assert_eq!(options.crash_after, None);
}
