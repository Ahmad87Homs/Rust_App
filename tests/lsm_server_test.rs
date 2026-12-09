use mini_lsm::lsm_server::LsmServer;

use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread;
use std::time::{SystemTime, UNIX_EPOCH};

static NEXT_DIR_ID: AtomicU64 = AtomicU64::new(0);

fn temp_db_dir() -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let sequence = NEXT_DIR_ID.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "mini-lsm-lsm-server-{}-{nanos}-{sequence}",
        std::process::id()
    ));

    fs::create_dir_all(&dir).unwrap();

    dir
}

fn cleanup(dir: &Path) {
    fs::remove_dir_all(dir).unwrap();
}

fn send(stream: &mut TcpStream, line: &str) {
    stream.write_all(line.as_bytes()).unwrap();
    stream.write_all(b"\n").unwrap();
    stream.flush().unwrap();
}

fn read_line(reader: &mut BufReader<TcpStream>) -> String {
    let mut line = String::new();
    reader.read_line(&mut line).unwrap();
    line.trim_end_matches(['\r', '\n']).to_string()
}

#[test]
fn lsm_server_reads_writes_deletes_and_compacts() {
    let dir = temp_db_dir();
    let server = LsmServer::bind("127.0.0.1:0", &dir).unwrap();
    let addr = server.local_addr().unwrap();
    let shutdown = server.shutdown_handle();
    let handle = thread::spawn(move || server.run());

    let mut stream = TcpStream::connect(addr).unwrap();
    let mut reader = BufReader::new(stream.try_clone().unwrap());

    send(&mut stream, "PING");
    assert_eq!(read_line(&mut reader), "PONG");

    send(&mut stream, "SET name Ahmad");
    assert_eq!(read_line(&mut reader), "OK");

    send(&mut stream, "GET name");
    assert_eq!(read_line(&mut reader), "VALUE Ahmad");

    send(&mut stream, "SET greeting hello world");
    assert_eq!(read_line(&mut reader), "OK");

    send(&mut stream, "GET greeting");
    assert_eq!(read_line(&mut reader), "VALUE hello world");

    send(&mut stream, "SET a 1");
    assert_eq!(read_line(&mut reader), "OK");
    send(&mut stream, "SET b 2");
    assert_eq!(read_line(&mut reader), "OK");
    send(&mut stream, "FLUSH");
    assert_eq!(read_line(&mut reader), "OK");

    send(&mut stream, "SET c 3");
    assert_eq!(read_line(&mut reader), "OK");
    send(&mut stream, "FLUSH");
    assert_eq!(read_line(&mut reader), "OK");

    send(&mut stream, "COMPACT");
    assert_eq!(read_line(&mut reader), "OK");

    send(&mut stream, "STATS");
    assert_eq!(read_line(&mut reader), "STATS memtable=0 sstables=1 l0=0");

    send(&mut stream, "GET a");
    assert_eq!(read_line(&mut reader), "VALUE 1");
    send(&mut stream, "GET b");
    assert_eq!(read_line(&mut reader), "VALUE 2");
    send(&mut stream, "GET c");
    assert_eq!(read_line(&mut reader), "VALUE 3");

    send(&mut stream, "DEL name");
    assert_eq!(read_line(&mut reader), "OK");

    send(&mut stream, "GET name");
    assert_eq!(read_line(&mut reader), "NOT_FOUND");

    send(&mut stream, "QUIT");
    assert_eq!(read_line(&mut reader), "BYE");

    drop(reader);
    drop(stream);

    shutdown.shutdown();
    handle.join().unwrap().unwrap();

    cleanup(&dir);
}

#[test]
fn lsm_server_data_survives_restart() {
    let dir = temp_db_dir();

    {
        let server = LsmServer::bind("127.0.0.1:0", &dir).unwrap();
        let addr = server.local_addr().unwrap();
        let shutdown = server.shutdown_handle();
        let handle = thread::spawn(move || server.run());

        let mut stream = TcpStream::connect(addr).unwrap();
        let mut reader = BufReader::new(stream.try_clone().unwrap());

        send(&mut stream, "SET persistent Ahmad");
        assert_eq!(read_line(&mut reader), "OK");
        send(&mut stream, "FLUSH");
        assert_eq!(read_line(&mut reader), "OK");

        send(&mut stream, "SET volatile value");
        assert_eq!(read_line(&mut reader), "OK");

        send(&mut stream, "QUIT");
        assert_eq!(read_line(&mut reader), "BYE");

        drop(reader);
        drop(stream);

        shutdown.shutdown();
        handle.join().unwrap().unwrap();
    }

    {
        let server = LsmServer::bind("127.0.0.1:0", &dir).unwrap();
        let addr = server.local_addr().unwrap();
        let shutdown = server.shutdown_handle();
        let handle = thread::spawn(move || server.run());

        let mut stream = TcpStream::connect(addr).unwrap();
        let mut reader = BufReader::new(stream.try_clone().unwrap());

        send(&mut stream, "GET persistent");
        assert_eq!(read_line(&mut reader), "VALUE Ahmad");

        send(&mut stream, "GET volatile");
        assert_eq!(read_line(&mut reader), "VALUE value");

        send(&mut stream, "QUIT");
        assert_eq!(read_line(&mut reader), "BYE");

        drop(reader);
        drop(stream);

        shutdown.shutdown();
        handle.join().unwrap().unwrap();
    }

    cleanup(&dir);
}

#[test]
fn lsm_server_reports_errors_and_keeps_connection_open() {
    let dir = temp_db_dir();
    let server = LsmServer::bind("127.0.0.1:0", &dir).unwrap();
    let addr = server.local_addr().unwrap();
    let shutdown = server.shutdown_handle();
    let handle = thread::spawn(move || server.run());

    let mut stream = TcpStream::connect(addr).unwrap();
    let mut reader = BufReader::new(stream.try_clone().unwrap());

    send(&mut stream, "GET");
    assert!(read_line(&mut reader).starts_with("ERROR"));

    send(&mut stream, "SET only-key");
    assert!(read_line(&mut reader).starts_with("ERROR"));

    send(&mut stream, "DEL");
    assert!(read_line(&mut reader).starts_with("ERROR"));

    send(&mut stream, "NOPE");
    assert!(read_line(&mut reader).starts_with("ERROR"));

    send(&mut stream, "PING");
    assert_eq!(read_line(&mut reader), "PONG");

    send(&mut stream, "QUIT");
    assert_eq!(read_line(&mut reader), "BYE");

    drop(reader);
    drop(stream);

    shutdown.shutdown();
    handle.join().unwrap().unwrap();

    cleanup(&dir);
}
