use std::error::Error;
use std::io::{self, BufRead, Write};

use mini_lsm::lsm::LsmDb;

fn main() -> Result<(), Box<dyn Error>> {
    let dir = std::env::args()
        .nth(1)
        .unwrap_or_else(|| "lsm-data".to_string());
    let mut db = LsmDb::open(&dir)?;

    let stdin = io::stdin();
    let mut stdout = io::stdout().lock();

    for line in stdin.lock().lines() {
        let line = line?;
        let (response, quit) = execute(&line, &mut db);

        writeln!(stdout, "{response}")?;
        stdout.flush()?;

        if quit {
            break;
        }
    }

    Ok(())
}

fn execute(line: &str, db: &mut LsmDb) -> (String, bool) {
    let mut parts = line.splitn(3, ' ');
    let command = parts.next().unwrap_or_default().to_ascii_uppercase();

    match command.as_str() {
        "" => ("ERROR empty command".to_string(), false),
        "PING" => ("PONG".to_string(), false),
        "PUT" => {
            let Some(key) = parts.next() else {
                return ("ERROR PUT requires a key".to_string(), false);
            };
            let Some(value) = parts.next() else {
                return ("ERROR PUT requires a value".to_string(), false);
            };

            match db.put(key.as_bytes(), value.as_bytes()) {
                Ok(()) => ("OK".to_string(), false),
                Err(error) => (format!("ERROR {error}"), false),
            }
        }
        "GET" => {
            let Some(key) = parts.next() else {
                return ("ERROR GET requires a key".to_string(), false);
            };

            match db.get(key.as_bytes()) {
                Ok(Some(value)) => (format!("VALUE {}", String::from_utf8_lossy(&value)), false),
                Ok(None) => ("NOT_FOUND".to_string(), false),
                Err(error) => (format!("ERROR {error}"), false),
            }
        }
        "DEL" => {
            let Some(key) = parts.next() else {
                return ("ERROR DEL requires a key".to_string(), false);
            };

            match db.delete(key.as_bytes()) {
                Ok(()) => ("OK".to_string(), false),
                Err(error) => (format!("ERROR {error}"), false),
            }
        }
        "SCAN" => {
            let start = parts.next().filter(|value| !value.is_empty());
            let end = parts.next().filter(|value| !value.is_empty());

            match db.scan(start.map(str::as_bytes), end.map(str::as_bytes)) {
                Ok(entries) => {
                    let mut response = String::new();

                    for (key, value) in entries {
                        response.push_str("ENTRY ");
                        response.push_str(&String::from_utf8_lossy(&key));
                        response.push(' ');
                        response.push_str(&String::from_utf8_lossy(&value));
                        response.push('\n');
                    }

                    response.push_str("END");

                    (response, false)
                }
                Err(error) => (format!("ERROR {error}"), false),
            }
        }
        "FLUSH" => match db.flush() {
            Ok(_) => ("OK".to_string(), false),
            Err(error) => (format!("ERROR {error}"), false),
        },
        "COMPACT" => match db.compact() {
            Ok(_) => ("OK".to_string(), false),
            Err(error) => (format!("ERROR {error}"), false),
        },
        "STATS" => (
            format!(
                "STATS memtable={} sstables={} l0={}",
                db.memtable_len(),
                db.sstable_count(),
                db.l0_count()
            ),
            false,
        ),
        "QUIT" => ("BYE".to_string(), true),
        _ => (format!("ERROR unknown command: {command}"), false),
    }
}
