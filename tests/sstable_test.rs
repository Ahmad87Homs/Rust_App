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
        "mini-lsm-{prefix}-{}-{nanos}-{sequence}",
        std::process::id()
    ));

    fs::create_dir_all(&dir).unwrap();

    dir
}

fn cleanup(dir: &Path) {
    fs::remove_dir_all(dir).unwrap();
}

fn ik(user_key: &[u8], sequence: u64, kind: ValueKind) -> InternalKey {
    InternalKey::new(user_key.to_vec(), sequence, kind)
}

#[test]
fn write_read_round_trip() {
    let dir = temp_dir("sstable-roundtrip");
    let path = dir.join("000001.sst");

    {
        let mut writer = SSTableWriter::create(&path).unwrap();

        writer.add(&ik(b"a", 2, ValueKind::Put), b"a2").unwrap();
        writer.add(&ik(b"a", 1, ValueKind::Put), b"a1").unwrap();
        writer.add(&ik(b"b", 3, ValueKind::Put), b"b3").unwrap();
        writer.finish().unwrap();
    }

    let reader = SSTableReader::open(&path).unwrap();

    assert_eq!(reader.max_sequence(), 3);
    assert_eq!(reader.get(b"a", 2).unwrap(), Some(Some(b"a2".to_vec())));
    assert_eq!(reader.get(b"a", 1).unwrap(), Some(Some(b"a1".to_vec())));
    assert_eq!(reader.get(b"b", 3).unwrap(), Some(Some(b"b3".to_vec())));
    assert_eq!(reader.get(b"a", 0).unwrap(), None);
    assert_eq!(reader.get(b"c", 3).unwrap(), None);

    let entries = reader.entries().unwrap();

    assert_eq!(entries.len(), 3);
    assert_eq!(entries[0].0, ik(b"a", 2, ValueKind::Put));
    assert_eq!(entries[1].0, ik(b"a", 1, ValueKind::Put));
    assert_eq!(entries[2].0, ik(b"b", 3, ValueKind::Put));
    assert_eq!(entries[0].1, b"a2");

    cleanup(&dir);
}

#[test]
fn tombstones_are_visible_at_the_right_snapshot() {
    let dir = temp_dir("sstable-tombstone");
    let path = dir.join("000001.sst");

    {
        let mut writer = SSTableWriter::create(&path).unwrap();

        writer.add(&ik(b"a", 2, ValueKind::Delete), b"").unwrap();
        writer.add(&ik(b"a", 1, ValueKind::Put), b"a1").unwrap();
        writer.finish().unwrap();
    }

    let reader = SSTableReader::open(&path).unwrap();

    assert_eq!(reader.get(b"a", 2).unwrap(), Some(None));
    assert_eq!(reader.get(b"a", 1).unwrap(), Some(Some(b"a1".to_vec())));

    cleanup(&dir);
}

#[test]
fn lookups_cross_multiple_data_blocks() {
    let dir = temp_dir("sstable-blocks");
    let path = dir.join("000001.sst");

    {
        let mut writer = SSTableWriter::create(&path).unwrap();
        let value = vec![b'x'; 512];

        for index in 0..200 {
            let key = format!("key-{index:04}");
            writer
                .add(&ik(key.as_bytes(), 1, ValueKind::Put), &value)
                .unwrap();
        }

        writer.finish().unwrap();
    }

    let reader = SSTableReader::open(&path).unwrap();

    assert!(reader.block_count() > 1);
    assert_eq!(reader.entries().unwrap().len(), 200);
    assert_eq!(
        reader.get(b"key-0150", 1).unwrap(),
        Some(Some(vec![b'x'; 512]))
    );
    assert_eq!(reader.get(b"key-9999", 1).unwrap(), None);

    cleanup(&dir);
}

#[test]
fn empty_table_round_trips() {
    let dir = temp_dir("sstable-empty");
    let path = dir.join("000001.sst");

    {
        let writer = SSTableWriter::create(&path).unwrap();
        writer.finish().unwrap();
    }

    let reader = SSTableReader::open(&path).unwrap();

    assert_eq!(reader.max_sequence(), 0);
    assert_eq!(reader.block_count(), 0);
    assert!(reader.entries().unwrap().is_empty());
    assert_eq!(reader.get(b"a", 1).unwrap(), None);

    cleanup(&dir);
}

#[test]
fn writer_rejects_out_of_order_keys() {
    let dir = temp_dir("sstable-order");
    let path = dir.join("000001.sst");
    let mut writer = SSTableWriter::create(&path).unwrap();

    writer.add(&ik(b"b", 1, ValueKind::Put), b"1").unwrap();

    assert!(writer.add(&ik(b"a", 1, ValueKind::Put), b"2").is_err());
    assert!(writer.add(&ik(b"b", 1, ValueKind::Put), b"3").is_err());

    cleanup(&dir);
}

#[test]
fn open_rejects_a_bad_magic_number() {
    let dir = temp_dir("sstable-magic");
    let path = dir.join("000001.sst");

    fs::write(&path, [0_u8; 32]).unwrap();

    assert!(SSTableReader::open(&path).is_err());

    cleanup(&dir);
}

#[test]
fn open_rejects_a_truncated_file() {
    let dir = temp_dir("sstable-truncated");
    let path = dir.join("000001.sst");

    fs::write(&path, b"too short").unwrap();

    assert!(SSTableReader::open(&path).is_err());

    cleanup(&dir);
}
