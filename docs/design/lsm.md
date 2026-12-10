# LSM engine design

This note records the core durability and concurrency decisions in the
implemented LSM engine. It describes the current code, not the optional
extensions listed as out of scope in the README.

## Scope

The engine is a single-process embedded store with:

- a `BTreeMap` memtable holding versioned internal keys;
- an atomic batch WAL in `000001.wal`;
- immutable SSTables with prefix-compressed data blocks, restart points,
  an index block, and a footer;
- an append-only manifest containing complete version snapshots;
- stable snapshots and range scans;
- full compaction of all SSTables into one level-1 table;
- a thread-safe `SharedDb` wrapper with optional background maintenance;
- deterministic crash points for flush and compaction recovery tests.

Compaction is deliberately full rather than leveled. The optional unsafe
skiplist/arena, Tokio, fuzz, benchmark, `mmap`, and `io_uring` work is out
of scope.

## On-disk layout

``` text
<db>/
├── 000001.wal          unflushed LSM writes
├── 000123.sst          immutable table (six-digit file number)
├── 000123.sst.tmp      temporary table before rename
├── MANIFEST-000001     append-only complete-version records
├── CURRENT             name of the active manifest
└── CURRENT.tmp         temporary file used to replace CURRENT
```

- The WAL and manifest reuse the generic checksummed record format.
- A manifest record key is `version`; its value is a complete encoded
  `FileMeta` set. Recovery uses the last complete record.
- `CURRENT` is replaced by writing and syncing `CURRENT.tmp`, renaming it
  over `CURRENT`, then syncing the directory.
- On first open without `CURRENT`, existing `.sst` files are adopted into
  a bootstrap version and a manifest is written. This preserves data from
  the earlier table-only layout.

## Internal keys and readers

An internal key is `(user_key, sequence, kind)`. Keys sort by user key
ascending and sequence descending, so the newest visible version comes
first. A reader at sequence `S` ignores versions with a larger sequence and
treats a visible tombstone as absent.

`Version` groups file metadata by level. Level 0 is searched newest file
first; point lookups and scans merge results by internal-key order. A
`Snapshot` owns a cloned memtable and an `Arc<Version>`. Flushes and
compactions replace the live `Arc<Version>`, while existing snapshots keep
their old readers alive. This is why old SSTables can be deleted after a
manifest commit without invalidating a snapshot.

## Write path

`put` and `delete` are one-operation `WriteBatch` values. `LsmDb::write`
performs the following:

1. Reject an empty batch as a no-op.
2. Assign contiguous sequence numbers starting at `next_sequence`.
3. Encode one WAL record containing the first sequence, operation count,
   and every `(kind, key, value)` tuple.
4. Append the record with `SyncMode::Always` (default) or `Never`.
5. Apply every operation to the memtable with its assigned sequence.
6. Advance `next_sequence` only after the append succeeds.

A failed append therefore changes neither the memtable nor the sequence
counter. A malformed complete batch record fails open instead of applying
a prefix. `SyncMode::Never` skips the per-write `sync_data`, so it does not
provide the same crash-durability guarantee as `SyncMode::Always`.

## Flush protocol

1. Take the memtable entries and choose the next file number.
2. Write `NNNNNN.sst.tmp`, sync it, rename it to `NNNNNN.sst`, and sync
   the directory.
3. Open the table reader.
4. Append a complete version snapshot that includes the new level-0 table
   to the manifest.
5. Install the new `Arc<Version>` in memory.
6. Truncate the WAL and clear the dirty flag.

If the flush fails before the manifest commit, the memtable is restored
where possible and the unreferenced table is removed on the next open. If
it fails after the manifest commit but before WAL truncation, recovery
uses the installed table and skips WAL operations whose sequences are
already covered by the version. Replaying recovery is therefore
idempotent.

## Full compaction protocol

Compaction first flushes any pending memtable, then merges every SSTable:

1. Iterate all entries in internal-key order.
2. Keep the newest visible version per user key.
3. Drop tombstones and older versions.
4. If live entries remain, write and install one level-1 table; otherwise
   commit an empty version.
5. Commit the manifest and install the new version.
6. Delete the old files and sync the directory.

Because all old files are replaced by one complete version record,
tombstones are safe to drop. A crash before the manifest commit leaves the
old version readable and the new table unreferenced. A crash after the
commit leaves stale old files that are removed on the next open.

## Recovery

`LsmDb::open_with_options` performs:

1. Open or bootstrap the manifest and build the referenced `Version`.
2. Fail if a referenced SSTable is missing.
3. Record the version's maximum sequence.
4. Scan and replay the WAL into a fresh memtable, skipping operations
   already covered by that sequence.
5. Truncate a torn WAL tail; reject a complete corrupt record.
6. Compute the next file number from the maximum on-disk `.sst` number
   before cleanup, preventing number reuse.
7. Remove `CURRENT.tmp`, `.tmp` files, and unreferenced `.sst` files.
8. Set `next_sequence` above both the version and WAL maxima.

This yields a valid version and a memtable containing only operations not
already represented by SSTables.

## Concurrency and maintenance

`SharedDb` wraps `LsmDb` in `Arc<RwLock<LsmDb>>`:

- reads and snapshots take a read lock;
- writes, flushes, and compactions take a write lock;
- `start_maintenance` runs a worker that periodically flushes when the
  memtable reaches `flush_threshold` and compacts when level 0 reaches
  `l0_trigger`;
- `MaintenanceHandle` stops and joins the worker on drop.

The worker holds the write lock while flushing or compacting. There is no
group commit, write stall, immutable-memtable pipeline, or leveled
compaction yet.

## Crash matrix

| Failure point | Durable state | Recovery result |
| --- | --- | --- |
| During WAL append | Incomplete final record | Torn tail truncated |
| After WAL sync | Complete record | Acknowledged batch replayed |
| Complete corrupt WAL record | Invalid payload/checksum | Open fails |
| After flush table sync, before manifest commit | Orphan table; old version | WAL replays; orphan removed |
| After flush manifest commit, before WAL reset | Table installed; WAL still present | Installed version wins; covered WAL entries skipped |
| After compact table sync, before manifest commit | Orphan merged table; old files | Old version readable; orphan removed |
| After compact manifest commit, before old-file cleanup | New version; stale old files | New version readable; stale files removed |
| Recovery interrupted and repeated | Same manifest/WAL prefix | Same logical state |

The crash points are injected with `Options::crash_after` and are one-shot.
They test the publish ordering directly; they are not a general filesystem
simulator.

## Test coverage

- `tests/version_test.rs`: manifest formatting, recovery, `CURRENT`, and
  bootstrap behavior.
- `tests/manifest_recovery_test.rs`: orphan cleanup, tombstone removal,
  and missing referenced tables.
- `tests/lsm_test.rs`: point operations, WAL replay, sequence recovery,
  torn tails, and corrupt records.
- `tests/batch_test.rs`: atomic batches, legacy WAL records, empty
  batches, and `SyncMode::Never`.
- `tests/snapshot_test.rs` and `tests/scan_test.rs`: stable snapshots,
  file pinning during compaction, ordering, tombstones, and range bounds.
- `tests/crash_recovery_test.rs`: every crash point in the table above.
- `tests/concurrency_test.rs`: concurrent writers and background
  maintenance.
- `tests/lsm_server_test.rs`: LSM TCP protocol, restart, and error
  handling.
- `scripts/lsm_e2e.sh` and `scripts/lsm_server_e2e.sh`: real-process
  end-to-end checks, including WAL truncation, `.tmp` cleanup, and restart.
