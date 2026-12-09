use std::io::{self, BufRead, BufReader, Write};
use std::net::{SocketAddr, TcpListener, TcpStream, ToSocketAddrs};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::Duration;

use crate::server::ServerError;
use crate::shared::SharedDb;

const ACCEPT_POLL_INTERVAL: Duration = Duration::from_millis(5);

/// A handle that asks a running [`LsmServer`] to stop accepting connections.
pub struct LsmShutdown {
    flag: Arc<AtomicBool>,
}

impl LsmShutdown {
    pub fn shutdown(&self) {
        self.flag.store(true, Ordering::Relaxed);
    }
}

/// A single-threaded TCP server backed by the LSM engine.
///
/// Protocol:
///
/// ```text
/// PING              -> PONG
/// SET <key> <value> -> OK
/// GET <key>         -> VALUE <value> | NOT_FOUND
/// DEL <key>         -> OK
/// FLUSH             -> OK
/// COMPACT           -> OK
/// STATS             -> STATS memtable=<n> sstables=<n> l0=<n>
/// QUIT              -> BYE
/// ```
pub struct LsmServer {
    listener: TcpListener,
    db: SharedDb,
    shutdown: Arc<AtomicBool>,
}

impl LsmServer {
    pub fn bind(addr: impl ToSocketAddrs, dir: impl AsRef<Path>) -> Result<Self, ServerError> {
        let db = SharedDb::open(dir)?;
        let listener = TcpListener::bind(addr)?;

        listener.set_nonblocking(true)?;

        Ok(Self {
            listener,
            db,
            shutdown: Arc::new(AtomicBool::new(false)),
        })
    }

    pub fn local_addr(&self) -> Result<SocketAddr, ServerError> {
        Ok(self.listener.local_addr()?)
    }

    pub fn shutdown_handle(&self) -> LsmShutdown {
        LsmShutdown {
            flag: Arc::clone(&self.shutdown),
        }
    }

    pub fn run(self) -> Result<(), ServerError> {
        while !self.shutdown.load(Ordering::Relaxed) {
            match self.listener.accept() {
                Ok((stream, _)) => {
                    stream.set_nonblocking(false)?;

                    if let Err(error) = handle_client(stream, &self.db) {
                        eprintln!("LSM connection error: {error}");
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

fn handle_client(mut stream: TcpStream, db: &SharedDb) -> Result<(), ServerError> {
    let reader_stream = stream.try_clone()?;
    let reader = BufReader::new(reader_stream);

    for line in reader.lines() {
        let line = line?;

        let (response, close) = match execute(&line, db) {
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

fn execute(line: &str, db: &SharedDb) -> Result<(String, bool), ServerError> {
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

            db.put(key.as_bytes(), value.as_bytes())?;

            Ok(("OK\n".to_string(), false))
        }
        "GET" => {
            let key = parts
                .next()
                .ok_or_else(|| ServerError::Protocol("GET requires a key".to_string()))?;

            match db.get(key.as_bytes())? {
                Some(value) => Ok((
                    format!("VALUE {}\n", String::from_utf8_lossy(&value)),
                    false,
                )),
                None => Ok(("NOT_FOUND\n".to_string(), false)),
            }
        }
        "DEL" => {
            let key = parts
                .next()
                .ok_or_else(|| ServerError::Protocol("DEL requires a key".to_string()))?;

            db.delete(key.as_bytes())?;

            Ok(("OK\n".to_string(), false))
        }
        "FLUSH" => {
            db.flush()?;

            Ok(("OK\n".to_string(), false))
        }
        "COMPACT" => {
            db.compact()?;

            Ok(("OK\n".to_string(), false))
        }
        "STATS" => {
            let stats = db.stats();

            Ok((
                format!(
                    "STATS memtable={} sstables={} l0={}\n",
                    stats.memtable_len, stats.sstable_count, stats.l0_count
                ),
                false,
            ))
        }
        "QUIT" => Ok(("BYE\n".to_string(), true)),
        _ => Ok((format!("ERROR unknown command: {command}\n"), false)),
    }
}
