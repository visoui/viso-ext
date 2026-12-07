//! WebTransport: a session opened through the client — its base URL,
//! headers and request interceptors — over HTTP/3, carrying streams each
//! way and datagrams. In the browser it is the page's own `WebTransport`;
//! elsewhere no platform's stack has one, so the crate carries QUIC on a
//! thread of its own, trusting servers as the system does.
//!
//! A session is its own: a [`Transport`](crate::Transport) the client is
//! given, as a [`Mock`](crate::Mock), sends its requests and WebSockets
//! but not its sessions.

#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
mod browser;
#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
use browser as backend;

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
mod quic;
#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
use quic as backend;

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::Duration;

use crate::{CancelToken, Client, Error, Headers, Request, Result, address};

/// What a session is opened with, once the interceptors had the request.
pub(crate) struct Options {
    pub(crate) url: String,
    /// The browser sends no header of the app's and keeps its own pings.
    #[cfg_attr(all(target_arch = "wasm32", target_os = "unknown"), allow(dead_code))]
    pub(crate) headers: Headers,
    pub(crate) hashes: Vec<[u8; 32]>,
    #[cfg_attr(all(target_arch = "wasm32", target_os = "unknown"), allow(dead_code))]
    pub(crate) keepalive: Option<Duration>,
    pub(crate) timeout: Option<Duration>,
}

/// A WebTransport session being put together; [`connect`](Self::connect)
/// opens it.
#[must_use = "a session does nothing until connected"]
pub struct WebTransportBuilder {
    client: Client,
    request: Request,
    path: String,
    query: Vec<(String, String)>,
    hashes: Vec<[u8; 32]>,
    keepalive: Option<Duration>,
    cancel: Option<CancelToken>,
}

impl WebTransportBuilder {
    pub(crate) fn new(client: Client, path: &str) -> WebTransportBuilder {
        let config = client.config();
        WebTransportBuilder {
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
            hashes: Vec::new(),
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

    /// Trusts a server whose certificate hashes, in SHA-256, to `hash`,
    /// instead of as the system trusts it: for a server of the app's own
    /// with a certificate of its own making, as the browser's
    /// `serverCertificateHashes`, which takes only a certificate valid for
    /// at most two weeks. May be given more than once.
    pub fn certificate_hash(mut self, hash: [u8; 32]) -> Self {
        self.hashes.push(hash);
        self
    }

    /// Keeps the connection alive through what drops quiet ones, sending
    /// something every `interval`; the browser keeps its own.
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
    /// answers once the server took it. A server answering other than 2xx
    /// fails it with [`Error::Status`], where the platform tells the
    /// status; the browser tells only that it failed.
    pub fn connect(self) -> WebTransportConnecting {
        let cancel = self.cancel.clone();
        WebTransportConnecting {
            future: Box::pin(self.open()),
            cancel,
        }
    }

    async fn open(self) -> Result<WebTransport> {
        let WebTransportBuilder {
            client,
            mut request,
            path,
            query,
            hashes,
            keepalive,
            cancel: _,
        } = self;
        let config = client.config();
        let url = address::join(config.base_url.as_deref(), &path)?;
        request.url = session_url(&address::with_query(&url, &query))?;
        config.intercept(&mut request).await?;
        let session = backend::connect(Options {
            url: request.url,
            headers: request.headers,
            hashes,
            keepalive,
            timeout: request.timeout,
        })?
        .await?;
        Ok(WebTransport {
            session: Arc::new(session),
        })
    }
}

/// `url` as WebTransport takes it: `https`, which a base URL of `http`
/// cannot be made.
fn session_url(url: &str) -> Result<String> {
    let (scheme, _) = url
        .split_once("://")
        .ok_or_else(|| Error::Url(format!("{url:?} has no scheme")))?;
    if scheme.eq_ignore_ascii_case("https") {
        Ok(url.to_owned())
    } else {
        Err(Error::Url(format!(
            "{scheme}: is not https, which WebTransport takes alone"
        )))
    }
}

/// A session opening: answers with it once the server took it. Dropping
/// it gives the session up.
#[must_use = "a session is given up when its future is dropped"]
pub struct WebTransportConnecting {
    future: Pin<Box<dyn Future<Output = Result<WebTransport>> + Send>>,
    cancel: Option<CancelToken>,
}

impl Future for WebTransportConnecting {
    type Output = Result<WebTransport>;

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Result<WebTransport>> {
        if let Some(token) = &self.cancel
            && token.wake_on_cancel(cx.waker())
        {
            return Poll::Ready(Err(Error::Cancelled));
        }
        self.future.as_mut().poll(cx)
    }
}

/// An open WebTransport session. Clones share it, so one task may take
/// the server's streams while another reads datagrams; dropping the last
/// closes it, as [`close`](Self::close) with code 0 does.
///
/// Once it closed, [`accept_bi`](Self::accept_bi),
/// [`accept_uni`](Self::accept_uni) and
/// [`receive_datagram`](Self::receive_datagram) answer `None`, and what
/// would send fails with [`Error::SessionClosed`].
#[derive(Clone)]
pub struct WebTransport {
    session: Arc<backend::Session>,
}

impl std::fmt::Debug for WebTransport {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WebTransport")
            .field("closed", &self.closed())
            .finish_non_exhaustive()
    }
}

impl WebTransport {
    /// Opens a stream both ways.
    pub async fn open_bi(&self) -> Result<(SendStream, RecvStream)> {
        let (send, recv) = self.session.open_bi().await?;
        Ok((SendStream(send), RecvStream(recv)))
    }

    /// Opens a stream to the server.
    pub async fn open_uni(&self) -> Result<SendStream> {
        Ok(SendStream(self.session.open_uni().await?))
    }

    /// The next stream the server opened both ways; `None` once the
    /// session closed.
    pub async fn accept_bi(&self) -> Result<Option<(SendStream, RecvStream)>> {
        let accepted = self.session.accept_bi().await?;
        Ok(accepted.map(|(send, recv)| (SendStream(send), RecvStream(recv))))
    }

    /// The next stream the server opened to the client; `None` once the
    /// session closed.
    pub async fn accept_uni(&self) -> Result<Option<RecvStream>> {
        Ok(self.session.accept_uni().await?.map(RecvStream))
    }

    /// Sends `payload` as a datagram: it arrives whole or not at all, in
    /// any order, and is never sent again. One longer than
    /// [`max_datagram_size`](Self::max_datagram_size) fails.
    pub fn send_datagram(&self, payload: &[u8]) -> Result<()> {
        self.session.send_datagram(payload)
    }

    /// The next datagram that came; `None` once the session closed.
    /// Datagrams the app does not take in time are dropped.
    pub async fn receive_datagram(&self) -> Result<Option<Vec<u8>>> {
        self.session.receive_datagram().await
    }

    /// The longest datagram the path takes now, where it is known.
    pub fn max_datagram_size(&self) -> Option<usize> {
        self.session.max_datagram_size()
    }

    /// Closes it with `code` and `reason`, for every clone, waiting a
    /// while for the server to end it in turn.
    pub async fn close(&self, code: u32, reason: &str) -> Result<()> {
        self.session.close(code, reason).await
    }

    /// The code and reason it closed with, by either side, once it closed.
    pub fn closed(&self) -> Option<(u32, String)> {
        self.session.closed()
    }
}

/// A stream's sending side. Dropping it finishes the stream, as
/// [`finish`](Self::finish) does.
pub struct SendStream(backend::SendHalf);

impl std::fmt::Debug for SendStream {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SendStream").finish_non_exhaustive()
    }
}

impl SendStream {
    /// Sends all of `bytes`, answering once the stream took them; a
    /// receiver reading slower holds it back.
    pub async fn write(&mut self, bytes: &[u8]) -> Result<()> {
        self.0.write(bytes).await
    }

    /// Ends the stream after what was written.
    pub fn finish(self) -> Result<()> {
        self.0.finish()
    }

    /// Gives the stream up with `code`, what was written and not yet
    /// taken with it.
    pub fn reset(self, code: u32) {
        self.0.reset(code);
    }

    /// Sends this stream's data before that of streams with a lower
    /// `priority`; all start at 0.
    pub fn set_priority(&self, priority: i32) {
        self.0.set_priority(priority);
    }
}

/// A stream's receiving side. Dropping it before the stream ended stops
/// the stream with code 0.
pub struct RecvStream(backend::RecvHalf);

impl std::fmt::Debug for RecvStream {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RecvStream").finish_non_exhaustive()
    }
}

impl RecvStream {
    /// Reads into `buf`, answering how much came; `None` once the stream
    /// ended. A stream the sender reset fails with [`Error::Reset`].
    pub async fn read(&mut self, buf: &mut [u8]) -> Result<Option<usize>> {
        self.0.read(buf).await
    }

    /// The next chunk as it came; `None` once the stream ended.
    pub async fn read_chunk(&mut self) -> Result<Option<Vec<u8>>> {
        self.0.read_chunk().await
    }

    /// The rest of the stream, failing past `limit` bytes.
    pub async fn read_to_end(self, limit: usize) -> Result<Vec<u8>> {
        self.0.read_to_end(limit).await
    }

    /// Asks the sender to stop with `code`, what it still sends dropped.
    pub fn stop(self, code: u32) {
        self.0.stop(code);
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn sessions_take_https_alone() {
        assert_eq!(super::session_url("https://h/x").unwrap(), "https://h/x");
        assert!(super::session_url("http://h/x").is_err());
        assert!(super::session_url("wss://h/x").is_err());
    }
}
