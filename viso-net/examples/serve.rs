//! The live tests' server on a port of the host's, for a device to reach:
//! `cargo run --example serve -- 0.0.0.0:8711`.

#[path = "../tests/server/mod.rs"]
mod server;

fn main() {
    let address = std::env::args()
        .nth(1)
        .unwrap_or_else(|| "127.0.0.1:8711".into());
    let listener = std::net::TcpListener::bind(&address).expect("the address is free");
    println!("serving on {address}");
    server::run(listener);
}
