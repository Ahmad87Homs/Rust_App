use std::fmt;
use std::io;

/// Errors produced by the write-ahead log.
#[derive(Debug)]
pub enum WalError {
    /// An underlying I/O operation failed.
    Io(io::Error),
    /// A record's structure is malformed (for example, a length field
    /// points past the end of the buffer).
    InvalidRecord(String),
    /// Bytes are structurally valid but their contents cannot be trusted
    /// (for example, a CRC32 mismatch).
    Corruption(String),
    /// A previous append failed partway through. The writer's position may
    /// no longer be a record boundary, so it must not be used again.
    WriterPoisoned,
}

impl fmt::Display for WalError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(error) => write!(f, "I/O error: {error}"),
            Self::InvalidRecord(reason) => write!(f, "Invalid record: {reason}"),
            Self::Corruption(reason) => write!(f, "WAL corruption: {reason}"),
            Self::WriterPoisoned => f.write_str("WAL writer is poisoned"),
        }
    }
}

impl std::error::Error for WalError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(error) => Some(error),
            _ => None,
        }
    }
}

impl From<io::Error> for WalError {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}
