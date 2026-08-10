//! macOS and iOS: URLSession, with a delegate of the crate's, so each
//! response's body is handed over as it comes. The sessions take the
//! system's cookies, proxies, certificates and VPN as they are.
//!
//! A task suspended mid-body goes on reading, so a body the app reads
//! slower is held back by the delegate waiting instead, which stops the
//! session reading. A session therefore runs one request at a time, and
//! waiting holds no other back; once done, it is kept for the next request
//! to the same origin, its connections with it, until idle a minute.
//!
//! A WebSocket runs on a session of its own, as long as it is open.
//!
//! URLSession holds back the first 512 bytes of a body whose response
//! names no media type, to guess one: a stream sends its type.

mod socket;

use std::collections::HashMap;
use std::io::Read;
use std::ptr::{self, NonNull};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

use objc2::rc::Retained;
use objc2::runtime::{NSObject, NSObjectProtocol, ProtocolObject};
use objc2::{AllocAnyThread, DefinedClass, define_class, msg_send};
use objc2_foundation::{
    NSData, NSError, NSHTTPURLResponse, NSInputStream, NSMutableCopying, NSMutableURLRequest,
    NSOperationQueue, NSOutputStream, NSStream, NSString, NSURL, NSURLErrorDomain, NSURLRequest,
    NSURLResponse, NSURLSession, NSURLSessionConfiguration, NSURLSessionDataDelegate,
    NSURLSessionDataTask, NSURLSessionDelegate, NSURLSessionResponseDisposition, NSURLSessionTask,
    NSURLSessionTaskDelegate, NSURLSessionWebSocketCloseCode, NSURLSessionWebSocketDelegate,
    NSURLSessionWebSocketTask,
};

use crate::address::origin;
use crate::hold::Hold;
use crate::{Body, Channel, Error, Exchange, Headers, Request, Transport};
use socket::Socket;

/// What URLSession times a request out after: never, in effect, the crate
/// keeping the app's timeouts itself, and the server's quiet not counted
/// while the app holds the body back.
const LONG: f64 = 7.0 * 24.0 * 3600.0;

/// How long a session is kept for the next request to its origin.
const IDLE: Duration = Duration::from_secs(60);

/// How many sessions are kept for one origin.
const KEPT: usize = 8;

/// The request a session is running.
struct Task {
    id: usize,
    exchange: Arc<Exchange>,
    /// The redirects it may still follow.
    redirects: u32,
    hold: Arc<Hold>,
    /// The session, kept while it runs, and its origin to go back under.
    session: Arc<Session>,
    origin: String,
    /// A body read as it goes, to read again when URLSession sends it
    /// again, and what kept it from being read.
    body: Body,
    unread: Arc<Mutex<Option<String>>>,
}

#[derive(Default)]
struct Ivars {
    task: Mutex<Option<Task>>,
    socket: Mutex<Option<Arc<Socket>>>,
}

impl Ivars {
    fn task(&self) -> MutexGuard<'_, Option<Task>> {
        self.task.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn socket(&self) -> MutexGuard<'_, Option<Arc<Socket>>> {
        self.socket.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The socket `task` runs, if it is this session's.
    fn socket_of(&self, task: &NSURLSessionTask) -> Option<Arc<Socket>> {
        self.socket()
            .as_ref()
            .filter(|s| s.id == task.taskIdentifier())
            .cloned()
    }

    /// `task`'s exchange and hold, if it is the one running.
    fn running(&self, task: &NSURLSessionTask) -> Option<(Arc<Exchange>, Arc<Hold>)> {
        self.task()
            .as_ref()
            .filter(|t| t.id == task.taskIdentifier())
            .map(|t| (t.exchange.clone(), t.hold.clone()))
    }
}

define_class!(
    // SAFETY: NSObject has no subclassing requirements, and the delegate
    // does not implement `Drop`.
    #[unsafe(super(NSObject))]
    #[ivars = Ivars]
    struct Delegate;

    unsafe impl NSObjectProtocol for Delegate {}

    unsafe impl NSURLSessionDelegate for Delegate {}

    unsafe impl NSURLSessionTaskDelegate for Delegate {
        #[unsafe(method(URLSession:task:willPerformHTTPRedirection:newRequest:completionHandler:))]
        fn will_redirect(
            &self,
            _session: &NSURLSession,
            task: &NSURLSessionTask,
            _response: &NSHTTPURLResponse,
            request: &NSURLRequest,
            completion: &block2::DynBlock<dyn Fn(*mut NSURLRequest)>,
        ) {
            let follow = {
                let mut running = self.ivars().task();
                match running.as_mut() {
                    Some(t) if t.id == task.taskIdentifier() && t.redirects > 0 => {
                        t.redirects -= 1;
                        true
                    }
                    _ => false,
                }
            };
            // One to another origin goes without the request's credentials,
            // and one to the same with them, which URLSession drops.
            let next = follow.then(|| {
                let from = task.currentRequest();
                let url = |r: Option<&NSURLRequest>| {
                    r.and_then(|r| r.URL())
                        .and_then(|u| u.absoluteString())
                        .map(|u| origin(&u.to_string()))
                };
                let next = request.mutableCopy();
                let authorization = NSString::from_str("Authorization");
                if url(from.as_deref()).is_none() || url(from.as_deref()) != url(Some(request)) {
                    for name in [&*authorization, &NSString::from_str("Cookie")] {
                        next.setValue_forHTTPHeaderField(None, name);
                    }
                } else if let Some(token) = from
                    .and_then(|r| r.valueForHTTPHeaderField(&authorization))
                    .filter(|_| next.valueForHTTPHeaderField(&authorization).is_none())
                {
                    next.setValue_forHTTPHeaderField(Some(&token), &authorization);
                }
                Retained::into_super(next)
            });
            let next: *const NSURLRequest = next.as_deref().map_or(ptr::null(), |r| r);
            completion.call((next.cast_mut(),));
        }

        #[unsafe(method(URLSession:task:didSendBodyData:totalBytesSent:totalBytesExpectedToSend:))]
        fn did_send(
            &self,
            _session: &NSURLSession,
            task: &NSURLSessionTask,
            _sent: i64,
            total_sent: i64,
            expected: i64,
        ) {
            if let Some((exchange, _)) = self.ivars().running(task) {
                let expected = u64::try_from(expected).ok().filter(|&n| n > 0);
                exchange.sent(total_sent.max(0) as u64, expected);
            }
        }

        #[unsafe(method(URLSession:task:didCompleteWithError:))]
        fn did_complete(
            &self,
            _session: &NSURLSession,
            task: &NSURLSessionTask,
            error: Option<&NSError>,
        ) {
            if let Some(socket) = self
                .ivars()
                .socket()
                .take_if(|s| s.id == task.taskIdentifier())
            {
                return socket.ended(error);
            }
            let Some(done) = self
                .ivars()
                .task()
                .take_if(|t| t.id == task.taskIdentifier())
            else {
                return;
            };
            sessions().keep(done.origin, done.session);
            let unread = done.unread.lock().unwrap_or_else(|e| e.into_inner()).take();
            match (error, unread) {
                (Some(_), Some(unread)) => done.exchange.fail(Error::Body(unread)),
                (Some(error), None) => done.exchange.fail(failure(error)),
                (None, _) => done.exchange.finish(),
            }
        }

        #[unsafe(method(URLSession:task:needNewBodyStream:))]
        fn need_body_again(
            &self,
            _session: &NSURLSession,
            task: &NSURLSessionTask,
            completion: &block2::DynBlock<dyn Fn(*mut NSInputStream)>,
        ) {
            let stream = self
                .ivars()
                .task()
                .as_ref()
                .filter(|t| t.id == task.taskIdentifier())
                .and_then(|t| body_stream(&t.body, &t.unread));
            let stream: *const NSInputStream = stream.as_deref().map_or(ptr::null(), |s| s);
            completion.call((stream.cast_mut(),));
        }
    }

    unsafe impl NSURLSessionWebSocketDelegate for Delegate {
        #[unsafe(method(URLSession:webSocketTask:didOpenWithProtocol:))]
        fn did_open(
            &self,
            _session: &NSURLSession,
            task: &NSURLSessionWebSocketTask,
            protocol: Option<&NSString>,
        ) {
            if let Some(socket) = self.ivars().socket_of(task) {
                socket.opened(protocol.map(|p| p.to_string()).filter(|p| !p.is_empty()));
            }
        }

        #[unsafe(method(URLSession:webSocketTask:didCloseWithCode:reason:))]
        fn did_close(
            &self,
            _session: &NSURLSession,
            task: &NSURLSessionWebSocketTask,
            code: NSURLSessionWebSocketCloseCode,
            reason: Option<&NSData>,
        ) {
            if let Some(socket) = self.ivars().socket_of(task) {
                socket.closed(code.0.clamp(0, 4999) as u16, reason);
            }
        }
    }

    unsafe impl NSURLSessionDataDelegate for Delegate {
        #[unsafe(method(URLSession:dataTask:didReceiveResponse:completionHandler:))]
        fn did_receive_response(
            &self,
            _session: &NSURLSession,
            task: &NSURLSessionDataTask,
            response: &NSURLResponse,
            completion: &block2::DynBlock<dyn Fn(NSURLSessionResponseDisposition)>,
        ) {
            if let Some((exchange, _)) = self.ivars().running(task) {
                let (status, headers) = match response.downcast_ref::<NSHTTPURLResponse>() {
                    Some(http) => (http.statusCode().clamp(0, 999) as u16, headers(http)),
                    None => (200, Headers::new()),
                };
                let url = response
                    .URL()
                    .and_then(|url| url.absoluteString())
                    .map(|url| url.to_string())
                    .unwrap_or_default();
                exchange.respond(status, headers, url);
            }
            completion.call((NSURLSessionResponseDisposition::Allow,));
        }

        #[unsafe(method(URLSession:dataTask:didReceiveData:))]
        fn did_receive_data(
            &self,
            _session: &NSURLSession,
            task: &NSURLSessionDataTask,
            data: &NSData,
        ) {
            if let Some((exchange, hold)) = self.ivars().running(task) {
                exchange.receive(data.to_vec());
                // Waiting here stops the session reading; given up, the
                // task is cancelled.
                hold.wait();
            }
        }
    }
);

/// The response's header fields, as URLSession gathers them.
fn headers(response: &NSHTTPURLResponse) -> Headers {
    let fields = response.allHeaderFields();
    let mut headers = Headers::new();
    for key in fields.allKeys() {
        let (Some(name), Some(value)) = (
            key.downcast_ref::<NSString>(),
            fields
                .objectForKey(&key)
                .and_then(|v| v.downcast::<NSString>().ok()),
        ) else {
            continue;
        };
        headers.append(name.to_string(), value.to_string());
    }
    headers
}

/// What URLSession's error means.
fn failure(error: &NSError) -> Error {
    let said = error.localizedDescription().to_string();
    // SAFETY: a framework constant.
    let url_domain = unsafe { NSURLErrorDomain };
    if !error.domain().isEqualToString(url_domain) {
        return Error::Platform(said);
    }
    match error.code() {
        -999 => Error::Cancelled,
        -1001 => Error::Timeout,
        -1009 | -1018 | -1020 => Error::Offline,
        -1000 | -1002 => Error::Url(said),
        -1022 | -1206..=-1200 => Error::Tls(said),
        -1006..=-1003 | -1011 => Error::Connect(said),
        _ => Error::Platform(said),
    }
}

/// A stream URLSession reads `body` from, filled by a thread of its own as
/// it is read: a buffer at a time, a file read only as it goes. What keeps
/// the body from being read goes into `unread`.
fn body_stream(
    body: &Body,
    unread: &Arc<Mutex<Option<String>>>,
) -> Option<Retained<NSInputStream>> {
    const BUFFER: usize = 64 * 1024;
    let (mut input, mut output) = (None, None);
    NSStream::getBoundStreamsWithBufferSize_inputStream_outputStream(
        BUFFER,
        Some(&mut input),
        Some(&mut output),
    );
    let (input, output) = (input?, SendStream(output?));
    let mut reader = body.reader();
    let unread = unread.clone();
    std::thread::Builder::new()
        .name("viso-net body".into())
        .spawn(move || {
            let output = output;
            output.0.open();
            let mut buffer = vec![0u8; BUFFER];
            'body: loop {
                let n = match reader.read(&mut buffer) {
                    Ok(0) => break,
                    Ok(n) => n,
                    Err(error) => {
                        *unread.lock().unwrap_or_else(|e| e.into_inner()) = Some(error.to_string());
                        break;
                    }
                };
                let mut at = 0;
                while at < n {
                    // SAFETY: `n - at` bytes of the buffer from `at`; the
                    // call blocks until the stream has room, and fails once
                    // URLSession closed its end.
                    let wrote = unsafe {
                        let from = NonNull::new_unchecked(buffer.as_mut_ptr().add(at));
                        output.0.write_maxLength(from, n - at)
                    };
                    if wrote <= 0 {
                        break 'body;
                    }
                    at += wrote as usize;
                }
            }
            output.0.close();
        })
        .ok()?;
    Some(input)
}

/// The end a body is written into, moved to the thread that writes it.
struct SendStream(Retained<NSOutputStream>);

// SAFETY: the stream is used by the one thread it is moved to.
unsafe impl Send for SendStream {}

/// A session with a delegate of its own, running one request at a time.
struct Session {
    session: Retained<NSURLSession>,
    delegate: Retained<Delegate>,
}

// SAFETY: URLSession and its tasks may be used from any thread; the
// delegate's state is behind a lock.
unsafe impl Send for Session {}
// SAFETY: as above.
unsafe impl Sync for Session {}

impl Session {
    fn new() -> Session {
        let delegate: Retained<Delegate> = {
            let this = Delegate::alloc().set_ivars(Ivars::default());
            // SAFETY: NSObject's designated initializer.
            unsafe { msg_send![super(this), init] }
        };
        let queue = NSOperationQueue::new();
        // The delegate is called in order, one at a time.
        queue.setMaxConcurrentOperationCount(1);
        let config = NSURLSessionConfiguration::defaultSessionConfiguration();
        // SAFETY: the session keeps the delegate and queue it is given.
        let session = unsafe {
            NSURLSession::sessionWithConfiguration_delegate_delegateQueue(
                &config,
                Some(ProtocolObject::from_ref(&*delegate)),
                Some(&queue),
            )
        };
        Session { session, delegate }
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        self.session.invalidateAndCancel();
    }
}

/// A task handed to the exchange's callbacks.
struct SendTask(Retained<NSURLSessionDataTask>);

// SAFETY: a URLSession task may be cancelled from any thread.
unsafe impl Send for SendTask {}

/// The sessions done with their requests, by origin, each with when it
/// was last used.
struct Sessions {
    idle: Mutex<Idle>,
}

type Idle = HashMap<String, Vec<(Arc<Session>, Instant)>>;

fn sessions() -> &'static Sessions {
    static SESSIONS: OnceLock<Sessions> = OnceLock::new();
    SESSIONS.get_or_init(|| Sessions {
        idle: Mutex::new(HashMap::new()),
    })
}

impl Sessions {
    fn idle(&self) -> MutexGuard<'_, Idle> {
        self.idle.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// A session for a request to `origin`: the last used there, else a
    /// new one.
    fn take(&self, origin: &str) -> Arc<Session> {
        let mut idle = self.idle();
        Self::forget_stale(&mut idle);
        idle.get_mut(origin)
            .and_then(Vec::pop)
            .map(|(session, _)| session)
            .unwrap_or_else(|| Arc::new(Session::new()))
    }

    /// Keeps `session`, done, for the next request to `origin`.
    fn keep(&self, origin: String, session: Arc<Session>) {
        let mut idle = self.idle();
        Self::forget_stale(&mut idle);
        let kept = idle.entry(origin).or_default();
        if kept.len() == KEPT {
            kept.remove(0);
        }
        kept.push((session, Instant::now()));
    }

    fn forget_stale(idle: &mut Idle) {
        idle.retain(|_, kept| {
            kept.retain(|(_, since)| since.elapsed() < IDLE);
            !kept.is_empty()
        });
    }
}

struct UrlSession;

impl Transport for UrlSession {
    fn start(&self, request: &Request, exchange: Arc<Exchange>) {
        let Some(url) = NSURL::URLWithString(&NSString::from_str(&request.url)) else {
            return exchange.fail(Error::Url(format!("{:?} is not a URL", request.url)));
        };
        let ns = NSMutableURLRequest::requestWithURL(&url);
        ns.setHTTPMethod(&NSString::from_str(request.method.as_str()));
        ns.setTimeoutInterval(LONG);
        for (name, value) in request.headers.iter() {
            ns.addValue_forHTTPHeaderField(&NSString::from_str(value), &NSString::from_str(name));
        }
        let unread = Arc::new(Mutex::new(None));
        match &request.body {
            Body::Empty => {}
            Body::Bytes(bytes) => ns.setHTTPBody(Some(&NSData::with_bytes(bytes))),
            Body::Parts(_) => {
                let Some(stream) = body_stream(&request.body, &unread) else {
                    return exchange.fail(Error::Platform("the body could not be streamed".into()));
                };
                ns.setHTTPBodyStream(Some(&stream));
                ns.setValue_forHTTPHeaderField(
                    Some(&NSString::from_str(&request.body.len().to_string())),
                    &NSString::from_str("Content-Length"),
                );
            }
        }
        let origin = origin(&request.url);
        let session = sessions().take(&origin);
        let task = session.session.dataTaskWithRequest(&ns);
        let hold = Arc::new(Hold::default());
        *session.delegate.ivars().task() = Some(Task {
            id: task.taskIdentifier(),
            exchange: exchange.clone(),
            redirects: request.redirects,
            hold: hold.clone(),
            session: session.clone(),
            origin,
            body: request.body.clone(),
            unread,
        });
        exchange.on_flow({
            let hold = hold.clone();
            move |go| hold.flow(go)
        });
        exchange.on_abort({
            let task = SendTask(task.clone());
            move || {
                hold.give_up();
                task.0.cancel();
            }
        });
        task.resume();
    }

    fn connect(&self, request: &Request, protocols: &[String], channel: Arc<Channel>) {
        socket::connect(request, protocols, channel);
    }
}

pub(crate) fn transport() -> Arc<dyn Transport> {
    Arc::new(UrlSession)
}
