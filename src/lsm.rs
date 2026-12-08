use std::cmp::Ordering;
use std::fs;
use std::path::{Path, PathBuf};

use crate::error::WalError;
use crate::memtable::{InternalKey, MAX_SEQUENCE, Memtable};
use crate::sstable::{SSTableReader, SSTableWriter};

/// A small LSM database: a mutable memtable plus immutable SSTables.
///
/// There is no write-ahead log at this layer yet, so unflushed memtable writes
/// are lost if the process exits. `flush` makes the memtable durable.
pub struct LsmDb {
    dir: PathBuf,
    memtable: Memtable,
    /// Newest table first.
    sstables: Vec<SSTableReader>,
    next_sequence: u64,
    next_file_number: u64,
}

impl LsmDb {
    pub fn open(path: impl AsRef<Path>) -> Result<Self, WalError> {
        let dir = path.as_ref().to_path_buf();
        fs::create_dir_all(&dir)?;

        let mut files = Vec::new();

        for entry in fs::read_dir(&dir)? {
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

            files.push((number, path));
        }

        files.sort_by_key(|(number, _)| *number);

        let mut sstables = Vec::new();
        let mut max_sequence = 0;
        let mut max_file_number = 0;

        for (number, path) in files {
            let reader = SSTableReader::open(&path)?;
            max_sequence = max_sequence.max(reader.max_sequence());
            max_file_number = max_file_number.max(number);
            sstables.push(reader);
        }

        sstables.reverse();

        Ok(Self {
            dir,
            memtable: Memtable::new(),
            sstables,
            next_sequence: max_sequence.saturating_add(1),
            next_file_number: max_file_number.saturating_add(1),
        })
    }

    pub fn put(&mut self, key: &[u8], value: &[u8]) -> Result<(), WalError> {
        let sequence = self.allocate_sequence()?;
        self.memtable.put(sequence, key.to_vec(), value.to_vec());

        Ok(())
    }

    pub fn delete(&mut self, key: &[u8]) -> Result<(), WalError> {
        let sequence = self.allocate_sequence()?;
        self.memtable.delete(sequence, key.to_vec());

        Ok(())
    }

    pub fn get(&self, key: &[u8]) -> Result<Option<Vec<u8>>, WalError> {
        self.get_at(key, self.next_sequence.saturating_sub(1))
    }

    pub fn get_at(&self, key: &[u8], snapshot: u64) -> Result<Option<Vec<u8>>, WalError> {
        if let Some(visible) = self.memtable.get(key, snapshot) {
            return Ok(visible.map(|value| value.to_vec()));
        }

        for table in &self.sstables {
            if let Some(visible) = table.get(key, snapshot)? {
                return Ok(visible);
            }
        }

        Ok(None)
    }

    /// Writes the current memtable to a new SSTable.
    ///
    /// Returns `false` when the memtable was already empty.
    pub fn flush(&mut self) -> Result<bool, WalError> {
        if self.memtable.is_empty() {
            return Ok(false);
        }

        let entries = self.memtable.take_entries();
        let number = self.next_file_number;
        let final_path = self.dir.join(format!("{number:06}.sst"));
        let tmp_path = self.dir.join(format!("{number:06}.sst.tmp"));

        let write_result = write_sstable(&tmp_path, &entries)
            .and_then(|()| {
                fs::rename(&tmp_path, &final_path)?;
                Ok(())
            })
            .and_then(|()| SSTableReader::open(&final_path));

        let reader = match write_result {
            Ok(reader) => reader,
            Err(error) => {
                let _ = fs::remove_file(&tmp_path);
                let _ = fs::remove_file(&final_path);
                self.memtable.restore_entries(entries);
                return Err(error);
            }
        };

        if let Err(error) = sync_dir(&self.dir) {
            let _ = fs::remove_file(&final_path);
            self.memtable.restore_entries(entries);
            return Err(error);
        }

        self.next_file_number += 1;
        self.sstables.insert(0, reader);

        Ok(true)
    }

    /// Merges every SSTable into one, keeping the newest version of each user
    /// key. Tombstones are retained: removing them without an atomic manifest
    /// could resurrect an older value after a crash.
    ///
    /// Returns `false` when there was nothing to compact.
    pub fn compact(&mut self) -> Result<bool, WalError> {
        self.flush()?;

        if self.sstables.is_empty() {
            return Ok(false);
        }

        let mut iterators: Vec<std::vec::IntoIter<(InternalKey, Vec<u8>)>> = self
            .sstables
            .iter()
            .map(|table| table.entries().map(|entries| entries.into_iter()))
            .collect::<Result<Vec<_>, WalError>>()?;

        let number = self.next_file_number;
        let final_path = self.dir.join(format!("{number:06}.sst"));
        let tmp_path = self.dir.join(format!("{number:06}.sst.tmp"));

        let mut wrote_any = false;
        let write_result = (|| -> Result<(), WalError> {
            let mut writer = SSTableWriter::create(&tmp_path)?;
            let mut last_user_key: Option<Vec<u8>> = None;

            loop {
                let mut best: Option<(usize, InternalKey)> = None;

                for (index, iterator) in iterators.iter_mut().enumerate() {
                    if let Some((key, _)) = iterator.as_slice().first() {
                        let replace = match &best {
                            None => true,
                            Some((_, best_key)) => key.cmp(best_key) == Ordering::Less,
                        };

                        if replace {
                            best = Some((index, key.clone()));
                        }
                    }
                }

                let Some((index, _)) = best else {
                    break;
                };

                let (key, value) = iterators[index].next().ok_or_else(|| {
                    WalError::Corruption("merge iterator ended unexpectedly".to_string())
                })?;

                if last_user_key.as_deref() != Some(key.user_key()) {
                    writer.add(&key, &value)?;
                    last_user_key = Some(key.user_key().to_vec());
                    wrote_any = true;
                }
            }

            writer.finish()?;

            if !wrote_any {
                fs::remove_file(&tmp_path)?;
            }

            Ok(())
        })();

        if let Err(error) = write_result {
            let _ = fs::remove_file(&tmp_path);
            return Err(error);
        }

        let old_tables = if wrote_any {
            fs::rename(&tmp_path, &final_path)?;

            if let Err(error) = sync_dir(&self.dir) {
                let _ = fs::remove_file(&final_path);
                return Err(error);
            }

            let reader = match SSTableReader::open(&final_path) {
                Ok(reader) => reader,
                Err(error) => {
                    let _ = fs::remove_file(&final_path);
                    return Err(error);
                }
            };

            std::mem::replace(&mut self.sstables, vec![reader])
        } else {
            std::mem::take(&mut self.sstables)
        };

        for table in old_tables {
            let _ = fs::remove_file(table.path());
        }

        sync_dir(&self.dir)?;
        self.next_file_number += 1;

        Ok(true)
    }

    pub fn memtable_len(&self) -> usize {
        self.memtable.len()
    }

    pub fn sstable_count(&self) -> usize {
        self.sstables.len()
    }

    /// The sequence number that the next write will use.
    pub fn next_sequence(&self) -> u64 {
        self.next_sequence
    }

    fn allocate_sequence(&mut self) -> Result<u64, WalError> {
        if self.next_sequence > MAX_SEQUENCE {
            return Err(WalError::InvalidRecord(
                "sequence number space is exhausted".to_string(),
            ));
        }

        let sequence = self.next_sequence;
        self.next_sequence += 1;

        Ok(sequence)
    }
}

fn write_sstable(path: &Path, entries: &[(InternalKey, Vec<u8>)]) -> Result<(), WalError> {
    let mut writer = SSTableWriter::create(path)?;

    for (key, value) in entries {
        writer.add(key, value)?;
    }

    writer.finish()
}

#[cfg(unix)]
fn sync_dir(dir: &Path) -> Result<(), WalError> {
    std::fs::File::open(dir)?.sync_all()?;

    Ok(())
}

#[cfg(not(unix))]
fn sync_dir(_dir: &Path) -> Result<(), WalError> {
    Ok(())
}
