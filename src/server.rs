use std::fmt;
use std::io::{self, BufRead, BufReader, Write};
use std::net::{SocketAddr, TcpListener, TcpStream, ToSocketAddrs};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::Duration;

use crate::db::Db;
use crate::error::WalError;

/// How long the accept loop sleeps before checking the shutdown flag again.
const ACCEPT_POLL_INTERVAL: Duration = Duration::from_millis(5);

/// Errors produced by the TCP server.
#[derive(Debug)]
pub enum ServerError {
    Io(io::Error),
    Wal(WalError),
    Protocol(String),
}

impl fmt::Display for ServerError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(error) => write!(f, "I/O error: {error}"),
            Self::Wal(error) => write!(f, "storage error: {error}"),
            Self::Protocol(message) => write!(f, "protocol error: {message}"),
        }
    }
}

impl std::error::Error for ServerError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(error) => Some(error),
            Self::Wal(error) => Some(error),
            Self::Protocol(_) => None,
        }
    }
}

impl From<io::Error> for ServerError {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

impl From<WalError> for ServerError {
    fn from(error: WalError) -> Self {
        Self::Wal(error)
    }
}

/// A handle that asks a running [`Server`] to stop accepting connections.
pub struct Shutdown {
    flag: Arc<AtomicBool>,
}

impl Shutdown {
    pub fn shutdown(&self) {
        self.flag.store(true, Ordering::Relaxed);
    }
}

/// A single-threaded TCP server for the key-value database.
///
/// Connections are served one at a time. Each connection speaks a small
/// line-based protocol:
///
/// ```text
/// PING              -> PONG
/// SET <key> <value> -> OK
/// GET <key>         -> VALUE <value> | NOT_FOUND
/// COMPACT           -> OK
/// QUIT              -> BYE
/// ```
pub struct Server {
    listener: TcpListener,
    db: Option<Db>,
    dir: PathBuf,
    shutdown: Arc<AtomicBool>,
}

impl Server {
    /// Binds the listener and opens the database in `dir`.
    pub fn bind(addr: impl ToSocketAddrs, dir: impl AsRef<Path>) -> Result<Self, ServerError> {
        let dir = dir.as_ref().to_path_buf();
        let db = Db::open(&dir)?;
        let listener = TcpListener::bind(addr)?;

        // Non-blocking accepts let the loop notice the shutdown flag.
        listener.set_nonblocking(true)?;

        Ok(Self {
            listener,
            db: Some(db),
            dir,
            shutdown: Arc::new(AtomicBool::new(false)),
        })
    }

    /// Returns the address the listener is bound to.
    pub fn local_addr(&self) -> Result<SocketAddr, ServerError> {
        Ok(self.listener.local_addr()?)
    }

    /// Returns a handle that can stop the server from another thread.
    pub fn shutdown_handle(&self) -> Shutdown {
        Shutdown {
            flag: Arc::clone(&self.shutdown),
        }
    }

    /// Accepts and serves connections until shutdown is requested.
    pub fn run(mut self) -> Result<(), ServerError> {
        while !self.shutdown.load(Ordering::Relaxed) {
            match self.listener.accept() {
                Ok((stream, _)) => {
                    stream.set_nonblocking(false)?;

                    if let Err(error) = handle_client(stream, &mut self.db, &self.dir) {
                        eprintln!("connection error: {error}");
                    }
                }
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                    thread::sleep(ACCEPT_POLL_INTERVAL);
                }
                Err(error) => return Err(error.into()),
            }
        }

        Ok(())
    }
}

fn handle_client(
    mut stream: TcpStream,
    db: &mut Option<Db>,
    dir: &Path,
) -> Result<(), ServerError> {
    let reader_stream = stream.try_clone()?;
    let reader = BufReader::new(reader_stream);

    for line in reader.lines() {
        let line = line?;

        let (response, close) = match execute(&line, db, dir) {
            Ok(result) => result,
            Err(error) => (format!("ERROR {error}\n"), false),
        };

        stream.write_all(response.as_bytes())?;
        stream.flush()?;

        if close {
            break;
        }
    }

    Ok(())
}

fn execute(line: &str, db: &mut Option<Db>, dir: &Path) -> Result<(String, bool), ServerError> {
    let mut parts = line.splitn(3, ' ');
    let command = parts.next().unwrap_or_default().to_ascii_uppercase();

    match command.as_str() {
        "" => Ok(("ERROR empty command\n".to_string(), false)),
        "PING" => Ok(("PONG\n".to_string(), false)),
        "SET" => {
            let key = parts
                .next()
                .ok_or_else(|| ServerError::Protocol("SET requires a key".to_string()))?;
            let value = parts
                .next()
                .ok_or_else(|| ServerError::Protocol("SET requires a value".to_string()))?;

            let db = db
                .as_mut()
                .ok_or_else(|| ServerError::Protocol("database is unavailable".to_string()))?;

            db.insert(key.as_bytes(), value.as_bytes())?;

            Ok(("OK\n".to_string(), false))
        }
        "GET" => {
            let key = parts
                .next()
                .ok_or_else(|| ServerError::Protocol("GET requires a key".to_string()))?;

            let db = db
                .as_mut()
                .ok_or_else(|| ServerError::Protocol("database is unavailable".to_string()))?;

            match db.read(key.as_bytes())? {
                Some(value) => Ok((
                    format!("VALUE {}\n", String::from_utf8_lossy(&value)),
                    false,
                )),
                None => Ok(("NOT_FOUND\n".to_string(), false)),
            }
        }
        "COMPACT" => {
            let current = db
                .take()
                .ok_or_else(|| ServerError::Protocol("database is unavailable".to_string()))?;

            match current.compact() {
                Ok(compacted) => {
                    *db = Some(compacted);

                    Ok(("OK\n".to_string(), false))
                }
                Err(error) => {
                    // Compaction may have failed after consuming the handle.
                    // Try to reopen from whatever state is on disk.
                    *db = Db::open(dir).ok();

                    Err(ServerError::Wal(error))
                }
            }
        }
        "QUIT" => Ok(("BYE\n".to_string(), true)),
        _ => Ok((format!("ERROR unknown command: {command}\n"), false)),
    }
}
