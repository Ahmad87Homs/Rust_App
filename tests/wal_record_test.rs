use mini_lsm::wal::record::WalRecord;

#[test]
fn test_encode_decode() {
    let original = WalRecord::new(100, b"name".to_vec(), b"Ahmad".to_vec());

    let encoded = original.encode().unwrap();
    let decoded = WalRecord::decode(&encoded).unwrap();

    assert_eq!(original, decoded);
}

#[test]
fn test_decode_empty_input() {
    assert!(WalRecord::decode(&[]).is_err());
}

#[test]
fn test_decode_invalid_size() {
    let data = vec![0, 0, 0, 0];
    assert!(WalRecord::decode(&data).is_err());
}

#[test]
fn test_decode_truncated_record() {
    let record = WalRecord::new(100, b"key".to_vec(), b"value".to_vec());

    let mut encoded = record.encode().unwrap();
    encoded.pop();

    assert!(WalRecord::decode(&encoded).is_err());
}
#[test]
fn test_crc_detects_corruption() {
    let record = WalRecord::new(100, b"account".to_vec(), b"500".to_vec());

    let mut encoded = record.encode().unwrap();

    // Corrupt the value.
    let last = encoded.len() - 1;
    encoded[last] ^= 0x01;

    assert!(WalRecord::decode(&encoded).is_err());
}

#[test]
fn test_crc_valid_record() {
    let record = WalRecord::new(100, b"account".to_vec(), b"500".to_vec());

    let encoded = record.encode().unwrap();
    let decoded = WalRecord::decode(&encoded).unwrap();

    assert_eq!(record, decoded);
}

#[test]
fn test_empty_key_and_value_round_trip() {
    let record = WalRecord::new(0, Vec::new(), Vec::new());

    let encoded = record.encode().unwrap();
    let decoded = WalRecord::decode(&encoded).unwrap();

    assert_eq!(record, decoded);
}

#[test]
fn test_decode_rejects_record_size_mismatch() {
    let record = WalRecord::new(100, b"key".to_vec(), b"value".to_vec());

    let mut encoded = record.encode().unwrap();

    // Claim a different record size, then repair the CRC so that only the
    // size check can reject this record.
    encoded[4..8].copy_from_slice(&999u32.to_le_bytes());
    let checksum = crc32fast::hash(&encoded[4..]);
    encoded[0..4].copy_from_slice(&checksum.to_le_bytes());

    assert!(WalRecord::decode(&encoded).is_err());
}
