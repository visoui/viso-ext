//! HTTP/3 as much as a WebTransport client needs: variable-length
//! integers, frames, the settings, the CONNECT request and its answer in
//! QPACK without the dynamic table, capsules, and the codes streams are
//! reset with.

use std::sync::OnceLock;

use super::tables::{HUFFMAN, STATIC};

pub(super) const FRAME_DATA: u64 = 0x00;
pub(super) const FRAME_HEADERS: u64 = 0x01;
pub(super) const FRAME_SETTINGS: u64 = 0x04;

pub(super) const STREAM_CONTROL: u64 = 0x00;
pub(super) const STREAM_QPACK_ENCODER: u64 = 0x02;
pub(super) const STREAM_QPACK_DECODER: u64 = 0x03;
/// What opens a WebTransport stream: as a unidirectional stream's type,
/// and as a bidirectional stream's first frame type.
pub(super) const STREAM_WEBTRANSPORT_UNI: u64 = 0x54;
pub(super) const STREAM_WEBTRANSPORT_BIDI: u64 = 0x41;

pub(super) const H3_NO_ERROR: u64 = 0x100;
pub(super) const H3_STREAM_CREATION_ERROR: u64 = 0x103;

const SETTINGS_ENABLE_CONNECT_PROTOCOL: u64 = 0x08;
const SETTINGS_H3_DATAGRAM: u64 = 0x33;
const SETTINGS_H3_DATAGRAM_DRAFT: u64 = 0xff_d277;
const SETTINGS_ENABLE_WEBTRANSPORT: u64 = 0x2b60_3742;
const SETTINGS_WEBTRANSPORT_MAX_SESSIONS_DRAFT: u64 = 0xc671_706a;
const SETTINGS_WEBTRANSPORT_MAX_SESSIONS: u64 = 0x14e9_cd29;

const CAPSULE_CLOSE_SESSION: u64 = 0x2843;
/// The longest close reason a capsule carries.
const REASON_BYTES: usize = 1024;

/// The first and last HTTP/3 codes WebTransport's own codes take.
const FIRST_CODE: u64 = 0x52e4_a40f_a8db;
const LAST_CODE: u64 = 0x52e5_ac98_3162;

/// Appends `value` as a variable-length integer.
pub(super) fn put_varint(out: &mut Vec<u8>, value: u64) {
    match value {
        0..0x40 => out.push(value as u8),
        0x40..0x4000 => out.extend_from_slice(&(value as u16 | 0x4000).to_be_bytes()),
        0x4000..0x4000_0000 => out.extend_from_slice(&(value as u32 | 0x8000_0000).to_be_bytes()),
        _ => out.extend_from_slice(&(value | 0xc000_0000_0000_0000).to_be_bytes()),
    }
}

/// How many bytes the variable-length integer starting with `first` takes.
pub(super) fn varint_len(first: u8) -> usize {
    1 << (first >> 6)
}

/// Takes a variable-length integer off the front of `bytes`.
pub(super) fn get_varint(bytes: &mut &[u8]) -> Option<u64> {
    let len = varint_len(*bytes.first()?);
    let (head, rest) = bytes.split_at_checked(len)?;
    let value = head[1..]
        .iter()
        .fold(u64::from(head[0] & 0x3f), |value, &byte| {
            value << 8 | u64::from(byte)
        });
    *bytes = rest;
    Some(value)
}

/// A frame of `kind` around `payload`.
pub(super) fn frame(kind: u64, payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(payload.len() + 16);
    put_varint(&mut out, kind);
    put_varint(&mut out, payload.len() as u64);
    out.extend_from_slice(payload);
    out
}

/// What a client's control stream opens with: its type, then the
/// settings that ask for WebTransport and datagrams, in the current
/// drafts' ids and the older ones servers still read.
pub(super) fn control_stream() -> Vec<u8> {
    let mut settings = Vec::new();
    for id in [
        SETTINGS_H3_DATAGRAM,
        SETTINGS_H3_DATAGRAM_DRAFT,
        SETTINGS_ENABLE_WEBTRANSPORT,
        SETTINGS_WEBTRANSPORT_MAX_SESSIONS_DRAFT,
        SETTINGS_WEBTRANSPORT_MAX_SESSIONS,
    ] {
        put_varint(&mut settings, id);
        put_varint(&mut settings, 1);
    }
    let mut out = Vec::new();
    put_varint(&mut out, STREAM_CONTROL);
    out.extend(frame(FRAME_SETTINGS, &settings));
    out
}

/// What a server's settings say it takes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct Peer {
    /// Extended CONNECT, which a session opens with.
    pub connect: bool,
    /// WebTransport sessions.
    pub webtransport: bool,
    /// HTTP/3 datagrams.
    pub datagrams: bool,
}

/// What a SETTINGS frame's `payload` says, or `None` where it cannot be read.
pub(super) fn read_settings(mut payload: &[u8]) -> Option<Peer> {
    let mut peer = Peer::default();
    while !payload.is_empty() {
        let id = get_varint(&mut payload)?;
        let value = get_varint(&mut payload)?;
        match id {
            SETTINGS_ENABLE_CONNECT_PROTOCOL => peer.connect = value == 1,
            SETTINGS_H3_DATAGRAM | SETTINGS_H3_DATAGRAM_DRAFT => peer.datagrams |= value == 1,
            SETTINGS_ENABLE_WEBTRANSPORT => peer.webtransport |= value == 1,
            SETTINGS_WEBTRANSPORT_MAX_SESSIONS_DRAFT | SETTINGS_WEBTRANSPORT_MAX_SESSIONS => {
                peer.webtransport |= value > 0
            }
            _ => {}
        }
    }
    Some(peer)
}

/// Appends `value` as an integer behind a `prefix`-bit prefix, the bits
/// above it `flags`.
fn put_int(out: &mut Vec<u8>, flags: u8, prefix: u8, mut value: u64) {
    let max = (1u64 << prefix) - 1;
    if value < max {
        out.push(flags | value as u8);
        return;
    }
    out.push(flags | max as u8);
    value -= max;
    while value >= 0x80 {
        out.push(value as u8 | 0x80);
        value >>= 7;
    }
    out.push(value as u8);
}

/// Takes an integer behind a `prefix`-bit prefix off the front of `bytes`.
fn get_int(bytes: &mut &[u8], prefix: u8) -> Option<u64> {
    let (&first, mut rest) = bytes.split_first()?;
    let max = (1u64 << prefix) - 1;
    let mut value = u64::from(first) & max;
    if value == max {
        let mut shift = 0;
        loop {
            let (&byte, more) = rest.split_first()?;
            rest = more;
            value = value.checked_add(u64::from(byte & 0x7f).checked_shl(shift)?)?;
            if byte & 0x80 == 0 {
                break;
            }
            shift += 7;
            if shift > 56 {
                return None;
            }
        }
    }
    *bytes = rest;
    Some(value)
}

/// Appends `text` as a string literal behind a `prefix`-bit length, the
/// bits above the Huffman flag `flags`; it goes as it is.
fn put_string(out: &mut Vec<u8>, flags: u8, prefix: u8, text: &str) {
    put_int(out, flags, prefix, text.len() as u64);
    out.extend_from_slice(text.as_bytes());
}

/// Takes a string literal behind a `prefix`-bit length, its Huffman flag
/// the bit above, off the front of `bytes`.
fn get_string(bytes: &mut &[u8], prefix: u8) -> Option<String> {
    let huffman = bytes.first()? & (1 << prefix) != 0;
    let len = usize::try_from(get_int(bytes, prefix)?).ok()?;
    let (text, rest) = bytes.split_at_checked(len)?;
    *bytes = rest;
    let text = if huffman {
        unhuffman(text)?
    } else {
        text.to_vec()
    };
    String::from_utf8(text).ok()
}

/// The Huffman code's bytes by code length, each list sorted by code.
fn huffman_by_len() -> &'static [Vec<(u32, u8)>; 31] {
    static BY_LEN: OnceLock<[Vec<(u32, u8)>; 31]> = OnceLock::new();
    BY_LEN.get_or_init(|| {
        let mut by_len: [Vec<(u32, u8)>; 31] = Default::default();
        for (byte, &(code, len)) in HUFFMAN.iter().enumerate() {
            by_len[len as usize].push((code, byte as u8));
        }
        for codes in &mut by_len {
            codes.sort_unstable();
        }
        by_len
    })
}

/// `bytes` Huffman-decoded, or `None` where they are not a code.
fn unhuffman(bytes: &[u8]) -> Option<Vec<u8>> {
    let by_len = huffman_by_len();
    let mut out = Vec::with_capacity(bytes.len() * 8 / 5);
    let (mut code, mut len) = (0u32, 0usize);
    for &byte in bytes {
        for bit in (0..8).rev() {
            code = code << 1 | u32::from(byte >> bit & 1);
            len += 1;
            if len > 30 {
                return None;
            }
            if let Ok(at) = by_len[len].binary_search_by_key(&code, |&(code, _)| code) {
                out.push(by_len[len][at].1);
                (code, len) = (0, 0);
            }
        }
    }
    // What is left pads the last byte: fewer than eight bits, all ones.
    (len < 8 && code == (1 << len) - 1).then_some(out)
}

/// The extended CONNECT that opens a session at `authority` and `path`,
/// carrying `headers`, as a HEADERS frame.
pub(super) fn connect_request(
    authority: &str,
    path: &str,
    headers: &[(String, String)],
) -> Vec<u8> {
    let mut block = vec![0, 0];
    // `:method CONNECT` and `:scheme https`, whole from the static table.
    put_int(&mut block, 0xc0, 6, 15);
    put_int(&mut block, 0xc0, 6, 23);
    // `:authority` and `:path` by their static names.
    put_int(&mut block, 0x50, 4, 0);
    put_string(&mut block, 0, 7, authority);
    put_int(&mut block, 0x50, 4, 1);
    put_string(&mut block, 0, 7, path);
    let mut literal = |name: &str, value: &str| {
        put_string(&mut block, 0x20, 3, name);
        put_string(&mut block, 0, 7, value);
    };
    literal(":protocol", "webtransport");
    literal("sec-webtransport-http3-draft02", "1");
    for (name, value) in headers {
        let name = name.to_ascii_lowercase();
        if !matches!(
            name.as_str(),
            "host" | "connection" | "keep-alive" | "transfer-encoding" | "upgrade" | "te"
        ) && !name.starts_with(':')
        {
            literal(&name, value);
        }
    }
    frame(FRAME_HEADERS, &block)
}

/// The fields of a HEADERS frame's `block`, or `None` where it cannot be
/// read without the dynamic table, which the client offers none of.
pub(super) fn read_fields(mut block: &[u8]) -> Option<Vec<(String, String)>> {
    if get_int(&mut block, 8)? != 0 {
        return None;
    }
    get_int(&mut block, 7)?;
    let mut fields = Vec::new();
    while let Some(&first) = block.first() {
        let field = if first & 0x80 != 0 {
            if first & 0x40 == 0 {
                return None;
            }
            let (name, value) = STATIC.get(usize::try_from(get_int(&mut block, 6)?).ok()?)?;
            (name.to_string(), value.to_string())
        } else if first & 0xc0 == 0x40 {
            if first & 0x10 == 0 {
                return None;
            }
            let (name, _) = STATIC.get(usize::try_from(get_int(&mut block, 4)?).ok()?)?;
            (name.to_string(), get_string(&mut block, 7)?)
        } else if first & 0xe0 == 0x20 {
            let name = get_string(&mut block, 3)?;
            (name, get_string(&mut block, 7)?)
        } else {
            return None;
        };
        fields.push(field);
    }
    Some(fields)
}

/// The capsule that closes a session with `code` and `reason`, in a DATA
/// frame; a reason past the capsule's bound is cut at a character.
pub(super) fn close_capsule(code: u32, reason: &str) -> Vec<u8> {
    let mut end = reason.len().min(REASON_BYTES);
    while !reason.is_char_boundary(end) {
        end -= 1;
    }
    let reason = &reason.as_bytes()[..end];
    let mut capsule = Vec::new();
    put_varint(&mut capsule, CAPSULE_CLOSE_SESSION);
    put_varint(&mut capsule, 4 + reason.len() as u64);
    capsule.extend_from_slice(&code.to_be_bytes());
    capsule.extend_from_slice(reason);
    frame(FRAME_DATA, &capsule)
}

/// Capsules gathered from a CONNECT stream's DATA frames, which may cut
/// them anywhere.
#[derive(Default)]
pub(super) struct Capsules {
    pending: Vec<u8>,
}

impl Capsules {
    /// The longest a capsule may be before the stream is given up.
    const MAX: usize = 64 << 10;

    /// Takes a DATA frame's payload, answering with the close a capsule
    /// carried; `Err` where the capsules cannot be read.
    pub(super) fn feed(&mut self, data: &[u8]) -> Result<Option<(u32, String)>, ()> {
        self.pending.extend_from_slice(data);
        loop {
            let mut rest = &self.pending[..];
            let (Some(kind), Some(len)) = (get_varint(&mut rest), get_varint(&mut rest)) else {
                return self.wait();
            };
            let len = usize::try_from(len).map_err(|_| ())?;
            if len > Self::MAX {
                return Err(());
            }
            let Some(value) = rest.get(..len) else {
                return self.wait();
            };
            if kind == CAPSULE_CLOSE_SESSION {
                let code = value.get(..4).ok_or(())?;
                let code = u32::from_be_bytes(code.try_into().map_err(|_| ())?);
                let reason = String::from_utf8_lossy(&value[4..]).into_owned();
                return Ok(Some((code, reason)));
            }
            let used = self.pending.len() - rest.len() + len;
            self.pending.drain(..used);
        }
    }

    fn wait(&self) -> Result<Option<(u32, String)>, ()> {
        if self.pending.len() > Self::MAX {
            Err(())
        } else {
            Ok(None)
        }
    }
}

/// Whether a connection closed with `code` closed for an HTTP/3 or QPACK
/// failure.
pub(super) fn is_failure(code: u64) -> bool {
    matches!(code, 0x101..=0x110 | 0x200..=0x202)
}

/// The HTTP/3 code a WebTransport stream is reset or stopped with for
/// the app's `code`.
pub(super) fn to_http(code: u32) -> u64 {
    let code = u64::from(code);
    FIRST_CODE + code + code / 0x1e
}

/// The app's code of the HTTP/3 code a stream was reset or stopped with;
/// a code outside WebTransport's range, as some servers send, comes as it
/// is where it fits.
pub(super) fn from_http(code: u64) -> u32 {
    if (FIRST_CODE..=LAST_CODE).contains(&code) && !(code - 0x21).is_multiple_of(0x1f) {
        let shifted = code - FIRST_CODE;
        (shifted - shifted / 0x1f) as u32
    } else {
        u32::try_from(code).unwrap_or(0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn varints_round_trip() {
        for value in [
            0,
            1,
            0x3f,
            0x40,
            0x3fff,
            0x4000,
            0x3fff_ffff,
            0x4000_0000,
            (1 << 62) - 1,
        ] {
            let mut out = Vec::new();
            put_varint(&mut out, value);
            assert_eq!(out.len(), varint_len(out[0]));
            let mut bytes = &out[..];
            assert_eq!(get_varint(&mut bytes), Some(value));
            assert!(bytes.is_empty());
        }
        assert_eq!(get_varint(&mut &[0x40][..]), None);
    }

    #[test]
    fn prefix_integers_round_trip() {
        for prefix in [3, 4, 6, 7, 8] {
            for value in [
                0,
                1,
                6,
                7,
                14,
                15,
                62,
                63,
                126,
                127,
                128,
                254,
                255,
                1337,
                1 << 40,
            ] {
                let mut out = Vec::new();
                put_int(&mut out, 0, prefix, value);
                let mut bytes = &out[..];
                assert_eq!(get_int(&mut bytes, prefix), Some(value), "{prefix} {value}");
                assert!(bytes.is_empty());
            }
        }
        // The example from the HPACK specification: 1337 behind 5 bits.
        let mut out = Vec::new();
        put_int(&mut out, 0, 5, 1337);
        assert_eq!(out, [0x1f, 0x9a, 0x0a]);
    }

    #[test]
    fn huffman_decodes_the_specifications_examples() {
        let www = [
            0xf1, 0xe3, 0xc2, 0xe5, 0xf2, 0x3a, 0x6b, 0xa0, 0xab, 0x90, 0xf4, 0xff,
        ];
        assert_eq!(unhuffman(&www).as_deref(), Some(&b"www.example.com"[..]));
        let no_cache = [0xa8, 0xeb, 0x10, 0x64, 0x9c, 0xbf];
        assert_eq!(unhuffman(&no_cache).as_deref(), Some(&b"no-cache"[..]));
        let status = [0x64, 0x02];
        assert_eq!(unhuffman(&status).as_deref(), Some(&b"302"[..]));
        // Padding of zeros, or of a whole byte, is no code.
        assert_eq!(unhuffman(&[0x00]), None);
        assert_eq!(unhuffman(&[0x64, 0x02, 0xff]), None);
    }

    #[test]
    fn the_request_reads_back() {
        let request = connect_request(
            "example.com:4433",
            "/live?room=7",
            &[
                ("Authorization".into(), "Bearer t".into()),
                ("Host".into(), "x".into()),
            ],
        );
        let mut bytes = &request[..];
        assert_eq!(get_varint(&mut bytes), Some(FRAME_HEADERS));
        assert_eq!(get_varint(&mut bytes), Some(bytes.len() as u64));
        let fields = read_fields(bytes).unwrap();
        let fields: Vec<(&str, &str)> = fields
            .iter()
            .map(|(n, v)| (n.as_str(), v.as_str()))
            .collect();
        assert_eq!(
            fields,
            [
                (":method", "CONNECT"),
                (":scheme", "https"),
                (":authority", "example.com:4433"),
                (":path", "/live?room=7"),
                (":protocol", "webtransport"),
                ("sec-webtransport-http3-draft02", "1"),
                ("authorization", "Bearer t"),
            ]
        );
    }

    #[test]
    fn an_answer_reads_with_huffman_and_static_fields() {
        // `:status 200` indexed, then `server: x` with a static name and a
        // Huffman value, then a literal name.
        let mut block = vec![0, 0];
        put_int(&mut block, 0xc0, 6, 25);
        put_int(&mut block, 0x50, 4, 92);
        block.extend_from_slice(&[0x80 | 2, 0x64, 0x02]);
        put_string(&mut block, 0x20, 3, "x-a");
        put_string(&mut block, 0, 7, "b");
        let fields = read_fields(&block).unwrap();
        assert_eq!(fields[0], (":status".into(), "200".into()));
        assert_eq!(fields[1], ("server".into(), "302".into()));
        assert_eq!(fields[2], ("x-a".into(), "b".into()));
        // A dynamic table reference is refused.
        assert_eq!(read_fields(&[1, 0, 0x80]), None);
        assert_eq!(read_fields(&[0, 0, 0x80 | 1]), None);
    }

    #[test]
    fn settings_read_each_draft() {
        let control = control_stream();
        let mut bytes = &control[..];
        assert_eq!(get_varint(&mut bytes), Some(STREAM_CONTROL));
        assert_eq!(get_varint(&mut bytes), Some(FRAME_SETTINGS));
        let len = get_varint(&mut bytes).unwrap() as usize;
        let peer = read_settings(&bytes[..len]).unwrap();
        assert!(peer.webtransport && peer.datagrams && !peer.connect);

        let mut server = Vec::new();
        for (id, value) in [
            (SETTINGS_ENABLE_CONNECT_PROTOCOL, 1),
            (SETTINGS_H3_DATAGRAM, 1),
            (0x21, 9),
        ] {
            put_varint(&mut server, id);
            put_varint(&mut server, value);
        }
        put_varint(&mut server, SETTINGS_WEBTRANSPORT_MAX_SESSIONS_DRAFT);
        put_varint(&mut server, 0);
        let peer = read_settings(&server).unwrap();
        assert_eq!(
            peer,
            Peer {
                connect: true,
                webtransport: false,
                datagrams: true
            }
        );
        assert_eq!(read_settings(&[0x08]), None);
    }

    #[test]
    fn capsules_gather_across_frames() {
        let close = close_capsule(7, "bye");
        let mut bytes = &close[..];
        assert_eq!(get_varint(&mut bytes), Some(FRAME_DATA));
        let len = get_varint(&mut bytes).unwrap() as usize;
        let capsule = &bytes[..len];
        let mut capsules = Capsules::default();
        // An unknown capsule first, then the close cut in two.
        let mut unknown = Vec::new();
        put_varint(&mut unknown, 0x17);
        put_varint(&mut unknown, 2);
        unknown.extend_from_slice(b"hi");
        assert_eq!(capsules.feed(&unknown), Ok(None));
        assert_eq!(capsules.feed(&capsule[..3]), Ok(None));
        assert_eq!(capsules.feed(&capsule[3..]), Ok(Some((7, "bye".into()))));
        // A reason too long is cut at a character.
        let long = "é".repeat(600);
        let close = close_capsule(1, &long);
        let mut capsules = Capsules::default();
        let mut bytes = &close[..];
        get_varint(&mut bytes);
        get_varint(&mut bytes);
        let (_, reason) = capsules.feed(bytes).unwrap().unwrap();
        assert_eq!(reason.len(), 1024);
    }

    #[test]
    fn codes_round_trip_past_the_reserved_ones() {
        for code in [0, 1, 0x1d, 0x1e, 0x1f, 0x3c, 1000, u32::MAX] {
            let http = to_http(code);
            assert!((FIRST_CODE..=LAST_CODE).contains(&http));
            assert!(
                !(http - 0x21).is_multiple_of(0x1f),
                "{code} lands on a reserved code"
            );
            assert_eq!(from_http(http), code);
        }
        assert_eq!(to_http(u32::MAX), LAST_CODE);
        assert_eq!(from_http(42), 42);
    }
}
