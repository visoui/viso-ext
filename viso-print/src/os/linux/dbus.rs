//! A small D-Bus client that only speaks the XDG desktop portal's Print
//! interface: `PreparePrint` for the dialog, then `Print` with the document.

use std::{
    env,
    io::{self, Read, Write},
    os::fd::{AsRawFd, FromRawFd, RawFd},
    os::unix::net::UnixStream,
    time::Duration,
};

const DEST: &str = "org.freedesktop.portal.Desktop";
const PATH: &str = "/org/freedesktop/portal/desktop";
const PRINT: &str = "org.freedesktop.portal.Print";

/// D-Bus caps a message at 128 MiB.
const MAX_MSG: usize = 128 * 1024 * 1024;

// Message types.
const METHOD_RETURN: u8 = 2;
const ERROR: u8 = 3;
const SIGNAL: u8 = 4;

/// How a portal request ended.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Outcome {
    /// The user confirmed: for `PreparePrint`, with the token `Print` takes.
    Done(Option<u32>),
    Cancelled,
    Failed,
}

/// Whether the session bus has a portal with the Print interface.
pub(super) fn has_print_portal() -> bool {
    let Ok(mut connection) = Connection::session(Duration::from_secs(2)) else {
        return false;
    };
    let mut body = Vec::new();
    put_string(&mut body, PRINT);
    put_string(&mut body, "version");
    connection
        .call(
            DEST,
            PATH,
            "org.freedesktop.DBus.Properties",
            "Get",
            "ss",
            &body,
        )
        .is_ok()
}

/// Show the print dialog, then print the document `fd` reads with the
/// settings the user chose.
pub(super) fn print(parent: &str, title: &str, fd: RawFd) -> io::Result<Outcome> {
    let mut connection = Connection::session(Duration::from_secs(10))?;
    // A dialog stays up as long as the user likes.
    connection.stream.set_read_timeout(None)?;

    let request = connection.request(&prepare_print_body(parent, title), "PreparePrint", None)?;
    let token = match connection.await_response(&request)? {
        Outcome::Done(token) => token,
        other => return Ok(other),
    };
    let request = connection.request(&print_body(parent, title, token), "Print", Some(fd))?;
    match connection.await_response(&request)? {
        Outcome::Done(_) => Ok(Outcome::Done(None)),
        other => Ok(other),
    }
}

/// `PreparePrint(s parent_window, s title, a{sv} settings, a{sv} page_setup,
/// a{sv} options)`, with no preset settings, modal to the parent.
fn prepare_print_body(parent: &str, title: &str) -> Vec<u8> {
    let mut body = Vec::new();
    put_string(&mut body, parent);
    put_string(&mut body, title);
    put_dict(&mut body, &[]);
    put_dict(&mut body, &[]);
    put_dict(&mut body, &[("modal", Value::Bool(true))]);
    body
}

/// `Print(s parent_window, s title, h fd, a{sv} options)`, the document as
/// the message's first fd, with the token `PreparePrint` answered.
fn print_body(parent: &str, title: &str, token: Option<u32>) -> Vec<u8> {
    let mut body = Vec::new();
    put_string(&mut body, parent);
    put_string(&mut body, title);
    put_u32(&mut body, 0); // fd index
    let mut options = vec![("modal", Value::Bool(true))];
    if let Some(token) = token {
        options.push(("token", Value::U32(token)));
    }
    put_dict(&mut body, &options);
    body
}

struct Msg {
    mtype: u8,
    member: Option<String>,
    path: Option<String>,
    le: bool,
    body: Vec<u8>,
}

struct Connection {
    stream: UnixStream,
    serial: u32,
    /// `Response` signals that arrived before their request's handle.
    early: Vec<Msg>,
}

impl Connection {
    fn session(timeout: Duration) -> io::Result<Self> {
        let addr = env::var("DBUS_SESSION_BUS_ADDRESS")
            .map_err(|_| err("DBUS_SESSION_BUS_ADDRESS not set"))?;
        let mut stream = connect(&addr)?;
        stream.set_read_timeout(Some(timeout))?;
        authenticate(&mut stream)?;

        let mut connection = Self {
            stream,
            serial: 0,
            early: Vec::new(),
        };
        connection.call(
            "org.freedesktop.DBus",
            "/org/freedesktop/DBus",
            "org.freedesktop.DBus",
            "Hello",
            "",
            &[],
        )?;
        let mut rule = Vec::new();
        put_string(
            &mut rule,
            "type='signal',interface='org.freedesktop.portal.Request',member='Response'",
        );
        connection.call(
            "org.freedesktop.DBus",
            "/org/freedesktop/DBus",
            "org.freedesktop.DBus",
            "AddMatch",
            "s",
            &rule,
        )?;
        Ok(connection)
    }

    fn next_serial(&mut self) -> u32 {
        self.serial += 1;
        self.serial
    }

    /// Send a method call and read until its reply arrives.
    fn call(
        &mut self,
        dest: &str,
        path: &str,
        iface: &str,
        member: &str,
        sig: &str,
        body: &[u8],
    ) -> io::Result<Msg> {
        let serial = self.next_serial();
        let msg = method_call(serial, dest, path, iface, member, sig, body, 0);
        self.stream.write_all(&msg)?;
        self.reply()
    }

    /// Call a Print portal method, which answers with a request handle.
    fn request(&mut self, body: &[u8], member: &str, fd: Option<RawFd>) -> io::Result<String> {
        let sig = if fd.is_some() {
            "ssha{sv}"
        } else {
            "ssa{sv}a{sv}a{sv}"
        };
        let serial = self.next_serial();
        let msg = method_call(
            serial,
            DEST,
            PATH,
            PRINT,
            member,
            sig,
            body,
            u32::from(fd.is_some()),
        );
        match fd {
            Some(fd) => send_with_fd(&self.stream, &msg, fd)?,
            None => self.stream.write_all(&msg)?,
        }
        let reply = self.reply()?;
        Reader::new(reply.le, &reply.body)
            .string()
            .ok_or_else(|| err("missing request handle"))
    }

    /// Read until a method return or error arrives, keeping the portal's
    /// signals that come first.
    fn reply(&mut self) -> io::Result<Msg> {
        loop {
            let m = self.read_message()?;
            match m.mtype {
                METHOD_RETURN => return Ok(m),
                ERROR => return Err(err("D-Bus error reply")),
                SIGNAL if m.member.as_deref() == Some("Response") => self.early.push(m),
                _ => continue,
            }
        }
    }

    /// Wait for the portal's `Response` signal to `request`.
    fn await_response(&mut self, request: &str) -> io::Result<Outcome> {
        let is_answer = |m: &Msg| {
            m.mtype == SIGNAL
                && m.path.as_deref() == Some(request)
                && m.member.as_deref() == Some("Response")
        };
        if let Some(index) = self.early.iter().position(is_answer) {
            let m = self.early.remove(index);
            return Ok(parse_response(m.le, &m.body));
        }
        loop {
            let m = self.read_message()?;
            if is_answer(&m) {
                return Ok(parse_response(m.le, &m.body));
            }
        }
    }

    fn read_message(&mut self) -> io::Result<Msg> {
        let mut head = [0u8; 16];
        self.stream.read_exact(&mut head)?;
        let le = head[0] == b'l';
        let body_len = read_u32(le, &head[4..8]) as usize;
        let fields_len = read_u32(le, &head[12..16]) as usize;
        if body_len > MAX_MSG || fields_len > MAX_MSG {
            return Err(err("oversized D-Bus message"));
        }

        let mut fields = vec![0u8; fields_len];
        self.stream.read_exact(&mut fields)?;
        let pad = (8 - ((16 + fields_len) % 8)) % 8;
        io::copy(&mut (&self.stream).take(pad as u64), &mut io::sink())?;
        let mut body = vec![0u8; body_len];
        self.stream.read_exact(&mut body)?;

        Ok(Msg {
            mtype: head[1],
            member: header_field(le, &fields, 3), // MEMBER
            path: header_field(le, &fields, 1),   // PATH
            le,
            body,
        })
    }
}

/// A `Response(u response, a{sv} results)` body: 0 is success, 1 a
/// cancellation, anything else a failure. On success, the `token` result
/// if there is one.
fn parse_response(le: bool, body: &[u8]) -> Outcome {
    let mut r = Reader::new(le, body);
    match r.u32() {
        Some(0) => Outcome::Done(r.dict_u32("token")),
        Some(1) => Outcome::Cancelled,
        _ => Outcome::Failed,
    }
}

// ---- encoding ----

/// A variant value in an `a{sv}` options dictionary.
enum Value {
    Bool(bool),
    U32(u32),
}

fn align(buf: &mut Vec<u8>, n: usize) {
    let rem = buf.len() % n;
    if rem != 0 {
        buf.resize(buf.len() + n - rem, 0);
    }
}

fn put_u32(buf: &mut Vec<u8>, v: u32) {
    align(buf, 4);
    buf.extend_from_slice(&v.to_le_bytes());
}

fn put_string(buf: &mut Vec<u8>, s: &str) {
    put_u32(buf, s.len() as u32);
    buf.extend_from_slice(s.as_bytes());
    buf.push(0);
}

fn put_signature(buf: &mut Vec<u8>, s: &str) {
    buf.push(s.len() as u8);
    buf.extend_from_slice(s.as_bytes());
    buf.push(0);
}

/// Append an `a{sv}` dictionary of `entries`.
fn put_dict(buf: &mut Vec<u8>, entries: &[(&str, Value)]) {
    align(buf, 4);
    let len_pos = buf.len();
    buf.extend_from_slice(&0u32.to_le_bytes());
    align(buf, 8);
    let start = buf.len();
    for (key, value) in entries {
        align(buf, 8);
        put_string(buf, key);
        match value {
            Value::Bool(b) => {
                put_signature(buf, "b");
                put_u32(buf, u32::from(*b));
            }
            Value::U32(u) => {
                put_signature(buf, "u");
                put_u32(buf, *u);
            }
        }
    }
    let len = (buf.len() - start) as u32;
    buf[len_pos..len_pos + 4].copy_from_slice(&len.to_le_bytes());
}

fn put_header_str(buf: &mut Vec<u8>, code: u8, sig: &str, val: &str) {
    align(buf, 8);
    buf.push(code);
    put_signature(buf, sig);
    put_string(buf, val);
}

#[allow(clippy::too_many_arguments)]
fn method_call(
    serial: u32,
    dest: &str,
    path: &str,
    iface: &str,
    member: &str,
    sig: &str,
    body: &[u8],
    fds: u32,
) -> Vec<u8> {
    let mut fields = Vec::new();
    put_header_str(&mut fields, 1, "o", path); // PATH
    put_header_str(&mut fields, 6, "s", dest); // DESTINATION
    put_header_str(&mut fields, 2, "s", iface); // INTERFACE
    put_header_str(&mut fields, 3, "s", member); // MEMBER
    if !sig.is_empty() {
        align(&mut fields, 8);
        fields.push(8); // SIGNATURE
        put_signature(&mut fields, "g");
        put_signature(&mut fields, sig);
    }
    if fds > 0 {
        align(&mut fields, 8);
        fields.push(9); // UNIX_FDS
        put_signature(&mut fields, "u");
        put_u32(&mut fields, fds);
    }

    let mut msg = Vec::with_capacity(16 + fields.len() + body.len());
    msg.extend_from_slice(&[b'l', 1, 0, 1]); // little-endian, method call, no flags, v1
    msg.extend_from_slice(&(body.len() as u32).to_le_bytes());
    msg.extend_from_slice(&serial.to_le_bytes());
    msg.extend_from_slice(&(fields.len() as u32).to_le_bytes());
    msg.extend_from_slice(&fields);
    align(&mut msg, 8);
    msg.extend_from_slice(body);
    msg
}

// ---- parsing ----

fn read_u32(le: bool, b: &[u8]) -> u32 {
    let a = [b[0], b[1], b[2], b[3]];
    if le {
        u32::from_le_bytes(a)
    } else {
        u32::from_be_bytes(a)
    }
}

/// The string value of the header field `want` (PATH = 1, MEMBER = 3).
fn header_field(le: bool, fields: &[u8], want: u8) -> Option<String> {
    let mut r = Reader::new(le, fields);
    while r.pos < fields.len() {
        r.align(8);
        let code = *fields.get(r.pos)?;
        r.pos += 1;
        let sig = r.signature()?;
        if code == want && (sig == "s" || sig == "o") {
            return r.string();
        }
        r.skip_value(sig.as_bytes())?;
    }
    None
}

fn elem_align(c: u8) -> usize {
    match c {
        b'y' | b'g' | b'v' => 1,
        b'n' | b'q' => 2,
        b'b' | b'u' | b'i' | b'h' | b's' | b'o' | b'a' => 4,
        _ => 8,
    }
}

fn skip_type(sig: &[u8]) -> Option<&[u8]> {
    let (c, rest) = sig.split_first()?;
    match c {
        b'a' => skip_type(rest),
        b'(' | b'{' => {
            let mut depth = 1;
            let mut r = rest;
            while depth > 0 {
                let (x, after) = r.split_first()?;
                match x {
                    b'(' | b'{' => depth += 1,
                    b')' | b'}' => depth -= 1,
                    _ => {}
                }
                r = after;
            }
            Some(r)
        }
        _ => Some(rest),
    }
}

struct Reader<'a> {
    b: &'a [u8],
    pos: usize,
    le: bool,
}

impl<'a> Reader<'a> {
    fn new(le: bool, b: &'a [u8]) -> Self {
        Self { b, pos: 0, le }
    }

    fn align(&mut self, n: usize) {
        self.pos = (self.pos + n - 1) & !(n - 1);
    }

    fn u32(&mut self) -> Option<u32> {
        self.align(4);
        let s = self.b.get(self.pos..self.pos + 4)?;
        self.pos += 4;
        Some(read_u32(self.le, s))
    }

    fn string(&mut self) -> Option<String> {
        let n = self.u32()? as usize;
        let s = self.b.get(self.pos..self.pos + n)?;
        self.pos += n + 1; // bytes + nul
        Some(String::from_utf8_lossy(s).into_owned())
    }

    fn signature(&mut self) -> Option<String> {
        let n = *self.b.get(self.pos)? as usize;
        self.pos += 1;
        let s = self.b.get(self.pos..self.pos + n)?;
        self.pos += n + 1;
        Some(String::from_utf8_lossy(s).into_owned())
    }

    /// The `u` value under `key` in the `a{sv}` at the reader's position.
    fn dict_u32(&mut self, key: &str) -> Option<u32> {
        let n = self.u32()? as usize;
        self.align(8);
        let end = self.pos + n;
        while self.pos < end {
            self.align(8);
            let entry = self.string()?;
            let sig = self.signature()?;
            if entry == key && sig == "u" {
                return self.u32();
            }
            self.skip_value(sig.as_bytes())?;
        }
        None
    }

    fn skip_value<'s>(&mut self, sig: &'s [u8]) -> Option<&'s [u8]> {
        let (c, rest) = sig.split_first()?;
        match c {
            b'y' => self.pos += 1,
            b'b' | b'u' | b'i' | b'h' => {
                self.align(4);
                self.pos += 4;
            }
            b'n' | b'q' => {
                self.align(2);
                self.pos += 2;
            }
            b'x' | b't' | b'd' => {
                self.align(8);
                self.pos += 8;
            }
            b's' | b'o' => {
                self.string()?;
            }
            b'g' => {
                self.signature()?;
            }
            b'v' => {
                let inner = self.signature()?;
                self.skip_value(inner.as_bytes())?;
            }
            b'a' => {
                let len = self.u32()? as usize;
                self.align(elem_align(*rest.first()?));
                let end = self.pos + len;
                while self.pos < end {
                    self.skip_value(rest)?;
                }
                self.pos = end;
                return skip_type(rest);
            }
            b'(' | b'{' => {
                self.align(8);
                let mut inner = rest;
                while *inner.first()? != b')' && *inner.first()? != b'}' {
                    inner = self.skip_value(inner)?;
                }
                return Some(&inner[1..]);
            }
            _ => return None,
        }
        Some(rest)
    }
}

// ---- transport ----

fn connect(addr: &str) -> io::Result<UnixStream> {
    for entry in addr.split(';') {
        let Some(rest) = entry.strip_prefix("unix:") else {
            continue;
        };
        for kv in rest.split(',') {
            if let Some(p) = kv.strip_prefix("path=") {
                return UnixStream::connect(p);
            }
            if let Some(a) = kv.strip_prefix("abstract=") {
                return connect_abstract(a.as_bytes());
            }
        }
    }
    Err(err("no unix D-Bus address"))
}

fn connect_abstract(name: &[u8]) -> io::Result<UnixStream> {
    // SAFETY: a zeroed `sockaddr_un` is a valid empty address.
    let mut addr: libc::sockaddr_un = unsafe { std::mem::zeroed() };
    if name.len() >= addr.sun_path.len() {
        return Err(err("abstract socket name too long"));
    }
    addr.sun_family = libc::AF_UNIX as _;
    for (i, &b) in name.iter().enumerate() {
        addr.sun_path[i + 1] = b as _; // a leading nul marks an abstract socket
    }
    let len = std::mem::size_of::<libc::sa_family_t>() + 1 + name.len();
    // SAFETY: plain socket creation; the fd is owned below.
    let fd = unsafe { libc::socket(libc::AF_UNIX, libc::SOCK_STREAM, 0) };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: `fd` is a fresh socket this function owns.
    let stream = unsafe { UnixStream::from_raw_fd(fd) };
    // SAFETY: `addr` is a valid `sockaddr_un` of at least `len` bytes.
    let connected = unsafe {
        libc::connect(
            fd,
            &addr as *const libc::sockaddr_un as *const libc::sockaddr,
            len as _,
        )
    };
    if connected < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(stream)
}

fn authenticate(stream: &mut UnixStream) -> io::Result<()> {
    stream.write_all(&[0])?; // the required nul byte
    // SAFETY: `getuid` cannot fail.
    let uid = unsafe { libc::getuid() };
    stream.write_all(format!("AUTH EXTERNAL {}\r\n", hex(&uid.to_string())).as_bytes())?;
    if !read_line(stream)?.starts_with("OK") {
        return Err(err("D-Bus auth rejected"));
    }
    stream.write_all(b"NEGOTIATE_UNIX_FD\r\n")?;
    if !read_line(stream)?.starts_with("AGREE_UNIX_FD") {
        return Err(err("D-Bus peer refused fd passing"));
    }
    stream.write_all(b"BEGIN\r\n")?;
    Ok(())
}

fn read_line(stream: &mut UnixStream) -> io::Result<String> {
    let mut out = Vec::new();
    let mut byte = [0u8; 1];
    loop {
        stream.read_exact(&mut byte)?;
        match byte[0] {
            b'\n' => break,
            b'\r' => {}
            b => out.push(b),
        }
    }
    Ok(String::from_utf8_lossy(&out).into_owned())
}

/// Send `data` with `fd` attached as SCM_RIGHTS ancillary data.
fn send_with_fd(stream: &UnixStream, data: &[u8], fd: RawFd) -> io::Result<()> {
    let mut iov = libc::iovec {
        iov_base: data.as_ptr() as *mut libc::c_void,
        iov_len: data.len(),
    };
    let mut cbuf = [0u64; 8]; // 8-byte-aligned room for one fd's control message
    // SAFETY: a zeroed `msghdr` is a valid empty header.
    let mut msg: libc::msghdr = unsafe { std::mem::zeroed() };
    msg.msg_iov = &mut iov;
    msg.msg_iovlen = 1;
    msg.msg_control = cbuf.as_mut_ptr() as *mut libc::c_void;
    msg.msg_controllen = std::mem::size_of_val(&cbuf) as _;
    // SAFETY: `msg` points at `cbuf`, which has room for the one control
    // message written here; `iov` and `data` outlive the `sendmsg` call,
    // which only reads them.
    let sent = unsafe {
        let cmsg = libc::CMSG_FIRSTHDR(&msg);
        (*cmsg).cmsg_level = libc::SOL_SOCKET;
        (*cmsg).cmsg_type = libc::SCM_RIGHTS;
        (*cmsg).cmsg_len = libc::CMSG_LEN(std::mem::size_of::<RawFd>() as u32) as _;
        std::ptr::copy_nonoverlapping(
            &fd as *const RawFd as *const u8,
            libc::CMSG_DATA(cmsg),
            std::mem::size_of::<RawFd>(),
        );
        msg.msg_controllen = libc::CMSG_SPACE(std::mem::size_of::<RawFd>() as u32) as _;
        libc::sendmsg(stream.as_raw_fd(), &msg, 0)
    };
    if sent < 0 {
        return Err(io::Error::last_os_error());
    }
    if sent as usize != data.len() {
        return Err(err("short D-Bus sendmsg"));
    }
    Ok(())
}

fn hex(s: &str) -> String {
    let mut out = String::with_capacity(s.len() * 2);
    for b in s.bytes() {
        out.push(char::from_digit((b >> 4) as u32, 16).unwrap());
        out.push(char::from_digit((b & 0xf) as u32, 16).unwrap());
    }
    out
}

fn err(msg: &str) -> io::Error {
    io::Error::other(msg)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The `a{sv}` options at the end of a PreparePrint body.
    #[test]
    fn prepare_print_has_empty_settings_and_a_modal_option() {
        let body = prepare_print_body("x11:2a", "Invoice");
        let mut r = Reader::new(true, &body);
        assert_eq!(r.string().as_deref(), Some("x11:2a"));
        assert_eq!(r.string().as_deref(), Some("Invoice"));
        assert_eq!(r.u32(), Some(0)); // settings
        r.align(8);
        assert_eq!(r.u32(), Some(0)); // page setup
        r.align(8);
        let options_len = r.u32().unwrap() as usize;
        r.align(8);
        assert_eq!(body.len() - r.pos, options_len);
        assert_eq!(r.string().as_deref(), Some("modal"));
        assert_eq!(r.signature().as_deref(), Some("b"));
        assert_eq!(r.u32(), Some(1));
        assert_eq!(r.pos, body.len());
    }

    #[test]
    fn print_carries_the_fd_index_and_the_token() {
        let body = print_body("", "Invoice", Some(42));
        let mut r = Reader::new(true, &body);
        assert_eq!(r.string().as_deref(), Some(""));
        assert_eq!(r.string().as_deref(), Some("Invoice"));
        assert_eq!(r.u32(), Some(0)); // fd index
        assert_eq!(r.dict_u32("token"), Some(42));
        let mut r = Reader::new(true, &body);
        r.string();
        r.string();
        r.u32();
        assert_eq!(r.dict_u32("modal"), None); // a `b`, not a `u`
    }

    #[test]
    fn a_method_call_names_its_signature_and_fds() {
        let body = print_body("", "t", None);
        let msg = method_call(7, DEST, PATH, PRINT, "Print", "ssha{sv}", &body, 1);
        assert_eq!(&msg[..4], &[b'l', 1, 0, 1]);
        assert_eq!(read_u32(true, &msg[4..8]) as usize, body.len());
        assert_eq!(read_u32(true, &msg[8..12]), 7);
        let fields_len = read_u32(true, &msg[12..16]) as usize;
        let fields = &msg[16..16 + fields_len];
        assert_eq!(header_field(true, fields, 1).as_deref(), Some(PATH));
        assert_eq!(header_field(true, fields, 3).as_deref(), Some("Print"));
        assert_eq!(header_field(true, fields, 2).as_deref(), Some(PRINT));
        assert!(msg.ends_with(&body));
        assert_eq!((16 + fields_len).div_ceil(8) * 8 + body.len(), msg.len());
    }

    /// A `Response` as a portal sends it: the code, then results holding
    /// settings, the page setup and the token.
    fn response(code: u32, token: Option<u32>) -> Vec<u8> {
        let mut body = Vec::new();
        put_u32(&mut body, code);
        align(&mut body, 4);
        let len_pos = body.len();
        body.extend_from_slice(&0u32.to_le_bytes());
        align(&mut body, 8);
        let start = body.len();
        // settings: a{sv} with one string entry
        align(&mut body, 8);
        put_string(&mut body, "settings");
        put_signature(&mut body, "a{sv}");
        align(&mut body, 4);
        let inner_len = body.len();
        body.extend_from_slice(&0u32.to_le_bytes());
        align(&mut body, 8);
        let inner_start = body.len();
        put_string(&mut body, "n-copies");
        put_signature(&mut body, "s");
        put_string(&mut body, "2");
        let n = (body.len() - inner_start) as u32;
        body[inner_len..inner_len + 4].copy_from_slice(&n.to_le_bytes());
        if let Some(token) = token {
            align(&mut body, 8);
            put_string(&mut body, "token");
            put_signature(&mut body, "u");
            put_u32(&mut body, token);
        }
        let len = (body.len() - start) as u32;
        body[len_pos..len_pos + 4].copy_from_slice(&len.to_le_bytes());
        body
    }

    #[test]
    fn a_response_answers_with_its_token() {
        assert_eq!(
            parse_response(true, &response(0, Some(9))),
            Outcome::Done(Some(9))
        );
        assert_eq!(
            parse_response(true, &response(0, None)),
            Outcome::Done(None)
        );
        assert_eq!(parse_response(true, &response(1, None)), Outcome::Cancelled);
        assert_eq!(parse_response(true, &response(2, None)), Outcome::Failed);
        assert_eq!(parse_response(true, &[]), Outcome::Failed);
    }
}
