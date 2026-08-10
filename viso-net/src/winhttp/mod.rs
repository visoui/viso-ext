//! Windows: WinHTTP in its asynchronous mode, one session for the process
//! with the system's proxy settings, its cookies, HTTP/2 and gzip. The
//! body is read a buffer at a time, the next read asked for only while the
//! app keeps up, so a body it reads slower holds the connection back.
//!
//! Redirects are followed here rather than by WinHTTP, as the other
//! platforms follow them: one past the last allowed is the answer, a 303
//! (and a 301 or 302 after a POST) is fetched, and one to another origin
//! drops the request's credentials.
//!
//! A WebSocket is WinHTTP's own, on the same session.

mod socket;

use std::ffi::c_void;
use std::ptr;
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};

use windows_sys::Win32::Foundation::{ERROR_INSUFFICIENT_BUFFER, GetLastError};
use windows_sys::Win32::Networking::WinHttp::{
    URL_COMPONENTS, WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, WINHTTP_ACCESS_TYPE_DEFAULT_PROXY,
    WINHTTP_ADDREQ_FLAG_ADD, WINHTTP_ASYNC_RESULT, WINHTTP_CALLBACK_STATUS_HANDLE_CLOSING,
    WINHTTP_CALLBACK_STATUS_HEADERS_AVAILABLE, WINHTTP_CALLBACK_STATUS_READ_COMPLETE,
    WINHTTP_CALLBACK_STATUS_REQUEST_ERROR, WINHTTP_CALLBACK_STATUS_SENDREQUEST_COMPLETE,
    WINHTTP_CALLBACK_STATUS_WRITE_COMPLETE, WINHTTP_DECOMPRESSION_FLAG_DEFLATE,
    WINHTTP_DECOMPRESSION_FLAG_GZIP, WINHTTP_DISABLE_REDIRECTS, WINHTTP_FLAG_ASYNC,
    WINHTTP_FLAG_ESCAPE_DISABLE, WINHTTP_FLAG_ESCAPE_DISABLE_QUERY, WINHTTP_FLAG_SECURE,
    WINHTTP_INTERNET_SCHEME_HTTPS, WINHTTP_OPTION_CONTEXT_VALUE, WINHTTP_OPTION_DECOMPRESSION,
    WINHTTP_OPTION_DISABLE_FEATURE, WINHTTP_OPTION_ENABLE_HTTP_PROTOCOL,
    WINHTTP_PROTOCOL_FLAG_HTTP2, WINHTTP_QUERY_FLAG_NUMBER, WINHTTP_QUERY_RAW_HEADERS_CRLF,
    WINHTTP_QUERY_STATUS_CODE, WinHttpAddRequestHeaders, WinHttpCloseHandle, WinHttpConnect,
    WinHttpCrackUrl, WinHttpOpen, WinHttpOpenRequest, WinHttpQueryHeaders, WinHttpReadData,
    WinHttpReceiveResponse, WinHttpSendRequest, WinHttpSetOption, WinHttpSetStatusCallback,
    WinHttpSetTimeouts, WinHttpWriteData,
};

use crate::address::{origin, resolve};
use std::io::Read;

use crate::{Body, BodyReader, Channel, Error, Exchange, Headers, Method, Request, Transport};

/// How much of the body is read, and sent, at a time.
const BUFFER: usize = 64 * 1024;

/// The notifications the session's callback takes: every completion, and
/// a handle's closing.
const NOTIFIED: u32 = 0x007e_0000 | WINHTTP_CALLBACK_STATUS_HANDLE_CLOSING;

/// What WinHTTP gives back for a callback it could not set.
const NO_CALLBACK: usize = usize::MAX;

/// The process's session, its callback set.
struct Session(*mut c_void);

// SAFETY: a WinHTTP handle may be used from any thread.
unsafe impl Send for Session {}
// SAFETY: as above.
unsafe impl Sync for Session {}

fn session() -> Option<&'static Session> {
    static SESSION: OnceLock<Option<Session>> = OnceLock::new();
    SESSION
        .get_or_init(|| {
            let agent = wide("viso-net");
            // SAFETY: a NUL-terminated agent; the proxy names may be null.
            // The automatic proxy needs Windows 8.1; before it, the
            // configured one.
            let session = unsafe {
                let open = |access| {
                    WinHttpOpen(
                        agent.as_ptr(),
                        access,
                        ptr::null(),
                        ptr::null(),
                        WINHTTP_FLAG_ASYNC,
                    )
                };
                let session = open(WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY);
                if session.is_null() {
                    open(WINHTTP_ACCESS_TYPE_DEFAULT_PROXY)
                } else {
                    session
                }
            };
            if session.is_null() {
                return None;
            }
            // SAFETY: the session just opened; each option is given a u32,
            // and one a version of Windows lacks is left as it is.
            unsafe {
                set_u32(
                    session,
                    WINHTTP_OPTION_ENABLE_HTTP_PROTOCOL,
                    WINHTTP_PROTOCOL_FLAG_HTTP2,
                );
                set_u32(
                    session,
                    WINHTTP_OPTION_DECOMPRESSION,
                    WINHTTP_DECOMPRESSION_FLAG_GZIP | WINHTTP_DECOMPRESSION_FLAG_DEFLATE,
                );
                let previous = WinHttpSetStatusCallback(session, Some(callback), NOTIFIED, 0);
                if previous.map_or(0, |f| f as usize) == NO_CALLBACK {
                    WinHttpCloseHandle(session);
                    return None;
                }
            }
            Some(Session(session))
        })
        .as_ref()
}

/// Sets `option` of `handle` to `value`; whether it took.
///
/// # Safety
///
/// `handle` is a live WinHTTP handle and `option` one that takes a u32.
unsafe fn set_u32(handle: *mut c_void, option: u32, value: u32) -> bool {
    // SAFETY: the caller's contract; the value outlives the call.
    unsafe { WinHttpSetOption(handle, option, (&raw const value).cast(), 4) != 0 }
}

/// `text` as UTF-16, NUL-terminated.
fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

/// A request on its way, shared by its handles' callbacks: each handle
/// holds a reference as its context, given back as the handle closes.
struct Call {
    exchange: Arc<Exchange>,
    state: Mutex<State>,
}

struct State {
    method: Method,
    url: String,
    headers: Headers,
    body: Body,
    /// How many more redirects it may follow.
    redirects: u32,
    connect: *mut c_void,
    request: *mut c_void,
    /// How much of the body has gone.
    sent: usize,
    /// What a read fills, kept until it completes.
    buffer: Box<[u8]>,
    /// The body as it is read out, a buffer at a time, each kept until
    /// its write completes.
    reader: BodyReader,
    outgoing: Box<[u8]>,
    /// Whether the body is being read, a read is out, the app holds it
    /// back, the request was given up.
    responded: bool,
    reading: bool,
    held: bool,
    given_up: bool,
}

// SAFETY: the handles are used from any thread, as WinHTTP allows.
unsafe impl Send for State {}

impl Call {
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Opens a request for the URL as it now stands, and sends it. No
    /// lock is held across a call into WinHTTP, which may call back on the
    /// calling thread.
    fn open(self: &Arc<Self>) -> Result<(), Error> {
        let Some(session) = session() else {
            return Err(Error::Unsupported);
        };
        let (url, method, headers, total) = {
            let state = self.state();
            (
                state.url.clone(),
                state.method,
                state.headers.clone(),
                state.body.len(),
            )
        };
        let (secure, host, port, path) = crack(&url)?;
        let total = u32::try_from(total)
            .map_err(|_| Error::Platform("WinHTTP sends a body of 4 GiB at most".into()))?;
        // SAFETY: NUL-terminated strings outliving each call; each handle
        // made is recorded before anything can call back for it, and
        // closed once, by whoever takes it from the state.
        unsafe {
            let connect = WinHttpConnect(session.0, wide(&host).as_ptr(), port, 0);
            if connect.is_null() {
                return Err(last_failure());
            }
            let flags = WINHTTP_FLAG_ESCAPE_DISABLE
                | WINHTTP_FLAG_ESCAPE_DISABLE_QUERY
                | if secure { WINHTTP_FLAG_SECURE } else { 0 };
            let request = WinHttpOpenRequest(
                connect,
                wide(method.as_str()).as_ptr(),
                wide(&path).as_ptr(),
                ptr::null(),
                ptr::null(),
                ptr::null(),
                flags,
            );
            if request.is_null() {
                let error = last_failure();
                WinHttpCloseHandle(connect);
                return Err(error);
            }
            let context = Arc::into_raw(self.clone()) as usize;
            if WinHttpSetOption(
                request,
                WINHTTP_OPTION_CONTEXT_VALUE,
                (&raw const context).cast(),
                size_of::<usize>() as u32,
            ) == 0
            {
                let error = last_failure();
                drop(Arc::from_raw(context as *const Call));
                WinHttpCloseHandle(request);
                WinHttpCloseHandle(connect);
                return Err(error);
            }
            {
                let mut state = self.state();
                if state.given_up {
                    drop(state);
                    WinHttpCloseHandle(request);
                    WinHttpCloseHandle(connect);
                    return Ok(());
                }
                state.connect = connect;
                state.request = request;
                state.sent = 0;
                state.reader = state.body.reader();
                state.responded = false;
            }
            set_u32(
                request,
                WINHTTP_OPTION_DISABLE_FEATURE,
                WINHTTP_DISABLE_REDIRECTS,
            );
            // The crate keeps the app's timeouts; the system's for
            // connecting stays.
            WinHttpSetTimeouts(request, 0, 60_000, 0, 0);
            let mut lines = String::new();
            for (name, value) in headers.iter() {
                let field = format!("{name}: {value}").replace(['\0', '\r', '\n'], "");
                lines.push_str(&field);
                lines.push_str("\r\n");
            }
            if !lines.is_empty() {
                let lines = wide(&lines);
                WinHttpAddRequestHeaders(
                    request,
                    lines.as_ptr(),
                    u32::MAX,
                    WINHTTP_ADDREQ_FLAG_ADD,
                );
            }
            if WinHttpSendRequest(request, ptr::null(), 0, ptr::null(), 0, total, context) == 0 {
                let error = last_failure();
                let handles = self.state().take_handles();
                close(handles);
                return Err(error);
            }
        }
        Ok(())
    }

    /// Sends the next of the body, or asks for the response once it went.
    fn send_next(&self, request: *mut c_void) {
        let next = {
            let mut state = self.state();
            if state.given_up || state.request != request {
                return;
            }
            let state = &mut *state;
            state
                .reader
                .read(&mut state.outgoing)
                .map(|n| (n > 0).then_some((state.outgoing.as_ptr(), n as u32)))
        };
        let next = match next {
            Ok(next) => next,
            Err(error) => return self.fail(request, Error::Body(error.to_string())),
        };
        // SAFETY: the bytes are the state's, kept until the handle closes
        // and written to by no one while the write is out.
        let asked = unsafe {
            match next {
                Some((bytes, n)) => WinHttpWriteData(request, bytes.cast(), n, ptr::null_mut()),
                None => WinHttpReceiveResponse(request, ptr::null_mut()),
            }
        };
        if asked == 0 {
            self.fail(request, last_failure());
        }
    }

    /// So many bytes of the body went.
    fn wrote(&self, request: *mut c_void, n: u32) {
        let (sent, total) = {
            let mut state = self.state();
            if state.request != request {
                return;
            }
            state.sent += n as usize;
            (state.sent as u64, state.body.len())
        };
        self.exchange.sent(sent, Some(total));
        self.send_next(request);
    }

    /// The response's head came: followed where it redirects, else told.
    fn head(self: &Arc<Self>, request: *mut c_void) {
        let mut status: u32 = 0;
        let mut length = 4u32;
        // SAFETY: the request's handle, in its callback; the number is
        // written into a u32 of that length.
        unsafe {
            WinHttpQueryHeaders(
                request,
                WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
                ptr::null(),
                (&raw mut status).cast(),
                &mut length,
                ptr::null_mut(),
            );
        }
        let fields = raw_headers(request);
        let status = status.min(999) as u16;
        let location = fields.get("location").map(str::to_owned);
        let redirect = {
            let mut state = self.state();
            if state.given_up || state.request != request {
                return;
            }
            match location {
                Some(to)
                    if matches!(status, 301 | 302 | 303 | 307 | 308) && state.redirects > 0 =>
                {
                    let to = resolve(&state.url, &to);
                    state.follow(status, to);
                    Some(state.take_handles())
                }
                _ => {
                    state.responded = true;
                    None
                }
            }
        };
        match redirect {
            Some(handles) => {
                close(handles);
                if let Err(error) = self.open() {
                    self.exchange.fail(error);
                }
            }
            None => {
                let url = self.state().url.clone();
                self.exchange.respond(status, fields, url);
                self.read();
            }
        }
    }

    /// Asks for the next of the body, unless a read is out or the app
    /// holds it back.
    fn read(&self) {
        let (request, buffer) = {
            let mut state = self.state();
            if !state.responded || state.reading || state.held || state.given_up {
                return;
            }
            state.reading = true;
            (state.request, state.buffer.as_mut_ptr())
        };
        // SAFETY: the buffer is the state's, kept until the handle closes
        // and touched by no one while the read is out.
        if unsafe { WinHttpReadData(request, buffer.cast(), BUFFER as u32, ptr::null_mut()) } == 0 {
            self.fail(request, last_failure());
        }
    }

    /// A read gave `n` bytes; none is the body's end.
    fn data(&self, request: *mut c_void, n: u32) {
        let chunk = {
            let mut state = self.state();
            if state.request != request {
                return;
            }
            state.reading = false;
            state.buffer[..n as usize].to_vec()
        };
        if chunk.is_empty() {
            let handles = self.state().take_handles();
            close(handles);
            return self.exchange.finish();
        }
        self.exchange.receive(chunk);
        self.read();
    }

    /// The request failed with WinHTTP's `error`.
    fn fail(&self, request: *mut c_void, error: Error) {
        let handles = {
            let mut state = self.state();
            if state.request != request {
                return;
            }
            state.take_handles()
        };
        close(handles);
        self.exchange.fail(error);
    }

    /// Holds the body back (`false`) or reads on (`true`).
    fn flow(&self, go: bool) {
        self.state().held = !go;
        if go {
            self.read();
        }
    }

    /// The app gave the request up.
    fn give_up(&self) {
        let handles = {
            let mut state = self.state();
            state.given_up = true;
            state.take_handles()
        };
        close(handles);
    }
}

impl State {
    /// Goes on to `to`, as a redirect with `status` said.
    fn follow(&mut self, status: u16, to: String) {
        self.redirects -= 1;
        let fetched = status == 303 && self.method != Method::Head
            || matches!(status, 301 | 302) && self.method == Method::Post;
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

    /// The handles, for the caller to close outside the lock.
    fn take_handles(&mut self) -> [*mut c_void; 2] {
        let handles = [self.request, self.connect];
        self.request = ptr::null_mut();
        self.connect = ptr::null_mut();
        handles
    }
}

/// Closes a request's handle, then its connection's.
fn close(handles: [*mut c_void; 2]) {
    for handle in handles.into_iter().filter(|h| !h.is_null()) {
        // SAFETY: a handle taken from the state, so closed once.
        unsafe { WinHttpCloseHandle(handle) };
    }
}

/// `url`'s parts: whether it is HTTPS, its host, port, and path with the
/// query.
fn crack(url: &str) -> Result<(bool, String, u16, String), Error> {
    let url = url.split('#').next().unwrap_or(url);
    let text: Vec<u16> = url.encode_utf16().collect();
    // SAFETY: plain C data, null pointers and zeros a valid start.
    let mut parts: URL_COMPONENTS = unsafe { std::mem::zeroed() };
    parts.dwStructSize = size_of::<URL_COMPONENTS>() as u32;
    // Each part found where it lies in the text.
    parts.dwSchemeLength = u32::MAX;
    parts.dwHostNameLength = u32::MAX;
    parts.dwUrlPathLength = u32::MAX;
    parts.dwExtraInfoLength = u32::MAX;
    // SAFETY: the text and its length; the parts point into it, read
    // while it lives.
    let (host, path) = unsafe {
        if WinHttpCrackUrl(text.as_ptr(), text.len() as u32, 0, &mut parts) == 0 {
            return Err(Error::Url(format!("{url:?} is not a URL")));
        }
        let piece = |at: *mut u16, n: u32| {
            if at.is_null() {
                String::new()
            } else {
                String::from_utf16_lossy(std::slice::from_raw_parts(at, n as usize))
            }
        };
        let path = piece(parts.lpszUrlPath, parts.dwUrlPathLength)
            + &piece(parts.lpszExtraInfo, parts.dwExtraInfoLength);
        (piece(parts.lpszHostName, parts.dwHostNameLength), path)
    };
    let path = if path.is_empty() {
        "/".to_owned()
    } else {
        path
    };
    Ok((
        parts.nScheme == WINHTTP_INTERNET_SCHEME_HTTPS,
        host,
        parts.nPort,
        path,
    ))
}

/// The response's header fields.
fn raw_headers(request: *mut c_void) -> Headers {
    let mut bytes = 0u32;
    // SAFETY: the request's handle; the first call only measures, the
    // second fills a buffer of that many bytes.
    let text = unsafe {
        WinHttpQueryHeaders(
            request,
            WINHTTP_QUERY_RAW_HEADERS_CRLF,
            ptr::null(),
            ptr::null_mut(),
            &mut bytes,
            ptr::null_mut(),
        );
        if GetLastError() != ERROR_INSUFFICIENT_BUFFER {
            return Headers::new();
        }
        let mut buffer = vec![0u16; (bytes as usize).div_ceil(2)];
        if WinHttpQueryHeaders(
            request,
            WINHTTP_QUERY_RAW_HEADERS_CRLF,
            ptr::null(),
            buffer.as_mut_ptr().cast(),
            &mut bytes,
            ptr::null_mut(),
        ) == 0
        {
            return Headers::new();
        }
        buffer.truncate(bytes as usize / 2);
        String::from_utf16_lossy(&buffer)
    };
    // The status line first, then a field a line.
    text.split("\r\n")
        .skip(1)
        .filter_map(|line| line.split_once(':'))
        .map(|(name, value)| (name.trim().to_owned(), value.trim().to_owned()))
        .collect()
}

/// The calling thread's last WinHTTP error.
fn last_failure() -> Error {
    // SAFETY: reads the thread's last error.
    failure(unsafe { GetLastError() })
}

/// What WinHTTP's `code` is, as the client tells it.
fn failure(code: u32) -> Error {
    let said = format!("WinHTTP error {code}");
    match code {
        12002 => Error::Timeout,
        12017 => Error::Cancelled,
        12005 | 12006 => Error::Url(said),
        12037 | 12038 | 12044 | 12045 | 12057 | 12157 | 12169 | 12170 | 12175 | 12179 => {
            Error::Tls(said)
        }
        12007 | 12029 | 12030 | 12031 | 12152 => Error::Connect(said),
        _ => Error::Platform(said),
    }
}

/// The session's callback, for every handle under it.
unsafe extern "system" fn callback(
    handle: *mut c_void,
    context: usize,
    status: u32,
    info: *mut c_void,
    length: u32,
) {
    if context == 0 {
        return;
    }
    if status == WINHTTP_CALLBACK_STATUS_HANDLE_CLOSING {
        // SAFETY: the handle's own reference, given back once, last.
        drop(unsafe { Arc::from_raw(context as *const Call) });
        return;
    }
    // SAFETY: the handle's reference keeps the call alive until it closes,
    // which is the last callback; a borrowed clone is taken for the body.
    let call = unsafe {
        Arc::increment_strong_count(context as *const Call);
        Arc::from_raw(context as *const Call)
    };
    match status {
        WINHTTP_CALLBACK_STATUS_SENDREQUEST_COMPLETE => call.send_next(handle),
        WINHTTP_CALLBACK_STATUS_WRITE_COMPLETE => {
            // SAFETY: a write's completion gives the bytes written.
            call.wrote(handle, unsafe { *info.cast::<u32>() });
        }
        WINHTTP_CALLBACK_STATUS_HEADERS_AVAILABLE => call.head(handle),
        WINHTTP_CALLBACK_STATUS_READ_COMPLETE => call.data(handle, length),
        WINHTTP_CALLBACK_STATUS_REQUEST_ERROR => {
            // SAFETY: an error's completion gives its result.
            let result = unsafe { &*info.cast::<WINHTTP_ASYNC_RESULT>() };
            call.fail(handle, failure(result.dwError));
        }
        _ => {}
    }
}

struct WinHttp;

impl Transport for WinHttp {
    fn start(&self, request: &Request, exchange: Arc<Exchange>) {
        let call = Arc::new(Call {
            exchange: exchange.clone(),
            state: Mutex::new(State {
                method: request.method,
                url: request.url.clone(),
                headers: request.headers.clone(),
                body: request.body.clone(),
                redirects: request.redirects,
                connect: ptr::null_mut(),
                request: ptr::null_mut(),
                sent: 0,
                buffer: vec![0; BUFFER].into_boxed_slice(),
                reader: request.body.reader(),
                outgoing: vec![0; BUFFER].into_boxed_slice(),
                responded: false,
                reading: false,
                held: false,
                given_up: false,
            }),
        });
        exchange.on_flow({
            let call = call.clone();
            move |go| call.flow(go)
        });
        exchange.on_abort({
            let call = call.clone();
            move || call.give_up()
        });
        if let Err(error) = call.open() {
            exchange.fail(error);
        }
    }

    fn connect(&self, request: &Request, protocols: &[String], channel: Arc<Channel>) {
        socket::connect(request, protocols, channel);
    }
}

pub(crate) fn transport() -> Arc<dyn Transport> {
    Arc::new(WinHttp)
}
