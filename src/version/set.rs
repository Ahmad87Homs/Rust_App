use std::path::Path;
use std::sync::Arc;

use crate::error::WalError;
use crate::memtable::InternalKey;
use crate::sstable::SSTableReader;

/// Metadata for one immutable SSTable.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FileMeta {
    pub number: u64,
    pub level: u8,
}

#[derive(Clone)]
struct LevelFile {
    meta: FileMeta,
    reader: Arc<SSTableReader>,
}

/// An immutable set of SSTables grouped by level.
///
/// Level 0 files may overlap and are ordered newest-first. Higher levels are
/// ordered by file number; the current compaction strategy keeps one file at
/// level 1, so files within a higher level do not overlap.
#[derive(Clone)]
pub struct Version {
    levels: Vec<Vec<LevelFile>>,
}

impl Version {
    pub fn empty() -> Self {
        Self {
            levels: vec![Vec::new()],
        }
    }

    pub fn from_metas(dir: &Path, metas: &[FileMeta]) -> Result<Self, WalError> {
        let mut files = Vec::with_capacity(metas.len());

        for meta in metas {
            let path = dir.join(format!("{:06}.sst", meta.number));
            let reader = Arc::new(SSTableReader::open(&path)?);

            files.push((*meta, reader));
        }

        Ok(Self::from_files(files))
    }

    pub fn from_files(files: Vec<(FileMeta, Arc<SSTableReader>)>) -> Self {
        let max_level = files.iter().map(|(meta, _)| meta.level).max();

        let Some(max_level) = max_level else {
            return Self::empty();
        };

        let mut levels = vec![Vec::new(); usize::from(max_level) + 1];

        for (meta, reader) in files {
            levels[usize::from(meta.level)].push(LevelFile { meta, reader });
        }

        for (level, files) in levels.iter_mut().enumerate() {
            if level == 0 {
                files.sort_by_key(|file| std::cmp::Reverse(file.meta.number));
            } else {
                files.sort_by_key(|file| file.meta.number);
            }
        }

        Self { levels }
    }

    pub fn with_file(&self, meta: FileMeta, reader: Arc<SSTableReader>) -> Self {
        let mut files = self
            .levels
            .iter()
            .flatten()
            .map(|file| (file.meta, Arc::clone(&file.reader)))
            .collect::<Vec<_>>();

        files.push((meta, reader));

        Self::from_files(files)
    }

    pub fn metas(&self) -> Vec<FileMeta> {
        self.levels.iter().flatten().map(|file| file.meta).collect()
    }

    pub fn get(&self, key: &[u8], snapshot: u64) -> Result<Option<Option<Vec<u8>>>, WalError> {
        for level in &self.levels {
            for file in level {
                if let Some(visible) = file.reader.get(key, snapshot)? {
                    return Ok(Some(visible));
                }
            }
        }

        Ok(None)
    }

    pub fn entries(&self) -> Result<Vec<(InternalKey, Vec<u8>)>, WalError> {
        let mut entries = Vec::new();

        for file in self.levels.iter().flatten() {
            entries.extend(file.reader.entries()?);
        }

        Ok(entries)
    }

    pub fn files(&self) -> impl Iterator<Item = &Arc<SSTableReader>> {
        self.levels.iter().flatten().map(|file| &file.reader)
    }

    pub fn file_count(&self) -> usize {
        self.levels.iter().map(Vec::len).sum()
    }

    pub fn l0_count(&self) -> usize {
        self.level_count(0)
    }

    pub fn level_count(&self, level: usize) -> usize {
        self.levels.get(level).map_or(0, Vec::len)
    }

    pub fn max_sequence(&self) -> u64 {
        self.files()
            .map(|reader| reader.max_sequence())
            .max()
            .unwrap_or(0)
    }
}
