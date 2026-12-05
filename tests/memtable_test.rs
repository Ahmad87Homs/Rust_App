use mini_lsm::memtable::Memtable;

#[test]
fn get_returns_latest_visible_value() {
    let mut memtable = Memtable::new();

    memtable.put(1, b"name".to_vec(), b"Ahmad".to_vec());
    memtable.put(2, b"name".to_vec(), b"Ali".to_vec());

    assert_eq!(memtable.get(b"name", 2), Some(Some(&b"Ali"[..])));
    assert_eq!(memtable.get(b"name", 1), Some(Some(&b"Ahmad"[..])));
    assert_eq!(memtable.get(b"name", 0), None);
}

#[test]
fn get_with_max_snapshot_returns_latest() {
    let mut memtable = Memtable::new();

    memtable.put(1, b"name".to_vec(), b"Ahmad".to_vec());
    memtable.put(2, b"name".to_vec(), b"Ali".to_vec());

    assert_eq!(memtable.get(b"name", u64::MAX), Some(Some(&b"Ali"[..])));
}

#[test]
fn delete_is_a_tombstone() {
    let mut memtable = Memtable::new();

    memtable.put(1, b"name".to_vec(), b"Ahmad".to_vec());
    memtable.delete(2, b"name".to_vec());

    assert_eq!(memtable.get(b"name", 2), Some(None));
    assert_eq!(memtable.get(b"name", 1), Some(Some(&b"Ahmad"[..])));
}

#[test]
fn missing_key_returns_none() {
    let mut memtable = Memtable::new();

    memtable.put(1, b"name".to_vec(), b"Ahmad".to_vec());

    assert_eq!(memtable.get(b"missing", 1), None);
}

#[test]
fn keys_are_independent() {
    let mut memtable = Memtable::new();

    memtable.put(1, b"a".to_vec(), b"1".to_vec());
    memtable.put(2, b"b".to_vec(), b"2".to_vec());

    assert_eq!(memtable.get(b"a", 2), Some(Some(&b"1"[..])));
    assert_eq!(memtable.get(b"b", 2), Some(Some(&b"2"[..])));
}

#[test]
fn snapshot_older_than_all_versions_returns_none() {
    let mut memtable = Memtable::new();

    memtable.put(5, b"name".to_vec(), b"Ahmad".to_vec());

    assert_eq!(memtable.get(b"name", 4), None);
}

#[test]
fn len_and_is_empty() {
    let mut memtable = Memtable::new();

    assert!(memtable.is_empty());
    assert_eq!(memtable.len(), 0);

    memtable.put(1, b"a".to_vec(), b"1".to_vec());
    memtable.put(2, b"b".to_vec(), b"2".to_vec());

    assert!(!memtable.is_empty());
    assert_eq!(memtable.len(), 2);
}
