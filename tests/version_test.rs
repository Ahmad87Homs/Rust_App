use mini_lsm::memtable::{InternalKey, ValueKind};
use mini_lsm::sstable::{SSTableReader, SSTableWriter};
use mini_lsm::version::{FileMeta, Manifest, Version};

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;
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
        "mini-lsm-version-{prefix}-{}-{nanos}-{sequence}",
        std::process::id()
    ));

    fs::create_dir_all(&dir).unwrap();

    dir
}

fn cleanup(dir: &Path) {
    fs::remove_dir_all(dir).unwrap();
}

fn write_table(dir: &Path, number: u64, entries: &[(&[u8], &[u8], u64)]) -> Arc<SSTableReader> {
    let path = dir.join(format!("{number:06}.sst"));
    let mut writer = SSTableWriter::create(&path).unwrap();

    for (key, value, sequence) in entries {
        writer
            .add(
                &InternalKey::new(key.to_vec(), *sequence, ValueKind::Put),
                value,
            )
            .unwrap();
    }

    writer.finish().unwrap();

    Arc::new(SSTableReader::open(&path).unwrap())
}

#[test]
fn manifest_recovers_the_last_committed_version() {
    let dir = temp_dir("manifest-round-trip");

    {
        let mut manifest = Manifest::open(&dir).unwrap();

        assert!(manifest.current().is_empty());

        manifest
            .commit(&[FileMeta {
                number: 1,
                level: 0,
            }])
            .unwrap();
        manifest
            .commit(&[
                FileMeta {
                    number: 2,
                    level: 0,
                },
                FileMeta {
                    number: 3,
                    level: 1,
                },
            ])
            .unwrap();
    }

    {
        let manifest = Manifest::open(&dir).unwrap();

        assert_eq!(
            manifest.current(),
            &[
                FileMeta {
                    number: 2,
                    level: 0,
                },
                FileMeta {
                    number: 3,
                    level: 1,
                },
            ]
        );
    }

    cleanup(&dir);
}

#[test]
fn manifest_truncates_a_torn_final_record() {
    let dir = temp_dir("manifest-torn");
    let path = dir.join("MANIFEST-000001");

    {
        let mut manifest = Manifest::open(&dir).unwrap();
        manifest
            .commit(&[FileMeta {
                number: 7,
                level: 0,
            }])
            .unwrap();
    }

    let valid_len = fs::metadata(&path).unwrap().len();

    {
        let mut file = fs::OpenOptions::new().append(true).open(&path).unwrap();
        file.write_all(&[0xde, 0xad, 0xbe]).unwrap();
        file.sync_all().unwrap();
    }

    {
        let manifest = Manifest::open(&dir).unwrap();

        assert_eq!(
            manifest.current(),
            &[FileMeta {
                number: 7,
                level: 0,
            }]
        );
    }

    assert_eq!(fs::metadata(&path).unwrap().len(), valid_len);

    cleanup(&dir);
}

#[test]
fn manifest_bootstraps_from_existing_sstables_when_current_is_missing() {
    let dir = temp_dir("manifest-bootstrap");

    write_table(&dir, 1, &[(b"a", b"1", 1)]);
    write_table(&dir, 2, &[(b"b", b"2", 1)]);

    let manifest = Manifest::open(&dir).unwrap();

    assert_eq!(
        manifest.current(),
        &[
            FileMeta {
                number: 2,
                level: 0,
            },
            FileMeta {
                number: 1,
                level: 0,
            },
        ]
    );

    let version = Version::from_metas(&dir, manifest.current()).unwrap();

    assert_eq!(version.file_count(), 2);
    assert_eq!(version.get(b"a", 1).unwrap(), Some(Some(b"1".to_vec())));
    assert_eq!(version.get(b"b", 1).unwrap(), Some(Some(b"2".to_vec())));

    cleanup(&dir);
}

#[test]
fn version_reads_newest_level_zero_file_first() {
    let dir = temp_dir("version-l0-order");

    let older = write_table(&dir, 1, &[(b"a", b"1", 1)]);
    let newer = write_table(&dir, 2, &[(b"a", b"2", 2)]);

    let version = Version::from_files(vec![
        (
            FileMeta {
                number: 1,
                level: 0,
            },
            older,
        ),
        (
            FileMeta {
                number: 2,
                level: 0,
            },
            newer,
        ),
    ]);

    assert_eq!(version.get(b"a", 2).unwrap(), Some(Some(b"2".to_vec())));
    assert_eq!(version.get(b"a", 1).unwrap(), Some(Some(b"1".to_vec())));

    cleanup(&dir);
}

#[test]
fn version_rejects_a_missing_referenced_table() {
    let dir = temp_dir("version-missing");

    let result = Version::from_metas(
        &dir,
        &[FileMeta {
            number: 99,
            level: 0,
        }],
    );

    assert!(result.is_err());

    cleanup(&dir);
}
