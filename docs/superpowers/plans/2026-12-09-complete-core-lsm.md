# Complete Core LSM Engine Implementation Plan

> **Status:** Completed. The checkboxes record the original task plan; see
> `docs/design/lsm.md`, the README, and the test suite for the final
> implementation and verification results.
>
> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [x]`) syntax for tracking.

**Goal:** Finish the core mini-lsm project: manifest/version set, snapshots and range scans, atomic write batches, deterministic crash recovery tests, thread-safe access with background maintenance, and a dedicated LSM TCP server.

**Architecture:** Add a manifest-backed version set with atomic file lifecycle, then build snapshots/scans and write batches on top. Compaction becomes a two-level L0/L1 merge that can safely drop tombstones. A `SharedDb` wrapper adds an `RwLock` and a background maintenance thread. A separate `LsmServer` exposes the LSM engine over TCP while the existing Bitcask server remains intact.

**Tech Stack:** Rust 2024, standard library, `crc32fast` only. No new dependencies.

**Spec:** The user-supplied project README (core success criteria in section 12). Optional unsafe skiplist, Tokio, fuzzing, benchmarks, `mmap`, and `io_uring` are out of scope.

## Global Constraints

- Keep the existing Bitcask `mini_lsm::db::Db` public API and tests working.
- `LsmDb` remains the LSM engine type; re-export `Options`, `SyncMode`, `Snapshot`, and `WriteBatch` from `lib.rs`.
- Default write durability is `SyncMode::Always`.
- All filesystem writes that publish new state are synced before the manifest references them.
- No `unsafe`; no new crates.
- Every task ends with `cargo test`, `cargo clippy --all-targets -- -D warnings`, and `cargo fmt --all --check`.
- End-to-end scripts must pass on Linux/WSL.

## Review Focus

1. **Partial manifest records:** recovery must select a complete old or new version, never a half-written file set.
2. **Orphan and missing SSTables:** unreferenced tables are ignored and cleaned; a referenced missing table is an error, not silent data loss.
3. **Snapshots across compaction:** a held snapshot keeps reading its pinned in-memory tables and memtable copy after files are deleted.
4. **Batch atomicity:** a torn or corrupt batch record applies all operations or none.
5. **Concurrent maintenance:** background flush/compaction must not lose acknowledged writes, deadlock, or make snapshots unstable.

---

### Task 1: Manifest and Version Set

**Files:**
- Create: `src/version/mod.rs`
- Create: `src/version/manifest.rs`
- Create: `src/version/version.rs`
- Modify: `src/lib.rs`
- Test: `tests/version_test.rs`

**Interfaces:**
- `pub struct FileMeta { pub number: u64, pub level: u8 }`
- `Manifest::open(dir: &Path) -> Result<Manifest, WalError>`
- `Manifest::current(&self) -> &[FileMeta]`
- `Manifest::commit(&mut self, metas: &[FileMeta]) -> Result<(), WalError>`
- `Version::empty() -> Version`
- `Version::from_metas(dir: &Path, metas: &[FileMeta]) -> Result<Version, WalError>`
- `Version::with_file(&self, meta: FileMeta, reader: Arc<SSTableReader>) -> Version`
- `Version::from_files(files: Vec<(FileMeta, Arc<SSTableReader>)>) -> Version`
- `Version::get(&self, key: &[u8], snapshot: u64) -> Result<Option<Option<Vec<u8>>>, WalError>`
- `Version::entries(&self) -> Result<Vec<(InternalKey, Vec<u8>)>, WalError>`
- `Version::metas(&self) -> Vec<FileMeta>`
- `Version::file_count(&self) -> usize`, `l0_count()`, `level_count(level)`, `max_sequence()`

- [x] **Step 1: Write failing manifest round-trip and recovery tests**

```rust
#[test]
fn manifest_recovers_the_last_committed_version() {
    // create a temp dir, open Manifest, commit two file sets, reopen, assert current() == second
}

#[test]
fn manifest_truncates_a_torn_final_record() {
    // commit a version, append three garbage bytes to the manifest, reopen, assert current() survives
}

#[test]
fn manifest_bootstraps_from_existing_sstables_when_current_is_missing() {
    // write two valid SSTables, call Manifest::open, assert both appear as level-0 files
}
```

- [x] **Step 2: Run the tests and verify they fail because the modules do not exist**

Run: `cargo test --test version_test`
Expected: compile error for missing `mini_lsm::version`.

- [x] **Step 3: Implement FileMeta, VersionEdit, Manifest, and Version**

Manifest files: `CURRENT` contains `MANIFEST-000001\n`; the manifest is an append-only WAL log where each record key is `b"version"` and the value is:

```text
format_version u32 = 1
file_count u32
repeat: number u64, level u32
```

`Manifest::open` reads `CURRENT`, replays the last complete version record, truncates a torn tail, and opens a `WalWriter` for appends. With no `CURRENT`, it bootstraps from existing numeric `*.sst` files as level 0 and writes `CURRENT` atomically through `CURRENT.tmp` plus rename and directory sync. `commit` writes and syncs one full version snapshot.

`Version` groups `Arc<SSTableReader>` values by level. Level 0 is newest-first by file number; higher levels are ordered by file number. Reads try level 0 first, then higher levels.

- [x] **Step 4: Run the version tests and the existing suite**

Run: `cargo test`
Expected: all tests pass.

- [x] **Step 5: Commit**

```bash
git add src/version src/lib.rs tests/version_test.rs
git commit -m "Add manifest-backed version set"
```

---

### Task 2: Integrate Manifest and Versions into LsmDb

**Files:**
- Modify: `src/lsm.rs`
- Modify: `src/sstable/table.rs` (only if a file-number accessor is needed)
- Test: `tests/lsm_test.rs`, `tests/compaction_test.rs` (Bitcask unchanged), new `tests/manifest_recovery_test.rs`

**Interfaces:**
- `LsmDb` owns `version: Arc<Version>` and `manifest: Manifest`.
- `LsmDb::open` loads the manifest, replays the WAL, cleans orphan `.tmp` and `.sst` files, and computes `next_file_number` from the maximum on-disk number before cleanup.
- `flush`: write/sync/rename SSTable, commit manifest, install version, then reset the WAL.
- `compact`: merge all L0 and L1 files, keep the newest version per user key, drop tombstones, write one L1 SSTable, commit manifest, install version, delete unreferenced files.

- [x] **Step 1: Write failing recovery tests**

```rust
#[test]
fn orphan_sstable_is_removed_and_does_not_resurrect_data() {
    // write a valid orphan table with a high file number, reopen, assert the file is gone
}

#[test]
fn compaction_drops_tombstones_safely() {
    // put a, flush, delete a, flush, compact, reopen; get(a) is None
    // open the only remaining SSTable and assert it has no entry for user key a
}

#[test]
fn missing_manifest_referenced_table_fails_open() {
    // flush a table, remove its .sst file, assert LsmDb::open returns Err
}
```

- [x] **Step 2: Run the tests and verify they fail**

Run: `cargo test --test manifest_recovery_test`
Expected: orphan cleanup and tombstone-dropping assertions fail.

- [x] **Step 3: Replace the flat SSTable vector with a Version**

Keep `memtable_len`, `sstable_count`, `next_sequence`, and existing public behavior. `sstable_count` becomes `version.file_count()`. `get_at` checks the memtable and then `version.get`. Open removes `.sst.tmp`, `CURRENT.tmp`, and unreferenced `.sst` files after loading the manifest; a referenced missing file is an error.

`flush` ordering: write table, sync, rename, sync directory, manifest commit, install `Arc<Version>`, reset WAL. If the manifest commit fails, leave the new table on disk and restore the memtable so recovery can decide; never delete a potentially referenced table.

`compact` ordering: flush first; collect all entries; keep the newest entry per user key; skip tombstones; write/sync/rename a new level-1 table; manifest commit with only that table (or an empty set when no live keys remain); install the version; delete old files; sync directory.

- [x] **Step 4: Run all tests**

Run: `cargo test`
Expected: existing LSM tests and new recovery tests pass.

- [x] **Step 5: Commit**

```bash
git add src/lsm.rs tests/lsm_test.rs tests/manifest_recovery_test.rs
git commit -m "Use manifest versions for LSM file lifecycle"
```

---

### Task 3: Snapshots and Range Scans

**Files:**
- Modify: `src/lsm.rs`
- Modify: `src/memtable/table.rs` (derive `Clone`, add `entries()`)
- Create: `src/snapshot.rs` or define `Snapshot` in `src/lsm.rs`
- Modify: `src/lib.rs`
- Test: `tests/snapshot_test.rs`, `tests/scan_test.rs`

**Interfaces:**
- `LsmDb::snapshot(&self) -> Snapshot`
- `LsmDb::scan(&self, start: Option<&[u8]>, end: Option<&[u8]>) -> Result<Vec<(Vec<u8>, Vec<u8>)>, WalError>`
- `Snapshot::sequence(&self) -> u64`
- `Snapshot::get(&self, key: &[u8]) -> Result<Option<Vec<u8>>, WalError>`
- `Snapshot::scan(&self, start: Option<&[u8]>, end: Option<&[u8]>) -> Result<Vec<(Vec<u8>, Vec<u8>)>, WalError>`
- Scan is start-inclusive, end-exclusive; `None` means unbounded.

- [x] **Step 1: Write failing snapshot and scan tests**

```rust
#[test]
fn snapshot_is_stable_across_writes_and_compaction() {
    let mut db = LsmDb::open(&dir).unwrap();
    db.put(b"a", b"1").unwrap();
    let snapshot = db.snapshot();
    db.put(b"a", b"2").unwrap();
    db.flush().unwrap();
    db.compact().unwrap();
    assert_eq!(snapshot.get(b"a").unwrap(), Some(b"1".to_vec()));
    assert_eq!(db.get(b"a").unwrap(), Some(b"2".to_vec()));
}

#[test]
fn scan_merges_memtable_and_sstables_in_key_order() {
    // flush a/c, write b/d, assert scan(None, None) == [(a,..),(b,..),(c,..),(d,..)]
}

#[test]
fn scan_applies_tombstones_and_range_bounds() {
    // put a,b,c; delete b; assert scan(Some(b"a"), Some(b"c")) == [a]
}
```

- [x] **Step 2: Run the tests and verify they fail**

Run: `cargo test --test snapshot_test --test scan_test`
Expected: missing `snapshot`/`scan` methods.

- [x] **Step 3: Implement Snapshot and scan**

`Snapshot` owns a cloned `Memtable`, an `Arc<Version>` clone, and the sequence number. `get` checks the cloned memtable then the pinned version. `scan` collects memtable and version entries, sorts by `InternalKey`, applies the snapshot, keeps only the first visible version per user key, drops tombstones, filters the range, and returns `(user_key, value)` pairs.

- [x] **Step 4: Run all tests**

Run: `cargo test`
Expected: all tests pass.

- [x] **Step 5: Commit**

```bash
git add src/lsm.rs src/memtable/table.rs src/snapshot.rs src/lib.rs tests/snapshot_test.rs tests/scan_test.rs
git commit -m "Add snapshot reads and range scans"
```

---

### Task 4: WriteBatch, Options, and SyncMode

**Files:**
- Modify: `src/lsm.rs`
- Modify: `src/wal/writer.rs`
- Modify: `src/lib.rs`
- Test: `tests/batch_test.rs`, `tests/wal_test.rs`

**Interfaces:**
- `WriteBatch::new`, `put(&mut self, key, value)`, `delete(&mut self, key)`, `len`, `is_empty`
- `LsmDb::write(&mut self, batch: WriteBatch) -> Result<(), WalError>`
- `Options { pub sync: SyncMode, pub flush_threshold: usize, pub l0_compaction_trigger: usize }`
- `SyncMode::{Always, Never}`
- `LsmDb::open_with_options(path, options)`
- `WalWriter::append_with_sync(record, sync: bool)`

- [x] **Step 1: Write failing batch tests**

```rust
#[test]
fn batch_round_trips_as_one_atomic_unit() {
    let mut batch = WriteBatch::new();
    batch.put(b"a", b"1").put(b"b", b"2");
    db.write(batch).unwrap();
    drop(db);
    let db = LsmDb::open(&dir).unwrap();
    assert_eq!(db.get(b"a").unwrap(), Some(b"1".to_vec()));
    assert_eq!(db.get(b"b").unwrap(), Some(b"2".to_vec()));
}

#[test]
fn batch_sequences_are_contiguous() {
    // one batch of three operations advances next_sequence by three
}

#[test]
fn put_then_delete_in_one_batch_deletes_the_key() {
    // batch.put(a,1).delete(a); get(a) is None
}
```

- [x] **Step 2: Run the tests and verify they fail**

Run: `cargo test --test batch_test`
Expected: missing `WriteBatch`/`write`.

- [x] **Step 3: Implement batch WAL records**

All LSM writes become one WAL record with payload kind `2`:

```text
kind u8 = 2
first_sequence u64
operation_count u32
repeat: operation_kind u8 (0 = delete, 1 = put), key_len u32, key, value_len u32, value
```

`put` and `delete` build a one-operation batch. Recovery still accepts the older single-operation payload kinds `0`/`1` for compatibility. A batch record allocates `count` contiguous sequences only after the WAL append succeeds. Torn records are truncated; complete corrupt records fail open.

`Options` defaults to `SyncMode::Always`, `flush_threshold = 1024`, `l0_compaction_trigger = 4`. `SyncMode::Never` skips per-write `sync_data` but still flushes to the OS; flushing an SSTable and committing the manifest remains durable.

- [x] **Step 4: Run all tests**

Run: `cargo test`
Expected: all tests pass, including the existing WAL reset test.

- [x] **Step 5: Commit**

```bash
git add src/lsm.rs src/wal/writer.rs src/lib.rs tests/batch_test.rs tests/wal_test.rs
git commit -m "Add atomic write batches and sync options"
```

---

### Task 5: Deterministic Crash-Point Recovery

**Files:**
- Modify: `src/lsm.rs`
- Test: `tests/crash_recovery_test.rs`

**Interfaces:**
- `pub enum CrashPoint { FlushAfterTableSync, FlushAfterManifestCommit, CompactAfterTableSync, CompactAfterManifestCommit }`
- `Options { pub crash_after: Option<CrashPoint>, .. }`
- `LsmDb::open_with_options` honors the crash point on the next flush/compaction.

- [x] **Step 1: Write failing crash tests**

```rust
#[test]
fn flush_crash_after_table_sync_keeps_data_in_the_wal() {
    let options = Options { crash_after: Some(CrashPoint::FlushAfterTableSync), ..Options::default() };
    let mut db = LsmDb::open_with_options(&dir, options).unwrap();
    db.put(b"a", b"1").unwrap();
    assert!(db.flush().is_err());
    drop(db);
    let db = LsmDb::open(&dir).unwrap();
    assert_eq!(db.get(b"a").unwrap(), Some(b"1".to_vec()));
}

#[test]
fn compaction_crash_after_manifest_commit_cleans_old_files_on_reopen() {
    // create two tables, compact with the crash point, reopen, assert one live table remains
}
```

- [x] **Step 2: Run the tests and verify they fail**

Run: `cargo test --test crash_recovery_test`
Expected: missing `CrashPoint`/`open_with_options`.

- [x] **Step 3: Add crash hooks at the publish boundaries**

Place hooks after table sync/rename, after manifest commit, and after the new version is installed. A matched hook returns `WalError::Io(io::Error::other("injected crash ..."))`. Tests drop the handle and reopen with default options, then assert data and file cleanup. Recovery must remove orphan tables and `.tmp` files, and must never delete a table referenced by the manifest.

- [x] **Step 4: Run all tests**

Run: `cargo test`
Expected: all crash tests pass and existing suite remains green.

- [x] **Step 5: Commit**

```bash
git add src/lsm.rs tests/crash_recovery_test.rs
git commit -m "Add deterministic crash-point recovery tests"
```

---

### Task 6: SharedDb, Concurrency, and Background Maintenance

**Files:**
- Create: `src/shared.rs`
- Modify: `src/lsm.rs` (add `maybe_flush`/`maybe_compact` helpers if needed)
- Modify: `src/lib.rs`
- Test: `tests/concurrency_test.rs`

**Interfaces:**
- `SharedDb::open(path)`, `open_with_options(path, options)`
- `SharedDb::put/get/delete/write/snapshot/scan/flush/compact/stats`
- `MaintenanceConfig { pub interval: Duration, pub flush_threshold: usize, pub l0_trigger: usize }`
- `SharedDb::start_maintenance(&self, config) -> MaintenanceHandle`
- `MaintenanceHandle::stop(self)`

- [x] **Step 1: Write failing concurrency tests**

```rust
#[test]
fn concurrent_writers_do_not_lose_acknowledged_puts() {
    // 4 threads x 25 unique keys through Arc<SharedDb>; join; verify every key
}

#[test]
fn background_maintenance_flushes_and_compacts() {
    // interval 5ms, flush_threshold 5, l0_trigger 2; write 30 keys; wait for sstable_count == 1
}
```

- [x] **Step 2: Run the tests and verify they fail**

Run: `cargo test --test concurrency_test`
Expected: missing `SharedDb`.

- [x] **Step 3: Implement SharedDb**

`SharedDb` wraps `Arc<RwLock<LsmDb>>`. Reads and writes lock appropriately; `snapshot` returns an owned `Snapshot`. `start_maintenance` spawns a thread that periodically takes the write lock, flushes when `memtable_len >= flush_threshold`, and compacts when `l0_count >= l0_trigger`. `MaintenanceHandle::stop` sets an `AtomicBool`, joins the worker, and is also called from `Drop`. Errors are reported to stderr and do not panic.

- [x] **Step 4: Run all tests**

Run: `cargo test`
Expected: concurrency and background tests pass; no deadlocks in repeated runs.

- [x] **Step 5: Commit**

```bash
git add src/shared.rs src/lsm.rs src/lib.rs tests/concurrency_test.rs
git commit -m "Add thread-safe handle and background maintenance"
```

---

### Task 7: Dedicated LSM TCP Server

**Files:**
- Create: `src/lsm_server.rs`
- Create: `src/bin/lsm_server.rs`
- Modify: `src/lib.rs`
- Test: `tests/lsm_server_test.rs`
- Create: `scripts/lsm_server_e2e.sh`

**Interfaces:**
- `LsmServer::bind(addr, dir)`, `local_addr`, `shutdown_handle`, `run`
- Protocol: `PING`, `SET key value`, `GET key`, `DEL key`, `FLUSH`, `COMPACT`, `STATS`, `QUIT`
- `STATS` response: `STATS memtable=<n> sstables=<n> l0=<n>`

- [x] **Step 1: Write failing server tests**

```rust
#[test]
fn lsm_server_reads_writes_deletes_and_compacts() {
    // start server on port 0, SET/GET/DEL/FLUSH/COMPACT/STATS, assert responses
}

#[test]
fn lsm_server_data_survives_restart() {
    // stop server, reopen the same directory, GET the value
}
```

- [x] **Step 2: Run the tests and verify they fail**

Run: `cargo test --test lsm_server_test`
Expected: missing `LsmServer`.

- [x] **Step 3: Implement LsmServer and the REPL scan command**

Keep the existing Bitcask `Server` unchanged so existing data and tests remain valid. The new server owns `LsmDb`, serves connections one at a time, and uses the same shutdown pattern as the Bitcask server. Add `SCAN [start] [end]` to `src/bin/lsm.rs`, printing `ENTRY <key> <value>` lines followed by `END`.

- [x] **Step 4: Write and run the LSM server end-to-end script**

The script starts `target/debug/lsm_server` on a candidate port, exercises SET/GET/DEL/FLUSH/COMPACT/STATS, checks `.sst` count, absence of `.tmp`, WAL truncation, restarts the server, and verifies persistence. It exits non-zero with a clear message on failure.

Run: `bash scripts/lsm_server_e2e.sh`
Expected: PASS with all checks.

- [x] **Step 5: Commit**

```bash
git add src/lsm_server.rs src/bin/lsm_server.rs src/lib.rs tests/lsm_server_test.rs scripts/lsm_server_e2e.sh src/bin/lsm.rs
git commit -m "Add dedicated LSM TCP server and scan command"
```

---

### Task 8: Documentation and Final Verification

**Files:**
- Modify: `README.md`
- Create: `docs/design/lsm-architecture.md`
- Create: `docs/design/crash-consistency.md`
- Create: `docs/journal/2026-12-09.md`
- Modify: `scripts/lsm_e2e.sh` (add SCAN/STATS checks)

- [x] **Step 1: Update the README**

Describe the completed LSM path: WAL, manifest/version set, snapshots/scans, two-level compaction with tombstone removal, batch writes, sync modes, shared handle/background maintenance, and both servers. Document the crash-point test harness and explicitly list the deferred optional work (`Fs`/`SimFs`, unsafe skiplist, Tokio, fuzzing, benchmarks).

- [x] **Step 2: Add design and journal notes**

Write the manifest publish ordering, recovery rules, snapshot pinning, compaction/tombstone safety, and crash-point expectations. Add one journal entry using the README template.

- [x] **Step 3: Extend the LSM REPL end-to-end script**

Add `SCAN` checks across memtable and SSTables, `STATS` level counts, snapshot-stability coverage through `COMPACT`, and batch recovery if the REPL exposes it.

- [x] **Step 4: Run every gate**

```bash
cargo test
cargo clippy --all-targets -- -D warnings
cargo fmt --all --check
bash scripts/e2e.sh
bash scripts/lsm_e2e.sh
bash scripts/lsm_server_e2e.sh
```

Expected: all tests and scripts pass.

- [x] **Step 5: Commit and push**

```bash
git add README.md docs scripts/lsm_e2e.sh
git commit -m "Document completed core LSM engine"
git push origin Traits
```

Use the Windows Git fallback for push if WSL credential prompting hangs:

```powershell
git -c safe.directory='*' -c core.fileMode=false push origin Traits
```
