//! WebSocket over WinHTTP: the request upgraded, then its messages read
//! one at a time, the next asked for only while the app keeps up. WinHTTP
//! pings the server itself; one send is out at a time, and the app's close
//! goes once its sends went.

use std::collections::VecDeque;
use std::ffi::c_void;
use std::ptr;
use std::sync::{Arc, Mutex, MutexGuard, Weak};

use windows_sys::Win32::Networking::WinHttp::{
    WINHTTP_ASYNC_RESULT, WINHTTP_CALLBACK_STATUS_CLOSE_COMPLETE,
    WINHTTP_CALLBACK_STATUS_HANDLE_CLOSING, WINHTTP_CALLBACK_STATUS_HEADERS_AVAILABLE,
    WINHTTP_CALLBACK_STATUS_READ_COMPLETE, WINHTTP_CALLBACK_STATUS_REQUEST_ERROR,
    WINHTTP_CALLBACK_STATUS_SENDREQUEST_COMPLETE, WINHTTP_CALLBACK_STATUS_SHUTDOWN_COMPLETE,
    WINHTTP_CALLBACK_STATUS_WRITE_COMPLETE, WINHTTP_DISABLE_REDIRECTS, WINHTTP_FLAG_ESCAPE_DISABLE,
    WINHTTP_FLAG_ESCAPE_DISABLE_QUERY, WINHTTP_FLAG_SECURE, WINHTTP_OPTION_CONTEXT_VALUE,
    WINHTTP_OPTION_DISABLE_FEATURE, WINHTTP_OPTION_UPGRADE_TO_WEB_SOCKET,
    WINHTTP_QUERY_FLAG_NUMBER, WINHTTP_QUERY_STATUS_CODE, WINHTTP_WEB_SOCKET_ASYNC_RESULT,
    WINHTTP_WEB_SOCKET_BINARY_MESSAGE_BUFFER_TYPE, WINHTTP_WEB_SOCKET_BUFFER_TYPE,
    WINHTTP_WEB_SOCKET_CLOSE_BUFFER_TYPE, WINHTTP_WEB_SOCKET_STATUS,
    WINHTTP_WEB_SOCKET_UTF8_MESSAGE_BUFFER_TYPE, WinHttpAddRequestHeaders, WinHttpCloseHandle,
    WinHttpConnect, WinHttpOpenRequest, WinHttpQueryHeaders, WinHttpReceiveResponse,
    WinHttpSendRequest, WinHttpSetOption, WinHttpSetStatusCallback, WinHttpSetTimeouts,
    WinHttpWebSocketClose, WinHttpWebSocketCompleteUpgrade, WinHttpWebSocketQueryCloseStatus,
    WinHttpWebSocketReceive, WinHttpWebSocketSend, WinHttpWebSocketShutdown,
};

use super::{
    BUFFER, NO_CALLBACK, crack, failure, last_failure, raw_headers, session, set_u32, wide,
};
use crate::socket::refused;
use crate::{Channel, Error, Link, Message, Request, Sent};

/// The notifications a socket's handles take.
const NOTIFIED: u32 = WINHTTP_CALLBACK_STATUS_SENDREQUEST_COMPLETE
    | WINHTTP_CALLBACK_STATUS_HEADERS_AVAILABLE
    | WINHTTP_CALLBACK_STATUS_READ_COMPLETE
    | WINHTTP_CALLBACK_STATUS_WRITE_COMPLETE
    | WINHTTP_CALLBACK_STATUS_REQUEST_ERROR
    | WINHTTP_CALLBACK_STATUS_CLOSE_COMPLETE
    | WINHTTP_CALLBACK_STATUS_SHUTDOWN_COMPLETE
    | WINHTTP_CALLBACK_STATUS_HANDLE_CLOSING;

/// A WebSocket, shared by its handles' callbacks and its channel: each
/// handle holds a reference as its context, given back as it closes.
struct Socket {
    channel: Weak<Channel>,
    state: Mutex<State>,
}

struct State {
    connect: *mut c_void,
    /// The upgrading request, then the socket it became.
    request: *mut c_void,
    socket: *mut c_void,
    protocol: Option<String>,
    /// What a read fills, kept until it completes, and the message so far.
    buffer: Box<[u8]>,
    incoming: Vec<u8>,
    reading: bool,
    held: bool,
    /// Messages to send, and the one out, kept until its write completes.
    out: VecDeque<(Vec<u8>, WINHTTP_WEB_SOCKET_BUFFER_TYPE, Sent)>,
    sending: Option<(Vec<u8>, Sent)>,
    /// The close the app asked for, and whether it went.
    closing: Option<(u16, String)>,
    close_sent: bool,
    done: bool,
}

// SAFETY: the handles are used from any thread, as WinHTTP allows.
unsafe impl Send for State {}

impl State {
    /// The handles, for the caller to close outside the lock.
    fn take_handles(&mut self) -> [*mut c_void; 3] {
        self.done = true;
        let handles = [self.socket, self.request, self.connect];
        self.socket = ptr::null_mut();
        self.request = ptr::null_mut();
        self.connect = ptr::null_mut();
        handles
    }
}

fn close(handles: impl IntoIterator<Item = *mut c_void>) {
    for handle in handles.into_iter().filter(|h| !h.is_null()) {
        // SAFETY: a handle taken from the state, so closed once.
        unsafe { WinHttpCloseHandle(handle) };
    }
}

impl Socket {
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Ends it: every handle closed, the sends not gone told so.
    fn end(&self, ended: Result<(u16, String), Error>) {
        let (handles, left) = {
            let mut state = self.state();
            let sending = state.sending.take().map(|(_, sent)| sent);
            let left: Vec<Sent> = state
                .out
                .drain(..)
                .map(|(_, _, sent)| sent)
                .chain(sending)
                .collect();
            (state.take_handles(), left)
        };
        close(handles);
        for sent in left {
            sent(Err(Error::Closed(1006, String::new())));
        }
        if let Some(channel) = self.channel.upgrade() {
            match ended {
                Ok((code, reason)) => channel.closed(code, reason),
                Err(error) => channel.fail(error),
            }
        }
    }

    /// Opens the upgrading request and sends it. No lock is held across a
    /// call into WinHTTP, which may call back on the calling thread.
    fn open(self: &Arc<Self>, url: &str, lines: &str) -> Result<(), Error> {
        let session = session().ok_or(Error::Unsupported)?;
        // WinHTTP takes a WebSocket's URL by its HTTP scheme.
        let url = match url.split_once("://") {
            Some(("wss", rest)) => format!("https://{rest}"),
            Some((_, rest)) => format!("http://{rest}"),
            None => url.to_owned(),
        };
        let (secure, host, port, path) = crack(&url)?;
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
                wide("GET").as_ptr(),
                wide(&path).as_ptr(),
                ptr::null(),
                ptr::null(),
                ptr::null(),
                flags,
            );
            if request.is_null() {
                let error = last_failure();
                close([connect]);
                return Err(error);
            }
            let previous = WinHttpSetStatusCallback(request, Some(callback), NOTIFIED, 0);
            let context = Arc::into_raw(self.clone()) as usize;
            if previous.map_or(0, |f| f as usize) == NO_CALLBACK
                || WinHttpSetOption(
                    request,
                    WINHTTP_OPTION_CONTEXT_VALUE,
                    (&raw const context).cast(),
                    size_of::<usize>() as u32,
                ) == 0
            {
                let error = last_failure();
                drop(Arc::from_raw(context as *const Socket));
                close([request, connect]);
                return Err(error);
            }
            {
                let mut state = self.state();
                if state.done {
                    drop(state);
                    close([request, connect]);
                    return Ok(());
                }
                state.connect = connect;
                state.request = request;
            }
            WinHttpSetOption(
                request,
                WINHTTP_OPTION_UPGRADE_TO_WEB_SOCKET,
                ptr::null(),
                0,
            );
            set_u32(
                request,
                WINHTTP_OPTION_DISABLE_FEATURE,
                WINHTTP_DISABLE_REDIRECTS,
            );
            // The crate keeps the opening's timeout; a socket is quiet as
            // long as it likes.
            WinHttpSetTimeouts(request, 0, 60_000, 0, 0);
            if !lines.is_empty() {
                let lines = wide(lines);
                WinHttpAddRequestHeaders(
                    request,
                    lines.as_ptr(),
                    u32::MAX,
                    windows_sys::Win32::Networking::WinHttp::WINHTTP_ADDREQ_FLAG_ADD,
                );
            }
            if WinHttpSendRequest(request, ptr::null(), 0, ptr::null(), 0, 0, context) == 0 {
                let error = last_failure();
                let handles = self.state().take_handles();
                close(handles);
                return Err(error);
            }
        }
        Ok(())
    }

    /// The request went: asks for the answer.
    fn sent_request(&self, request: *mut c_void) {
        // SAFETY: the request's handle, in its callback.
        if unsafe { WinHttpReceiveResponse(request, ptr::null_mut()) } == 0 {
            self.end(Err(last_failure()));
        }
    }

    /// The answer came: upgraded where the server took it.
    fn answered(self: &Arc<Self>, request: *mut c_void) {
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
        if status != 101 {
            return self.end(Err(refused(status.min(999) as u16, fields)));
        }
        let context = Arc::into_raw(self.clone()) as usize;
        // SAFETY: the request's handle, answered with 101; the socket takes
        // the reference as its context, given back as it closes.
        let socket = unsafe {
            let socket = WinHttpWebSocketCompleteUpgrade(request, context);
            if !socket.is_null() {
                WinHttpSetStatusCallback(socket, Some(callback), NOTIFIED, 0);
            }
            socket
        };
        if socket.is_null() {
            let error = last_failure();
            // SAFETY: the reference not taken by a socket.
            drop(unsafe { Arc::from_raw(context as *const Socket) });
            return self.end(Err(error));
        }
        let request = {
            let mut state = self.state();
            if state.done {
                drop(state);
                return close([socket]);
            }
            state.socket = socket;
            state.protocol = fields.get("sec-websocket-protocol").map(str::to_owned);
            std::mem::replace(&mut state.request, ptr::null_mut())
        };
        // Done with, once upgraded.
        close([request]);
        let protocol = self.state().protocol.clone();
        if let Some(channel) = self.channel.upgrade() {
            channel.opened(protocol);
        }
        self.read();
        self.send_next();
    }

    /// Asks for the next of a message, unless one is out or the app holds
    /// it back.
    fn read(&self) {
        let (socket, buffer) = {
            let mut state = self.state();
            if state.reading || state.held || state.done || state.socket.is_null() {
                return;
            }
            state.reading = true;
            (state.socket, state.buffer.as_mut_ptr())
        };
        // SAFETY: the buffer is the state's, kept until the handle closes
        // and touched by no one while the read is out.
        let code = unsafe {
            WinHttpWebSocketReceive(
                socket,
                buffer.cast(),
                BUFFER as u32,
                ptr::null_mut(),
                ptr::null_mut(),
            )
        };
        if code != 0 {
            self.end(Err(failure(code)));
        }
    }

    /// A read gave `n` bytes of a message, or the server's close.
    fn came(&self, socket: *mut c_void, n: u32, kind: WINHTTP_WEB_SOCKET_BUFFER_TYPE) {
        enum Came {
            Message(Message),
            Part,
            /// The server's close, answered unless the app's went.
            Close {
                answer: bool,
            },
        }
        let came = {
            let mut state = self.state();
            if state.socket != socket {
                return;
            }
            state.reading = false;
            let state = &mut *state;
            state
                .incoming
                .extend_from_slice(&state.buffer[..n as usize]);
            match kind {
                WINHTTP_WEB_SOCKET_UTF8_MESSAGE_BUFFER_TYPE => {
                    let bytes = std::mem::take(&mut state.incoming);
                    Came::Message(Message::Text(String::from_utf8(bytes).unwrap_or_else(
                        |e| String::from_utf8_lossy(e.as_bytes()).into_owned(),
                    )))
                }
                WINHTTP_WEB_SOCKET_BINARY_MESSAGE_BUFFER_TYPE => {
                    Came::Message(Message::Binary(std::mem::take(&mut state.incoming)))
                }
                WINHTTP_WEB_SOCKET_CLOSE_BUFFER_TYPE => {
                    state.incoming.clear();
                    Came::Close {
                        answer: !std::mem::replace(&mut state.close_sent, true),
                    }
                }
                _ => Came::Part,
            }
        };
        match came {
            Came::Message(message) => {
                if let Some(channel) = self.channel.upgrade() {
                    channel.receive(message);
                }
            }
            Came::Part => {}
            Came::Close { answer: true } => return self.server_closed(socket),
            // The app's close completes on its own.
            Came::Close { answer: false } => return,
        }
        self.read();
    }

    /// The server closed it: told, and answered.
    fn server_closed(&self, socket: *mut c_void) {
        let (code, reason) = close_status(socket);
        if let Some(channel) = self.channel.upgrade() {
            channel.closed(code, reason);
        }
        // SAFETY: the socket's handle; the close needs no buffer.
        if unsafe { WinHttpWebSocketShutdown(socket, code, ptr::null(), 0) } != 0 {
            self.end(Ok((code, String::new())));
        }
    }

    /// Sends the next message, unless one is out; the app's close, once
    /// none is left.
    fn send_next(&self) {
        enum Next {
            Send(*mut c_void, WINHTTP_WEB_SOCKET_BUFFER_TYPE, *const u8, u32),
            Close(*mut c_void, u16, Vec<u8>),
        }
        let next = {
            let mut state = self.state();
            if state.done || state.socket.is_null() || state.sending.is_some() {
                return;
            }
            match state.out.pop_front() {
                Some((payload, kind, sent)) => {
                    let (at, n) = (payload.as_ptr(), payload.len() as u32);
                    state.sending = Some((payload, sent));
                    Next::Send(state.socket, kind, at, n)
                }
                None => match state.closing.take() {
                    Some((code, reason)) if !state.close_sent => {
                        state.close_sent = true;
                        let reason = reason.into_bytes();
                        Next::Close(state.socket, code, reason)
                    }
                    _ => return,
                },
            }
        };
        // SAFETY: the socket's handle; a message's bytes are the state's,
        // kept until its write completes, a close's for the call.
        let code = unsafe {
            match &next {
                Next::Send(socket, kind, at, n) => {
                    WinHttpWebSocketSend(*socket, *kind, (*at).cast(), *n)
                }
                Next::Close(socket, code, reason) => WinHttpWebSocketClose(
                    *socket,
                    *code,
                    reason.as_ptr().cast(),
                    reason.len().min(123) as u32,
                ),
            }
        };
        if code != 0 {
            self.end(Err(failure(code)));
        }
    }

    /// The message out went.
    fn wrote(&self, socket: *mut c_void) {
        let sent = {
            let mut state = self.state();
            if state.socket != socket {
                return;
            }
            state.sending.take()
        };
        if let Some((_, sent)) = sent {
            sent(Ok(()));
        }
        self.send_next();
    }
}

/// The close the server sent, or the one given up for.
fn close_status(socket: *mut c_void) -> (u16, String) {
    let mut code = 1005u16;
    let mut reason = [0u8; 123];
    let mut length = 0u32;
    // SAFETY: the socket's handle; the reason is written into a buffer of
    // its length.
    let asked = unsafe {
        WinHttpWebSocketQueryCloseStatus(
            socket,
            &mut code,
            reason.as_mut_ptr().cast(),
            reason.len() as u32,
            &mut length,
        )
    };
    if asked != 0 {
        return (1005, String::new());
    }
    let length = (length as usize).min(reason.len());
    (
        code,
        String::from_utf8_lossy(&reason[..length]).into_owned(),
    )
}

impl Link for Socket {
    fn send(&self, message: Message, sent: Sent) {
        let (payload, kind) = match message {
            Message::Text(text) => (
                text.into_bytes(),
                WINHTTP_WEB_SOCKET_UTF8_MESSAGE_BUFFER_TYPE,
            ),
            Message::Binary(bytes) => (bytes, WINHTTP_WEB_SOCKET_BINARY_MESSAGE_BUFFER_TYPE),
        };
        let refused = {
            let mut state = self.state();
            if state.done || state.closing.is_some() || state.close_sent {
                Some(sent)
            } else {
                state.out.push_back((payload, kind, sent));
                None
            }
        };
        match refused {
            Some(sent) => sent(Err(Error::Closed(1006, String::new()))),
            None => self.send_next(),
        }
    }

    fn close(&self, code: u16, reason: &str) {
        let opening = {
            let mut state = self.state();
            if state.done || state.closing.is_some() || state.close_sent {
                return;
            }
            if state.socket.is_null() {
                Some(state.take_handles())
            } else {
                state.closing = Some((code, reason.to_owned()));
                None
            }
        };
        match opening {
            // Given up opening.
            Some(handles) => close(handles),
            None => self.send_next(),
        }
    }

    fn flow(&self, go: bool) {
        self.state().held = !go;
        if go {
            self.read();
        }
    }
}

/// A socket's handles' callback.
unsafe extern "system" fn callback(
    handle: *mut c_void,
    context: usize,
    status: u32,
    info: *mut c_void,
    _length: u32,
) {
    if context == 0 {
        return;
    }
    if status == WINHTTP_CALLBACK_STATUS_HANDLE_CLOSING {
        // SAFETY: the handle's own reference, given back once, last.
        drop(unsafe { Arc::from_raw(context as *const Socket) });
        return;
    }
    // SAFETY: the handle's reference keeps the socket alive until it
    // closes, which is the last callback; a borrowed clone is taken.
    let socket = unsafe {
        Arc::increment_strong_count(context as *const Socket);
        Arc::from_raw(context as *const Socket)
    };
    let (upgraded, ours) = {
        let state = socket.state();
        (
            state.socket == handle,
            state.socket == handle || state.request == handle,
        )
    };
    if !ours {
        // A handle given up, closing.
        return;
    }
    match status {
        WINHTTP_CALLBACK_STATUS_SENDREQUEST_COMPLETE => socket.sent_request(handle),
        WINHTTP_CALLBACK_STATUS_HEADERS_AVAILABLE => socket.answered(handle),
        WINHTTP_CALLBACK_STATUS_READ_COMPLETE if upgraded => {
            // SAFETY: a socket's read gives its status.
            let read = unsafe { &*info.cast::<WINHTTP_WEB_SOCKET_STATUS>() };
            socket.came(handle, read.dwBytesTransferred, read.eBufferType);
        }
        WINHTTP_CALLBACK_STATUS_WRITE_COMPLETE if upgraded => socket.wrote(handle),
        WINHTTP_CALLBACK_STATUS_CLOSE_COMPLETE => {
            let closed = close_status(handle);
            socket.end(Ok(closed));
        }
        WINHTTP_CALLBACK_STATUS_SHUTDOWN_COMPLETE => socket.end(Ok(close_status(handle))),
        WINHTTP_CALLBACK_STATUS_REQUEST_ERROR => {
            let code = if upgraded {
                // SAFETY: a socket's error gives its result and operation.
                unsafe {
                    (*info.cast::<WINHTTP_WEB_SOCKET_ASYNC_RESULT>())
                        .AsyncResult
                        .dwError
                }
            } else {
                // SAFETY: a request's error gives its result.
                unsafe { (*info.cast::<WINHTTP_ASYNC_RESULT>()).dwError }
            };
            socket.end(Err(failure(code)));
        }
        _ => {}
    }
}

/// Opens a WebSocket to `request`'s URL, offering `protocols`.
pub(super) fn connect(request: &Request, protocols: &[String], channel: Arc<Channel>) {
    let socket = Arc::new(Socket {
        channel: Arc::downgrade(&channel),
        state: Mutex::new(State {
            connect: ptr::null_mut(),
            request: ptr::null_mut(),
            socket: ptr::null_mut(),
            protocol: None,
            buffer: vec![0; BUFFER].into_boxed_slice(),
            incoming: Vec::new(),
            reading: false,
            held: false,
            out: VecDeque::new(),
            sending: None,
            closing: None,
            close_sent: false,
            done: false,
        }),
    });
    channel.link(socket.clone());
    let mut lines = String::new();
    for (name, value) in request.headers.iter() {
        lines.push_str(&format!("{name}: {value}").replace(['\0', '\r', '\n'], ""));
        lines.push_str("\r\n");
    }
    if !protocols.is_empty() {
        lines.push_str(&format!(
            "Sec-WebSocket-Protocol: {}\r\n",
            protocols.join(", ")
        ));
    }
    if let Err(error) = socket.open(&request.url, &lines) {
        channel.fail(error);
    }
}
