//! The test server's WebSocket: echoes each message; `close` has it close
//! with 4000, `many N` sends N numbered messages, a ping is answered.

use std::io::{BufReader, Read, Write};
use std::net::TcpStream;

/// The handshake's answer to `key`.
pub fn accept(key: &str) -> String {
    let mut input = key.as_bytes().to_vec();
    input.extend_from_slice(b"258EAFA5-E914-47DA-95CA-C5AB0DC85B11");
    base64(&sha1(&input))
}

/// Serves the socket on `stream` once the handshake went.
pub fn serve(reader: &mut BufReader<TcpStream>, stream: &mut TcpStream) -> std::io::Result<()> {
    let mut message = Vec::new();
    let mut text = false;
    // Whether the server's close went, so the client's ends it.
    let mut closing = false;
    loop {
        let (fin, opcode, payload) = read_frame(reader)?;
        match opcode {
            0x0..=0x2 => {
                if opcode != 0 {
                    text = opcode == 1;
                    message.clear();
                }
                message.extend_from_slice(&payload);
                if !fin {
                    continue;
                }
                let said = String::from_utf8_lossy(&message).into_owned();
                if text && said == "close" {
                    let mut body = 4000u16.to_be_bytes().to_vec();
                    body.extend_from_slice(b"asked");
                    write_frame(stream, 0x8, &body)?;
                    closing = true;
                } else if let Some(n) = said.strip_prefix("many ").filter(|_| text) {
                    for i in 0..n.parse::<usize>().unwrap_or(0) {
                        write_frame(
                            stream,
                            0x1,
                            format!("{i:08} {}", "x".repeat(1000)).as_bytes(),
                        )?;
                    }
                } else {
                    write_frame(stream, if text { 0x1 } else { 0x2 }, &message)?;
                }
            }
            0x8 => {
                if !closing {
                    write_frame(stream, 0x8, &payload)?;
                }
                return Ok(());
            }
            0x9 => write_frame(stream, 0xA, &payload)?,
            _ => {}
        }
    }
}

fn read_frame(reader: &mut impl Read) -> std::io::Result<(bool, u8, Vec<u8>)> {
    let mut head = [0u8; 2];
    reader.read_exact(&mut head)?;
    let mut length = u64::from(head[1] & 0x7f);
    if length == 126 {
        let mut n = [0u8; 2];
        reader.read_exact(&mut n)?;
        length = u64::from(u16::from_be_bytes(n));
    } else if length == 127 {
        let mut n = [0u8; 8];
        reader.read_exact(&mut n)?;
        length = u64::from_be_bytes(n);
    }
    let mut mask = [0u8; 4];
    if head[1] & 0x80 != 0 {
        reader.read_exact(&mut mask)?;
    }
    let mut payload = vec![0u8; length as usize];
    reader.read_exact(&mut payload)?;
    for (i, byte) in payload.iter_mut().enumerate() {
        *byte ^= mask[i % 4];
    }
    Ok((head[0] & 0x80 != 0, head[0] & 0x0f, payload))
}

fn write_frame(stream: &mut impl Write, opcode: u8, payload: &[u8]) -> std::io::Result<()> {
    let mut frame = vec![0x80 | opcode];
    match payload.len() {
        n if n < 126 => frame.push(n as u8),
        n if n < 65536 => {
            frame.push(126);
            frame.extend_from_slice(&(n as u16).to_be_bytes());
        }
        n => {
            frame.push(127);
            frame.extend_from_slice(&(n as u64).to_be_bytes());
        }
    }
    frame.extend_from_slice(payload);
    stream.write_all(&frame)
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
        for i in 0..16 {
            w[i] = u32::from_be_bytes([
                block[4 * i],
                block[4 * i + 1],
                block[4 * i + 2],
                block[4 * i + 3],
            ]);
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
            e = d;
            d = c;
            c = b.rotate_left(30);
            b = a;
            a = t;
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
    let mut out = String::new();
    for chunk in bytes.chunks(3) {
        let n = (u32::from(chunk[0]) << 16)
            | (u32::from(*chunk.get(1).unwrap_or(&0)) << 8)
            | u32::from(*chunk.get(2).unwrap_or(&0));
        for i in 0..4 {
            if i <= chunk.len() {
                out.push(TABLE[(n >> (18 - 6 * i) & 63) as usize] as char);
            } else {
                out.push('=');
            }
        }
    }
    out
}
