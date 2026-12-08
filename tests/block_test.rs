use mini_lsm::memtable::{InternalKey, ValueKind};
use mini_lsm::sstable::block::{Block, BlockBuilder};

fn ik(user_key: &[u8], sequence: u64) -> InternalKey {
    InternalKey::new(user_key.to_vec(), sequence, ValueKind::Put)
}

fn build_block(entries: &[(InternalKey, &[u8])]) -> Vec<u8> {
    let mut builder = BlockBuilder::new();

    for (key, value) in entries {
        builder.add(key, value).unwrap();
    }

    builder.finish().unwrap()
}

#[test]
fn empty_block_round_trips() {
    let data = BlockBuilder::new().finish().unwrap();
    let block = Block::decode(data).unwrap();

    assert!(block.entries().unwrap().is_empty());
    assert_eq!(block.seek(&ik(b"a", 1)).unwrap(), None);
}

#[test]
fn entries_round_trip_in_order() {
    let mut builder = BlockBuilder::new();

    for index in 0..50 {
        let key = format!("key-{index:04}");
        let value = format!("value-{index}");

        builder
            .add(&ik(key.as_bytes(), 1), value.as_bytes())
            .unwrap();
    }

    let block = Block::decode(builder.finish().unwrap()).unwrap();
    let entries = block.entries().unwrap();

    assert_eq!(entries.len(), 50);

    for (index, (key, value)) in entries.iter().enumerate() {
        let expected_key = format!("key-{index:04}");
        let expected_value = format!("value-{index}");

        assert_eq!(key.user_key(), expected_key.as_bytes());
        assert_eq!(key.sequence(), 1);
        assert_eq!(value, expected_value.as_bytes());
    }
}

#[test]
fn seek_returns_the_first_entry_at_or_after_the_target() {
    let data = build_block(&[
        (ik(b"a", 2), b"a2"),
        (ik(b"a", 1), b"a1"),
        (ik(b"b", 1), b"b1"),
        (ik(b"d", 1), b"d1"),
    ]);
    let block = Block::decode(data).unwrap();

    assert_eq!(block.seek(&ik(b"a", 2)).unwrap().unwrap().1, b"a2");
    assert_eq!(block.seek(&ik(b"a", 1)).unwrap().unwrap().1, b"a1");
    assert_eq!(block.seek(&ik(b"a", 3)).unwrap().unwrap().1, b"a2");
    assert_eq!(block.seek(&ik(b"b", 1)).unwrap().unwrap().1, b"b1");
    assert_eq!(block.seek(&ik(b"c", 1)).unwrap().unwrap().1, b"d1");
    assert_eq!(block.seek(&ik(b"e", 1)).unwrap(), None);
}

#[test]
fn seek_before_the_first_key_returns_the_first_entry() {
    let data = build_block(&[(ik(b"b", 1), b"b1"), (ik(b"c", 1), b"c1")]);
    let block = Block::decode(data).unwrap();

    assert_eq!(block.seek(&ik(b"a", 1)).unwrap().unwrap().1, b"b1");
}

#[test]
fn prefix_user_keys_sort_correctly() {
    // A raw byte comparison of "a" ++ trailer and "a\0" ++ trailer would put
    // "a\0" first. The block must use InternalKey ordering instead.
    let data = build_block(&[(ik(b"a", 1), b"1"), (ik(b"a\0", 1), b"2")]);
    let block = Block::decode(data).unwrap();
    let entries = block.entries().unwrap();

    assert_eq!(entries[0].0.user_key(), b"a");
    assert_eq!(entries[1].0.user_key(), b"a\0");
    assert_eq!(block.seek(&ik(b"a", 1)).unwrap().unwrap().1, b"1");
    assert_eq!(block.seek(&ik(b"a\0", 1)).unwrap().unwrap().1, b"2");
}

#[test]
fn builder_rejects_out_of_order_keys() {
    let mut builder = BlockBuilder::new();

    builder.add(&ik(b"b", 1), b"1").unwrap();

    assert!(builder.add(&ik(b"a", 1), b"2").is_err());
    assert!(builder.add(&ik(b"b", 1), b"3").is_err());
}

#[test]
fn shared_prefixes_are_compressed() {
    let mut builder = BlockBuilder::new();

    for index in 0..32 {
        let key = format!("common-prefix-{index:04}");
        builder.add(&ik(key.as_bytes(), 1), b"x").unwrap();
    }

    let data = builder.finish().unwrap();
    let uncompressed_size = 32 * (b"common-prefix-0000".len() + 1);

    assert!(
        data.len() < uncompressed_size,
        "expected prefix compression: {} < {}",
        data.len(),
        uncompressed_size
    );

    let block = Block::decode(data).unwrap();
    assert_eq!(block.entries().unwrap().len(), 32);
}

#[test]
fn decode_rejects_truncated_input() {
    assert!(Block::decode(vec![0, 0, 0]).is_err());
}

#[test]
fn decode_rejects_an_invalid_restart_offset() {
    let mut data = build_block(&[(ik(b"a", 1), b"1"), (ik(b"b", 1), b"2")]);

    // The last 8 bytes are one restart offset followed by the restart count.
    let restart_position = data.len() - 8;
    data[restart_position..restart_position + 4].copy_from_slice(&999_u32.to_le_bytes());

    assert!(Block::decode(data).is_err());
}
