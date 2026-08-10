//! WebSocket: a connection opened through the client — its base URL,
//! headers and request interceptors — that sends and receives messages,
//! over the platform's own stack as a request goes.
//!
//! A [`Channel`] stands between a transport, which tells it what came on
//! any thread, and the socket the app holds; messages the app has not
//! taken yet hold the transport back past a bound, as a body does.

use std::collections::VecDeque;
use std::future::{Future, poll_fn};
use std::pin::Pin;
use std::sync::{Arc, Mutex, MutexGuard, Weak};
use std::task::{Context, Poll, Waker};
use std::time::Duration;

use crate::clock::Instant;
use crate::{CancelToken, Client, Error, Headers, Request, Response, Result, address, timer};

/// Held back past this much taken by no one, let go below the other.
const HIGH_BYTES: usize = 4 << 20;
const LOW_BYTES: usize = 1 << 20;
const HIGH_COUNT: usize = 1024;
const LOW_COUNT: usize = 256;

/// How long a close waits for the server's.
const CLOSING: Duration = Duration::from_secs(5);

/// A message on a WebSocket.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Message {
    Text(String),
    Binary(Vec<u8>),
}

impl Message {
    fn len(&self) -> usize {
        match self {
            Message::Text(text) => text.len(),
            Message::Binary(bytes) => bytes.len(),
        }
    }
}

impl From<String> for Message {
    fn from(text: String) -> Message {
        Message::Text(text)
    }
}

impl From<&str> for Message {
    fn from(text: &str) -> Message {
        Message::Text(text.to_owned())
    }
}

impl From<Vec<u8>> for Message {
    fn from(bytes: Vec<u8>) -> Message {
        Message::Binary(bytes)
    }
}

impl From<&[u8]> for Message {
    fn from(bytes: &[u8]) -> Message {
        Message::Binary(bytes.to_vec())
    }
}

/// What called back once a message went, or could not.
pub type Sent = Box<dyn FnOnce(Result<()>) + Send>;

/// How a [`Channel`] reaches its transport.
pub trait Link: Send + Sync {
    /// Sends `message`, calling `sent` once it went.
    fn send(&self, message: Message, sent: Sent);
    /// Closes with `code` and `reason`, or before it opened, gives it up.
    fn close(&self, code: u16, reason: &str);
    /// Holds the reading back (`false`) or reads on (`true`).
    fn flow(&self, go: bool);
    /// Pings the server, where the platform lets the app: to keep the
    /// connection alive through what drops quiet ones.
    fn ping(&self) {}
}

enum State {
    Connecting,
    Open { protocol: Option<String> },
    Closed { code: u16, reason: String },
    Failed(Option<Error>),
}

struct Inner {
    state: State,
    incoming: VecDeque<Message>,
    buffered: usize,
    held: bool,
    link: Option<Arc<dyn Link>>,
    waker: Option<Waker>,
}

/// A WebSocket between its transport and the app: the transport tells it
/// it opened, each message that came, the close or the failure, from any
/// thread; [`Transport::connect`](crate::Transport::connect) is given one.
pub struct Channel {
    inner: Mutex<Inner>,
}

impl Channel {
    fn new() -> Arc<Channel> {
        Arc::new(Channel {
            inner: Mutex::new(Inner {
                state: State::Connecting,
                incoming: VecDeque::new(),
                buffered: 0,
                held: false,
                link: None,
                waker: None,
            }),
        })
    }

    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn wake(inner: &mut Inner) -> Option<Waker> {
        inner.waker.take()
    }

    // The transport's side.

    /// How the channel reaches the transport: given before anything else,
    /// so a socket given up while connecting is closed.
    pub fn link(&self, link: Arc<dyn Link>) {
        let closed = {
            let mut inner = self.lock();
            let closed = !matches!(inner.state, State::Connecting | State::Open { .. });
            inner.link = Some(link.clone());
            closed
        };
        if closed {
            link.close(1001, "");
        }
    }

    /// It opened, the server choosing `protocol` of those asked.
    pub fn opened(&self, protocol: Option<String>) {
        let waker = {
            let mut inner = self.lock();
            if !matches!(inner.state, State::Connecting) {
                return;
            }
            inner.state = State::Open { protocol };
            Self::wake(&mut inner)
        };
        if let Some(waker) = waker {
            waker.wake();
        }
    }

    /// A message came.
    pub fn receive(&self, message: Message) {
        let (waker, hold) = {
            let mut inner = self.lock();
            if !matches!(inner.state, State::Open { .. }) {
                return;
            }
            inner.buffered += message.len();
            inner.incoming.push_back(message);
            let full = inner.buffered > HIGH_BYTES || inner.incoming.len() > HIGH_COUNT;
            let hold = (full && !inner.held).then(|| {
                inner.held = true;
                inner.link.clone()
            });
            (Self::wake(&mut inner), hold.flatten())
        };
        if let Some(link) = hold {
            link.flow(false);
        }
        if let Some(waker) = waker {
            waker.wake();
        }
    }

    /// The server closed it with `code` and `reason`, or the closing the
    /// app began ended.
    pub fn closed(&self, code: u16, reason: String) {
        self.end(State::Closed { code, reason });
    }

    /// It failed: before opening, or since.
    pub fn fail(&self, error: Error) {
        self.end(State::Failed(Some(error)));
    }

    fn end(&self, state: State) {
        let waker = {
            let mut inner = self.lock();
            if matches!(inner.state, State::Closed { .. } | State::Failed(_)) {
                return;
            }
            inner.state = state;
            Self::wake(&mut inner)
        };
        if let Some(waker) = waker {
            waker.wake();
        }
    }

    /// Whether it ended, so a transport may stop.
    pub fn is_done(&self) -> bool {
        matches!(self.lock().state, State::Closed { .. } | State::Failed(_))
    }

    // The crate's side.

    fn poll_open(&self, cx: &mut Context<'_>) -> Poll<Result<Option<String>>> {
        let mut inner = self.lock();
        match &mut inner.state {
            State::Connecting => {
                inner.waker = Some(cx.waker().clone());
                Poll::Pending
            }
            State::Open { protocol } => Poll::Ready(Ok(protocol.clone())),
            State::Closed { code, reason } => {
                Poll::Ready(Err(Error::Closed(*code, reason.clone())))
            }
            State::Failed(error) => Poll::Ready(Err(error.take().unwrap_or(Error::Cancelled))),
        }
    }

    fn poll_receive(&self, cx: &mut Context<'_>) -> Poll<Result<Option<Message>>> {
        let (ready, go) = {
            let mut inner = self.lock();
            match inner.incoming.pop_front() {
                Some(message) => {
                    inner.buffered -= message.len();
                    let low = inner.buffered < LOW_BYTES && inner.incoming.len() < LOW_COUNT;
                    let go = (inner.held && low).then(|| {
                        inner.held = false;
                        inner.link.clone()
                    });
                    (Poll::Ready(Ok(Some(message))), go.flatten())
                }
                None => match &mut inner.state {
                    State::Closed { .. } => (Poll::Ready(Ok(None)), None),
                    State::Failed(error) => {
                        let error = error.take().unwrap_or(Error::Closed(1006, String::new()));
                        inner.state = State::Failed(None);
                        (Poll::Ready(Err(error)), None)
                    }
                    _ => {
                        inner.waker = Some(cx.waker().clone());
                        (Poll::Pending, None)
                    }
                },
            }
        };
        if let Some(link) = go {
            link.flow(true);
        }
        ready
    }

    fn poll_closed(&self, cx: &mut Context<'_>) -> Poll<()> {
        let mut inner = self.lock();
        if matches!(inner.state, State::Closed { .. } | State::Failed(_)) {
            return Poll::Ready(());
        }
        inner.waker = Some(cx.waker().clone());
        Poll::Pending
    }

    fn current_link(&self) -> Option<Arc<dyn Link>> {
        self.lock().link.clone()
    }

    /// Closes it from the app's side, where it is still open or opening.
    fn shut(&self, code: u16, reason: &str) {
        let link = {
            let inner = self.lock();
            match inner.state {
                State::Connecting | State::Open { .. } => inner.link.clone(),
                _ => None,
            }
        };
        if let Some(link) = link {
            link.close(code, reason);
        }
    }

    /// Pings every `interval` while it is open.
    fn keep_alive(self: &Arc<Self>, interval: Duration) {
        let weak: Weak<Channel> = Arc::downgrade(self);
        timer::at(Instant::now() + interval, move || {
            let Some(channel) = weak.upgrade() else {
                return;
            };
            let link = {
                let inner = channel.lock();
                match inner.state {
                    State::Connecting | State::Open { .. } => inner.link.clone(),
                    _ => return,
                }
            };
            if let Some(link) = link {
                link.ping();
            }
            channel.keep_alive(interval);
        });
    }
}

/// A WebSocket being put together; [`connect`](Self::connect) opens it.
#[must_use = "a socket does nothing until connected"]
pub struct SocketBuilder {
    client: Client,
    request: Request,
    path: String,
    query: Vec<(String, String)>,
    protocols: Vec<String>,
    keepalive: Option<Duration>,
    cancel: Option<CancelToken>,
}

impl SocketBuilder {
    pub(crate) fn new(client: Client, path: &str) -> SocketBuilder {
        let config = client.config();
        SocketBuilder {
            request: Request {
                method: crate::Method::Get,
                url: String::new(),
                headers: config.headers.clone(),
                body: crate::Body::Empty,
                timeout: config.timeout,
                read_timeout: None,
                redirects: 0,
            },
            path: path.to_owned(),
            query: config.query.clone(),
            protocols: Vec::new(),
            keepalive: None,
            cancel: None,
            client,
        }
    }

    /// Adds `key=value` to the query.
    pub fn query(mut self, key: impl Into<String>, value: impl ToString) -> Self {
        self.query.push((key.into(), value.to_string()));
        self
    }

    /// Sets the header `name` of the opening request, over the client's;
    /// the browser sends none of the page's own.
    pub fn header(mut self, name: impl Into<String>, value: impl Into<String>) -> Self {
        self.request.headers.set(name, value);
        self
    }

    /// Authorizes it with a bearer token, where the platform sends one.
    pub fn bearer(self, token: impl std::fmt::Display) -> Self {
        self.header("Authorization", format!("Bearer {token}"))
    }

    /// The subprotocols it offers, the server choosing one.
    pub fn protocols<S: Into<String>>(mut self, protocols: impl IntoIterator<Item = S>) -> Self {
        self.protocols = protocols.into_iter().map(Into::into).collect();
        self
    }

    /// Pings the server every `interval`, where the platform lets the app,
    /// to keep the connection alive; the browser keeps its own.
    pub fn keepalive(mut self, interval: Duration) -> Self {
        self.keepalive = Some(interval);
        self
    }

    /// How long opening may take, over the client's timeout.
    pub fn timeout(mut self, timeout: Duration) -> Self {
        self.request.timeout = Some(timeout);
        self
    }

    /// Cancelled with `token` while it opens.
    pub fn cancel_with(mut self, token: &CancelToken) -> Self {
        self.cancel = Some(token.clone());
        self
    }

    /// Opens it, through the client's request interceptors; the future
    /// answers once the server took it. A server answering other than
    /// `101` fails it with [`Error::Status`].
    pub fn connect(self) -> Connecting {
        let cancel = self.cancel.clone();
        Connecting {
            future: Box::pin(self.open()),
            cancel,
        }
    }

    async fn open(self) -> Result<WebSocket> {
        let SocketBuilder {
            client,
            mut request,
            path,
            query,
            protocols,
            keepalive,
            cancel: _,
        } = self;
        let config = client.config();
        let url = address::join(config.base_url.as_deref(), &path)?;
        request.url = socket_url(&address::with_query(&url, &query))?;
        config.intercept(&mut request).await?;
        let channel = Channel::new();
        let opening = Opening(Some(channel.clone()));
        config
            .transport()
            .connect(&request, &protocols, channel.clone());
        let deadline = request.timeout.map(|timeout| {
            let weak = Arc::downgrade(&channel);
            timer::at(Instant::now() + timeout, move || {
                if let Some(channel) = weak.upgrade()
                    && matches!(channel.lock().state, State::Connecting)
                {
                    channel.fail(Error::Timeout);
                    channel.shut(1001, "");
                }
            })
        });
        let done = poll_fn(|cx| channel.poll_open(cx)).await;
        if let Some(key) = deadline {
            timer::cancel(key);
        }
        finish(opening, done, keepalive)
    }
}

/// The socket opened, or why not.
fn finish(
    opening: Opening,
    done: Result<Option<String>>,
    keepalive: Option<Duration>,
) -> Result<WebSocket> {
    let protocol = done?;
    let channel = opening.hand_over();
    if let Some(interval) = keepalive {
        channel.keep_alive(interval);
    }
    Ok(WebSocket { channel, protocol })
}

/// `url` with a WebSocket scheme: `http` becomes `ws`, `https` `wss`.
fn socket_url(url: &str) -> Result<String> {
    let (scheme, rest) = url
        .split_once("://")
        .ok_or_else(|| Error::Url(format!("{url:?} has no scheme")))?;
    let scheme = match scheme.to_ascii_lowercase().as_str() {
        "ws" | "http" => "ws",
        "wss" | "https" => "wss",
        other => return Err(Error::Url(format!("{other}: is not a WebSocket scheme"))),
    };
    Ok(format!("{scheme}://{rest}"))
}

/// A channel not yet handed to its socket, closed if the future opening
/// it is dropped.
struct Opening(Option<Arc<Channel>>);

impl Opening {
    fn hand_over(mut self) -> Arc<Channel> {
        self.0.take().expect("handed over once")
    }
}

impl Drop for Opening {
    fn drop(&mut self) {
        if let Some(channel) = self.0.take() {
            channel.fail(Error::Cancelled);
            channel.shut(1001, "");
        }
    }
}

/// A WebSocket opening: answers with it once the server took it. Dropping
/// it gives the socket up.
#[must_use = "a socket is given up when its future is dropped"]
pub struct Connecting {
    future: Pin<Box<dyn Future<Output = Result<WebSocket>> + Send>>,
    cancel: Option<CancelToken>,
}

impl Future for Connecting {
    type Output = Result<WebSocket>;

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Result<WebSocket>> {
        if let Some(token) = &self.cancel
            && token.wake_on_cancel(cx.waker())
        {
            return Poll::Ready(Err(Error::Cancelled));
        }
        self.future.as_mut().poll(cx)
    }
}

/// An open WebSocket. Messages come in order through
/// [`receive`](Self::receive); dropping it closes it as going away.
pub struct WebSocket {
    channel: Arc<Channel>,
    protocol: Option<String>,
}

impl std::fmt::Debug for WebSocket {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WebSocket")
            .field("protocol", &self.protocol)
            .finish_non_exhaustive()
    }
}

impl WebSocket {
    /// The subprotocol the server chose.
    pub fn protocol(&self) -> Option<&str> {
        self.protocol.as_deref()
    }

    /// Sends `message`, answering once it went.
    pub async fn send(&self, message: impl Into<Message>) -> Result<()> {
        let message = message.into();
        let link = {
            let inner = self.channel.lock();
            match &inner.state {
                State::Open { .. } => inner.link.clone(),
                State::Closed { code, reason } => return Err(Error::Closed(*code, reason.clone())),
                _ => return Err(Error::Closed(1006, String::new())),
            }
        };
        let Some(link) = link else {
            return Err(Error::Closed(1006, String::new()));
        };
        #[derive(Default)]
        struct Sending {
            sent: Option<Result<()>>,
            waker: Option<Waker>,
        }
        let sending: Arc<Mutex<Sending>> = Arc::default();
        let told = sending.clone();
        link.send(
            message,
            Box::new(move |sent| {
                let waker = {
                    let mut told = told.lock().unwrap_or_else(|e| e.into_inner());
                    told.sent = Some(sent);
                    told.waker.take()
                };
                if let Some(waker) = waker {
                    waker.wake();
                }
            }),
        );
        poll_fn(|cx| {
            let mut sending = sending.lock().unwrap_or_else(|e| e.into_inner());
            match sending.sent.take() {
                Some(sent) => Poll::Ready(sent),
                None => {
                    sending.waker = Some(cx.waker().clone());
                    Poll::Pending
                }
            }
        })
        .await
    }

    /// The next message; `None` once the socket closed.
    pub async fn receive(&mut self) -> Result<Option<Message>> {
        poll_fn(|cx| self.channel.poll_receive(cx)).await
    }

    /// Closes it with `code` (1000 for a normal close) and `reason`,
    /// waiting a while for the server's close.
    pub async fn close(self, code: u16, reason: &str) -> Result<()> {
        self.channel.shut(code, reason);
        let weak = Arc::downgrade(&self.channel);
        let key = timer::at(Instant::now() + CLOSING, move || {
            if let Some(channel) = weak.upgrade() {
                channel.fail(Error::Timeout);
            }
        });
        poll_fn(|cx| self.channel.poll_closed(cx)).await;
        timer::cancel(key);
        match &self.channel.lock().state {
            State::Failed(Some(Error::Timeout)) => Err(Error::Timeout),
            _ => Ok(()),
        }
    }

    /// The server's close code and reason, once it closed.
    pub fn closed(&self) -> Option<(u16, String)> {
        match &self.channel.lock().state {
            State::Closed { code, reason } => Some((*code, reason.clone())),
            _ => None,
        }
    }
}

impl Drop for WebSocket {
    fn drop(&mut self) {
        self.channel.shut(1001, "");
        if let Some(link) = self.channel.current_link() {
            // Read on, so the transport sees the close through.
            link.flow(true);
        }
    }
}

/// The opening request's answer where it was not `101`.
pub(crate) fn refused(status: u16, headers: Headers) -> Error {
    Error::Status(Box::new(Response::ready(status, headers, Vec::new())))
}
