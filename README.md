# mini-lsm

[![CI](https://github.com/Ahmad87Homs/Rust_App/actions/workflows/ci.yml/badge.svg?branch=main)](https://github.com/Ahmad87Homs/Rust_App/actions/workflows/ci.yml)

`mini-lsm` is a crash-safe, embedded LSM-tree key-value storage engine written
in Rust. It is a single-process, Linux-first project that favors clear, safe
Rust over production-grade tuning. The repository also preserves an earlier
Bitcask-style append-only engine and exposes both engines through line-oriented
TCP servers.

> **Project status:** the core LSM engine, thread-safe handle, Bitcask engine,
> REPL, and both TCP servers are implemented and covered by automated tests.
>
> **Not production software:** the project prioritizes understandability and
> correctness over throughput, operational tooling, and compatibility with
> production databases such as RocksDB.

## At a glance

| Property | Value |
| --- | --- |
| Language | Rust 2024 edition |
| Storage models | LSM tree (`LsmDb`) and Bitcask-style log (`Db`) |
| Durability | CRC32-checked WAL, `fsync` by default, manifest-backed file lifecycle |
| Concurrency | `SharedDb` wraps `Arc<RwLock<LsmDb>>` with optional background maintenance |
| Interfaces | Rust library, LSM REPL, LSM TCP server, Bitcask TCP server |
| Verification | unit/integration tests, crash-point tests, three end-to-end scripts, GitHub Actions |
| External dependency | `crc32fast` |

## Features

- Point reads, writes, deletes, and ordered range scans.
- Atomic multi-key writes through `WriteBatch`.
- Sequence-numbered snapshots with stable historical reads.
- A `BTreeMap` memtable holding versioned internal keys.
- A batch-aware write-ahead log with CRC32 checksums, torn-tail recovery, and
  configurable synchronization.
- Prefix-compressed SSTables with restart points, an index block, and a footer.
- An append-only manifest containing complete version snapshots, with `CURRENT`
  replacement and orphan-file cleanup.
- Memtable flush and full compaction of all SSTables into one level-1 table.
- Deterministic crash points for flush and compaction before and after the
  manifest commit.
- A thread-safe `SharedDb` handle with optional background flush/compaction.
- A dedicated LSM TCP server and the original Bitcask TCP server.
- A scripted end-to-end test suite for both engines and both servers.

## Quick start

### Requirements

- Rust 1.85 or newer with a current stable toolchain. The project uses edition
  2024.
- Linux or WSL is recommended. Directory `fsync` is implemented on Unix; on
  other platforms the directory-sync helper is a no-op.
- `bash` for the end-to-end scripts.

```bash
rustup update stable
rustup component add rustfmt clippy
rustc --version
cargo --version
```

### Build, format, lint, and test

```bash
cargo build
cargo fmt --all --check
cargo clippy --all-targets -- -D warnings
cargo test
```

Run the real-process end-to-end scripts:

```bash
bash scripts/e2e.sh            # Bitcask engine, TCP server, log compaction
bash scripts/lsm_e2e.sh        # LSM WAL replay, snapshots, scans, flush, compaction
bash scripts/lsm_server_e2e.sh # LSM TCP server, restart, WAL and manifest recovery
```

## Running the programs

### Bitcask demo

```bash
cargo run
```

The default binary writes a few records to a temporary database, reopens it to
rebuild the index, demonstrates overwrite behavior, injects a torn tail into the
log, reopens again, and removes the temporary directory.

### LSM REPL

```bash
cargo run --bin lsm -- /tmp/lsm-demo
```

The argument is the database directory. Commands are line-oriented:

| Command | Response |
| --- | --- |
| `PING` | `PONG` |
| `PUT key value` | `OK` |
| `GET key` | `VALUE <value>` or `NOT_FOUND` |
| `DEL key` | `OK` |
| `SCAN [start] [end]` | `ENTRY key value` lines followed by `END` |
| `FLUSH` | `OK` |
| `COMPACT` | `OK` |
| `STATS` | `STATS memtable=<n> sstables=<n> l0=<n>` |
| `QUIT` | `BYE` |

`SCAN` ranges are start-inclusive and end-exclusive. Either bound may be
omitted.

### LSM TCP server

```bash
cargo run --bin lsm_server -- 127.0.0.1:7879 /tmp/lsm-server-data
```

The server handles one connection at a time. Protocol:

| Command | Response |
| --- | --- |
| `PING` | `PONG` |
| `SET key value` | `OK` |
| `GET key` | `VALUE <value>` or `NOT_FOUND` |
| `DEL key` | `OK` |
| `FLUSH` | `OK` |
| `COMPACT` | `OK` |
| `STATS` | `STATS memtable=<n> sstables=<n> l0=<n>` |
| `QUIT` | `BYE` |

### Bitcask TCP server

```bash
cargo run --bin server -- 127.0.0.1:7878 ./data
```

Protocol:

| Command | Response |
| --- | --- |
| `PING` | `PONG` |
| `SET key value` | `OK` |
| `GET key` | `VALUE <value>` or `NOT_FOUND` |
| `COMPACT` | `OK` |
| `QUIT` | `BYE` |

Both servers are text-oriented. Commands are space-delimited, keys must not
contain spaces, and values are the remainder of the command line. Responses use
UTF-8 lossy conversion, so the protocol is not a binary-safe transport.

## Library API

### LSM engine through `SharedDb`

`SharedDb` is the thread-safe handle. It is cloneable and can be shared between
threads.

```rust
use mini_lsm::{Options, SharedDb, SyncMode, WriteBatch};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let db = SharedDb::open_with_options(
        "/tmp/mydb",
        Options {
            sync: SyncMode::Always,
            ..Options::default()
        },
    )?;

    db.put(b"k1", b"v1")?;
    assert_eq!(db.get(b"k1")?.as_deref(), Some(&b"v1"[..]));
    db.delete(b"k1")?;

    let mut batch = WriteBatch::new();
    batch.put(b"a", b"1").put(b"b", b"2");
    db.write(batch)?;

    let snapshot = db.snapshot();
    for (key, value) in snapshot.scan(Some(b"a"), Some(b"z"))? {
        println!("{key:?}: {value:?}");
    }

    db.flush()?;
    db.compact()?;

    Ok(())
}
```

Important methods:

| Method | Purpose |
| --- | --- |
| `SharedDb::open` | Open with default options |
| `SharedDb::open_with_options` | Open with explicit durability and crash-injection options |
| `put`, `delete`, `write` | Write one value, one tombstone, or an atomic batch |
| `get`, `scan` | Read the latest visible state |
| `snapshot` | Capture a stable point-in-time view |
| `flush` | Write the active memtable to a level-0 SSTable |
| `compact` | Flush, merge all SSTables, and install one level-1 table |
| `stats`, `level_count` | Inspect memtable and table counts |
| `start_maintenance` | Start optional background flush/compaction |

`SharedDb::stats()` returns `DbStats` with `memtable_len`, `sstable_count`, and
`l0_count`. `SharedDb::start_maintenance()` returns a `MaintenanceHandle` that
stops and joins the worker when dropped.

### Direct `LsmDb` use

`LsmDb` exposes the same storage operations for single-threaded use through
`&mut self` for writes and `&self` for reads.

```rust
use mini_lsm::lsm::LsmDb;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut db = LsmDb::open("/tmp/lsm-direct")?;

    db.put(b"key", b"value")?;
    assert_eq!(db.get(b"key")?.as_deref(), Some(&b"value"[..]));
    db.delete(b"key")?;

    let snapshot = db.snapshot();
    let entries = snapshot.scan(Some(b"a"), Some(b"z"))?;
    println!("{} entries", entries.len());

    Ok(())
}
```

`LsmDb` also exposes `get_at(key, sequence)`, `next_sequence()`,
`memtable_len()`, `sstable_count()`, `l0_count()`, and `level_count(level)`.

### Snapshots and scans

A snapshot owns a cloned memtable and an `Arc<Version>`. It records the highest
visible sequence number, so later writes, flushes, and compactions do not change
its results. Old SSTables remain readable while a snapshot still holds the
version that references them.

`scan(start, end)` returns a materialized vector of live key/value pairs in
ascending key order. `start` is inclusive and `end` is exclusive. Deleted keys
and older versions are omitted.

### Bitcask engine

```rust
use mini_lsm::db::Db;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut db = Db::open("/tmp/bitcask")?;

    db.insert(b"key", b"value")?;
    assert_eq!(db.read(b"key")?.as_deref(), Some(&b"value"[..]));

    let mut db = db.compact()?;
    assert_eq!(db.read(b"key")?.as_deref(), Some(&b"value"[..]));

    Ok(())
}
```

`Db::compact` consumes the database because all file handles must be closed
before the compacted log replaces the old one. It returns a reopened `Db`.

## Architecture

### Write path

```text
put / delete / WriteBatch
        |
        v
assign contiguous sequence numbers
        |
        v
append one atomic WAL record
        |
        v
apply operations to the active BTreeMap memtable
        |
        v
return after WAL data is synchronized (SyncMode::Always)
        |
        +-- explicit FLUSH or background maintenance
                |
                v
        write NNNNNN.sst.tmp
                |
                v
        sync file, rename to NNNNNN.sst, sync directory
                |
                v
        append complete version to MANIFEST
                |
                v
        install Arc<Version> in memory
                |
                v
        truncate the WAL
```

There is one active memtable. The engine does not maintain an immutable
memtable pipeline; a flush takes the current memtable entries, writes them to a
new table, and restores the entries if the pre-commit steps fail.

### Read path

```text
get / scan / snapshot
        |
        v
active memtable: newest version visible at the requested sequence
        |
        v
Version levels: level 0 newest file first, then higher levels
        |
        v
newest visible version wins
        |
        v
visible tombstone means the key is absent
```

### Compaction

```text
compact()
        |
        v
flush the active memtable first
        |
        v
merge every SSTable in internal-key order
        |
        v
keep the newest version of each user key
        |
        v
drop tombstones and older versions
        |
        v
write one level-1 table, or commit an empty version
        |
        v
commit the manifest and install the new version
        |
        v
delete old files and sync the directory
```

Compaction is deliberately full rather than leveled. The `Version` type supports
multiple levels, and level-0 files may overlap, but the current compaction
policy always replaces all files with one level-1 table.

### Concurrency model

- `LsmDb` uses Rust's normal aliasing rules: writers need `&mut self`; readers
  need `&self`.
- `SharedDb` wraps `LsmDb` in `Arc<RwLock<LsmDb>>`. Reads and snapshots take a
  read lock; writes, flushes, and compactions take a write lock.
- `SharedDb::start_maintenance` starts a worker that wakes on an interval,
  flushes when the memtable reaches `MaintenanceConfig::flush_threshold`, and
  compacts when level 0 reaches `MaintenanceConfig::l0_trigger`.
- The maintenance worker holds the write lock while flushing or compacting.
- `MaintenanceHandle` stops and joins the worker when dropped.

## Data model

Internal keys combine a user key with a sequence number and a value kind:

```text
internal_key = user_key || trailer
trailer      = (sequence_number << 8 | kind) as u64

kind:
    0 = Delete
    1 = Put
```

Ordering is:

1. User key ascending.
2. Sequence number descending for the same user key.
3. Value kind descending as a final tie-breaker.

A reader at sequence `S` ignores versions with a larger sequence and uses the
newest remaining version. A visible delete tombstone means the key is absent.

## On-disk format

### LSM database directory

```text
<db>/
├── 000001.wal          unflushed LSM writes
├── 000123.sst          immutable SSTable, six-digit file number
├── 000123.sst.tmp      temporary table before the atomic rename
├── MANIFEST-000001     append-only complete-version records
├── CURRENT             name of the active manifest
└── CURRENT.tmp         temporary file used to replace CURRENT
```

### LSM WAL record

The WAL and manifest share the generic checksummed record format:

```text
CRC32 (4) | record_size (4) | timestamp (8) | key_len (4) | key | value_len (4) | value
```

The CRC covers every byte after the checksum field. An LSM WAL record payload
contains either:

- a batch header: `kind = 2 || first_sequence || operation_count`, followed by
  `(kind, key, value)` tuples; or
- a legacy single-operation form: `kind || sequence || value`.

The batch form is atomic: all operations receive contiguous sequence numbers and
are recovered together. A malformed complete batch fails open rather than
applying a prefix.

### SSTable

```text
data block 0
data block 1
...
index block
footer (32 bytes)
```

- Data blocks target approximately 4 KiB.
- Keys are prefix-compressed and restart points are recorded every 16 entries.
- The index block maps the last internal key of each data block to its block
  handle.
- The footer stores the index offset, index size, maximum sequence number, and
  magic value.
- SSTable data blocks currently have no per-block checksums. The reader performs
  structural validation and footer-magic validation.

### Manifest

Each manifest record has key `version` and a value containing a format version,
a file count, and `(file_number, level)` pairs for a complete version. Recovery
uses the last complete record.

`CURRENT` is replaced by writing and syncing `CURRENT.tmp`, renaming it over
`CURRENT`, and syncing the directory. If no `CURRENT` exists, opening the
database adopts existing `.sst` files into a bootstrap version and writes a new
manifest.

### Bitcask database directory

```text
<db>/
├── 000001.log          append-only data and recovery log
├── 000001.log.compact  temporary compacted log
└── 000001.log.old      previous log during the compacted-log swap
```

The Bitcask index maps each key to the location of its latest record in the log.
Values are always read back from disk. Opening scans the log, rebuilds the
index, truncates an incomplete final record, and rolls back an interrupted
compaction.

## Durability and recovery

### WAL and write acknowledgement

With the default `SyncMode::Always`, `LsmDb::write` appends and synchronizes the
WAL record before applying it to the memtable and returning `Ok`. An
acknowledged write therefore survives a process exit even without `FLUSH`.

`SyncMode::Never` still writes the record to the operating system but skips the
per-write `sync_data` call. It does not provide the same crash-durability
guarantee.

A failed append changes neither the memtable nor the sequence counter. A writer
that fails partway through an append is poisoned because its position may no
longer be a record boundary.

### Flush protocol

1. Take the active memtable entries and choose the next file number.
2. Write `NNNNNN.sst.tmp`, sync it, rename it to `NNNNNN.sst`, and sync the
   directory.
3. Open the table reader.
4. Append a complete version snapshot including the new level-0 table to the
   manifest.
5. Install the new `Arc<Version>` in memory.
6. Truncate the WAL and clear the dirty flag.

If the flush fails before the manifest commit, the memtable is restored where
possible and the unreferenced table is removed on the next open. If it fails
after the manifest commit but before WAL truncation, recovery uses the installed
table and skips WAL operations whose sequences are already covered.

### Compaction protocol

1. Flush the active memtable.
2. Merge all SSTables in internal-key order.
3. Keep the newest visible version per user key and drop tombstones.
4. Write and install one level-1 table, or commit an empty version if nothing is
   live.
5. Commit the manifest and install the new version.
6. Delete old files and sync the directory.

Because the new version replaces the complete old file set, tombstones can be
dropped safely. A held snapshot keeps its old `Arc<Version>` readers alive, so
deleting old files does not invalidate it.

### Recovery

`LsmDb::open_with_options` performs:

1. Open or bootstrap the manifest and build the referenced `Version`.
2. Fail if a referenced SSTable is missing.
3. Record the version's maximum sequence.
4. Scan and replay the WAL into a fresh memtable, skipping operations already
   covered by that sequence.
5. Truncate a torn WAL tail; reject a complete corrupt record.
6. Compute the next file number from the maximum on-disk `.sst` number before
   cleanup, preventing number reuse.
7. Remove `CURRENT.tmp`, `.tmp` files, and unreferenced `.sst` files.
8. Set `next_sequence` above both the version and WAL maxima.

### Crash matrix

| Failure point | Durable state | Recovery result |
| --- | --- | --- |
| During WAL append | Incomplete final record | Torn tail is truncated |
| After WAL sync | Complete record | Acknowledged batch is replayed |
| Complete corrupt WAL record | Invalid payload or checksum | Open fails |
| After flush table sync, before manifest commit | Orphan table; old version | WAL replays; orphan is removed |
| After flush manifest commit, before WAL reset | Table installed; WAL still present | Installed version wins; covered WAL entries are skipped |
| After compaction table sync, before manifest commit | Orphan merged table; old files | Old version remains readable; orphan is removed |
| After compaction manifest commit, before old-file cleanup | New version; stale old files | New version is readable; stale files are removed |
| Recovery interrupted and repeated | Same manifest/WAL prefix | Same logical state |

The crash points are injected with `Options::crash_after` and are one-shot. They
test publish ordering directly; they are not a general filesystem simulator.

## Configuration

`Options` controls opening and writing an LSM database:

| Field | Purpose |
| --- | --- |
| `sync` | `SyncMode::Always` (default) or `SyncMode::Never` |
| `flush_threshold` | Threshold field carried in `Options` |
| `l0_compaction_trigger` | Level-0 trigger field carried in `Options` |
| `crash_after` | One-shot `CrashPoint` injection for recovery tests |

`MaintenanceConfig` configures the background worker started by
`SharedDb::start_maintenance`:

| Field | Default | Purpose |
| --- | --- | --- |
| `interval` | 100 ms | Worker wake-up interval |
| `flush_threshold` | 1024 | Flush when the memtable reaches this many entries |
| `l0_trigger` | 4 | Compact when level 0 reaches this many tables |

Available crash points:

- `FlushAfterTableSync`
- `FlushAfterManifestCommit`
- `CompactAfterTableSync`
- `CompactAfterManifestCommit`

## Testing

The test suite is split by subsystem:

| Area | Tests |
| --- | --- |
| WAL records and recovery | `tests/wal_record_test.rs`, `tests/wal_test.rs` |
| Internal keys and memtable | `tests/internal_key_test.rs`, `tests/memtable_test.rs` |
| Blocks and SSTables | `tests/block_test.rs`, `tests/sstable_test.rs` |
| Versions and manifest | `tests/version_test.rs`, `tests/manifest_recovery_test.rs` |
| LSM operations | `tests/lsm_test.rs`, `tests/compaction_test.rs` |
| Batches | `tests/batch_test.rs` |
| Snapshots and scans | `tests/snapshot_test.rs`, `tests/scan_test.rs` |
| Crash recovery | `tests/crash_recovery_test.rs` |
| Concurrency and maintenance | `tests/concurrency_test.rs` |
| TCP servers | `tests/server_test.rs`, `tests/lsm_server_test.rs` |
| Bitcask engine | `tests/db_test.rs` |

The end-to-end scripts add real-process coverage:

- `scripts/e2e.sh`: Bitcask writes, recovery, compaction, and TCP protocol.
- `scripts/lsm_e2e.sh`: REPL writes, WAL replay, snapshots, scans, flush,
  compaction, restart, and recovery.
- `scripts/lsm_server_e2e.sh`: LSM server protocol, restart, WAL replay, manifest
  recovery, and statistics.

### Continuous integration

`.github/workflows/ci.yml` runs on:

- pushes to `main` and `Traits`;
- pull requests targeting `main`;
- manual dispatch.

The workflow installs stable Rust with `rustfmt` and `clippy`, caches Cargo
artifacts, then runs:

```bash
cargo fmt --all --check
cargo clippy --all-targets --locked -- -D warnings
cargo build --locked
cargo test --locked
bash scripts/e2e.sh
bash scripts/lsm_e2e.sh
bash scripts/lsm_server_e2e.sh
```

## Main repository layout

```text
.
├── .github/workflows/ci.yml
├── Cargo.toml
├── Cargo.lock
├── README.md
├── docs/
│   └── design/lsm.md
├── scripts/
│   ├── e2e.sh
│   ├── lsm_e2e.sh
│   └── lsm_server_e2e.sh
├── src/
│   ├── bin/
│   │   ├── lsm.rs
│   │   ├── lsm_server.rs
│   │   └── server.rs
│   ├── db.rs
│   ├── error.rs
│   ├── fs_util.rs
│   ├── index.rs
│   ├── lib.rs
│   ├── lsm.rs
│   ├── lsm_server.rs
│   ├── main.rs
│   ├── memtable/
│   ├── options.rs
│   ├── server.rs
│   ├── shared.rs
│   ├── snapshot.rs
│   ├── sstable/
│   ├── version/
│   ├── wal/
│   └── write_batch.rs
└── tests/
    ├── batch_test.rs
    ├── block_test.rs
    ├── compaction_test.rs
    ├── concurrency_test.rs
    ├── crash_recovery_test.rs
    ├── db_test.rs
    ├── internal_key_test.rs
    ├── lsm_server_test.rs
    ├── lsm_test.rs
    ├── manifest_recovery_test.rs
    ├── memtable_test.rs
    ├── scan_test.rs
    ├── server_test.rs
    ├── snapshot_test.rs
    ├── sstable_test.rs
    ├── version_test.rs
    ├── wal_record_test.rs
    └── wal_test.rs
```

## Limitations

- Compaction is full (all SSTables to one level-1 file), not leveled.
- The manifest is append-only and stores complete version snapshots. There is no
  manifest rewriting or garbage collection.
- SSTables are read fully into memory. There is no block cache or bloom filter.
- SSTable data blocks have no per-block checksums.
- There is one writer at a time behind `RwLock`. There is no group commit, write
  stall, or immutable-memtable pipeline.
- Background maintenance holds the write lock while flushing or compacting.
- Snapshots clone the active memtable and pin an `Arc<Version>`, so snapshot
  creation has a memory cost.
- Range scans materialize all results into a `Vec`; they are not streaming
  iterators.
- The TCP servers are single-threaded and handle one connection at a time.
- The LSM and Bitcask servers are separate binaries with separate protocols.
- The engine is single-process. Atomicity is per `WriteBatch`; there are no
  cross-batch transactions.
- Directory synchronization is a no-op on non-Unix platforms, so the engine is
  Linux-first.

## Out of scope

The following work is intentionally not implemented:

- unsafe skiplist or arena memtable;
- Tokio or an async server;
- fuzzing;
- benchmarks;
- `mmap`;
- `io_uring`;
- column families, secondary indexes, replication, or SQL;
- RocksDB compatibility;
- multi-process access or cross-batch transactions.

## Design notes

The detailed LSM durability and recovery decisions are documented in
[`docs/design/lsm.md`](docs/design/lsm.md).

## License

No license has been selected yet. Choose MIT or Apache-2.0 before distributing
the project.
