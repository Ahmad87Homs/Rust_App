use std::error::Error;

use mini_lsm::server::Server;

fn main() -> Result<(), Box<dyn Error>> {
    let mut args = std::env::args().skip(1);
    let addr = args.next().unwrap_or_else(|| "127.0.0.1:7878".to_string());
    let dir = args.next().unwrap_or_else(|| "data".to_string());

    let server = Server::bind(&addr, &dir)?;

    println!("mini-LSM server listening on {}", server.local_addr()?);
    println!("database directory: {dir}");
    println!("commands: PING, SET <key> <value>, GET <key>, COMPACT, QUIT");

    server.run()?;

    Ok(())
}
