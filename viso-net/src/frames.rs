//! A WebSocket client's wire format: the opening handshake, and frames
//! masked as a client masks them, for a platform whose own stack speaks
//! none.

// Built for its tests elsewhere.
#![cfg_attr(not(target_os = "android"), allow(dead_code))]

use std::collections::hash_map::RandomState;
use std::hash::BuildHasher;
use std::sync::atomic::{AtomicU64, Ordering};

use crate::socket::refused;
use crate::{Error, Headers, Request};

pub(crate) const CONTINUATION: u8 = 0x0;
pub(crate) const TEXT: u8 = 0x1;
pub(crate) const BINARY: u8 = 0x2;
pub(crate) const CLOSE: u8 = 0x8;
pub(crate) const PING: u8 = 0x9;
pub(crate) const PONG: u8 = 0xa;

/// Where a WebSocket's URL leads.
pub(crate) struct Target {
    pub(crate) secure: bool,
    pub(crate) host: String,
    pub(crate) port: u16,
    /// The `Host` field, the port with it where not the scheme's own.
    pub(crate) authority: String,
    /// The path with the query.
    pub(crate) path: String,
}

pub(crate) fn target(url: &str) -> Result<Target, Error> {
    let bad = || Error::Url(format!("{url:?} is not a WebSocket URL"));
    let (scheme, rest) = url.split_once("://").ok_or_else(bad)?;
    let secure = match scheme.to_ascii_lowercase().as_str() {
        "wss" => true,
        "ws" => false,
        _ => return Err(bad()),
    };
    let rest = rest.split('#').next().unwrap_or(rest);
    let at = rest.find(['/', '?']).unwrap_or(rest.len());
    let (authority, path) = rest.split_at(at);
    let authority = authority.rsplit('@').next().unwrap_or(authority);
    let path = match path {
        "" => "/".to_owned(),
        p if p.starts_with('?') => format!("/{p}"),
        p => p.to_owned(),
    };
    let (host, port) = match authority.rsplit_once(':') {
        Some((host, port)) if !port.contains(']') => {
            (host, Some(port.parse::<u16>().map_err(|_| bad())?))
        }
        _ => (authority, None),
    };
    if host.is_empty() {
        return Err(bad());
    }
    let port = port.unwrap_or(if secure { 443 } else { 80 });
    let shown = if port == if secure { 443 } else { 80 } {
        host.to_owned()
    } else {
        format!("{host}:{port}")
    };
    Ok(Target {
        secure,
        host: host
            .trim_start_matches('[')
            .trim_end_matches(']')
            .to_owned(),
        port,
        authority: shown,
        path,
    })
}

/// Random bytes, from keys the process draws from the system.
fn random() -> u64 {
    static COUNT: AtomicU64 = AtomicU64::new(0);
    static KEYS: std::sync::OnceLock<RandomState> = std::sync::OnceLock::new();
    KEYS.get_or_init(RandomState::new)
        .hash_one(COUNT.fetch_add(1, Ordering::Relaxed))
}

/// A client's frame: `payload` masked, under `opcode`, whole.
pub(crate) fn frame(opcode: u8, payload: &[u8]) -> Vec<u8> {
    let mut frame = Vec::with_capacity(payload.len() + 14);
    frame.push(0x80 | opcode);
    match payload.len() {
        n if n < 126 => frame.push(0x80 | n as u8),
        n if n < 65536 => {
            frame.push(0x80 | 126);
            frame.extend_from_slice(&(n as u16).to_be_bytes());
        }
        n => {
            frame.push(0x80 | 127);
            frame.extend_from_slice(&(n as u64).to_be_bytes());
        }
    }
    let mask = (random() as u32).to_ne_bytes();
    frame.extend_from_slice(&mask);
    frame.extend(payload.iter().enumerate().map(|(i, b)| b ^ mask[i % 4]));
    frame
}

/// A close's payload: its code and reason, the reason cut to fit.
pub(crate) fn close_payload(code: u16, reason: &str) -> Vec<u8> {
    let mut payload = code.to_be_bytes().to_vec();
    let mut end = reason.len().min(123);
    while !reason.is_char_boundary(end) {
        end -= 1;
    }
    payload.extend_from_slice(&reason.as_bytes()[..end]);
    payload
}

/// The server's answer to the handshake: the protocol it chose, or why it
/// was not taken.
pub(crate) fn answer(head: &str, accept: &str) -> Result<Option<String>, Error> {
    let mut lines = head.split("\r\n");
    let status: u16 = lines
        .next()
        .and_then(|line| line.split_whitespace().nth(1))
        .and_then(|s| s.parse().ok())
        .unwrap_or(0);
    let fields: Headers = lines
        .filter_map(|line| line.split_once(':'))
        .map(|(name, value)| (name.trim().to_owned(), value.trim().to_owned()))
        .collect();
    if status != 101 {
        return Err(refused(status, fields));
    }
    let upgraded = fields
        .get("upgrade")
        .is_some_and(|u| u.eq_ignore_ascii_case("websocket"));
    if !upgraded || fields.get("sec-websocket-accept") != Some(accept) {
        return Err(Error::Platform(
            "the server did not take the WebSocket".into(),
        ));
    }
    Ok(fields.get("sec-websocket-protocol").map(str::to_owned))
}

/// The next whole frame in `incoming`, taken out: whether it ends its
/// message, its opcode, its payload.
pub(crate) fn next_frame(incoming: &mut Vec<u8>) -> Result<Option<(bool, u8, Vec<u8>)>, Error> {
    let [first, second, ..] = incoming[..] else {
        return Ok(None);
    };
    if second & 0x80 != 0 {
        return Err(Error::Platform("the server masked a frame".into()));
    }
    let (length, at) = match second & 0x7f {
        126 if incoming.len() >= 4 => (u16::from_be_bytes([incoming[2], incoming[3]]) as u64, 4),
        127 if incoming.len() >= 10 => {
            let mut n = [0u8; 8];
            n.copy_from_slice(&incoming[2..10]);
            (u64::from_be_bytes(n), 10)
        }
        126 | 127 => return Ok(None),
        n => (n as u64, 2),
    };
    let Ok(length) = usize::try_from(length) else {
        return Err(Error::Platform("a frame too big for memory".into()));
    };
    if incoming.len() < at + length {
        // Room for the rest, at once.
        incoming.reserve(at + length - incoming.len());
        return Ok(None);
    }
    let payload = incoming[at..at + length].to_vec();
    incoming.drain(..at + length);
    Ok(Some((first & 0x80 != 0, first & 0x0f, payload)))
}

/// The handshake's request, and the accept its answer must carry.
pub(crate) fn opening(
    target: &Target,
    request: &Request,
    protocols: &[String],
    cookies: Option<String>,
) -> (Vec<u8>, String) {
    let mut nonce = [0u8; 16];
    nonce[..8].copy_from_slice(&random().to_ne_bytes());
    nonce[8..].copy_from_slice(&random().to_ne_bytes());
    let key = base64(&nonce);
    let accept = base64(&sha1(
        format!("{key}258EAFA5-E914-47DA-95CA-C5AB0DC85B11").as_bytes(),
    ));
    let mut head = format!(
        "GET {} HTTP/1.1\r\nHost: {}\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: {key}\r\nSec-WebSocket-Version: 13\r\n",
        target.path, target.authority
    );
    if !protocols.is_empty() {
        head.push_str(&format!(
            "Sec-WebSocket-Protocol: {}\r\n",
            protocols.join(", ")
        ));
    }
    let own = |name: &str| request.headers.contains(name);
    if let Some(cookies) = cookies.filter(|_| !own("cookie")) {
        head.push_str(&format!("Cookie: {cookies}\r\n"));
    }
    for (name, value) in request.headers.iter() {
        let reserved = [
            "host",
            "upgrade",
            "connection",
            "sec-websocket-key",
            "sec-websocket-version",
        ];
        if !reserved.iter().any(|r| name.eq_ignore_ascii_case(r)) {
            head.push_str(&format!("{name}: {value}").replace(['\r', '\n'], ""));
            head.push_str("\r\n");
        }
    }
    head.push_str("\r\n");
    (head.into_bytes(), accept)
}

fn sha1(input: &[u8]) -> [u8; 20] {
    let mut h: [u32; 5] = [0x67452301, 0xEFCDAB89, 0x98BADCFE, 0x10325476, 0xC3D2E1F0];
    let mut data = input.to_vec();
    data.push(0x80);
    while data.len() % 64 != 56 {
        data.push(0);
    }
    data.extend_from_slice(&((input.len() as u64) * 8).to_be_bytes());
    for block in data.chunks(64) {
        let mut w = [0u32; 80];
        for (i, word) in block.chunks(4).enumerate() {
            w[i] = u32::from_be_bytes([word[0], word[1], word[2], word[3]]);
        }
        for i in 16..80 {
            w[i] = (w[i - 3] ^ w[i - 8] ^ w[i - 14] ^ w[i - 16]).rotate_left(1);
        }
        let [mut a, mut b, mut c, mut d, mut e] = h;
        for (i, &word) in w.iter().enumerate() {
            let (f, k) = match i {
                0..=19 => ((b & c) | (!b & d), 0x5A827999),
                20..=39 => (b ^ c ^ d, 0x6ED9EBA1),
                40..=59 => ((b & c) | (b & d) | (c & d), 0x8F1BBCDC),
                _ => (b ^ c ^ d, 0xCA62C1D6),
            };
            let t = a
                .rotate_left(5)
                .wrapping_add(f)
                .wrapping_add(e)
                .wrapping_add(k)
                .wrapping_add(word);
            (e, d, c, b, a) = (d, c, b.rotate_left(30), a, t);
        }
        for (x, y) in h.iter_mut().zip([a, b, c, d, e]) {
            *x = x.wrapping_add(y);
        }
    }
    let mut out = [0u8; 20];
    for (i, word) in h.iter().enumerate() {
        out[4 * i..4 * i + 4].copy_from_slice(&word.to_be_bytes());
    }
    out
}

fn base64(bytes: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let n = (u32::from(chunk[0]) << 16)
            | (u32::from(*chunk.get(1).unwrap_or(&0)) << 8)
            | u32::from(*chunk.get(2).unwrap_or(&0));
        for i in 0..4 {
            out.push(if i <= chunk.len() {
                TABLE[(n >> (18 - 6 * i) & 63) as usize] as char
            } else {
                '='
            });
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_handshake_and_frames_are_as_the_protocol_has_them() {
        assert_eq!(
            base64(&sha1(
                b"dGhlIHNhbXBsZSBub25jZQ==258EAFA5-E914-47DA-95CA-C5AB0DC85B11"
            )),
            "s3pPLMBiTxaQ9kYGzzhZRbK+xOo="
        );
        let t = target("wss://[::1]:8443/a?b=1#c").unwrap();
        assert_eq!(
            (
                t.secure,
                t.host.as_str(),
                t.port,
                t.authority.as_str(),
                t.path.as_str()
            ),
            (true, "::1", 8443, "[::1]:8443", "/a?b=1")
        );
        let t = target("ws://h?x").unwrap();
        assert_eq!(
            (t.port, t.authority.as_str(), t.path.as_str()),
            (80, "h", "/?x")
        );
        let sent = frame(TEXT, b"hi");
        assert_eq!(sent.len(), 2 + 4 + 2);
        assert_eq!(sent[..2], [0x81, 0x82]);
        assert_eq!([sent[6] ^ sent[2], sent[7] ^ sent[3]], *b"hi");
        let mut incoming = vec![0x01, 0x02, b'a', b'b', 0x80, 0x01, b'c'];
        assert_eq!(
            next_frame(&mut incoming).unwrap(),
            Some((false, TEXT, b"ab".to_vec()))
        );
        assert_eq!(
            next_frame(&mut incoming).unwrap(),
            Some((true, CONTINUATION, b"c".to_vec()))
        );
        assert_eq!(next_frame(&mut incoming).unwrap(), None);
        let mut big = vec![0x82, 126, 0x01, 0x00];
        assert_eq!(next_frame(&mut big).unwrap(), None);
        big.extend(std::iter::repeat_n(7, 256));
        assert_eq!(next_frame(&mut big).unwrap().map(|f| f.2.len()), Some(256));
        assert_eq!(close_payload(1000, "é".repeat(100).as_str()).len(), 2 + 122);
        let request = Request {
            method: crate::Method::Get,
            url: "ws://h:81/p".into(),
            headers: [("X-One".to_owned(), "1".to_owned())].into_iter().collect(),
            body: crate::Body::Empty,
            timeout: None,
            read_timeout: None,
            redirects: 0,
        };
        let t = target(&request.url).unwrap();
        let (sent, accept) = opening(&t, &request, &["chat".into()], Some("a=1".into()));
        let sent = String::from_utf8(sent).unwrap();
        assert!(
            sent.starts_with("GET /p HTTP/1.1\r\nHost: h:81\r\n"),
            "{sent}"
        );
        assert!(
            sent.contains("\r\nSec-WebSocket-Protocol: chat\r\nCookie: a=1\r\nX-One: 1\r\n\r\n")
        );
        let key = sent
            .split("Sec-WebSocket-Key: ")
            .nth(1)
            .unwrap()
            .split("\r\n")
            .next()
            .unwrap();
        assert_eq!(
            accept,
            base64(&sha1(
                format!("{key}258EAFA5-E914-47DA-95CA-C5AB0DC85B11").as_bytes()
            ))
        );
        let head = format!(
            "HTTP/1.1 101 Switching\r\nUpgrade: websocket\r\nSec-WebSocket-Accept: {accept}\r\nSec-WebSocket-Protocol: chat"
        );
        assert_eq!(answer(&head, &accept).unwrap().as_deref(), Some("chat"));
        assert!(matches!(answer(&head, "other"), Err(Error::Platform(_))));
        assert!(
            matches!(answer("HTTP/1.1 404 No", &accept), Err(Error::Status(r)) if r.status() == 404)
        );
    }
}
