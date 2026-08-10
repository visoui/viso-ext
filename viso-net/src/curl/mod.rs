//! Linux and the BSDs: libcurl, opened at run time, so an app starts where
//! it is missing and has no network there. Every request runs through
//! curl's multi interface on one thread of the crate's own; a body the app
//! reads slower pauses its transfer. Cookies, DNS answers and TLS sessions
//! are shared by every request of the process, and proxies come from the
//! environment, as curl reads them.
//!
//! Redirects are followed here rather than by curl, as the other platforms
//! follow them: one past the last allowed is the answer, a 303 (and a 301
//! or 302 after a POST) is fetched, and one to another origin drops the
//! request's credentials.
//!
//! A WebSocket opens on a thread of its own, then runs on the worker too.

mod socket;

use std::collections::HashMap;
use std::ffi::{CStr, CString, c_char, c_int, c_long, c_uint, c_void};
use std::ptr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Instant;

use crate::address::origin;
use std::io::Read;

use crate::{Body, BodyReader, Channel, Error, Exchange, Headers, Method, Request, Transport};
use socket::Socket;

type Code = c_int;
type Offset = i64;
type DataFn = unsafe extern "C" fn(*mut c_char, usize, usize, *mut c_void) -> usize;
type SeekFn = unsafe extern "C" fn(*mut c_void, Offset, c_int) -> c_int;
type ProgressFn = unsafe extern "C" fn(*mut c_void, Offset, Offset, Offset, Offset) -> c_int;

// Options: a long, an object pointer, a function pointer, an offset.
const URL: c_int = 10002;
const WRITEDATA: c_int = 10001;
const READDATA: c_int = 10009;
const ERRORBUFFER: c_int = 10010;
const HTTPHEADER: c_int = 10023;
const HEADERDATA: c_int = 10029;
const COOKIEFILE: c_int = 10031;
const CUSTOMREQUEST: c_int = 10036;
const XFERINFODATA: c_int = 10057;
const SHARE: c_int = 10100;
const ACCEPT_ENCODING: c_int = 10102;
const PRIVATE: c_int = 10103;
const SEEKDATA: c_int = 10168;
const PROTOCOLS_STR: c_int = 10318;
const WRITEFUNCTION: c_int = 20011;
const READFUNCTION: c_int = 20012;
const HEADERFUNCTION: c_int = 20079;
const SEEKFUNCTION: c_int = 20167;
const XFERINFOFUNCTION: c_int = 20219;
const NOPROGRESS: c_int = 43;
const NOBODY: c_int = 44;
const POST: c_int = 47;
const HTTPGET: c_int = 80;
const NOSIGNAL: c_int = 99;
const CONNECT_ONLY: c_int = 141;
const PROTOCOLS: c_int = 181;
const TCP_KEEPALIVE: c_int = 213;
const SUPPRESS_CONNECT_HEADERS: c_int = 265;
const POSTFIELDSIZE_LARGE: c_int = 30120;

const INFO_PRIVATE: c_int = 0x100015;
const INFO_REDIRECT_URL: c_int = 0x10001f;
const INFO_RESPONSE_CODE: c_int = 0x200002;
const INFO_ACTIVESOCKET: c_int = 0x50002c;

const GLOBAL_DEFAULT: c_long = 3;
const PROTOCOL_HTTP: c_long = 1;
const PROTOCOL_HTTPS: c_long = 2;
const PAUSE_RECEIVE: c_int = 1;
const PAUSE_NONE: c_int = 0;
const MESSAGE_DONE: c_int = 1;
const SHARE_DATA: c_int = 1;
const SHARE_LOCK: c_int = 3;
const SHARE_UNLOCK: c_int = 4;
const LOCK_COOKIE: c_long = 2;
const LOCK_DNS: c_long = 3;
const LOCK_SSL_SESSION: c_long = 4;
const SEEK_OK: c_int = 0;
const SEEK_FAIL: c_int = 1;
const ERROR_SIZE: usize = 256;
const READ_ABORT: usize = 0x1000_0000;
const WAIT_POLLIN: i16 = 1;
const WAIT_POLLOUT: i16 = 4;

/// A socket `curl_multi_poll` waits on besides the transfers'.
#[repr(C)]
struct WaitFd {
    fd: c_int,
    events: i16,
    revents: i16,
}

/// A message `curl_multi_info_read` gives.
#[repr(C)]
struct Message {
    message: c_int,
    easy: *mut c_void,
    data: MessageData,
}

#[repr(C)]
union MessageData {
    whatever: *mut c_void,
    result: Code,
}

/// The library's functions this crate calls.
struct Curl {
    global_init: unsafe extern "C" fn(c_long) -> Code,
    easy_init: unsafe extern "C" fn() -> *mut c_void,
    easy_cleanup: unsafe extern "C" fn(*mut c_void),
    easy_reset: unsafe extern "C" fn(*mut c_void),
    easy_setopt: unsafe extern "C" fn(*mut c_void, c_int, ...) -> Code,
    easy_perform: unsafe extern "C" fn(*mut c_void) -> Code,
    easy_getinfo: unsafe extern "C" fn(*mut c_void, c_int, ...) -> Code,
    easy_pause: unsafe extern "C" fn(*mut c_void, c_int) -> Code,
    easy_strerror: unsafe extern "C" fn(Code) -> *const c_char,
    slist_append: unsafe extern "C" fn(*mut c_void, *const c_char) -> *mut c_void,
    slist_free_all: unsafe extern "C" fn(*mut c_void),
    multi_init: unsafe extern "C" fn() -> *mut c_void,
    multi_add_handle: unsafe extern "C" fn(*mut c_void, *mut c_void) -> c_int,
    multi_remove_handle: unsafe extern "C" fn(*mut c_void, *mut c_void) -> c_int,
    multi_perform: unsafe extern "C" fn(*mut c_void, *mut c_int) -> c_int,
    multi_poll: unsafe extern "C" fn(*mut c_void, *mut WaitFd, c_uint, c_int, *mut c_int) -> c_int,
    multi_wakeup: unsafe extern "C" fn(*mut c_void) -> c_int,
    multi_info_read: unsafe extern "C" fn(*mut c_void, *mut c_int) -> *mut Message,
    share_init: unsafe extern "C" fn() -> *mut c_void,
    share_setopt: unsafe extern "C" fn(*mut c_void, c_int, ...) -> c_int,
    /// WebSocket, from 7.86, where curl was built with it.
    ws: Option<Ws>,
}

struct Ws {
    recv: unsafe extern "C" fn(
        *mut c_void,
        *mut c_void,
        usize,
        *mut usize,
        *mut *const socket::Frame,
    ) -> Code,
    send:
        unsafe extern "C" fn(*mut c_void, *const c_void, usize, *mut usize, Offset, c_uint) -> Code,
}

impl Curl {
    /// The library, where one is installed: 7.68 or later, for
    /// `curl_multi_poll` and `curl_multi_wakeup`.
    fn open() -> Option<Curl> {
        let library = [c"libcurl.so.4", c"libcurl-gnutls.so.4", c"libcurl.so"]
            .iter()
            .find_map(|name| {
                // SAFETY: a library opened by name and never closed, so the
                // symbols looked up in it stay valid.
                let handle =
                    unsafe { libc::dlopen(name.as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL) };
                (!handle.is_null()).then_some(handle)
            })?;
        macro_rules! functions {
            ($($field:ident = $name:literal),* ; $($given:ident),*) => {
                // SAFETY: each field's type spells the C signature of the
                // library's function of that name.
                Curl {$($field: unsafe { function(library, $name)? }),*, $($given),*}
            };
        }
        // SAFETY: as above.
        let ws = unsafe {
            function(library, c"curl_ws_recv")
                .zip(function(library, c"curl_ws_send"))
                .map(|(recv, send)| Ws { recv, send })
        };
        Some(functions! {
            global_init = c"curl_global_init",
            easy_init = c"curl_easy_init",
            easy_cleanup = c"curl_easy_cleanup",
            easy_reset = c"curl_easy_reset",
            easy_setopt = c"curl_easy_setopt",
            easy_perform = c"curl_easy_perform",
            easy_getinfo = c"curl_easy_getinfo",
            easy_pause = c"curl_easy_pause",
            easy_strerror = c"curl_easy_strerror",
            slist_append = c"curl_slist_append",
            slist_free_all = c"curl_slist_free_all",
            multi_init = c"curl_multi_init",
            multi_add_handle = c"curl_multi_add_handle",
            multi_remove_handle = c"curl_multi_remove_handle",
            multi_perform = c"curl_multi_perform",
            multi_poll = c"curl_multi_poll",
            multi_wakeup = c"curl_multi_wakeup",
            multi_info_read = c"curl_multi_info_read",
            share_init = c"curl_share_init",
            share_setopt = c"curl_share_setopt";
            ws
        })
    }
}

/// The function `name` in `library`, as `F`.
///
/// # Safety
///
/// `F` is a function pointer type matching the function's C signature.
unsafe fn function<F: Copy>(library: *mut c_void, name: &CStr) -> Option<F> {
    assert_eq!(size_of::<F>(), size_of::<*mut c_void>());
    // SAFETY: a symbol looked up in a library kept open; the caller's
    // contract makes it an `F`, a function's address on these targets
    // being its data pointer.
    unsafe {
        let symbol = libc::dlsym(library, name.as_ptr());
        (!symbol.is_null()).then(|| std::mem::transmute_copy::<*mut c_void, F>(&symbol))
    }
}

/// The thread that runs every transfer, and what it is told to do.
struct Worker {
    curl: Curl,
    multi: *mut c_void,
    share: *mut c_void,
    commands: Mutex<Vec<Command>>,
}

// SAFETY: the multi and share handles are used on the worker's thread
// alone, but for `curl_multi_wakeup`, which any thread may call; the
// commands are behind their lock.
unsafe impl Send for Worker {}
// SAFETY: as above.
unsafe impl Sync for Worker {}

type LockFn = unsafe extern "C" fn(*mut c_void, c_int, c_int, *mut c_void);
type UnlockFn = unsafe extern "C" fn(*mut c_void, c_int, *mut c_void);

/// A lock for each kind of data the share handle keeps.
struct Locks([std::cell::UnsafeCell<libc::pthread_mutex_t>; 8]);

// SAFETY: the mutexes are made to be used from any thread.
unsafe impl Sync for Locks {}

static LOCKS: Locks =
    Locks([const { std::cell::UnsafeCell::new(libc::PTHREAD_MUTEX_INITIALIZER) }; 8]);

/// `CURLSHOPT_LOCKFUNC`.
unsafe extern "C" fn lock(_: *mut c_void, data: c_int, _: c_int, _: *mut c_void) {
    if let Some(mutex) = LOCKS.0.get(data as usize) {
        // SAFETY: a static mutex, unlocked by `unlock` alone.
        unsafe { libc::pthread_mutex_lock(mutex.get()) };
    }
}

/// `CURLSHOPT_UNLOCKFUNC`.
unsafe extern "C" fn unlock(_: *mut c_void, data: c_int, _: *mut c_void) {
    if let Some(mutex) = LOCKS.0.get(data as usize) {
        // SAFETY: curl unlocks what it locked, on the same thread.
        unsafe { libc::pthread_mutex_unlock(mutex.get()) };
    }
}

enum Command {
    Start(Box<Transfer>),
    /// A socket, opened.
    Socket(Box<Socket>),
    Flow(u64, bool),
    Abort(u64),
}

/// The worker, started on first use; `None` without libcurl.
fn worker() -> Option<&'static Worker> {
    static WORKER: OnceLock<Option<&'static Worker>> = OnceLock::new();
    *WORKER.get_or_init(|| {
        let curl = Curl::open()?;
        // SAFETY: the library's set-up, before any other call into it; the
        // handles made are kept for the process.
        let (multi, share) = unsafe {
            if (curl.global_init)(GLOBAL_DEFAULT) != 0 {
                return None;
            }
            let multi = (curl.multi_init)();
            let share = (curl.share_init)();
            if multi.is_null() || share.is_null() {
                return None;
            }
            // A socket opens on a thread of its own, sharing with the worker.
            (curl.share_setopt)(share, SHARE_LOCK, lock as LockFn);
            (curl.share_setopt)(share, SHARE_UNLOCK, unlock as UnlockFn);
            for data in [LOCK_COOKIE, LOCK_DNS, LOCK_SSL_SESSION] {
                (curl.share_setopt)(share, SHARE_DATA, data);
            }
            (multi, share)
        };
        let worker: &'static Worker = Box::leak(Box::new(Worker {
            curl,
            multi,
            share,
            commands: Mutex::new(Vec::new()),
        }));
        std::thread::Builder::new()
            .name("viso-net".into())
            .spawn(|| worker.run())
            .ok()?;
        Some(worker)
    })
}

impl Worker {
    fn send(&self, command: Command) {
        self.commands
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(command);
        // SAFETY: the multi handle lives for the process; any thread may
        // wake its poll.
        unsafe { (self.curl.multi_wakeup)(self.multi) };
    }

    /// Wakes the worker, to look at its sockets.
    fn wake(&self) {
        // SAFETY: as for `send`.
        unsafe { (self.curl.multi_wakeup)(self.multi) };
    }

    fn run(&'static self) -> ! {
        // Each transfer by key, owned here from its start to its end, and
        // each open socket.
        let mut transfers: HashMap<u64, *mut Transfer> = HashMap::new();
        let mut sockets: Vec<Box<Socket>> = Vec::new();
        let mut waits: Vec<WaitFd> = Vec::new();
        let mut commands = Vec::new();
        loop {
            std::mem::swap(
                &mut commands,
                &mut *self.commands.lock().unwrap_or_else(|e| e.into_inner()),
            );
            for command in commands.drain(..) {
                match command {
                    Command::Start(transfer) => {
                        let key = transfer.key;
                        let transfer = Box::into_raw(transfer);
                        // SAFETY: a transfer this thread now owns.
                        if unsafe { self.begin(transfer) } {
                            transfers.insert(key, transfer);
                        }
                    }
                    Command::Socket(socket) => sockets.push(socket),
                    Command::Flow(key, go) => {
                        if let Some(&transfer) = transfers.get(&key) {
                            let pause = if go { PAUSE_NONE } else { PAUSE_RECEIVE };
                            // SAFETY: a running transfer's handle; letting
                            // it go may call its callbacks here, which reach
                            // the transfer through their own pointer.
                            unsafe { (self.curl.easy_pause)((*transfer).easy, pause) };
                        }
                    }
                    Command::Abort(key) => {
                        if let Some(transfer) = transfers.remove(&key) {
                            // SAFETY: owned here and given up; its exchange
                            // has already failed.
                            drop(unsafe { Box::from_raw(transfer) });
                        }
                    }
                }
            }
            let mut running = 0;
            // SAFETY: the multi handle, on its thread; the callbacks run
            // inside reach each transfer through the pointer it was given.
            unsafe { (self.curl.multi_perform)(self.multi, &mut running) };
            loop {
                let mut left = 0;
                // SAFETY: as above; a message is read before the next call.
                let (message, easy, result) = unsafe {
                    let message = (self.curl.multi_info_read)(self.multi, &mut left);
                    if message.is_null() {
                        break;
                    }
                    ((*message).message, (*message).easy, (*message).data.result)
                };
                if message != MESSAGE_DONE {
                    continue;
                }
                let mut transfer: *mut Transfer = ptr::null_mut();
                // SAFETY: the handle's private pointer is its transfer.
                unsafe { (self.curl.easy_getinfo)(easy, INFO_PRIVATE, &mut transfer) };
                // SAFETY: a transfer this thread owns, its callbacks done.
                let key = unsafe { (*transfer).key };
                if !unsafe { self.done(transfer, result) } {
                    transfers.remove(&key);
                }
            }
            sockets.retain_mut(|socket| socket.pump());
            waits.clear();
            waits.extend(sockets.iter().map(|socket| socket.wait()));
            let wait = sockets
                .iter()
                .filter_map(|socket| socket.deadline())
                .min()
                .map_or(60_000, |at| {
                    at.saturating_duration_since(Instant::now()).as_millis() as c_int + 1
                })
                .min(60_000);
            // SAFETY: as above, with the sockets' own. Woken by a command,
            // a socket, or as curl's own timers need, else by the time a
            // socket needs, at most a minute.
            unsafe {
                (self.curl.multi_poll)(
                    self.multi,
                    waits.as_mut_ptr(),
                    waits.len() as c_uint,
                    wait,
                    ptr::null_mut(),
                )
            };
            for (socket, wait) in sockets.iter_mut().zip(&waits) {
                socket.woke(wait);
            }
        }
    }

    /// Sets `transfer` going; whether it is, else it is told and freed.
    ///
    /// # Safety
    ///
    /// `transfer` came from `Box::into_raw` and is owned by the caller.
    unsafe fn begin(&self, transfer: *mut Transfer) -> bool {
        // SAFETY: the caller's contract; no callback runs while the handle
        // is set up.
        let failed = unsafe {
            if (*transfer).exchange.is_done() {
                None
            } else {
                match self.configure(transfer) {
                    Ok(()) => {
                        (self.curl.multi_add_handle)(self.multi, (*transfer).easy);
                        return true;
                    }
                    Err(error) => Some(error),
                }
            }
        };
        // SAFETY: the caller's contract; the transfer is given up.
        let transfer = unsafe { Box::from_raw(transfer) };
        if let Some(error) = failed {
            transfer.exchange.fail(error);
        }
        false
    }

    /// Sets the handle up for the transfer as it now stands.
    ///
    /// # Safety
    ///
    /// `transfer` is live and owned by this thread, its handle out of the
    /// multi handle.
    unsafe fn configure(&self, transfer: *mut Transfer) -> Result<(), Error> {
        let curl = &self.curl;
        // SAFETY: the caller's contract. Each option is given a value of
        // its type; curl copies strings, and the header list, the error
        // buffer and the transfer outlive the handle's use of them.
        unsafe {
            let t = &mut *transfer;
            if t.easy.is_null() {
                t.easy = (curl.easy_init)();
                if t.easy.is_null() {
                    return Err(Error::Platform("curl could not make a handle".into()));
                }
            } else {
                (curl.easy_reset)(t.easy);
            }
            let easy = t.easy;
            let url = CString::new(t.url.as_str()).map_err(|_| Error::Url(t.url.clone()))?;
            (curl.easy_setopt)(easy, URL, url.as_ptr());
            if (curl.easy_setopt)(easy, PROTOCOLS_STR, c"http,https".as_ptr()) != 0 {
                (curl.easy_setopt)(easy, PROTOCOLS, PROTOCOL_HTTP | PROTOCOL_HTTPS);
            }
            (curl.easy_setopt)(easy, PRIVATE, transfer);
            (curl.easy_setopt)(easy, SHARE, self.share);
            (curl.easy_setopt)(easy, COOKIEFILE, c"".as_ptr());
            (curl.easy_setopt)(easy, NOSIGNAL, 1 as c_long);
            (curl.easy_setopt)(easy, TCP_KEEPALIVE, 1 as c_long);
            (curl.easy_setopt)(easy, SUPPRESS_CONNECT_HEADERS, 1 as c_long);
            t.error = [0; ERROR_SIZE];
            (curl.easy_setopt)(easy, ERRORBUFFER, t.error.as_mut_ptr());
            (curl.easy_setopt)(easy, HEADERFUNCTION, on_header as DataFn);
            (curl.easy_setopt)(easy, HEADERDATA, transfer);
            (curl.easy_setopt)(easy, WRITEFUNCTION, on_data as DataFn);
            (curl.easy_setopt)(easy, WRITEDATA, transfer);
            (curl.easy_setopt)(easy, NOPROGRESS, 0 as c_long);
            (curl.easy_setopt)(easy, XFERINFOFUNCTION, on_progress as ProgressFn);
            (curl.easy_setopt)(easy, XFERINFODATA, transfer);
            // The request's own Accept-Encoding takes the body as it comes.
            if !t.headers.contains("accept-encoding") {
                (curl.easy_setopt)(easy, ACCEPT_ENCODING, c"".as_ptr());
            }
            let sends = t.sends();
            match t.method {
                Method::Head => {
                    (curl.easy_setopt)(easy, NOBODY, 1 as c_long);
                }
                _ if sends => {
                    (curl.easy_setopt)(easy, POST, 1 as c_long);
                    (curl.easy_setopt)(easy, POSTFIELDSIZE_LARGE, t.body.len() as Offset);
                    (curl.easy_setopt)(easy, READFUNCTION, on_read as DataFn);
                    (curl.easy_setopt)(easy, READDATA, transfer);
                    (curl.easy_setopt)(easy, SEEKFUNCTION, on_seek as SeekFn);
                    (curl.easy_setopt)(easy, SEEKDATA, transfer);
                }
                Method::Get => {
                    (curl.easy_setopt)(easy, HTTPGET, 1 as c_long);
                }
                _ => {}
            }
            if !matches!(t.method, Method::Get | Method::Head | Method::Post) {
                let method = CString::new(t.method.as_str()).unwrap_or_default();
                (curl.easy_setopt)(easy, CUSTOMREQUEST, method.as_ptr());
            }
            if !t.list.is_null() {
                (curl.slist_free_all)(t.list);
                t.list = ptr::null_mut();
            }
            let mut lines: Vec<String> = t
                .headers
                .iter()
                .map(|(name, value)| {
                    let line = if value.is_empty() {
                        format!("{name};")
                    } else {
                        format!("{name}: {value}")
                    };
                    line.replace(['\0', '\r', '\n'], "")
                })
                .collect();
            // Nothing the request did not ask for: no waiting on a
            // `100 Continue`, no form type on a body without one.
            if !t.headers.contains("expect") {
                lines.push("Expect:".into());
            }
            if sends && !t.headers.contains("content-type") {
                lines.push("Content-Type:".into());
            }
            for line in lines {
                let line = CString::new(line).unwrap_or_default();
                let list = (curl.slist_append)(t.list, line.as_ptr());
                if list.is_null() {
                    return Err(Error::Platform("curl could not list the headers".into()));
                }
                t.list = list;
            }
            (curl.easy_setopt)(easy, HTTPHEADER, t.list);
            t.status = 0;
            t.fields = Headers::new();
            t.redirecting = false;
            t.reader = t.body.reader();
            t.unread = None;
            t.sent = 0;
        }
        Ok(())
    }

    /// Ends `transfer`, or follows its redirect; whether it goes on.
    ///
    /// # Safety
    ///
    /// `transfer` is live and owned by this thread, its callbacks done; if
    /// it does not go on, it is freed.
    unsafe fn done(&self, transfer: *mut Transfer, result: Code) -> bool {
        // SAFETY: the caller's contract.
        let failed = unsafe {
            let t = &mut *transfer;
            (self.curl.multi_remove_handle)(self.multi, t.easy);
            // Where a redirect goes, as curl resolves it against the URL.
            let to = (result == 0 && t.redirecting)
                .then(|| {
                    let mut to: *const c_char = ptr::null();
                    (self.curl.easy_getinfo)(t.easy, INFO_REDIRECT_URL, &mut to);
                    (!to.is_null()).then(|| CStr::from_ptr(to).to_string_lossy().into_owned())
                })
                .flatten();
            match (result, to) {
                (0, Some(to)) => {
                    t.follow(to);
                    match self.configure(transfer) {
                        Ok(()) => {
                            (self.curl.multi_add_handle)(self.multi, (*transfer).easy);
                            return true;
                        }
                        Err(error) => Some(error),
                    }
                }
                (0, None) => {
                    if !t.responded {
                        let mut status: c_long = 0;
                        (self.curl.easy_getinfo)(t.easy, INFO_RESPONSE_CODE, &mut status);
                        t.respond(status.clamp(0, 999) as u16);
                    }
                    None
                }
                // The body could not be read.
                (_, _) if t.unread.is_some() => t.unread.take().map(Error::Body),
                (code, _) => {
                    let said = CStr::from_ptr(t.error.as_ptr()).to_string_lossy();
                    let said = if said.is_empty() {
                        CStr::from_ptr((self.curl.easy_strerror)(code)).to_string_lossy()
                    } else {
                        said
                    };
                    Some(failure(code, said.into_owned()))
                }
            }
        };
        // SAFETY: the caller's contract; the transfer is given up.
        let transfer = unsafe { Box::from_raw(transfer) };
        match failed {
            Some(error) => transfer.exchange.fail(error),
            None => transfer.exchange.finish(),
        }
        false
    }
}

/// What curl's `code` is, as the client tells it.
fn failure(code: Code, said: String) -> Error {
    match code {
        1 | 3 => Error::Url(said),
        28 => Error::Timeout,
        35 | 51 | 53 | 54 | 58 | 59 | 60 | 64 | 66 | 77 | 80 | 82 | 83 | 90 | 91 | 98 => {
            Error::Tls(said)
        }
        5 | 6 | 7 | 8 | 16 | 18 | 52 | 55 | 56 | 92 | 95 => Error::Connect(said),
        23 | 42 => Error::Cancelled,
        _ => Error::Platform(said),
    }
}

/// A request on its way, owned by the worker's thread once started.
struct Transfer {
    worker: &'static Worker,
    key: u64,
    exchange: Arc<Exchange>,
    method: Method,
    url: String,
    headers: Headers,
    body: Body,
    /// How many more redirects it may follow.
    redirects: u32,
    easy: *mut c_void,
    list: *mut c_void,
    error: [c_char; ERROR_SIZE],
    /// The head coming: its status and fields so far.
    status: u16,
    fields: Headers,
    responded: bool,
    /// Whether the head said to go elsewhere, and it is followed.
    redirecting: bool,
    /// The body as it is read out, what kept it from being read, and how
    /// much was told sent.
    reader: BodyReader,
    unread: Option<String>,
    sent: u64,
}

// SAFETY: made on the requesting thread with no handle; from its start on
// the worker's thread alone touches it.
unsafe impl Send for Transfer {}

impl Drop for Transfer {
    fn drop(&mut self) {
        let curl = &self.worker.curl;
        // SAFETY: the handle and the list are this transfer's, on the
        // worker's thread; removing a handle not in the multi is no-op.
        unsafe {
            if !self.easy.is_null() {
                (curl.multi_remove_handle)(self.worker.multi, self.easy);
                (curl.easy_cleanup)(self.easy);
            }
            if !self.list.is_null() {
                (curl.slist_free_all)(self.list);
            }
        }
    }
}

impl Transfer {
    /// Whether it sends a body: one it has, or an empty one where the
    /// method takes one.
    fn sends(&self) -> bool {
        !self.body.is_empty() || matches!(self.method, Method::Post | Method::Put | Method::Patch)
    }

    fn respond(&mut self, status: u16) {
        self.responded = true;
        let fields = std::mem::take(&mut self.fields);
        self.exchange.respond(status, fields, self.url.clone());
    }

    /// A line of the head.
    fn header(&mut self, line: &[u8]) {
        if self.responded {
            // A chunked body's trailer.
            return;
        }
        let line = String::from_utf8_lossy(line);
        let line = line.trim_end_matches(['\r', '\n']);
        if line.starts_with("HTTP/") {
            self.status = line
                .split_whitespace()
                .nth(1)
                .and_then(|s| s.parse().ok())
                .unwrap_or(0);
            self.fields = Headers::new();
        } else if !line.is_empty() {
            if let Some((name, value)) = line.split_once(':') {
                self.fields.append(name.trim(), value.trim());
            }
        } else if !(100..200).contains(&self.status) {
            self.redirecting = matches!(self.status, 301 | 302 | 303 | 307 | 308)
                && self.redirects > 0
                && self.fields.contains("location");
            if !self.redirecting {
                self.respond(self.status);
            }
        }
    }

    /// Goes on to `to`, as the redirect said.
    fn follow(&mut self, to: String) {
        self.redirects -= 1;
        let fetched = self.status == 303 && self.method != Method::Head
            || matches!(self.status, 301 | 302) && self.method == Method::Post;
        if fetched {
            self.method = Method::Get;
            self.body = Body::Empty;
            self.headers.remove("content-type");
        }
        if origin(&to) != origin(&self.url) {
            self.headers.remove("authorization");
            self.headers.remove("cookie");
        }
        self.url = to;
    }

    /// A chunk of the body.
    fn data(&mut self, data: &[u8]) {
        if self.redirecting {
            return;
        }
        if !self.responded {
            self.respond(self.status);
        }
        self.exchange.receive(data.to_vec());
    }

    /// Fills `buffer` from the body; how much it took, or curl's word to
    /// stop.
    fn read(&mut self, buffer: &mut [u8]) -> usize {
        match self.reader.read(buffer) {
            Ok(n) => n,
            Err(error) => {
                self.unread = Some(error.to_string());
                READ_ABORT
            }
        }
    }
}

/// `CURLOPT_HEADERFUNCTION`: a line of the head.
unsafe extern "C" fn on_header(
    data: *mut c_char,
    size: usize,
    count: usize,
    transfer: *mut c_void,
) -> usize {
    let n = size * count;
    // SAFETY: curl hands over the transfer it was given and `n` bytes,
    // on the worker's thread, no other reference to the transfer live.
    unsafe { (*transfer.cast::<Transfer>()).header(std::slice::from_raw_parts(data.cast(), n)) };
    n
}

/// `CURLOPT_WRITEFUNCTION`: a chunk of the body.
unsafe extern "C" fn on_data(
    data: *mut c_char,
    size: usize,
    count: usize,
    transfer: *mut c_void,
) -> usize {
    let n = size * count;
    // SAFETY: as for the head.
    unsafe { (*transfer.cast::<Transfer>()).data(std::slice::from_raw_parts(data.cast(), n)) };
    n
}

/// `CURLOPT_READFUNCTION`: the next of the body to send.
unsafe extern "C" fn on_read(
    buffer: *mut c_char,
    size: usize,
    count: usize,
    transfer: *mut c_void,
) -> usize {
    // SAFETY: as for the head; the buffer is `size * count` bytes to write.
    unsafe {
        (*transfer.cast::<Transfer>())
            .read(std::slice::from_raw_parts_mut(buffer.cast(), size * count))
    }
}

/// `CURLOPT_SEEKFUNCTION`: send the body again from `offset`.
unsafe extern "C" fn on_seek(transfer: *mut c_void, offset: Offset, origin: c_int) -> c_int {
    // SAFETY: as for the head.
    let t = unsafe { &mut *transfer.cast::<Transfer>() };
    match u64::try_from(offset) {
        Ok(at) if origin == libc::SEEK_SET && at <= t.body.len() && t.reader.seek(at).is_ok() => {
            SEEK_OK
        }
        _ => SEEK_FAIL,
    }
}

/// `CURLOPT_XFERINFOFUNCTION`: so much went and came.
unsafe extern "C" fn on_progress(
    transfer: *mut c_void,
    _down_total: Offset,
    _down: Offset,
    _up_total: Offset,
    up: Offset,
) -> c_int {
    // SAFETY: as for the head.
    let t = unsafe { &mut *transfer.cast::<Transfer>() };
    let up = up.max(0) as u64;
    if up > t.sent && t.sends() {
        t.sent = up;
        t.exchange.sent(up, Some(t.body.len()));
    }
    0
}

struct Libcurl;

impl Transport for Libcurl {
    fn start(&self, request: &Request, exchange: Arc<Exchange>) {
        static NEXT_KEY: AtomicU64 = AtomicU64::new(1);
        let Some(worker) = worker() else {
            return exchange.fail(Error::Unsupported);
        };
        let key = NEXT_KEY.fetch_add(1, Ordering::Relaxed);
        worker.send(Command::Start(Box::new(Transfer {
            worker,
            key,
            exchange: exchange.clone(),
            method: request.method,
            url: request.url.clone(),
            headers: request.headers.clone(),
            body: request.body.clone(),
            redirects: request.redirects,
            easy: ptr::null_mut(),
            list: ptr::null_mut(),
            error: [0; ERROR_SIZE],
            status: 0,
            fields: Headers::new(),
            responded: false,
            redirecting: false,
            reader: request.body.reader(),
            unread: None,
            sent: 0,
        })));
        exchange.on_flow(move |go| worker.send(Command::Flow(key, go)));
        exchange.on_abort(move || worker.send(Command::Abort(key)));
    }

    fn connect(&self, request: &Request, protocols: &[String], channel: Arc<Channel>) {
        socket::connect(request, protocols, channel);
    }
}

pub(crate) fn transport() -> Arc<dyn Transport> {
    Arc::new(Libcurl)
}
