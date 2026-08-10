//! The test server: echoes, statuses, redirects (to another origin too), a
//! slow body, a big one, one that never answers, a WebSocket; open to a
//! page of any origin, as CORS asks.

/// What lets a page of any origin read the answers.
const OPEN: &str = "Access-Control-Allow-Origin: *\r\nAccess-Control-Expose-Headers: *\r\n";

mod socket;

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::time::Duration;

/// The byte at `i` of a big body.
pub fn pattern(i: usize) -> u8 {
    (i * 7 + i / 251) as u8
}

/// Serves each connection on `listener` on a thread of its own.
pub fn run(listener: TcpListener) {
    for stream in listener.incoming().flatten() {
        std::thread::spawn(move || {
            let _ = serve(stream);
        });
    }
}

fn serve(stream: TcpStream) -> std::io::Result<()> {
    let mut reader = BufReader::new(stream.try_clone()?);
    let mut stream = stream;
    let mut line = String::new();
    reader.read_line(&mut line)?;
    let mut parts = line.split_whitespace();
    let method = parts.next().unwrap_or("").to_owned();
    let path = parts.next().unwrap_or("/").to_owned();
    let mut headers = Vec::new();
    loop {
        let mut line = String::new();
        reader.read_line(&mut line)?;
        let line = line.trim_end();
        if line.is_empty() {
            break;
        }
        if let Some((name, value)) = line.split_once(':') {
            headers.push((name.trim().to_ascii_lowercase(), value.trim().to_owned()));
        }
    }
    let length: usize = headers
        .iter()
        .find(|(n, _)| n == "content-length")
        .and_then(|(_, v)| v.parse().ok())
        .unwrap_or(0);
    let mut body = vec![0; length];
    reader.read_exact(&mut body)?;
    let reply = |stream: &mut TcpStream, status: &str, extra: &str, body: &[u8]| {
        write!(
            stream,
            "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n{OPEN}{extra}\r\n",
            body.len()
        )?;
        stream.write_all(body)
    };
    let segments: Vec<&str> = path.trim_start_matches('/').split('/').collect();
    match segments.as_slice() {
        _ if method == "OPTIONS" => reply(
            &mut stream,
            "204 No Content",
            "Access-Control-Allow-Methods: *\r\nAccess-Control-Allow-Headers: *, Authorization\r\n",
            b"",
        ),
        // A WebSocket, the first protocol offered chosen.
        ["ws"] => {
            let field = |name: &str| {
                headers
                    .iter()
                    .find(|(n, _)| n == name)
                    .map(|(_, v)| v.clone())
            };
            let key = field("sec-websocket-key").unwrap_or_default();
            let protocol = field("sec-websocket-protocol")
                .and_then(|p| p.split(',').next().map(|p| p.trim().to_owned()))
                .map(|p| format!("Sec-WebSocket-Protocol: {p}\r\n"))
                .unwrap_or_default();
            write!(
                stream,
                "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {}\r\n{protocol}\r\n",
                socket::accept(&key)
            )?;
            socket::serve(&mut reader, &mut stream)
        }
        ["echo"] => {
            let mut text = format!("{method}\n");
            let told = |n: &str| n.starts_with("x-") || n == "authorization";
            for (name, value) in headers.iter().filter(|(n, _)| told(n)) {
                text.push_str(&format!("{name}: {value}\n"));
            }
            text.push('\n');
            let mut out = text.into_bytes();
            out.extend_from_slice(&body);
            reply(&mut stream, "200 OK", "Content-Type: text/plain\r\n", &out)
        }
        // To the rest of the path, here or on `localhost`, another origin;
        // `keep` asks for the same method and body again.
        ["to" | "away" | "keep", rest @ ..] => {
            let host = match segments[0] {
                "away" => format!("http://localhost:{}", stream.local_addr()?.port()),
                _ => String::new(),
            };
            let status = match segments[0] {
                "keep" => "307 Temporary Redirect",
                _ => "302 Found",
            };
            let location = format!("Location: {host}/{}\r\n", rest.join("/"));
            reply(&mut stream, status, &location, b"")
        }
        ["status", code] => reply(&mut stream, &format!("{code} Status"), "", code.as_bytes()),
        ["redirect", "0"] => reply(&mut stream, "200 OK", "", b"landed"),
        ["redirect", n] => {
            let next = n.parse::<u32>().unwrap_or(1) - 1;
            reply(
                &mut stream,
                "302 Found",
                &format!("Location: /redirect/{next}\r\n"),
                b"",
            )
        }
        // Typed: URLSession holds back an untyped body's first 512 bytes.
        ["slow"] => {
            write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Type: application/x-ndjson\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n{OPEN}\r\n"
            )?;
            for part in ["one,", "two,", "three"] {
                write!(stream, "{:x}\r\n{part}\r\n", part.len())?;
                stream.flush()?;
                std::thread::sleep(Duration::from_millis(150));
            }
            write!(stream, "0\r\n\r\n")
        }
        ["big", megabytes] => {
            let size = megabytes.parse::<usize>().unwrap_or(1) << 20;
            write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Length: {size}\r\nContent-Type: application/octet-stream\r\nConnection: close\r\n{OPEN}\r\n"
            )?;
            let block: Vec<u8> = (0..size).map(pattern).collect();
            stream.write_all(&block)
        }
        ["hang"] => {
            std::thread::sleep(Duration::from_secs(10));
            Ok(())
        }
        _ => reply(&mut stream, "404 Not Found", "", b""),
    }
}
