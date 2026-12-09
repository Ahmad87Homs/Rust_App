use mini_lsm::lsm::LsmDb;
use mini_lsm::{CrashPoint, Options};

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
        "mini-lsm-crash-{prefix}-{}-{nanos}-{sequence}",
        std::process::id()
    ));

    fs::create_dir_all(&dir).unwrap();

    dir
}

fn cleanup(dir: &Path) {
    fs::remove_dir_all(dir).unwrap();
}

fn count_sstables(dir: &Path) -> usize {
    fs::read_dir(dir)
        .unwrap()
        .filter_map(|entry| entry.ok())
        .map(|entry| entry.path())
        .filter(|path| path.extension().and_then(|value| value.to_str()) == Some("sst"))
        .count()
}

fn wal_path(dir: &Path) -> PathBuf {
    dir.join("000001.wal")
}

fn crash_options(point: CrashPoint) -> Options {
    Options {
        crash_after: Some(point),
        ..Options::default()
    }
}

#[test]
fn flush_crash_after_table_sync_keeps_data_in_the_wal() {
    let dir = temp_dir("flush-table-sync");

    {
        let mut db =
            LsmDb::open_with_options(&dir, crash_options(CrashPoint::FlushAfterTableSync)).unwrap();

        db.put(b"a", b"1").unwrap();

        assert!(db.flush().is_err());
        assert_eq!(db.get(b"a").unwrap(), Some(b"1".to_vec()));
    }

    assert_eq!(count_sstables(&dir), 1);

    {
        let db = LsmDb::open(&dir).unwrap();

        assert_eq!(db.sstable_count(), 0);
        assert_eq!(db.memtable_len(), 1);
        assert_eq!(db.get(b"a").unwrap(), Some(b"1".to_vec()));
    }

    assert_eq!(count_sstables(&dir), 0);

    cleanup(&dir);
}

#[test]
fn flush_crash_after_manifest_commit_uses_the_installed_table() {
    let dir = temp_dir("flush-manifest");

    {
        let mut db =
            LsmDb::open_with_options(&dir, crash_options(CrashPoint::FlushAfterManifestCommit))
                .unwrap();

        db.put(b"a", b"1").unwrap();

        assert!(db.flush().is_err());
        assert_eq!(db.sstable_count(), 1);
        assert_eq!(db.get(b"a").unwrap(), Some(b"1".to_vec()));
    }

    assert!(fs::metadata(wal_path(&dir)).unwrap().len() > 0);

    {
        let mut db = LsmDb::open(&dir).unwrap();

        // The manifest already covers the WAL record, so replay must skip it.
        assert_eq!(db.sstable_count(), 1);
        assert_eq!(db.memtable_len(), 0);
        assert_eq!(db.get(b"a").unwrap(), Some(b"1".to_vec()));

        assert!(!db.flush().unwrap());
    }

    assert_eq!(fs::metadata(wal_path(&dir)).unwrap().len(), 0);

    cleanup(&dir);
}

#[test]
fn compact_crash_after_table_sync_leaves_old_versions_readable() {
    let dir = temp_dir("compact-table-sync");

    {
        let mut db =
            LsmDb::open_with_options(&dir, crash_options(CrashPoint::CompactAfterTableSync))
                .unwrap();

        db.put(b"a", b"1").unwrap();
        db.put(b"b", b"2").unwrap();
        db.flush().unwrap();

        db.put(b"c", b"3").unwrap();
        db.flush().unwrap();

        assert_eq!(db.sstable_count(), 2);
        assert!(db.compact().is_err());
        assert_eq!(db.get(b"a").unwrap(), Some(b"1".to_vec()));
        assert_eq!(db.get(b"c").unwrap(), Some(b"3".to_vec()));
    }

    assert_eq!(count_sstables(&dir), 3);

    {
        let mut db = LsmDb::open(&dir).unwrap();

        assert_eq!(db.sstable_count(), 2);
        assert_eq!(count_sstables(&dir), 2);
        assert_eq!(db.get(b"a").unwrap(), Some(b"1".to_vec()));
        assert_eq!(db.get(b"c").unwrap(), Some(b"3".to_vec()));

        assert!(db.compact().unwrap());
        assert_eq!(db.sstable_count(), 1);
        assert_eq!(db.get(b"a").unwrap(), Some(b"1".to_vec()));
        assert_eq!(db.get(b"c").unwrap(), Some(b"3".to_vec()));
    }

    cleanup(&dir);
}

#[test]
fn compact_crash_after_manifest_commit_cleans_old_files_on_reopen() {
    let dir = temp_dir("compact-manifest");

    {
        let mut db =
            LsmDb::open_with_options(&dir, crash_options(CrashPoint::CompactAfterManifestCommit))
                .unwrap();

        db.put(b"a", b"1").unwrap();
        db.put(b"b", b"2").unwrap();
        db.flush().unwrap();

        db.put(b"c", b"3").unwrap();
        db.flush().unwrap();

        assert!(db.compact().is_err());
        assert_eq!(db.sstable_count(), 1);
        assert_eq!(db.get(b"a").unwrap(), Some(b"1".to_vec()));
        assert_eq!(db.get(b"c").unwrap(), Some(b"3".to_vec()));
    }

    assert_eq!(count_sstables(&dir), 3);

    {
        let db = LsmDb::open(&dir).unwrap();

        assert_eq!(db.sstable_count(), 1);
        assert_eq!(count_sstables(&dir), 1);
        assert_eq!(db.get(b"a").unwrap(), Some(b"1".to_vec()));
        assert_eq!(db.get(b"b").unwrap(), Some(b"2".to_vec()));
        assert_eq!(db.get(b"c").unwrap(), Some(b"3".to_vec()));
    }

    cleanup(&dir);
}

#[test]
fn compact_crash_with_only_tombstones_removes_files_on_reopen() {
    let dir = temp_dir("compact-empty");

    {
        let mut db =
            LsmDb::open_with_options(&dir, crash_options(CrashPoint::CompactAfterManifestCommit))
                .unwrap();

        db.put(b"a", b"1").unwrap();
        db.flush().unwrap();

        db.delete(b"a").unwrap();
        db.flush().unwrap();

        assert!(db.compact().is_err());
        assert_eq!(db.sstable_count(), 0);
        assert_eq!(db.get(b"a").unwrap(), None);
    }

    assert_eq!(count_sstables(&dir), 2);

    {
        let db = LsmDb::open(&dir).unwrap();

        assert_eq!(db.sstable_count(), 0);
        assert_eq!(count_sstables(&dir), 0);
        assert_eq!(db.get(b"a").unwrap(), None);
    }

    cleanup(&dir);
}
