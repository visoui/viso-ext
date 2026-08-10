//! WebSocket on Apple: URLSessionWebSocketTask, on a session of its own.
//! The next message is asked for only while the app keeps up, so one it
//! reads slower holds the socket back.

use std::sync::{Arc, Mutex, MutexGuard, Weak};

use block2::RcBlock;
use objc2::rc::Retained;
use objc2::{AllocAnyThread, DefinedClass};
use objc2_foundation::{
    NSData, NSError, NSHTTPURLResponse, NSMutableURLRequest, NSString, NSURL,
    NSURLSessionWebSocketCloseCode, NSURLSessionWebSocketMessage, NSURLSessionWebSocketMessageType,
    NSURLSessionWebSocketTask,
};

use super::{LONG, Session, failure, headers};
use crate::socket::refused;
use crate::{Channel, Error, Link, Message, Request, Sent};

/// Where the reading is, and the close the app began.
#[derive(Default)]
struct Reading {
    /// A message asked for, not come yet.
    asked: bool,
    held: bool,
    closing: Option<(u16, String)>,
}

/// A WebSocket a session runs.
pub(super) struct Socket {
    pub(super) id: usize,
    /// Itself, for what it asks the task to call back.
    me: Weak<Socket>,
    task: Retained<NSURLSessionWebSocketTask>,
    channel: Weak<Channel>,
    reading: Mutex<Reading>,
    /// The session, kept while it runs.
    _session: Arc<Session>,
}

impl Socket {
    fn reading(&self) -> MutexGuard<'_, Reading> {
        self.reading.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Asks for the next message.
    fn read(&self) {
        let Some(this) = self.me.upgrade() else {
            return;
        };
        let done = RcBlock::new(
            move |message: *mut NSURLSessionWebSocketMessage, _error: *mut NSError| {
                // SAFETY: the message is null or valid for the call.
                this.came(unsafe { message.as_ref() });
            },
        );
        // SAFETY: the block may be called on any thread: what it holds is
        // `Send` and `Sync`.
        unsafe { self.task.receiveMessageWithCompletionHandler(&done) };
    }

    /// A message came; none where the socket ended, which the session
    /// tells of itself.
    fn came(&self, message: Option<&NSURLSessionWebSocketMessage>) {
        let Some(channel) = self.channel.upgrade() else {
            return;
        };
        let message = message.map(|message| {
            if message.r#type() == NSURLSessionWebSocketMessageType::String {
                Message::Text(message.string().map(|s| s.to_string()).unwrap_or_default())
            } else {
                Message::Binary(message.data().map(|d| d.to_vec()).unwrap_or_default())
            }
        });
        let ended = message.is_none();
        if let Some(message) = message {
            channel.receive(message);
        }
        let again = {
            let mut reading = self.reading();
            reading.asked = !ended && !reading.held && !channel.is_done();
            reading.asked
        };
        if again {
            self.read();
        }
    }

    /// It opened: reads on.
    pub(super) fn opened(&self, protocol: Option<String>) {
        if let Some(channel) = self.channel.upgrade() {
            channel.opened(protocol);
        }
        let ask = {
            let mut reading = self.reading();
            let ask = !reading.asked && !reading.held;
            reading.asked |= ask;
            ask
        };
        if ask {
            self.read();
        }
    }

    /// The server closed it.
    pub(super) fn closed(&self, code: u16, reason: Option<&NSData>) {
        if let Some(channel) = self.channel.upgrade() {
            channel.closed(code, reason_text(reason));
        }
    }

    /// The task ended: closed as the app or the server asked, refused, or
    /// failed.
    pub(super) fn ended(&self, error: Option<&NSError>) {
        let Some(channel) = self.channel.upgrade() else {
            return;
        };
        let closing = self.reading().closing.take();
        let response = self.task.response();
        let refused_with = response
            .as_deref()
            .and_then(|r| r.downcast_ref::<NSHTTPURLResponse>())
            .filter(|http| http.statusCode() != 101)
            .map(|http| refused(http.statusCode().clamp(0, 999) as u16, headers(http)));
        match (closing, refused_with, error) {
            (Some((code, reason)), _, _) => channel.closed(code, reason),
            (None, Some(refused), _) => channel.fail(refused),
            (None, None, Some(error)) => channel.fail(failure(error)),
            (None, None, None) => {
                let code = self.task.closeCode().0;
                let code = if code == 0 { 1005 } else { code as u16 };
                channel.closed(code, reason_text(self.task.closeReason().as_deref()));
            }
        }
    }
}

/// A close's reason, as text.
fn reason_text(reason: Option<&NSData>) -> String {
    reason
        .map(|r| String::from_utf8_lossy(&r.to_vec()).into_owned())
        .unwrap_or_default()
}

impl Link for Socket {
    fn send(&self, message: Message, sent: Sent) {
        let message = match message {
            Message::Text(text) => NSURLSessionWebSocketMessage::initWithString(
                NSURLSessionWebSocketMessage::alloc(),
                &NSString::from_str(&text),
            ),
            Message::Binary(bytes) => NSURLSessionWebSocketMessage::initWithData(
                NSURLSessionWebSocketMessage::alloc(),
                &NSData::from_vec(bytes),
            ),
        };
        let sent = Mutex::new(Some(sent));
        let done = RcBlock::new(move |error: *mut NSError| {
            let sent = sent.lock().unwrap_or_else(|e| e.into_inner()).take();
            if let Some(sent) = sent {
                // SAFETY: the error is null or valid for the call.
                sent(match unsafe { error.as_ref() } {
                    None => Ok(()),
                    Some(error) => Err(failure(error)),
                });
            }
        });
        // SAFETY: the block may be called on any thread: what it holds is
        // `Send`.
        unsafe { self.task.sendMessage_completionHandler(&message, &done) };
    }

    fn close(&self, code: u16, reason: &str) {
        self.reading().closing = Some((code, reason.to_owned()));
        let reason = NSData::with_bytes(reason.as_bytes());
        self.task.cancelWithCloseCode_reason(
            NSURLSessionWebSocketCloseCode(code as isize),
            Some(&reason),
        );
    }

    fn flow(&self, go: bool) {
        let ask = {
            let mut reading = self.reading();
            reading.held = !go;
            let ask = go && !reading.asked;
            reading.asked |= ask;
            ask
        };
        if ask {
            self.read();
        }
    }

    fn ping(&self) {
        let pong = RcBlock::new(|_error: *mut NSError| {});
        // SAFETY: the block holds nothing.
        unsafe { self.task.sendPingWithPongReceiveHandler(&pong) };
    }
}

/// Opens a WebSocket to `request`'s URL, offering `protocols`.
pub(super) fn connect(request: &Request, protocols: &[String], channel: Arc<Channel>) {
    let Some(url) = NSURL::URLWithString(&NSString::from_str(&request.url)) else {
        return channel.fail(Error::Url(format!("{:?} is not a URL", request.url)));
    };
    let ns = NSMutableURLRequest::requestWithURL(&url);
    ns.setTimeoutInterval(LONG);
    for (name, value) in request.headers.iter() {
        ns.addValue_forHTTPHeaderField(&NSString::from_str(value), &NSString::from_str(name));
    }
    if !protocols.is_empty() {
        ns.setValue_forHTTPHeaderField(
            Some(&NSString::from_str(&protocols.join(", "))),
            &NSString::from_str("Sec-WebSocket-Protocol"),
        );
    }
    let session = Arc::new(Session::new());
    let task = session.session.webSocketTaskWithRequest(&ns);
    // The app's messages are as big as it makes them; what it has not
    // taken is bounded by the channel.
    task.setMaximumMessageSize(isize::MAX);
    let socket = Arc::new_cyclic(|me| Socket {
        id: task.taskIdentifier(),
        me: me.clone(),
        task: task.clone(),
        channel: Arc::downgrade(&channel),
        reading: Mutex::default(),
        _session: session.clone(),
    });
    *session.delegate.ivars().socket() = Some(socket.clone());
    channel.link(socket);
    task.resume();
}
