use mini_lsm::error::WalError;
use mini_lsm::memtable::{InternalKey, MAX_SEQUENCE, ValueKind};

#[test]
fn encode_decode_round_trip() {
    let key = InternalKey::new(b"name".to_vec(), 42, ValueKind::Put);

    let encoded = key.encode().unwrap();
    assert_eq!(encoded.len(), b"name".len() + 8);

    let decoded = InternalKey::decode(&encoded).unwrap();

    assert_eq!(decoded, key);
    assert_eq!(decoded.user_key(), b"name");
    assert_eq!(decoded.sequence(), 42);
    assert_eq!(decoded.kind(), ValueKind::Put);
}

#[test]
fn empty_user_key_round_trips() {
    let key = InternalKey::new(Vec::new(), 0, ValueKind::Delete);

    let decoded = InternalKey::decode(&key.encode().unwrap()).unwrap();

    assert_eq!(decoded, key);
    assert_eq!(decoded.user_key(), b"");
}

#[test]
fn ordering_puts_user_keys_first_then_newer_sequences() {
    let older = InternalKey::new(b"a".to_vec(), 1, ValueKind::Put);
    let newer = InternalKey::new(b"a".to_vec(), 2, ValueKind::Put);
    let next_key = InternalKey::new(b"b".to_vec(), 1, ValueKind::Put);

    // For the same user key, the newer sequence sorts first.
    assert!(newer < older);
    assert!(older < next_key);
}

#[test]
fn decode_rejects_short_input() {
    assert!(InternalKey::decode(&[0u8; 7]).is_err());
}

#[test]
fn decode_rejects_invalid_kind() {
    let mut encoded = InternalKey::new(b"k".to_vec(), 1, ValueKind::Put)
        .encode()
        .unwrap();

    // The kind is the least significant byte of the 8-byte trailer.
    let trailer_start = encoded.len() - 8;
    encoded[trailer_start] = 2;

    assert!(matches!(
        InternalKey::decode(&encoded),
        Err(WalError::InvalidRecord(_))
    ));
}

#[test]
fn encode_rejects_sequence_above_maximum() {
    let key = InternalKey::new(b"k".to_vec(), MAX_SEQUENCE + 1, ValueKind::Put);

    assert!(matches!(key.encode(), Err(WalError::InvalidRecord(_))));
}
