use crate::memtable::ValueKind;

/// One operation inside a [`WriteBatch`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct BatchOperation {
    pub(crate) kind: ValueKind,
    pub(crate) key: Vec<u8>,
    pub(crate) value: Vec<u8>,
}

/// A group of writes that are logged and acknowledged as one atomic unit.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WriteBatch {
    operations: Vec<BatchOperation>,
}

impl WriteBatch {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn put(&mut self, key: impl Into<Vec<u8>>, value: impl Into<Vec<u8>>) -> &mut Self {
        self.operations.push(BatchOperation {
            kind: ValueKind::Put,
            key: key.into(),
            value: value.into(),
        });

        self
    }

    pub fn delete(&mut self, key: impl Into<Vec<u8>>) -> &mut Self {
        self.operations.push(BatchOperation {
            kind: ValueKind::Delete,
            key: key.into(),
            value: Vec::new(),
        });

        self
    }

    pub fn len(&self) -> usize {
        self.operations.len()
    }

    pub fn is_empty(&self) -> bool {
        self.operations.is_empty()
    }

    pub(crate) fn operations(&self) -> &[BatchOperation] {
        &self.operations
    }

    pub(crate) fn into_operations(self) -> Vec<BatchOperation> {
        self.operations
    }
}
