use std::error::Error;
use std::fs;
use std::io::Write;
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

use mini_lsm::db::Db;

fn main() -> Result<(), Box<dyn Error>> {
    let dir = demo_dir()?;

    println!("mini-LSM: Bitcask-style append-only store");
    println!("=========================================");
    println!("database: {}", dir.display());
    println!();

    // 1. Write a handful of records and read them back through the index.
    {
        let mut db = Db::open(&dir)?;
        println!("1) Write and read");

        db.insert(b"name", b"Ahmad")?;
        db.insert(b"language", b"Rust")?;
        db.insert(b"project", b"mini-LSM")?;

        print_value(&mut db, b"name")?;
        print_value(&mut db, b"language")?;
        print_value(&mut db, b"project")?;
        print_value(&mut db, b"missing")?;
    }
    // The Db is dropped here: the in-memory index is gone.

    // 2. Reopening rebuilds the index by scanning the WAL.
    {
        let mut db = Db::open(&dir)?;
        println!("\n2) Reopen: index rebuilt from the WAL");

        print_value(&mut db, b"name")?;
        print_value(&mut db, b"language")?;
        print_value(&mut db, b"project")?;

        // 3. Appending a newer record for the same key wins.
        println!("\n3) Overwrite: the latest record wins");
        db.insert(b"name", b"Ali")?;
        print_value(&mut db, b"name")?;
    }

    // 4. Simulate a torn write by appending garbage, then reopen.
    let wal = dir.join("000001.log");
    let valid_len = fs::metadata(&wal)?.len();

    {
        let mut file = fs::OpenOptions::new().append(true).open(&wal)?;
        file.write_all(&[0xDE, 0xAD, 0xBE])?;
        file.sync_all()?;
    }

    println!("\n4) Crash simulation: appended 3 junk bytes to the WAL");

    {
        let mut db = Db::open(&dir)?;
        println!("   reopened after the torn tail:");

        print_value(&mut db, b"name")?;

        let recovered_len = fs::metadata(&wal)?.len();
        println!(
            "   WAL truncated from {} to {} bytes",
            valid_len + 3,
            recovered_len
        );
    }

    fs::remove_dir_all(&dir)?;
    println!("\nDemo database removed. Done.");

    Ok(())
}

fn print_value(db: &mut Db, key: &[u8]) -> Result<(), Box<dyn Error>> {
    let label = String::from_utf8_lossy(key);

    match db.read(key)? {
        Some(value) => println!("   get({label:?}) = {:?}", String::from_utf8_lossy(&value)),
        None => println!("   get({label:?}) = <missing>"),
    }

    Ok(())
}

fn demo_dir() -> Result<PathBuf, Box<dyn Error>> {
    let nanos = SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos();

    Ok(std::env::temp_dir().join(format!("mini-lsm-demo-{}-{nanos}", std::process::id())))
}
