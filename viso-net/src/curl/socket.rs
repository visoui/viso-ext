//! WebSocket over libcurl: the opening handshake on a thread of its own,
//! curl's `CONNECT_ONLY` way, then the connection handed to the worker,
//! which waits on its socket with the transfers' and reads it only while
//! the app keeps up. curl answers pings itself.

use std::collections::VecDeque;
use std::ffi::{CStr, CString, c_char, c_int, c_long, c_void};
use std::ptr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, Weak};
use std::time::Instant;

use super::{
    CONNECT_ONLY, COOKIEFILE, Command, DataFn, ERROR_SIZE, ERRORBUFFER, HEADERDATA, HEADERFUNCTION,
    HTTPHEADER, INFO_ACTIVESOCKET, INFO_RESPONSE_CODE, NOPROGRESS, NOSIGNAL, Offset, PROTOCOLS_STR,
    ProgressFn, SHARE, TCP_KEEPALIVE, URL, WAIT_POLLIN, WAIT_POLLOUT, WaitFd, Worker, XFERINFODATA,
    XFERINFOFUNCTION, failure, worker,
};
use crate::socket::refused;
use crate::{Channel, Error, Headers, Link, Message, Request, Sent};

/// How long a close the app began waits for the server's.
const CLOSING: std::time::Duration = std::time::Duration::from_secs(5);

const AGAIN: c_int = 81;
const GOT_NOTHING: c_int = 52;
const UNSUPPORTED_PROTOCOL: c_int = 1;

const TEXT: c_int = 1;
const BINARY: c_int = 2;
const CONT: c_int = 4;
const CLOSE: c_int = 8;
const PING: c_int = 16;
const PONG: c_int = 64;

/// What `curl_ws_recv` tells of the frame it read from.
#[repr(C)]
pub(super) struct Frame {
    age: c_int,
    flags: c_int,
    offset: Offset,
    bytesleft: Offset,
    len: usize,
}

/// What the app asked the socket, for the worker to do.
#[derive(Default)]
struct Asked {
    /// Frames to send, each with what to call once it went.
    out: VecDeque<(Vec<u8>, c_int, Option<Sent>)>,
    /// Whether the app closed it, or gave it up opening.
    closing: bool,
    /// Whether the worker is done with it.
    dead: bool,
}

/// The socket's side the app reaches, through its channel.
struct Shared {
    asked: Mutex<Asked>,
    held: AtomicBool,
    worker: &'static Worker,
}

impl Shared {
    fn asked(&self) -> MutexGuard<'_, Asked> {
        self.asked.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn push(&self, payload: Vec<u8>, flags: c_int, sent: Option<Sent>) {
        let refused = {
            let mut asked = self.asked();
            if asked.dead || (asked.closing && flags & CLOSE == 0) {
                sent
            } else {
                asked.out.push_back((payload, flags, sent));
                None
            }
        };
        match refused {
            Some(sent) => sent(Err(Error::Closed(1006, String::new()))),
            None => self.worker.wake(),
        }
    }
}

impl Link for Shared {
    fn send(&self, message: Message, sent: Sent) {
        let (payload, flags) = match message {
            Message::Text(text) => (text.into_bytes(), TEXT),
            Message::Binary(bytes) => (bytes, BINARY),
        };
        self.push(payload, flags, Some(sent));
    }

    fn close(&self, code: u16, reason: &str) {
        if std::mem::replace(&mut self.asked().closing, true) {
            return;
        }
        let mut payload = code.to_be_bytes().to_vec();
        payload.extend_from_slice(&reason.as_bytes()[..reason.len().min(123)]);
        self.push(payload, CLOSE, None);
    }

    fn flow(&self, go: bool) {
        self.held.store(!go, Ordering::Release);
        if go {
            self.worker.wake();
        }
    }

    fn ping(&self) {
        self.push(Vec::new(), PING, None);
    }
}

/// An open socket, owned by the worker.
pub(super) struct Socket {
    worker: &'static Worker,
    shared: Arc<Shared>,
    channel: Weak<Channel>,
    easy: *mut c_void,
    fd: c_int,
    /// The frame going out, how much of it went, and its callback.
    sending: Option<(Vec<u8>, c_int, usize, Option<Sent>)>,
    /// The message coming in, its kind, and a close's payload.
    incoming: Vec<u8>,
    kind: c_int,
    close: Vec<u8>,
    buffer: Box<[u8]>,
    /// Whether the socket may have more to read, or room to write, as its
    /// last call or poll said.
    readable: bool,
    writable: bool,
    was_held: bool,
    /// When the app's close went, to wait for the server's a while.
    closed_at: Option<Instant>,
}

// SAFETY: the handle is used by one thread at a time: the handshake's, then
// the worker's alone.
unsafe impl Send for Socket {}

impl Drop for Socket {
    fn drop(&mut self) {
        let left = {
            let mut asked = self.shared.asked();
            asked.dead = true;
            std::mem::take(&mut asked.out)
        };
        let sending = self.sending.take().map(|(_, _, _, sent)| sent);
        for sent in left
            .into_iter()
            .map(|(_, _, sent)| sent)
            .chain(sending)
            .flatten()
        {
            sent(Err(Error::Closed(1006, String::new())));
        }
        // SAFETY: the handle is this socket's, out of any multi handle.
        unsafe { (self.worker.curl.easy_cleanup)(self.easy) };
    }
}

impl Socket {
    /// What the worker waits on it for.
    pub(super) fn wait(&self) -> WaitFd {
        let mut events = 0;
        if !self.shared.held.load(Ordering::Acquire) {
            events |= WAIT_POLLIN;
        }
        if !self.writable {
            events |= WAIT_POLLOUT;
        }
        WaitFd {
            fd: self.fd,
            events,
            revents: 0,
        }
    }

    /// What the wait found.
    pub(super) fn woke(&mut self, wait: &WaitFd) {
        self.readable |= wait.revents & WAIT_POLLIN != 0;
        self.writable |= wait.revents & WAIT_POLLOUT != 0;
    }

    /// When the worker must look again, whatever comes.
    pub(super) fn deadline(&self) -> Option<Instant> {
        self.closed_at.map(|at| at + CLOSING)
    }

    /// Sends what is asked and reads what came; whether it goes on.
    pub(super) fn pump(&mut self) -> bool {
        if let Err(error) = self.send() {
            self.end(Err(error));
            return false;
        }
        let Some(channel) = self.channel.upgrade() else {
            // Given up: on until its close went.
            return self.sending.is_some() || !self.shared.asked().out.is_empty();
        };
        let held = self.shared.held.load(Ordering::Acquire);
        if self.was_held && !held {
            // What was read ahead and not waited on.
            self.readable = true;
        }
        self.was_held = held;
        while self.readable && !self.shared.held.load(Ordering::Acquire) {
            match self.receive(&channel) {
                Ok(true) => {}
                Ok(false) => self.readable = false,
                Err(ended) => {
                    self.end(ended);
                    return false;
                }
            }
        }
        if self.deadline().is_some_and(|at| Instant::now() >= at) {
            self.end(Err(Error::Timeout));
            return false;
        }
        true
    }

    /// Sends frames while there is room.
    fn send(&mut self) -> Result<(), Error> {
        let ws = self.worker.curl.ws.as_ref().ok_or(Error::Unsupported)?;
        while self.writable {
            if self.sending.is_none() {
                let Some((payload, flags, sent)) = self.shared.asked().out.pop_front() else {
                    return Ok(());
                };
                self.sending = Some((payload, flags, 0, sent));
            }
            let Some((payload, flags, at, _)) = self.sending.as_mut() else {
                return Ok(());
            };
            let mut sent = 0;
            // SAFETY: the handle's connection, on the worker's thread; the
            // rest of the payload, in a frame of `flags`.
            let code = unsafe {
                (ws.send)(
                    self.easy,
                    payload[*at..].as_ptr().cast(),
                    payload.len() - *at,
                    &mut sent,
                    0,
                    *flags as std::ffi::c_uint,
                )
            };
            match code {
                0 => {
                    *at += sent;
                    if *at == payload.len() {
                        let (_, flags, _, sent) = self.sending.take().expect("sending");
                        if flags & CLOSE != 0 {
                            self.closed_at = Some(Instant::now());
                        }
                        if let Some(sent) = sent {
                            sent(Ok(()));
                        }
                    }
                }
                AGAIN => self.writable = false,
                code => return Err(self.failure(code)),
            }
        }
        Ok(())
    }

    /// Reads once; whether there may be more, or how it ended.
    fn receive(&mut self, channel: &Channel) -> Result<bool, Result<(u16, String), Error>> {
        let ws = self
            .worker
            .curl
            .ws
            .as_ref()
            .ok_or(Err(Error::Unsupported))?;
        let mut n = 0;
        let mut frame: *const Frame = ptr::null();
        // SAFETY: the handle's connection, on the worker's thread, into
        // the socket's buffer; the frame is read before the next call.
        let (code, flags, left) = unsafe {
            let code = (ws.recv)(
                self.easy,
                self.buffer.as_mut_ptr().cast(),
                self.buffer.len(),
                &mut n,
                &mut frame,
            );
            match frame.as_ref() {
                Some(frame) if code == 0 => (code, frame.flags, frame.bytesleft),
                _ => (code, 0, 0),
            }
        };
        match code {
            0 => {}
            AGAIN => return Ok(false),
            GOT_NOTHING => return Err(Err(Error::Closed(1006, String::new()))),
            code => return Err(Err(self.failure(code))),
        }
        let data = &self.buffer[..n];
        if flags & (PING | PONG) != 0 {
            return Ok(true);
        }
        if flags & CLOSE != 0 {
            self.close.extend_from_slice(data);
            if left > 0 {
                return Ok(true);
            }
            let (code, reason) = match self.close.as_slice() {
                [high, low, reason @ ..] => (
                    u16::from_be_bytes([*high, *low]),
                    String::from_utf8_lossy(reason).into_owned(),
                ),
                _ => (1005, String::new()),
            };
            // The server's close, answered where the app had not begun one.
            if !std::mem::replace(&mut self.shared.asked().closing, true) {
                self.writable = true;
                self.sending = Some((
                    self.close[..self.close.len().min(2)].to_vec(),
                    CLOSE,
                    0,
                    None,
                ));
                let _ = self.send();
            }
            return Err(Ok((code, reason)));
        }
        if self.incoming.is_empty() && self.kind == 0 {
            self.kind = flags & (TEXT | BINARY);
        }
        self.incoming.extend_from_slice(data);
        if left == 0 && flags & CONT == 0 {
            let bytes = std::mem::take(&mut self.incoming);
            let message = if std::mem::take(&mut self.kind) == TEXT {
                Message::Text(
                    String::from_utf8(bytes)
                        .unwrap_or_else(|e| String::from_utf8_lossy(e.as_bytes()).into_owned()),
                )
            } else {
                Message::Binary(bytes)
            };
            channel.receive(message);
        }
        Ok(true)
    }

    /// Tells the channel how it ended.
    fn end(&self, ended: Result<(u16, String), Error>) {
        let Some(channel) = self.channel.upgrade() else {
            return;
        };
        match ended {
            Ok((code, reason)) => channel.closed(code, reason),
            // The connection went after the app's close, or its wait ran out.
            Err(_) if self.closed_at.is_some() => channel.closed(1005, String::new()),
            Err(error) => channel.fail(error),
        }
    }

    fn failure(&self, code: c_int) -> Error {
        // SAFETY: curl's static text for a code.
        let said = unsafe { CStr::from_ptr((self.worker.curl.easy_strerror)(code)) };
        failure(code, said.to_string_lossy().into_owned())
    }
}

/// The handshake's answer, as it comes.
#[derive(Default)]
struct Head {
    status: u16,
    fields: Headers,
}

/// `CURLOPT_HEADERFUNCTION` for the handshake.
unsafe extern "C" fn on_head(
    data: *mut c_char,
    size: usize,
    count: usize,
    head: *mut c_void,
) -> usize {
    let n = size * count;
    // SAFETY: curl hands over the head it was given and `n` bytes, on the
    // handshake's thread.
    let (head, line) = unsafe {
        (
            &mut *head.cast::<Head>(),
            std::slice::from_raw_parts(data.cast::<u8>(), n),
        )
    };
    let line = String::from_utf8_lossy(line);
    let line = line.trim_end_matches(['\r', '\n']);
    if line.starts_with("HTTP/") {
        head.status = line
            .split_whitespace()
            .nth(1)
            .and_then(|s| s.parse().ok())
            .unwrap_or(0);
        head.fields = Headers::new();
    } else if let Some((name, value)) = line.split_once(':') {
        head.fields.append(name.trim(), value.trim());
    }
    n
}

/// `CURLOPT_XFERINFOFUNCTION` for the handshake: stops it once given up.
unsafe extern "C" fn on_opening(
    shared: *mut c_void,
    _: Offset,
    _: Offset,
    _: Offset,
    _: Offset,
) -> c_int {
    // SAFETY: the shared state the handshake keeps alive.
    let shared = unsafe { &*shared.cast::<Shared>() };
    shared.asked().closing as c_int
}

/// Opens a WebSocket to `request`'s URL, offering `protocols`.
pub(super) fn connect(request: &Request, protocols: &[String], channel: Arc<Channel>) {
    let Some(worker) = worker().filter(|w| w.curl.ws.is_some()) else {
        return channel.fail(Error::Unsupported);
    };
    let shared = Arc::new(Shared {
        asked: Mutex::default(),
        held: AtomicBool::new(false),
        worker,
    });
    channel.link(shared.clone());
    let mut headers: Vec<String> = request
        .headers
        .iter()
        .map(|(name, value)| format!("{name}: {value}").replace(['\0', '\r', '\n'], ""))
        .collect();
    if !protocols.is_empty() {
        headers.push(format!("Sec-WebSocket-Protocol: {}", protocols.join(", ")));
    }
    let url = request.url.clone();
    let opened = std::thread::Builder::new()
        .name("viso-net socket".into())
        .spawn({
            let channel = Arc::downgrade(&channel);
            move || handshake(worker, &url, &headers, shared, channel)
        });
    if opened.is_err() {
        channel.fail(Error::Platform("no thread to open the socket on".into()));
    }
}

/// Opens the connection, then hands it to the worker.
fn handshake(
    worker: &'static Worker,
    url: &str,
    headers: &[String],
    shared: Arc<Shared>,
    channel: Weak<Channel>,
) {
    let curl = &worker.curl;
    let mut head = Head::default();
    let mut error = [0 as c_char; ERROR_SIZE];
    let Ok(url_c) = CString::new(url) else {
        if let Some(channel) = channel.upgrade() {
            channel.fail(Error::Url(url.to_owned()));
        }
        return;
    };
    // SAFETY: a handle of this thread's own; each option is given a value
    // of its type, curl copying strings, and the head, the error buffer, the
    // header list and the shared state outliving the handshake, after which
    // the options pointing at them are cleared.
    let (easy, code, status, fd) = unsafe {
        let easy = (curl.easy_init)();
        if easy.is_null() {
            if let Some(channel) = channel.upgrade() {
                channel.fail(Error::Platform("curl could not make a handle".into()));
            }
            return;
        }
        (curl.easy_setopt)(easy, URL, url_c.as_ptr());
        (curl.easy_setopt)(easy, PROTOCOLS_STR, c"ws,wss".as_ptr());
        (curl.easy_setopt)(easy, CONNECT_ONLY, 2 as c_long);
        (curl.easy_setopt)(easy, SHARE, worker.share);
        (curl.easy_setopt)(easy, COOKIEFILE, c"".as_ptr());
        (curl.easy_setopt)(easy, NOSIGNAL, 1 as c_long);
        (curl.easy_setopt)(easy, TCP_KEEPALIVE, 1 as c_long);
        (curl.easy_setopt)(easy, ERRORBUFFER, error.as_mut_ptr());
        (curl.easy_setopt)(easy, HEADERFUNCTION, on_head as DataFn);
        (curl.easy_setopt)(easy, HEADERDATA, &raw mut head);
        (curl.easy_setopt)(easy, NOPROGRESS, 0 as c_long);
        (curl.easy_setopt)(easy, XFERINFOFUNCTION, on_opening as ProgressFn);
        (curl.easy_setopt)(easy, XFERINFODATA, Arc::as_ptr(&shared));
        let mut list: *mut c_void = ptr::null_mut();
        for line in headers {
            let line = CString::new(line.as_str()).unwrap_or_default();
            let next = (curl.slist_append)(list, line.as_ptr());
            if !next.is_null() {
                list = next;
            }
        }
        (curl.easy_setopt)(easy, HTTPHEADER, list);
        let code = (curl.easy_perform)(easy);
        let mut status: c_long = 0;
        (curl.easy_getinfo)(easy, INFO_RESPONSE_CODE, &mut status);
        let mut fd: c_int = -1;
        (curl.easy_getinfo)(easy, INFO_ACTIVESOCKET, &mut fd);
        (curl.easy_setopt)(easy, HTTPHEADER, ptr::null_mut::<c_void>());
        (curl.easy_setopt)(easy, ERRORBUFFER, ptr::null_mut::<c_char>());
        (curl.easy_setopt)(easy, HEADERFUNCTION, ptr::null_mut::<c_void>());
        (curl.easy_setopt)(easy, NOPROGRESS, 1 as c_long);
        (curl.slist_free_all)(list);
        (easy, code, status, fd)
    };
    let socket = Socket {
        worker,
        shared: shared.clone(),
        channel: channel.clone(),
        easy,
        fd,
        sending: None,
        incoming: Vec::new(),
        kind: 0,
        close: Vec::new(),
        buffer: vec![0; 64 * 1024].into_boxed_slice(),
        readable: true,
        writable: true,
        was_held: false,
        closed_at: None,
    };
    let Some(channel) = channel.upgrade() else {
        return;
    };
    if code == 0 && status == 101 && fd >= 0 && !shared.asked().closing {
        let protocol = head.fields.get("sec-websocket-protocol").map(str::to_owned);
        // Open before the worker reads, so nothing that came is lost.
        channel.opened(protocol);
        worker.send(Command::Socket(Box::new(socket)));
        return;
    }
    drop(socket);
    channel.fail(match (code, status) {
        (UNSUPPORTED_PROTOCOL, _) => Error::Unsupported,
        (_, status) if status > 0 && status != 101 => refused(
            status.clamp(0, 999) as u16,
            std::mem::take(&mut head.fields),
        ),
        (code, _) => {
            // SAFETY: the error buffer, written by curl, ends in a zero.
            let said = unsafe { CStr::from_ptr(error.as_ptr()) }.to_string_lossy();
            let said = if said.is_empty() {
                // SAFETY: curl's static text for a code.
                unsafe { CStr::from_ptr((curl.easy_strerror)(code)) }.to_string_lossy()
            } else {
                said
            };
            failure(code, said.into_owned())
        }
    });
}
