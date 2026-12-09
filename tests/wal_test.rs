use mini_lsm::index::WalLocation;
use mini_lsm::wal::reader::WalReader;
use mini_lsm::wal::record::WalRecord;
use mini_lsm::wal::writer::WalWriter;

use std::fs;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

static NEXT_FILE_ID: AtomicU64 = AtomicU64::new(0);

fn temp_wal_path() -> std::path::PathBuf {
    // The clock alone is not unique enough: Windows clock resolution can give
    // two parallel tests the same timestamp. Combine it with the process id
    // and a per-process counter so every test gets its own file.
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let sequence = NEXT_FILE_ID.fetch_add(1, Ordering::Relaxed);

    std::env::temp_dir().join(format!(
        "mini-lsm-{}-{nanos}-{sequence}.log",
        std::process::id()
    ))
}

#[test]
fn append_and_read_record() {
    let path = temp_wal_path();

    let record = WalRecord::new(1000, b"name".to_vec(), b"Ahmad".to_vec());

    let location = {
        let mut writer = WalWriter::open(&path).unwrap();
        writer.append(&record).unwrap()
    };

    let mut reader = WalReader::open(&path).unwrap();
    let recovered = reader.read_record(location).unwrap();

    assert_eq!(recovered, record);

    fs::remove_file(path).unwrap();
}

#[test]
fn append_multiple_records() {
    let path = temp_wal_path();

    let first = WalRecord::new(1000, b"name".to_vec(), b"Ahmad".to_vec());
    let second = WalRecord::new(2000, b"name".to_vec(), b"Ali".to_vec());

    let locations = {
        let mut writer = WalWriter::open(&path).unwrap();

        let first_location = writer.append(&first).unwrap();
        let second_location = writer.append(&second).unwrap();

        (first_location, second_location)
    };

    assert!(locations.1.offset > locations.0.offset);

    let mut reader = WalReader::open(&path).unwrap();

    assert_eq!(reader.read_record(locations.0).unwrap(), first);
    assert_eq!(reader.read_record(locations.1).unwrap(), second);

    fs::remove_file(path).unwrap();
}

#[test]
fn writer_reopens_at_end_of_existing_wal() {
    let path = temp_wal_path();

    let first = WalRecord::new(1000, b"key1".to_vec(), b"value1".to_vec());
    let second = WalRecord::new(2000, b"key2".to_vec(), b"value2".to_vec());

    let first_location = {
        let mut writer = WalWriter::open(&path).unwrap();
        writer.append(&first).unwrap()
    };

    let second_location = {
        let mut writer = WalWriter::open(&path).unwrap();
        writer.append(&second).unwrap()
    };

    assert!(second_location.offset > first_location.offset);

    let mut reader = WalReader::open(&path).unwrap();

    assert_eq!(reader.read_record(first_location).unwrap(), first);
    assert_eq!(reader.read_record(second_location).unwrap(), second);

    fs::remove_file(path).unwrap();
}

#[test]
fn append_returns_contiguous_locations() {
    let path = temp_wal_path();

    let first = WalRecord::new(1000, b"a".to_vec(), b"1".to_vec());
    let second = WalRecord::new(2000, b"b".to_vec(), b"2".to_vec());
    let first_size = u32::try_from(first.encode().unwrap().len()).unwrap();

    let (first_location, second_location) = {
        let mut writer = WalWriter::open(&path).unwrap();

        (
            writer.append(&first).unwrap(),
            writer.append(&second).unwrap(),
        )
    };

    assert_eq!(first_location.offset, 0);
    assert_eq!(first_location.record_size, first_size);
    assert_eq!(second_location.offset, u64::from(first_size));

    fs::remove_file(path).unwrap();
}

#[test]
fn reset_truncates_the_log_and_allows_new_appends() {
    let path = temp_wal_path();

    {
        let mut writer = WalWriter::open(&path).unwrap();

        writer
            .append(&WalRecord::new(1000, b"old".to_vec(), b"value".to_vec()))
            .unwrap();

        writer.reset().unwrap();

        assert_eq!(fs::metadata(&path).unwrap().len(), 0);

        let location = writer
            .append(&WalRecord::new(2000, b"new".to_vec(), b"value".to_vec()))
            .unwrap();

        assert_eq!(location.offset, 0);
    }

    let mut reader = WalReader::open(&path).unwrap();
    let scan = reader.scan().unwrap();

    assert_eq!(scan.entries.len(), 1);
    assert_eq!(scan.entries[0].record.key(), b"new");
    assert_eq!(scan.entries[0].record.value(), b"value");

    fs::remove_file(path).unwrap();
}

#[test]
fn append_without_sync_still_writes_a_readable_record() {
    let path = temp_wal_path();
    let record = WalRecord::new(1000, b"name".to_vec(), b"Ahmad".to_vec());

    {
        let mut writer = WalWriter::open(&path).unwrap();
        writer.append_with_sync(&record, false).unwrap();
    }

    let mut reader = WalReader::open(&path).unwrap();
    let scan = reader.scan().unwrap();

    assert_eq!(scan.entries.len(), 1);
    assert_eq!(scan.entries[0].record, record);

    fs::remove_file(path).unwrap();
}

#[test]
fn reader_rejects_invalid_location_size() {
    let path = temp_wal_path();

    {
        let mut writer = WalWriter::open(&path).unwrap();
        writer
            .append(&WalRecord::new(0, b"k".to_vec(), b"v".to_vec()))
            .unwrap();
    }

    let mut reader = WalReader::open(&path).unwrap();

    for record_size in [0u32, 64 * 1024 * 1024 + 1] {
        let location = WalLocation {
            offset: 0,
            record_size,
        };

        assert!(reader.read_record(location).is_err());
    }

    fs::remove_file(path).unwrap();
}
