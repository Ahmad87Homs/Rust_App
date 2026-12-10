# mini-lsm

[![CI](https://github.com/Ahmad87Homs/Rust_App/actions/workflows/ci.yml/badge.svg?branch=main)](https://github.com/Ahmad87Homs/Rust_App/actions/workflows/ci.yml)

A crash-safe, embedded LSM-tree key-value storage engine in Rust,
developed incrementally as a practical systems-Rust learning project.

> **Status:** The core LSM engine is implemented. It includes internal keys,
> a `BTreeMap` memtable, a batch-aware WAL with torn-tail recovery,
> prefix-compressed SSTables, a manifest-backed version set, snapshots,
> range scans, atomic `WriteBatch` writes, full compaction, deterministic
> crash-point recovery, a thread-safe `SharedDb` with background
> maintenance, and a dedicated TCP server. The Bitcask engine and its
> server remain available. End-to-end coverage lives in `scripts/e2e.sh`,
> `scripts/lsm_e2e.sh`, and `scripts/lsm_server_e2e.sh`.
>
> **Intentionally out of scope:** the optional unsafe skiplist/arena
> extension, Tokio, fuzzing, benchmarks, `mmap`, and `io_uring`.
>
> **Learning project, not production software.** The objective is to
> learn idiomatic Rust and systems engineering through a real storage
> engine, not to match RocksDB.

------------------------------------------------------------------------

## Current implementation

Two storage engines coexist.

-   **Bitcask engine (`Db`)** --- append-only WAL, in-memory hash index,
    CRC32 records, torn-tail recovery, and log compaction. The original
    TCP server runs this engine.
-   **LSM engine (`LsmDb`)** --- internal keys with sequence numbers, a
    `BTreeMap` memtable, atomic batch WAL records, prefix-compressed data
    blocks with restart points, an SSTable index block and footer, a
    manifest-backed version set, memtable flush, full compaction, stable
    snapshots, and range scans.
-   **Shared LSM handle (`SharedDb`)** --- a cloneable `Arc<RwLock<LsmDb>>`
    wrapper with an optional background maintenance thread.

The LSM engine is exercised through a line-oriented REPL:

``` bash
cargo run --bin lsm -- /tmp/lsm-demo
```

Commands: `PUT key value`, `GET key`, `DEL key`,
`SCAN [start] [end]`, `FLUSH`, `COMPACT`, `STATS`, `PING`, `QUIT`.

Run the end-to-end scripts:

``` bash
bash scripts/e2e.sh            # Bitcask engine + TCP server + log compaction
bash scripts/lsm_e2e.sh        # LSM WAL replay, snapshots, scans, flush, compaction
bash scripts/lsm_server_e2e.sh # LSM TCP server, restart, WAL and manifest recovery
```

GitHub Actions runs formatting, Clippy, build, all Rust tests, and the three
end-to-end scripts on pushes to `main` and `Traits`. Pull requests targeting
`main` run the same checks.

### LSM write-ahead log

Each `PUT`, `DEL`, and `WriteBatch` is appended to `000001.wal` before the
in-memory memtable is updated. With the default `SyncMode::Always`, the
append is synchronized before the call returns. An acknowledged write
therefore survives a process exit even without `FLUSH`.
`SyncMode::Never` skips the per-write `sync_data` call but still writes the
record to the operating system.

-   The WAL reuses the existing checksummed record format. A batch payload
    contains `kind = 2 || first_sequence || operation_count`, followed by
    `(kind, key, value)` tuples. The decoder also accepts the earlier
    single-operation form, `kind || sequence || value`, so existing logs
    remain readable.
-   All operations in a batch receive contiguous sequence numbers and are
    recovered together. A complete batch record whose payload is malformed
    fails open rather than applying a prefix.
-   On open, the log is scanned in order and replayed into the memtable.
    An incomplete final record is truncated; a complete record with a bad
    checksum is reported as corruption.
-   Replay recovers the highest sequence number, so new writes never reuse
    a sequence number after a restart. Records whose sequence is already
    covered by the installed manifest version are skipped, making
    recovery idempotent after a flush that committed but did not truncate
    the WAL.
-   After a successful flush has installed and synced its SSTable, the
    WAL is truncated. A crash between the manifest commit and the
    truncation therefore replays no duplicate logical writes.

### LSM compaction semantics

-   All current SSTables are merged into one level-1 table.
-   The newest visible version of each user key is kept; older versions
    are dropped.
-   Tombstones are dropped during a full compaction because the manifest
    switches atomically to the merged table. Snapshots pin their
    `Arc<Version>` readers, so deleting old files cannot invalidate a
    snapshot or a reader that already captured the previous version.
-   The new SSTable is written to a temporary file, synced, renamed into
    place, and the directory is synced. The manifest then commits a
    complete version snapshot and the in-memory version is installed.
    Only after that are old files removed.
-   A crash before the manifest commit leaves an unreferenced table that
    is removed on the next open. A crash after the commit but before
    old-file cleanup leaves stale files that are also removed on open.
-   Deterministic crash points cover both flush and compaction, before
    and after the manifest commit.

### LSM limitations

-   Compaction is full (all SSTables to one file), not leveled.
-   The manifest is append-only and stores complete version snapshots;
    there is no manifest rewriting or garbage collection yet.
-   SSTables are read fully into memory; there is no block cache or bloom
    filter yet.
-   There is one writer at a time behind `RwLock`; there is no group
    commit, write stall, or immutable-memtable pipeline. Background
    maintenance flushes and compacts while holding the write lock.
-   The LSM TCP server is single-threaded and handles one connection at a
    time. The Bitcask TCP server remains separate.
-   The engine is single-process. Atomicity is per `WriteBatch`; there
    are no cross-batch transactions.

------------------------------------------------------------------------

## 1. Project objectives

Build a single-process, embedded key-value engine while learning the
Rust concepts that matter for systems programming.

### Learning objectives

  -----------------------------------------------------------------------
  Rust area                           Where it is practiced
  ----------------------------------- -----------------------------------
  Ownership and borrowing             Data ownership, API design,
                                      buffers, iterators

  Lifetimes                           Iterators borrowing from blocks and
                                      cached buffers

  Traits and generics                 Storage abstractions, filesystem
                                      abstraction, iterators

  Error handling                      `Result`, `Option`, typed errors,
                                      error propagation

  Collections                         `HashMap`, `BTreeMap`,
                                      `BinaryHeap`, `Vec`

  Memory management                   `Box`, `Rc`, `Arc`, `Weak`, `Drop`

  Concurrency                         Threads, channels, `Send`, `Sync`,
                                      locks, atomics

  Unsafe Rust                         Optional advanced skiplist and
                                      arena implementation

  Testing                             Unit, integration, property,
                                      fault-injection and model-checking
                                      tests

  Async boundary                      Optional Tokio server around the
                                      synchronous engine
  -----------------------------------------------------------------------

### Engineering objectives

-   Single-process, embedded, Linux-first storage engine.
-   Append-only write-ahead log (WAL).
-   In-memory memtable and immutable sorted-string tables (SSTables).
-   Point reads, writes, deletes and range scans.
-   Snapshot-consistent reads using sequence numbers.
-   Manifest and leveled compaction.
-   Deterministic recovery from simulated crashes.
-   Explicit durability semantics.

### Non-goals

-   SQL, secondary indexes or distributed replication.
-   Multi-process access or column families.
-   Cross-key transactions beyond atomic `WriteBatch`.
-   Production-grade compatibility with RocksDB.
-   Premature performance optimization or unnecessary `unsafe`.

The first implementation should favor clarity and safe Rust.
Optimization is introduced only when a measured need or a learning
milestone justifies it.

------------------------------------------------------------------------

## 2. Development principles

1.  **Build the simplest correct version first.** Prefer standard
    collections and safe Rust.
2.  **Understand before abstracting.** Do not introduce traits,
    generics, lifetimes or concurrency abstractions without
    understanding the problem they solve.
3.  **Do not fight the borrow checker blindly.** Understand the
    ownership conflict before considering cloning, reference counting or
    interior mutability.
4.  **Do not use `Arc<Mutex<T>>` by default.** First establish who owns
    the data and who needs to access it.
5.  **Keep `unsafe` out of the initial engine.** The safe implementation
    is the reference implementation for later experiments.
6.  **Test each feature as it is introduced.** Testing is part of
    implementation, not a final phase.
7.  **Record design decisions.** Explain non-obvious choices in
    `docs/design/`.
8.  **Compare Rust with C++ deliberately.** Record what the compiler,
    ownership model or type system changes about the design.

### Daily learning rhythm

Target: 60--90 minutes per day.

  Activity                Suggested time Expected output
  --------------------- ---------------- -------------------------------------
  Read and understand         15--20 min One Rust concept or design topic
  Implement                   35--50 min A small working change
  Test and review             10--15 min Tests, compiler and Clippy feedback
  Learning journal                 5 min A short C++ vs Rust note

At the end of each week, review the code and simplify it. Do not measure
progress only by lines of code.

------------------------------------------------------------------------

## 3. Scope and target API

The following LSM APIs are implemented. `SharedDb` is the thread-safe
handle; `LsmDb` exposes the same operations for direct single-threaded
use.

``` rust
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

    Ok(())
}
```

The API will continue to evolve as the implementation teaches us which
abstractions are useful. Avoid designing every public API before the
underlying behavior exists.

------------------------------------------------------------------------

## 4. Architecture

``` text
                         WRITE PATH
        put / delete / WriteBatch
                   |
                   v
             Sequence number
                   |
                   v
             WAL append
                   |
                   v
          Active memtable
                   |
          memtable becomes full
                   |
                   v
          Immutable memtable
                   |
             Background flush
                   |
                   v
                 SSTable
                   |
                   v
             Manifest update
                   |
                   v
             Version install


                         READ PATH
        get(key) / scan(range) / snapshot
                   |
                   v
             Active memtable
                   |
                   v
          Immutable memtables
                   |
                   v
             L0 SSTables
                   |
                   v
             L1, L2, ... SSTables
                   |
                   v
       Merge versions and apply snapshot
```

### Main components

  Module         Responsibility
  -------------- ----------------------------------------------------
  `wal`          Append-only, checksummed log and recovery
  `memtable`     Ordered in-memory key/value versions
  `sstable`      Immutable sorted files and block encoding
  `version`      File metadata, complete-version manifest, `CURRENT`
  `lsm`          Flush, full compaction, WAL replay and crash points
  `snapshot`     Stable historical reads and range scans
  `shared`       Thread-safe handle and background maintenance
  `write_batch`  Atomic multi-key write groups
  `options`      Durability policy, thresholds and fault injection
  `db`           Bitcask engine, recovery and compaction
  `server`       Bitcask TCP server
  `lsm_server`   Dedicated LSM TCP server

Start with a `BTreeMap` memtable. A custom skiplist is an optional
advanced exercise, not a prerequisite for a working engine.

### Internal keys

``` text
internal_key = user_key ++ trailer
trailer      = (sequence_number << 8 | kind) as u64

kind:
    1 = Put
    0 = Delete
```

Ordering:

-   User key ascending.
-   Sequence number descending for the same user key.

A snapshot at sequence `S` sees the newest version of each user key
whose sequence number is less than or equal to `S`. A visible tombstone
means the key is deleted.

------------------------------------------------------------------------

## 5. Development roadmap

The roadmap is organized into six milestones. The first five build a
useful safe storage engine. The sixth is an advanced extension.

The 12-week schedule is a target, not a deadline. Move forward when the
exit criteria are met, not simply because the calendar says so.

### Milestone 0 --- Toolchain and Rust foundations

**Target:** Week 1\
**Goal:** Become comfortable writing, building, testing and debugging
basic Rust programs.

#### Learn

-   Rust toolchain, `rustc`, Cargo and project structure.
-   Variables, mutability, scalar and compound types.
-   Functions, control flow and pattern matching.
-   Structs, enums and methods.
-   Ownership, moves, borrowing and references.
-   `String`, `&str`, `Vec<T>` and slices.
-   `Option<T>` and `Result<T, E>`.
-   Basic modules and unit tests.

#### Implement

-   Create the Cargo project and Git repository.
-   Add a small record encoder/decoder exercise.
-   Implement a small in-memory key/value map.
-   Add basic tests and documentation.

#### Test and review

``` bash
cargo check
cargo test
cargo fmt --all --check
cargo clippy --all-targets -- -D warnings
```

#### Exit criteria

-   Explain ownership, move and borrow using your own examples.
-   Distinguish `String` from `&str`, and `Vec<T>` from `&[T]`.
-   Explain when a function should take `T`, `&T` or `&mut T`.
-   Build and test the project without compiler warnings.
-   Complete relevant Rustlings exercises.

**Deliverable:** A compiling Rust project with a small tested in-memory
key/value prototype.

------------------------------------------------------------------------

### Milestone 1 --- Bitcask-style append-only storage

**Target:** Weeks 2--3\
**Goal:** Persist key/value operations in a log and recover them after
reopening the database.

#### Learn

-   `Read`, `Write`, `Seek`, `BufReader` and `BufWriter`.
-   `Result<T, E>`, `?` and custom errors with `thiserror`.
-   Enums and `match` for record types.
-   Traits and basic abstraction.
-   Little-endian encoding with `to_le_bytes` and `from_le_bytes`.
-   RAII and `Drop`.
-   Ownership of files and buffers.

#### Implement

-   Record format and encoder/decoder.
-   `put`, `get` and `delete`.
-   Append-only log file.
-   In-memory hash index.
-   Recovery by scanning the log.
-   CRC32C checksums.
-   Detection and handling of a truncated final record.

Keep the first version simple. Do not add log compaction until basic
recovery works.

#### Test plan

-   Encode then decode records and compare the result.
-   Test empty keys and values, large records and invalid lengths.
-   Test unknown record types and invalid checksums.
-   Reopen the database and verify recovered values.
-   Truncate the final record at different byte offsets.
-   Verify that an incomplete tail is handled according to the recovery
    policy.
-   Verify that a corrupt record before the final tail returns an error.

#### Exit criteria

-   `put`, `get` and `delete` work across process restarts.
-   Recovery reconstructs the expected index.
-   Invalid and corrupt input returns errors rather than crashing.
-   Unit and integration tests pass.

**Deliverable:** A small persistent key/value engine with log-based
recovery.

------------------------------------------------------------------------

### Milestone 2 --- Memtable, WAL and SSTables

**Target:** Weeks 4--6\
**Goal:** Build the core LSM-tree read and write paths using safe Rust.

#### Learn

-   Generics and trait bounds.
-   Static dispatch versus `dyn Trait`.
-   `Iterator` and `IntoIterator`.
-   `BTreeMap`, `BinaryHeap` and collection ordering.
-   Lifetimes and borrowed data.
-   `Box<T>`, `Rc<T>` and `Arc<T>`: what problem each solves.
-   `Cow<'a, T>` and the `Bytes` crate, when useful.

#### Implement in this order

1.  Internal key representation and ordering.
2.  Safe `BTreeMap` memtable.
3.  WAL records and replay.
4.  Block builder and block reader.
5.  Prefix compression and restart points.
6.  SSTable writer and reader.
7.  Index block and footer.
8.  Bloom filter.
9.  Basic point lookup from SSTables.
10. Merge iterator and range scans.
11. Flush an immutable memtable into an SSTable.

#### Iterator learning progression

Do not start with a complicated zero-copy iterator.

1.  Build an iterator that owns its data.
2.  Build an iterator over a borrowed slice.
3.  Add explicit lifetime parameters.
4.  Build a block iterator borrowing from a block buffer.
5.  Introduce zero-copy access where it improves the design.
6.  Implement merging and range iterators.

Example:

``` rust
struct BlockIterator<'a> {
    data: &'a [u8],
    position: usize,
}
```

Understand why the iterator cannot outlive the data it borrows.

#### Test plan

-   Internal key ordering, including multiple versions of one key.
-   Prefix compression and restart-point decoding.
-   Block boundary and malformed block tests.
-   Bloom filter positive and negative behavior.
-   SSTable write/read round trips.
-   Point lookups for present and absent keys.
-   Range scans across block boundaries.
-   Merge iterator ordering and duplicate-key handling.
-   WAL replay after reopening.
-   Flush followed by reads from the SSTable.

#### Exit criteria

-   Data can move from WAL and memtable to SSTable.
-   Point reads work across memtable and SSTable.
-   Range scans return correctly ordered results.
-   The safe implementation passes unit and integration tests.
-   You can explain the lifetime of borrowed block data.

**Deliverable:** A functioning single-threaded LSM-tree with WAL,
memtable and SSTables.

------------------------------------------------------------------------

### Milestone 3 --- Concurrency and snapshots

**Target:** Weeks 7--9\
**Goal:** Introduce concurrency gradually without compromising the safe
reference implementation.

#### Learn

-   Threads and thread lifecycle.
-   `Send` and `Sync`.
-   `Mutex<T>` and `RwLock<T>`.
-   `Arc<T>` and shared ownership.
-   Channels and message passing.
-   Atomic types and memory orderings.
-   Scoped threads.
-   Synchronization and deadlock basics.

Recommended reading: Mara Bos, *Rust Atomics and Locks*.

#### Implement in this order

1.  Add a writer lock around the existing safe implementation.
2.  Add sequence numbers.
3.  Implement snapshot reads.
4.  Introduce a background flush thread.
5.  Add immutable memtable management.
6.  Implement write stalls and backpressure.
7.  Add group commit after the basic WAL synchronization is correct.
8.  Test concurrent reads and writes.
9.  Model the critical synchronization protocols with Loom where
    practical.

#### Test plan

-   Concurrent writers do not lose acknowledged operations.
-   Concurrent readers see valid values.
-   Snapshot results remain stable after later writes.
-   Memtable switching does not lose or duplicate data.
-   Background flush does not expose incomplete SSTables.
-   Group commit preserves batch and sequence ordering.
-   Stress tests run repeatedly under multiple thread counts.
-   Loom explores modeled interleavings of selected synchronization
    protocols.

#### Exit criteria

-   Concurrent operations preserve the defined consistency guarantees.
-   Snapshots return stable historical views.
-   Background flushing works without corrupting reads.
-   The synchronization design and its invariants are documented.

**Deliverable:** A concurrent, snapshot-aware storage engine using safe
Rust.

------------------------------------------------------------------------

### Milestone 4 --- Versions, manifest and crash consistency

**Target:** Weeks 10--12\
**Goal:** Make file lifecycle, metadata updates and recovery robust
under injected failures.

#### Learn

-   `Arc<Version>` and shared lifetime management.
-   Trait-based filesystem abstractions.
-   Dependency injection for testability.
-   Atomic rename and filesystem synchronization semantics.
-   Property-based testing with `proptest`.
-   Deterministic fault injection.

#### Implement

1.  `Version` and `VersionEdit`.
2.  Manifest log and recovery.
3.  `CURRENT` file update protocol.
4.  SSTable metadata and file-number management.
5.  Leveled compaction picker.
6.  Compaction execution.
7.  Tombstone and obsolete-version cleanup.
8.  `Fs` trait.
9.  `RealFs` implementation.
10. `SimFs` with durable and volatile filesystem state.
11. Crash injection and recovery testing.

#### Test plan

-   Manifest replay reconstructs the expected version.
-   A new SSTable is durable before its manifest reference becomes
    durable.
-   Crashes during manifest update recover a valid version.
-   Crashes during compaction preserve readable data.
-   Snapshots and iterators pin the versions/files they need.
-   Old SSTables are not deleted while still referenced.
-   Repeated recovery produces the same state.
-   Random operations and crashes are compared against a `BTreeMap`
    reference model.

#### Crash scenarios

  -----------------------------------------------------------------------
  Failure point                       Expected property
  ----------------------------------- -----------------------------------
  During WAL append                   Incomplete final record is handled
                                      safely

  After WAL sync                      Acknowledged write is recoverable

  During SSTable creation             Incomplete output is not installed

  After SSTable sync, before manifest Unreferenced output is safe to
  update                              discard

  During manifest update              Recovery selects a valid metadata
                                      state

  During compaction                   Recovery retains a consistent file
                                      set

  During recovery                     A subsequent recovery is consistent
  -----------------------------------------------------------------------

The simulator must model the durability behavior it claims to test. A
successful `write()` is not equivalent to durable storage. Account for
file synchronization, directory synchronization and rename behavior.

#### Exit criteria

-   Manifest recovery reconstructs a consistent version.
-   Fault-injection tests cover documented crash points.
-   Property tests compare recovered state with the reference model.
-   Snapshot and file-lifetime invariants hold under flush and
    compaction.
-   Recovery is repeatable and deterministic for a given simulated
    failure.

**Deliverable:** A crash-tested storage engine with manifest, versions
and compaction.

------------------------------------------------------------------------

### Milestone 5 --- Hardening and optional network front-end

**Target:** After the core milestones\
**Goal:** Improve confidence and expose the engine through an external
interface.

#### Learn

-   Async Rust fundamentals.
-   Tokio tasks and channels.
-   `Future` and `async`/`await`.
-   Synchronous versus asynchronous I/O.
-   `spawn_blocking` and the sync/async boundary.
-   Fuzz testing and performance profiling.

#### Implement

-   Fuzz targets for WAL, block and manifest decoders.
-   Criterion benchmarks.
-   Flamegraph profiling.
-   A small Tokio server.
-   A limited Redis protocol implementation, if desired.
-   Keep synchronous storage work off Tokio's async executor using an
    appropriate blocking boundary.

Optional experiments:

-   `mmap`.
-   `io_uring`.
-   Comparison with `redb` and RocksDB bindings.
-   Additional compression or caching.

#### Test plan

-   Fuzz decoders with malformed and random input.
-   Verify server request/response behavior.
-   Test concurrent client requests.
-   Benchmark point reads, writes and range scans.
-   Record throughput and latency, not just a single performance number.
-   Profile before attempting optimization.

#### Exit criteria

-   Core engine tests still pass.
-   Fuzz targets run without known crashes or undefined behavior.
-   Benchmarks are reproducible and documented.
-   Optional server does not block the async runtime with synchronous
    storage work.

**Deliverable:** A hardened engine with optional network access and
performance measurements.

------------------------------------------------------------------------

## 6. Advanced extension --- Unsafe skiplist and arena

This is intentionally separate from the core roadmap. Do not make it a
dependency for completing the first storage engine.

### Prerequisites

-   Comfortable ownership and borrowing.
-   Understand `Box`, `Arc`, `Mutex` and `RwLock`.
-   Understand raw pointers and pointer validity.
-   Understand atomic operations and memory ordering.
-   Understand memory reclamation and concurrent object lifetime.

### Implementation stages

1.  Keep the tested `BTreeMap` implementation as the reference oracle.
2.  Implement a simple single-threaded skiplist using safe abstractions
    where possible.
3.  Study the data structure's pointer and lifetime invariants.
4.  Introduce a small, isolated unsafe module.
5.  Add an arena only when its ownership and destruction rules are
    clear.
6.  Introduce concurrency and memory reclamation as a separate design
    step.
7.  Document every unsafe block with a `// SAFETY:` explanation.

### Verification

-   Miri for supported undefined-behavior and memory-safety checks.
-   Loom for selected concurrent protocols and interleavings.
-   Property tests comparing skiplist behavior against `BTreeMap`.
-   Stress tests and targeted edge cases.

Miri and Loom are complementary tools; neither proves the entire
implementation correct.

**Exit criteria:** Every unsafe block has a documented invariant, tests
cover the relevant behavior, and the safe reference implementation
remains available.

------------------------------------------------------------------------

## 7. Testing strategy

Testing is continuous across all milestones. The following layers have
different responsibilities.

  -----------------------------------------------------------------------
  Test layer              Purpose                 Introduced
  ----------------------- ----------------------- -----------------------
  Unit tests              Validate small          Milestone 0
                          functions and data      
                          structures              

  Integration tests       Validate public         Milestone 1
                          database behavior       

  Reopen/recovery tests   Validate persistence    Milestone 1
                          across restarts         

  Property tests          Compare generated       Milestone 2, expanded
                          operations against a    in 4
                          reference model         

  Fault injection         Explore failures at I/O Milestone 1, expanded
                          boundaries              in 4

  Concurrency tests       Exercise concurrent     Milestone 3
                          operations              

  Loom                    Explore modeled         Milestone 3
                          synchronization         
                          interleavings           

  Miri                    Check unsafe code for   Advanced extension
                          supported classes of    
                          undefined behavior      

  Fuzzing                 Explore malformed       Milestone 5
                          on-disk input           
  -----------------------------------------------------------------------

### Reference model

Use a simple `BTreeMap`-based model to compare observable database
behavior.

For snapshot support, the reference model must retain enough operation
history to answer reads at a historical sequence number; a plain map of
only the latest values is insufficient.

Generate sequences containing operations such as:

-   `put`
-   `get`
-   `delete`
-   `WriteBatch`
-   `snapshot`
-   `scan`
-   `flush`
-   `compact`
-   `close` and `reopen`
-   simulated crash and recovery

Use reproducible random seeds so failures can be replayed.

### Crash simulator

All engine filesystem operations should go through the `Fs` abstraction
once that milestone is reached.

`SimFs` should distinguish:

-   Volatile state: writes visible before a crash.
-   Durable state: data that survives a simulated crash.
-   Synchronization operations: transitions that make data durable
    according to the simulator's contract.
-   Injected failures: errors, dropped unsynced data and torn writes.

The simulator should document its assumptions and should not claim to
model every behavior of every real filesystem.

### Invariants to validate

1.  **Durability:** Under `SyncMode::Always`, an operation acknowledged
    with `Ok` survives the modeled crash and recovery.
2.  **Prefix consistency:** Recovered state corresponds to a valid
    prefix of acknowledged operations.
3.  **Atomic batches:** A batch is entirely visible or entirely absent
    after recovery.
4.  **Snapshot consistency:** A snapshot's visible values do not change
    as later writes, flushes and compactions occur.
5.  **File lifetime:** Files remain available while a live version,
    iterator or snapshot needs them.
6.  **Publish ordering:** SSTable data and required directory metadata
    are synchronized before a manifest edit that references the file is
    made durable.
7.  **Idempotent recovery:** Repeating recovery after an interrupted
    recovery yields the same logical state.
8.  **Ordering:** Iterators return keys and versions in the documented
    order.

------------------------------------------------------------------------

## 8. Development workflow

### Initial setup

Install the stable Rust toolchain and the Rust Analyzer extension for
your editor.

``` bash
rustup update stable
rustup component add rustfmt clippy
rustc --version
cargo --version
```

Create the initial project:

``` bash
cargo new mini-lsm --lib
cd mini-lsm
```

Add development tools when the corresponding milestone needs them. Avoid
adding every dependency on day one.

Suggested tools:

-   `thiserror` --- typed library errors.
-   `crc32c` --- record checksums.
-   `proptest` --- property-based testing.
-   `criterion` --- benchmarks.
-   `tracing` --- structured diagnostics.
-   `cargo-nextest` --- test runner.
-   `loom` --- concurrency model checking.
-   `miri` --- unsafe-code checking.
-   `cargo-fuzz` --- decoder fuzzing.

### Daily commands

``` bash
cargo check
cargo test
cargo fmt --all --check
cargo clippy --all-targets -- -D warnings
```

### Workspace commands

Use these after the workspace has been created:

``` bash
cargo build --workspace
cargo test --workspace
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
```

Additional tools are milestone-specific:

``` bash
# Miri: nightly toolchain and supported targets required
cargo +nightly miri test

# Loom: run the dedicated model tests configured for the project
cargo test --test loom_models

# Fuzzing: after cargo-fuzz targets exist
cargo +nightly fuzz run wal_decode

# Benchmarks: after benchmark targets exist
cargo bench
```

Do not copy specialized commands into CI before their targets and
configuration exist.

### Definition of done for every task

-   [ ] Code compiles.
-   [ ] Tests cover normal behavior.
-   [ ] Relevant edge cases are tested.
-   [ ] Errors are handled explicitly.
-   [ ] Formatting and Clippy pass.
-   [ ] No unexplained `clone()`, `Arc<Mutex<_>>` or `unsafe`.
-   [ ] Learning journal entry is written.
-   [ ] Design decisions are documented when needed.

------------------------------------------------------------------------

## 9. Repository layout

Start small and introduce crates only when there is a real need to
separate them.

``` text
mini-lsm/
├── Cargo.toml
├── Cargo.lock
├── rust-toolchain.toml
├── src/
│   ├── lib.rs
│   ├── db.rs
│   ├── options.rs
│   ├── error.rs
│   ├── wal/
│   ├── memtable/
│   ├── sstable/
│   ├── iter/
│   ├── version/
│   ├── compaction/
│   └── fs/
├── tests/
│   ├── basic_db.rs
│   ├── recovery.rs
│   ├── snapshots.rs
│   └── crash_recovery.rs
├── benches/
├── docs/
│   ├── design/
│   └── journal/
└── README.md
```

Possible later additions:

``` text
crates/
├── mini-lsm-cli/
└── mini-lsm-server/

fuzz/
```

Do not introduce a multi-crate workspace until it provides a concrete
benefit.

------------------------------------------------------------------------

## 10. Learning journal

Create one short entry for each working day:

`docs/journal/YYYY-MM-DD.md`

Use this template:

``` markdown
# Learning journal — YYYY-MM-DD

## What I implemented
- 

## Rust concepts learned
- 

## What the compiler taught me
- 

## C++ vs Rust comparison
- C++:
- Rust:
- Important difference:

## Tests added or executed
- 

## Questions / next steps
- 
```

Also maintain design notes in `docs/design/` for important decisions,
such as ownership boundaries, iterator lifetimes, WAL durability and
synchronization protocols.

------------------------------------------------------------------------

## 11. Recommended learning resources

Use resources in this order:

1.  [The Rust Programming Language](https://doc.rust-lang.org/book/) ---
    primary introduction.
2.  [Rustlings](https://github.com/rust-lang/rustlings) --- exercises
    alongside the book.
3.  [Rust by Example](https://doc.rust-lang.org/rust-by-example/) ---
    practical language examples.
4.  [Rust for Rustaceans](https://rust-for-rustaceans.com/) ---
    idiomatic and advanced Rust after the fundamentals.
5.  [Rust Atomics and Locks](https://marabos.nl/atomics/) ---
    concurrency milestone.
6.  [The Rustonomicon](https://doc.rust-lang.org/nomicon/) --- before
    implementing unsafe abstractions.
7.  [skyzh/mini-lsm](https://github.com/skyzh/mini-lsm) --- compare your
    implementation after attempting each milestone.
8.  LevelDB and RocksDB design documentation --- storage-format and LSM
    design references.

------------------------------------------------------------------------

## 12. Project success criteria

The core learning project is successful when:

-   A user can put, get and delete values.
-   Data survives close and reopen.
-   WAL recovery handles incomplete tails according to the documented
    policy.
-   Data can flush into SSTables.
-   Point reads and range scans work across storage levels.
-   Snapshots provide stable historical reads.
-   Background flush and compaction preserve the documented invariants.
-   Manifest recovery and simulated crash tests pass.
-   The implementation remains understandable and predominantly safe
    Rust.
-   The developer can explain the ownership, borrowing, lifetime and
    concurrency decisions.

The advanced extension is successful when the custom unsafe data
structure has documented invariants and meaningful Miri, Loom, property
and stress-test coverage.

**The primary measure of success is understanding.** A smaller, correct,
well-tested engine is a better learning outcome than a large
implementation whose ownership and correctness properties are not
understood.

------------------------------------------------------------------------

## License

TBD --- choose MIT or Apache-2.0 before publishing the repository.
