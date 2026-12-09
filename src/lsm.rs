use std::collections::BTreeSet;
use std::fs::{self, OpenOptions};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::error::WalError;
use crate::fs_util::sync_dir;
use crate::memtable::{InternalKey, MAX_SEQUENCE, Memtable, ValueKind};
use crate::options::{CrashPoint, Options, SyncMode};
use crate::snapshot::{ScanResult, Snapshot};
use crate::sstable::{SSTableReader, SSTableWriter};
use crate::time::unix_millis;
use crate::version::{FileMeta, Manifest, Version};
use crate::wal::reader::WalReader;
use crate::wal::record::WalRecord;
use crate::wal::writer::WalWriter;
use crate::write_batch::{BatchOperation, WriteBatch};

/// Write-ahead log for unflushed memtable writes.
const WAL_FILE_NAME: &str = "000001.wal";

/// One byte of kind plus an eight-byte sequence number.
const WAL_PAYLOAD_SINGLE_HEADER_LEN: usize = 9;

/// Payload kind for an atomic batch record.
const WAL_PAYLOAD_BATCH: u8 = 2;

/// A decoded LSM operation: sequence, kind, user key, and value.
type DecodedWalOperation = (u64, ValueKind, Vec<u8>, Vec<u8>);

/// A small LSM database: a mutable memtable plus immutable SSTables.
///
/// Every write is appended to a write-ahead log and synchronized before it is
/// applied to the memtable, so an acknowledged write survives a process exit
/// even without an explicit [`LsmDb::flush`]. A flush moves the memtable into
/// an SSTable and then truncates the log. File lifecycle changes are published
/// through an append-only manifest.
pub struct LsmDb {
    dir: PathBuf,
    memtable: Memtable,
    version: Arc<Version>,
    manifest: Manifest,
    wal_writer: WalWriter,
    /// Whether the WAL may contain records not yet represented by an SSTable.
    wal_dirty: bool,
    next_sequence: u64,
    next_file_number: u64,
    options: Options,
}

impl LsmDb {
    pub fn open(path: impl AsRef<Path>) -> Result<Self, WalError> {
        Self::open_with_options(path, Options::default())
    }

    pub fn open_with_options(path: impl AsRef<Path>, options: Options) -> Result<Self, WalError> {
        let dir = path.as_ref().to_path_buf();
        fs::create_dir_all(&dir)?;

        let manifest = Manifest::open(&dir)?;
        let version = Arc::new(Version::from_metas(&dir, manifest.current())?);

        let wal_path = dir.join(WAL_FILE_NAME);
        let mut memtable = Memtable::new();
        let flushed_sequence = version.max_sequence();
        let max_wal_sequence = replay_wal(&wal_path, &mut memtable, flushed_sequence)?;
        let max_sequence = flushed_sequence.max(max_wal_sequence);

        // Compute the next number before orphan cleanup so a deleted orphan's
        // number is never reused.
        let max_file_number = max_on_disk_file_number(&dir)?;
        let wal_writer = WalWriter::open(&wal_path)?;

        let db = Self {
            dir,
            memtable,
            version,
            manifest,
            wal_writer,
            wal_dirty: max_wal_sequence > 0,
            next_sequence: max_sequence.saturating_add(1),
            next_file_number: max_file_number.saturating_add(1),
            options,
        };

        db.cleanup_unreferenced_files()?;

        Ok(db)
    }

    pub fn options(&self) -> Options {
        self.options
    }

    fn maybe_crash(&mut self, point: CrashPoint) -> Result<(), WalError> {
        if self.options.crash_after == Some(point) {
            self.options.crash_after = None;

            return Err(WalError::Io(io::Error::other(format!(
                "injected crash at {point:?}"
            ))));
        }

        Ok(())
    }

    pub fn put(&mut self, key: &[u8], value: &[u8]) -> Result<(), WalError> {
        let mut batch = WriteBatch::new();
        batch.put(key, value);

        self.write(batch)
    }

    pub fn delete(&mut self, key: &[u8]) -> Result<(), WalError> {
        let mut batch = WriteBatch::new();
        batch.delete(key);

        self.write(batch)
    }

    /// Applies all operations in `batch` as one atomic write.
    ///
    /// The batch is appended as a single WAL record. Sequence numbers are only
    /// advanced after that append succeeds, so a failed or torn write applies
    /// either the whole batch or none of it.
    pub fn write(&mut self, batch: WriteBatch) -> Result<(), WalError> {
        if batch.is_empty() {
            return Ok(());
        }

        let operation_count = u64::try_from(batch.len())
            .map_err(|_| WalError::InvalidRecord("batch is too large".to_string()))?;
        let first_sequence = self.next_sequence;
        let last_sequence = first_sequence
            .checked_add(operation_count - 1)
            .ok_or_else(|| WalError::InvalidRecord("batch sequence overflow".to_string()))?;

        if last_sequence > MAX_SEQUENCE {
            return Err(WalError::InvalidRecord(
                "sequence number space is exhausted".to_string(),
            ));
        }

        let payload = encode_batch_payload(first_sequence, batch.operations())?;
        let record = WalRecord::new(unix_millis()?, Vec::new(), payload);
        let sync = self.options.sync == SyncMode::Always;

        self.wal_writer.append_with_sync(&record, sync)?;
        self.wal_dirty = true;

        for (sequence, operation) in (first_sequence..).zip(batch.into_operations()) {
            match operation.kind {
                ValueKind::Put => {
                    self.memtable.put(sequence, operation.key, operation.value);
                }

                ValueKind::Delete => {
                    self.memtable.delete(sequence, operation.key);
                }
            }
        }

        self.next_sequence = last_sequence.saturating_add(1);

        Ok(())
    }

    pub fn get(&self, key: &[u8]) -> Result<Option<Vec<u8>>, WalError> {
        self.get_at(key, self.next_sequence.saturating_sub(1))
    }

    pub fn get_at(&self, key: &[u8], snapshot: u64) -> Result<Option<Vec<u8>>, WalError> {
        if let Some(visible) = self.memtable.get(key, snapshot) {
            return Ok(visible.map(|value| value.to_vec()));
        }

        if let Some(visible) = self.version.get(key, snapshot)? {
            return Ok(visible);
        }

        Ok(None)
    }

    /// Captures a stable view of the current memtable and SSTables.
    pub fn snapshot(&self) -> Snapshot {
        Snapshot::new(
            self.memtable.clone(),
            Arc::clone(&self.version),
            self.next_sequence.saturating_sub(1),
        )
    }

    /// Returns live key/value pairs in ascending key order.
    ///
    /// `start` is inclusive and `end` is exclusive; either may be unbounded.
    pub fn scan(&self, start: Option<&[u8]>, end: Option<&[u8]>) -> ScanResult {
        self.snapshot().scan(start, end)
    }

    /// Writes the current memtable to a new level-0 SSTable.
    ///
    /// Returns `false` when the memtable was already empty.
    pub fn flush(&mut self) -> Result<bool, WalError> {
        if self.memtable.is_empty() {
            // A previous flush may have installed its SSTable but failed to
            // truncate the log. Retrying should still make progress.
            if self.wal_dirty {
                self.wal_writer.reset()?;
                self.wal_dirty = false;
            }

            return Ok(false);
        }

        let entries = self.memtable.take_entries();
        let number = self.next_file_number;
        self.next_file_number = number.saturating_add(1);

        let final_path = self.dir.join(format!("{number:06}.sst"));
        let tmp_path = self.dir.join(format!("{number:06}.sst.tmp"));

        let write_result = write_sstable(&tmp_path, &entries)
            .and_then(|()| {
                fs::rename(&tmp_path, &final_path)?;
                Ok(())
            })
            .and_then(|()| sync_dir(&self.dir))
            .and_then(|()| SSTableReader::open(&final_path).map(Arc::new));

        let reader = match write_result {
            Ok(reader) => reader,
            Err(error) => {
                let _ = fs::remove_file(&tmp_path);
                let _ = fs::remove_file(&final_path);
                self.memtable.restore_entries(entries);
                return Err(error);
            }
        };

        if let Err(error) = self.maybe_crash(CrashPoint::FlushAfterTableSync) {
            // The table is an orphan because the manifest was never changed.
            // Restore the memtable so this live handle remains usable; a
            // restart will replay the WAL and remove the orphan.
            self.memtable.restore_entries(entries);
            return Err(error);
        }

        let meta = FileMeta { number, level: 0 };
        let new_version = self.version.with_file(meta, Arc::clone(&reader));
        let metas = new_version.metas();

        if let Err(error) = self.manifest.commit(&metas) {
            // A failed manifest append may or may not have reached the disk.
            // Leave the table in place and restore the memtable: recovery can
            // either use the table or discard it as an orphan.
            self.memtable.restore_entries(entries);
            return Err(error);
        }

        self.version = Arc::new(new_version);

        self.maybe_crash(CrashPoint::FlushAfterManifestCommit)?;

        // The SSTable is durable and installed, so the log records it covers
        // can be discarded. A crash between these two steps merely replays
        // records that are already in the table; recovery skips those
        // sequences, so duplicate versions are harmless.
        self.wal_writer.reset()?;
        self.wal_dirty = false;

        Ok(true)
    }

    /// Merges every SSTable into one level-1 file.
    ///
    /// Because all files are merged into the bottom level in one version
    /// install, tombstones and older versions can be dropped safely. A held
    /// snapshot keeps its own in-memory readers, so deleting the old files does
    /// not invalidate it.
    ///
    /// Returns `false` when there was nothing to compact.
    pub fn compact(&mut self) -> Result<bool, WalError> {
        self.flush()?;

        let old_version = Arc::clone(&self.version);

        if old_version.file_count() == 0 {
            return Ok(false);
        }
        if old_version.l0_count() == 0 && old_version.file_count() == 1 {
            return Ok(false);
        }

        let mut entries = old_version.entries()?;
        entries.sort_by(|(left, _), (right, _)| left.cmp(right));

        let mut live = Vec::new();
        let mut last_user_key: Option<Vec<u8>> = None;

        for (key, value) in entries {
            if last_user_key.as_deref() == Some(key.user_key()) {
                continue;
            }

            last_user_key = Some(key.user_key().to_vec());

            if key.kind() == ValueKind::Put {
                live.push((key, value));
            }
        }

        let number = self.next_file_number;
        self.next_file_number = number.saturating_add(1);

        if live.is_empty() {
            self.manifest.commit(&[])?;
            self.version = Arc::new(Version::empty());
            self.maybe_crash(CrashPoint::CompactAfterManifestCommit)?;
            remove_old_files(&self.dir, &old_version, number)?;
            sync_dir(&self.dir)?;

            return Ok(true);
        }

        let final_path = self.dir.join(format!("{number:06}.sst"));
        let tmp_path = self.dir.join(format!("{number:06}.sst.tmp"));

        let write_result = write_sstable(&tmp_path, &live)
            .and_then(|()| {
                fs::rename(&tmp_path, &final_path)?;
                Ok(())
            })
            .and_then(|()| sync_dir(&self.dir))
            .and_then(|()| SSTableReader::open(&final_path).map(Arc::new));

        let reader = match write_result {
            Ok(reader) => reader,
            Err(error) => {
                let _ = fs::remove_file(&tmp_path);
                let _ = fs::remove_file(&final_path);
                return Err(error);
            }
        };

        self.maybe_crash(CrashPoint::CompactAfterTableSync)?;

        let new_version = Version::from_files(vec![(FileMeta { number, level: 1 }, reader)]);
        let metas = new_version.metas();

        // On failure the new table stays on disk for recovery while this
        // handle continues serving the old version.
        self.manifest.commit(&metas)?;

        self.version = Arc::new(new_version);
        self.maybe_crash(CrashPoint::CompactAfterManifestCommit)?;

        remove_old_files(&self.dir, &old_version, number)?;
        sync_dir(&self.dir)?;

        Ok(true)
    }

    pub fn memtable_len(&self) -> usize {
        self.memtable.len()
    }

    pub fn sstable_count(&self) -> usize {
        self.version.file_count()
    }

    pub fn l0_count(&self) -> usize {
        self.version.l0_count()
    }

    pub fn level_count(&self, level: usize) -> usize {
        self.version.level_count(level)
    }

    /// The sequence number that the next write will use.
    pub fn next_sequence(&self) -> u64 {
        self.next_sequence
    }

    fn cleanup_unreferenced_files(&self) -> Result<(), WalError> {
        let referenced = self
            .version
            .metas()
            .into_iter()
            .map(|meta| meta.number)
            .collect::<BTreeSet<_>>();

        for entry in fs::read_dir(&self.dir)? {
            let entry = entry?;
            let path = entry.path();
            let extension = path.extension().and_then(|value| value.to_str());

            if extension == Some("tmp") {
                let _ = fs::remove_file(&path);
                continue;
            }

            if extension != Some("sst") {
                continue;
            }

            let Some(stem) = path.file_stem().and_then(|value| value.to_str()) else {
                continue;
            };
            let Ok(number) = stem.parse::<u64>() else {
                continue;
            };

            if !referenced.contains(&number) {
                fs::remove_file(&path)?;
            }
        }

        sync_dir(&self.dir)?;

        Ok(())
    }
}

fn max_on_disk_file_number(dir: &Path) -> Result<u64, WalError> {
    let mut max_number = 0;

    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();

        if path.extension().and_then(|value| value.to_str()) != Some("sst") {
            continue;
        }

        let Some(stem) = path.file_stem().and_then(|value| value.to_str()) else {
            continue;
        };
        let Ok(number) = stem.parse::<u64>() else {
            continue;
        };

        max_number = max_number.max(number);
    }

    Ok(max_number)
}

fn remove_old_files(dir: &Path, version: &Version, new_number: u64) -> Result<(), WalError> {
    for meta in version.metas() {
        if meta.number == new_number {
            continue;
        }

        let path = dir.join(format!("{:06}.sst", meta.number));
        let _ = fs::remove_file(path);
    }

    Ok(())
}

/// Encodes a batch as:
///
/// ```text
/// kind = 2 || first_sequence u64 || operation_count u32
/// repeat: kind u8 || key_len u32 || key || value_len u32 || value
/// ```
fn encode_batch_payload(
    first_sequence: u64,
    operations: &[BatchOperation],
) -> Result<Vec<u8>, WalError> {
    let count = u32::try_from(operations.len())
        .map_err(|_| WalError::InvalidRecord("too many operations in batch".to_string()))?;
    let mut payload = Vec::new();

    payload.push(WAL_PAYLOAD_BATCH);
    payload.extend_from_slice(&first_sequence.to_le_bytes());
    payload.extend_from_slice(&count.to_le_bytes());

    for operation in operations {
        payload.push(operation.kind as u8);

        let key_len = u32::try_from(operation.key.len())
            .map_err(|_| WalError::InvalidRecord("batch key is too large".to_string()))?;
        payload.extend_from_slice(&key_len.to_le_bytes());
        payload.extend_from_slice(&operation.key);

        let value_len = u32::try_from(operation.value.len())
            .map_err(|_| WalError::InvalidRecord("batch value is too large".to_string()))?;
        payload.extend_from_slice(&value_len.to_le_bytes());
        payload.extend_from_slice(&operation.value);
    }

    Ok(payload)
}

/// Decodes either an old single-operation record or a batch record into
/// `(sequence, kind, key, value)` operations.
fn decode_wal_operations(record: &WalRecord) -> Result<Vec<DecodedWalOperation>, WalError> {
    let payload = record.value();
    let Some(kind) = payload.first().copied() else {
        return Err(WalError::Corruption("empty LSM WAL payload".to_string()));
    };

    match kind {
        0 | 1 => {
            let (sequence, kind, value) = decode_single_payload(payload)?;

            Ok(vec![(
                sequence,
                kind,
                record.key().to_vec(),
                value.to_vec(),
            )])
        }

        WAL_PAYLOAD_BATCH => decode_batch_payload(payload),

        other => Err(WalError::Corruption(format!(
            "invalid LSM WAL payload kind {other}"
        ))),
    }
}

fn decode_single_payload(payload: &[u8]) -> Result<(u64, ValueKind, &[u8]), WalError> {
    if payload.len() < WAL_PAYLOAD_SINGLE_HEADER_LEN {
        return Err(WalError::Corruption(
            "LSM WAL payload is shorter than its header".to_string(),
        ));
    }

    let kind = match payload[0] {
        0 => ValueKind::Delete,
        1 => ValueKind::Put,
        other => {
            return Err(WalError::Corruption(format!(
                "invalid LSM WAL value kind {other}"
            )));
        }
    };

    let sequence_bytes: [u8; 8] = payload[1..WAL_PAYLOAD_SINGLE_HEADER_LEN]
        .try_into()
        .map_err(|_| WalError::Corruption("invalid LSM WAL sequence".to_string()))?;
    let sequence = u64::from_le_bytes(sequence_bytes);

    if sequence == 0 || sequence > MAX_SEQUENCE {
        return Err(WalError::Corruption(format!(
            "LSM WAL sequence {sequence} is out of range"
        )));
    }

    Ok((sequence, kind, &payload[WAL_PAYLOAD_SINGLE_HEADER_LEN..]))
}

fn decode_batch_payload(payload: &[u8]) -> Result<Vec<DecodedWalOperation>, WalError> {
    const BATCH_HEADER_LEN: usize = 13;
    const MIN_OPERATION_LEN: usize = 9;

    if payload.len() < BATCH_HEADER_LEN {
        return Err(WalError::Corruption(
            "batch payload is shorter than its header".to_string(),
        ));
    }

    let first_sequence = u64::from_le_bytes(
        payload[1..9]
            .try_into()
            .map_err(|_| WalError::Corruption("invalid batch first sequence".to_string()))?,
    );
    let count =
        usize::try_from(u32::from_le_bytes(payload[9..13].try_into().map_err(
            |_| WalError::Corruption("invalid batch operation count".to_string()),
        )?))
        .map_err(|_| WalError::Corruption("batch operation count is too large".to_string()))?;

    if count == 0 {
        return Err(WalError::Corruption(
            "batch contains no operations".to_string(),
        ));
    }

    let count_u64 = u64::try_from(count)
        .map_err(|_| WalError::Corruption("batch operation count is too large".to_string()))?;
    let last_sequence = first_sequence
        .checked_add(count_u64 - 1)
        .ok_or_else(|| WalError::Corruption("batch sequence range overflows".to_string()))?;

    if first_sequence == 0 || last_sequence > MAX_SEQUENCE {
        return Err(WalError::Corruption(format!(
            "batch sequence range {first_sequence}..={last_sequence} is out of range"
        )));
    }

    let minimum_len = count
        .checked_mul(MIN_OPERATION_LEN)
        .and_then(|bytes| bytes.checked_add(BATCH_HEADER_LEN))
        .ok_or_else(|| WalError::Corruption("batch size overflows".to_string()))?;

    if payload.len() < minimum_len {
        return Err(WalError::Corruption(
            "batch is shorter than its operation count".to_string(),
        ));
    }

    let mut operations = Vec::with_capacity(count);
    let mut offset = BATCH_HEADER_LEN;

    for sequence in (first_sequence..).take(count) {
        let Some(kind_byte) = payload.get(offset).copied() else {
            return Err(WalError::Corruption(
                "batch operation is truncated".to_string(),
            ));
        };
        offset += 1;

        let kind = match kind_byte {
            0 => ValueKind::Delete,
            1 => ValueKind::Put,
            other => {
                return Err(WalError::Corruption(format!(
                    "invalid batch operation kind {other}"
                )));
            }
        };

        let key_len = read_u32(payload, &mut offset)?;
        let key_end = offset
            .checked_add(key_len)
            .ok_or_else(|| WalError::Corruption("batch key length overflows".to_string()))?;
        let key = payload
            .get(offset..key_end)
            .ok_or_else(|| WalError::Corruption("batch key is truncated".to_string()))?
            .to_vec();
        offset = key_end;

        let value_len = read_u32(payload, &mut offset)?;
        let value_end = offset
            .checked_add(value_len)
            .ok_or_else(|| WalError::Corruption("batch value length overflows".to_string()))?;
        let value = payload
            .get(offset..value_end)
            .ok_or_else(|| WalError::Corruption("batch value is truncated".to_string()))?
            .to_vec();
        offset = value_end;

        if kind == ValueKind::Delete && !value.is_empty() {
            return Err(WalError::Corruption(
                "batch delete operation carries a value".to_string(),
            ));
        }

        operations.push((sequence, kind, key, value));
    }

    if offset != payload.len() {
        return Err(WalError::Corruption(
            "batch payload has trailing bytes".to_string(),
        ));
    }

    Ok(operations)
}

fn read_u32(data: &[u8], offset: &mut usize) -> Result<usize, WalError> {
    let end = offset
        .checked_add(4)
        .ok_or_else(|| WalError::Corruption("batch field offset overflows".to_string()))?;
    let bytes = data
        .get(*offset..end)
        .ok_or_else(|| WalError::Corruption("batch field is truncated".to_string()))?;
    let value = u32::from_le_bytes(
        bytes
            .try_into()
            .map_err(|_| WalError::Corruption("invalid batch field".to_string()))?,
    );

    *offset = end;

    usize::try_from(value).map_err(|_| WalError::Corruption("batch field is too large".to_string()))
}

/// Replays the WAL into `memtable` and truncates an incomplete final record.
///
/// Returns the highest sequence number found in the log, or zero when the log
/// is missing or empty.
fn replay_wal(
    path: &Path,
    memtable: &mut Memtable,
    flushed_sequence: u64,
) -> Result<u64, WalError> {
    if !path.exists() {
        return Ok(0);
    }

    let mut reader = WalReader::open(path)?;
    let scan = reader.scan()?;
    let mut max_sequence = 0;

    for entry in &scan.entries {
        for (sequence, kind, key, value) in decode_wal_operations(&entry.record)? {
            max_sequence = max_sequence.max(sequence);

            // A flush commits its manifest record before truncating the WAL.
            // If the process stopped in between, these records are already in
            // an SSTable and must not be applied twice.
            if sequence <= flushed_sequence {
                continue;
            }

            match kind {
                ValueKind::Put => {
                    memtable.put(sequence, key, value);
                }

                ValueKind::Delete => {
                    memtable.delete(sequence, key);
                }
            }
        }
    }

    // A torn final record was never acknowledged, so discarding it is safe.
    if scan.valid_len < scan.file_len {
        let file = OpenOptions::new().write(true).open(path)?;
        file.set_len(scan.valid_len)?;
        file.sync_all()?;
    }

    Ok(max_sequence)
}

fn write_sstable(path: &Path, entries: &[(InternalKey, Vec<u8>)]) -> Result<(), WalError> {
    let mut writer = SSTableWriter::create(path)?;

    for (key, value) in entries {
        writer.add(key, value)?;
    }

    writer.finish()
}
