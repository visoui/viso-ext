//! WebTransport over QUIC the crate carries, where the platform has no
//! WebTransport of its own: quinn driven on a thread of the crate's own,
//! HTTP/3 as much as a session needs, and the system's trust. The app's
//! futures poll quinn's streams from any executor; the thread drives the
//! connection and sorts what the server opens.

mod h3;
mod tables;
mod trust;

use std::future::Future;
use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr};
use std::pin::Pin;
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::task::{Context, Poll};
use std::time::Duration;

use bytes::Bytes;
use quinn::{ConnectionError, ReadError, SendDatagramError, VarInt, WriteError};
use tokio::runtime::Handle;
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinHandle;

use super::Options;
use crate::{Error, Headers, Result};

/// How long a close waits for the server to end the session in turn.
const CLOSING: Duration = Duration::from_secs(2);
/// The longest frame read whole off a control or CONNECT stream.
const MAX_FRAME: u64 = 64 << 10;

/// The thread QUIC runs on, started the first time a session opens.
fn runtime() -> Result<&'static Handle> {
    static RUNTIME: OnceLock<Option<Handle>> = OnceLock::new();
    RUNTIME
        .get_or_init(|| {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .ok()?;
            let handle = runtime.handle().clone();
            std::thread::Builder::new()
                .name("viso-net-quic".into())
                .spawn(move || runtime.block_on(std::future::pending::<()>()))
                .ok()?;
            Some(handle)
        })
        .as_ref()
        .ok_or_else(|| Error::Platform("no thread could be started for QUIC".into()))
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

fn code(value: u64) -> VarInt {
    VarInt::from_u64(value).unwrap_or(VarInt::MAX)
}

/// A session opening on the QUIC thread; dropping it gives it up.
pub(crate) struct Connect(JoinHandle<Result<Session>>);

impl Future for Connect {
    type Output = Result<Session>;

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Result<Session>> {
        Pin::new(&mut self.0).poll(cx).map(|done| match done {
            Ok(done) => done,
            Err(error) if error.is_cancelled() => Err(Error::Cancelled),
            Err(error) => Err(Error::Platform(error.to_string())),
        })
    }
}

impl Drop for Connect {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// Opens a session as `options` say.
pub(crate) fn connect(options: Options) -> Result<Connect> {
    let runtime = runtime()?;
    Ok(Connect(runtime.spawn(async move {
        match options.timeout {
            Some(timeout) => tokio::time::timeout(timeout, open(options))
                .await
                .unwrap_or(Err(Error::Timeout)),
            None => open(options).await,
        }
    })))
}

/// Where a session's URL points.
#[derive(Debug, PartialEq, Eq)]
struct Target {
    host: String,
    port: u16,
    authority: String,
    path: String,
}

impl Target {
    fn parse(url: &str) -> Result<Target> {
        let bad = |said: &str| Error::Url(format!("{url:?} {said}"));
        let (scheme, rest) = url.split_once("://").ok_or_else(|| bad("has no scheme"))?;
        if !scheme.eq_ignore_ascii_case("https") {
            return Err(bad("is not https, which WebTransport takes alone"));
        }
        let rest = rest.split('#').next().unwrap_or_default();
        let end = rest.find(['/', '?']).unwrap_or(rest.len());
        let (authority, path) = rest.split_at(end);
        let authority = authority.rsplit('@').next().unwrap_or_default();
        let (host, port) = match authority.strip_prefix('[') {
            Some(bracketed) => {
                let (host, port) = bracketed
                    .split_once(']')
                    .ok_or_else(|| bad("has an open bracket"))?;
                (host, port.strip_prefix(':'))
            }
            None => match authority.rsplit_once(':') {
                Some((host, port)) => (host, Some(port)),
                None => (authority, None),
            },
        };
        if host.is_empty() {
            return Err(bad("has no host"));
        }
        let port = match port {
            Some(port) => port
                .parse()
                .map_err(|_| bad("has a port that is not one"))?,
            None => 443,
        };
        let path = match path {
            "" => "/".to_owned(),
            query if query.starts_with('?') => format!("/{query}"),
            path => path.to_owned(),
        };
        Ok(Target {
            host: host.to_owned(),
            port,
            authority: authority.to_owned(),
            path,
        })
    }
}

async fn open(options: Options) -> Result<Session> {
    let target = Target::parse(&options.url)?;
    let address = tokio::net::lookup_host((target.host.as_str(), target.port))
        .await
        .map_err(|error| Error::Connect(format!("{}: {error}", target.host)))?
        .next()
        .ok_or_else(|| Error::Connect(format!("{}: has no address", target.host)))?;
    let bind: SocketAddr = if address.is_ipv6() {
        (Ipv6Addr::UNSPECIFIED, 0).into()
    } else {
        (Ipv4Addr::UNSPECIFIED, 0).into()
    };
    let endpoint =
        quinn::Endpoint::client(bind).map_err(|error| Error::Platform(error.to_string()))?;
    let connection = endpoint
        .connect_with(client_config(&options)?, address, &target.host)
        .map_err(|error| Error::Connect(error.to_string()))?
        .await
        .map_err(|error| lost(None, &error))?;
    let ending = Arc::new(Ending::default());
    match handshake(&connection, &target, &options.headers, &ending).await {
        Ok((control, connect, id, bi, uni)) => Ok(Session {
            connection,
            endpoint,
            id,
            prefix: {
                let mut prefix = Vec::new();
                h3::put_varint(&mut prefix, id / 4);
                prefix
            },
            control: Mutex::new(Some(control)),
            connect: Mutex::new(Some(connect)),
            ending,
            bi: tokio::sync::Mutex::new(bi),
            uni: tokio::sync::Mutex::new(uni),
        }),
        Err(error) => {
            connection.close(code(h3::H3_NO_ERROR), b"");
            Err(error)
        }
    }
}

type Incoming<T> = mpsc::UnboundedReceiver<T>;
type Handshake = (
    quinn::SendStream,
    quinn::SendStream,
    u64,
    Incoming<(quinn::SendStream, quinn::RecvStream)>,
    Incoming<quinn::RecvStream>,
);

/// HTTP/3 over the connection, then the CONNECT that opens the session:
/// the control stream, the CONNECT stream's sending side, the session's
/// id and what the server opens on it.
async fn handshake(
    connection: &quinn::Connection,
    target: &Target,
    headers: &Headers,
    ending: &Arc<Ending>,
) -> Result<Handshake> {
    let lost = |error: ConnectionError| lost(None, &error);
    let mut control = connection.open_uni().await.map_err(lost)?;
    control
        .write_all(&h3::control_stream())
        .await
        .map_err(|error| write_error(None, error))?;
    let (mut send, mut recv) = connection.open_bi().await.map_err(lost)?;
    let id = u64::from(send.id());
    let (settings, peer) = oneshot::channel();
    let (bi, bi_rx) = mpsc::unbounded_channel();
    let (uni, uni_rx) = mpsc::unbounded_channel();
    tokio::spawn(accept_uni(connection.clone(), id, settings, uni));
    tokio::spawn(accept_bi(connection.clone(), id, bi));
    let peer = peer.await.map_err(|_| match connection.close_reason() {
        Some(error) => lost(error),
        None => Error::Connect("the server sent no HTTP/3 settings".into()),
    })?;
    if !(peer.connect && peer.webtransport) {
        return Err(Error::Connect(
            "the server does not take WebTransport".into(),
        ));
    }
    let fields: Vec<(String, String)> = headers
        .iter()
        .map(|(name, value)| (name.to_owned(), value.to_owned()))
        .collect();
    send.write_all(&h3::connect_request(
        &target.authority,
        &target.path,
        &fields,
    ))
    .await
    .map_err(|error| write_error(None, error))?;
    let (status, headers) = answer(&mut recv).await?;
    if !(200..300).contains(&status) {
        return Err(crate::socket::refused(status, headers));
    }
    tokio::spawn(watch_connect(recv, connection.clone(), ending.clone()));
    Ok((control, send, id, bi_rx, uni_rx))
}

fn client_config(options: &Options) -> Result<quinn::ClientConfig> {
    let tls = trust::config(&options.hashes)?;
    let crypto = quinn::crypto::rustls::QuicClientConfig::try_from(tls)
        .map_err(|error| Error::Tls(error.to_string()))?;
    let mut config = quinn::ClientConfig::new(Arc::new(crypto));
    let mut transport = quinn::TransportConfig::default();
    transport.keep_alive_interval(options.keepalive);
    config.transport_config(Arc::new(transport));
    Ok(config)
}

/// The CONNECT's answer: its status and headers.
async fn answer(recv: &mut quinn::RecvStream) -> Result<(u16, Headers)> {
    loop {
        let Some((kind, payload)) = read_frame(recv).await? else {
            return Err(Error::Connect(
                "the server ended the CONNECT unanswered".into(),
            ));
        };
        if kind != h3::FRAME_HEADERS {
            continue;
        }
        let fields = h3::read_fields(&payload)
            .ok_or_else(|| Error::Connect("the server's answer could not be read".into()))?;
        let mut status = None;
        let mut headers = Headers::new();
        for (name, value) in fields {
            if name == ":status" {
                status = value.parse().ok();
            } else if !name.starts_with(':') {
                headers.append(name, value);
            }
        }
        let status =
            status.ok_or_else(|| Error::Connect("the server's answer has no status".into()))?;
        // An interim answer comes before the final one.
        if !(100..200).contains(&status) {
            return Ok((status, headers));
        }
    }
}

/// A variable-length integer off `recv`, or `None` where it ended first.
async fn read_varint(recv: &mut quinn::RecvStream) -> Result<Option<u64>> {
    let mut bytes = [0u8; 8];
    match recv.read(&mut bytes[..1]).await {
        Ok(Some(1)) => {}
        Ok(_) => return Ok(None),
        Err(error) => return Err(read_error(None, error)),
    }
    let len = h3::varint_len(bytes[0]);
    read_exact(recv, &mut bytes[1..len]).await?;
    Ok(h3::get_varint(&mut &bytes[..len]))
}

async fn read_exact(recv: &mut quinn::RecvStream, bytes: &mut [u8]) -> Result<()> {
    recv.read_exact(bytes).await.map_err(|error| match error {
        quinn::ReadExactError::FinishedEarly(_) => {
            Error::Connect("a stream ended in a frame".into())
        }
        quinn::ReadExactError::ReadError(error) => read_error(None, error),
    })
}

/// The next frame off `recv`: its type and payload, or `None` where the
/// stream ended between frames. A long frame of a type the client does
/// not read is skipped.
async fn read_frame(recv: &mut quinn::RecvStream) -> Result<Option<(u64, Vec<u8>)>> {
    let Some(kind) = read_varint(recv).await? else {
        return Ok(None);
    };
    let len = read_varint(recv)
        .await?
        .ok_or_else(|| Error::Connect("a stream ended in a frame".into()))?;
    if len > MAX_FRAME {
        if matches!(
            kind,
            h3::FRAME_DATA | h3::FRAME_HEADERS | h3::FRAME_SETTINGS
        ) {
            return Err(Error::Connect(format!(
                "a frame of {len} bytes is too long"
            )));
        }
        let mut left = len;
        while left > 0 {
            let chunk = recv
                .read_chunk(left as usize, true)
                .await
                .map_err(|error| read_error(None, error))?
                .ok_or_else(|| Error::Connect("a stream ended in a frame".into()))?;
            left -= chunk.bytes.len() as u64;
        }
        return Ok(Some((kind, Vec::new())));
    }
    let mut payload = vec![0; len as usize];
    read_exact(recv, &mut payload).await?;
    Ok(Some((kind, payload)))
}

/// Sorts the streams the server opens one way: its control stream gives
/// the settings, a WebTransport stream of the session goes to the app,
/// QPACK's are read away, and others are refused.
async fn accept_uni(
    connection: quinn::Connection,
    session: u64,
    settings: oneshot::Sender<h3::Peer>,
    streams: mpsc::UnboundedSender<quinn::RecvStream>,
) {
    let settings = Arc::new(Mutex::new(Some(settings)));
    while let Ok(mut recv) = connection.accept_uni().await {
        let settings = settings.clone();
        let streams = streams.clone();
        tokio::spawn(async move {
            match read_varint(&mut recv).await {
                Ok(Some(h3::STREAM_CONTROL)) => control(recv, settings).await,
                Ok(Some(h3::STREAM_QPACK_ENCODER | h3::STREAM_QPACK_DECODER)) => {
                    while let Ok(Some(_)) = recv.read_chunk(usize::MAX, true).await {}
                }
                Ok(Some(h3::STREAM_WEBTRANSPORT_UNI)) => match read_varint(&mut recv).await {
                    Ok(Some(id)) if id == session => {
                        let _ = streams.send(recv);
                    }
                    _ => {
                        let _ = recv.stop(code(h3::H3_STREAM_CREATION_ERROR));
                    }
                },
                Ok(Some(_)) => {
                    let _ = recv.stop(code(h3::H3_STREAM_CREATION_ERROR));
                }
                _ => {}
            }
        });
    }
}

/// The server's control stream: its settings first, then read on while
/// it stays open, as a control stream must.
async fn control(
    mut recv: quinn::RecvStream,
    settings: Arc<Mutex<Option<oneshot::Sender<h3::Peer>>>>,
) {
    let Some(settings) = lock(&settings).take() else {
        return;
    };
    match read_frame(&mut recv).await {
        Ok(Some((h3::FRAME_SETTINGS, payload))) => {
            if let Some(peer) = h3::read_settings(&payload) {
                let _ = settings.send(peer);
            }
        }
        _ => return,
    }
    while let Ok(Some(_)) = read_frame(&mut recv).await {}
}

/// Hands the app each stream the server opens both ways on the session;
/// others are refused.
async fn accept_bi(
    connection: quinn::Connection,
    session: u64,
    streams: mpsc::UnboundedSender<(quinn::SendStream, quinn::RecvStream)>,
) {
    while let Ok((mut send, mut recv)) = connection.accept_bi().await {
        let streams = streams.clone();
        tokio::spawn(async move {
            if let Ok(Some(h3::STREAM_WEBTRANSPORT_BIDI)) = read_varint(&mut recv).await
                && let Ok(Some(id)) = read_varint(&mut recv).await
                && id == session
            {
                let _ = streams.send((send, recv));
                return;
            }
            let _ = send.reset(code(h3::H3_STREAM_CREATION_ERROR));
            let _ = recv.stop(code(h3::H3_STREAM_CREATION_ERROR));
        });
    }
}

/// Reads the CONNECT stream for the server's close: a capsule, or the
/// stream ended; either ends the session and the connection with it.
async fn watch_connect(
    mut recv: quinn::RecvStream,
    connection: quinn::Connection,
    ending: Arc<Ending>,
) {
    let mut capsules = h3::Capsules::default();
    let closed = loop {
        match read_frame(&mut recv).await {
            Ok(Some((h3::FRAME_DATA, data))) => match capsules.feed(&data) {
                Ok(Some(close)) => break close,
                Ok(None) => {}
                Err(()) => break (0, String::new()),
            },
            Ok(Some(_)) => {}
            Ok(None) => break (0, String::new()),
            Err(_) if connection.close_reason().is_some() => return,
            Err(_) => break (0, String::new()),
        }
    };
    ending.close(closed.0, &closed.1);
    connection.close(code(h3::H3_NO_ERROR), b"");
}

/// How a session ended, where it ended by a close: the code and reason
/// either side closed it with.
#[derive(Default)]
struct Ending {
    closed: Mutex<Option<(u32, String)>>,
}

impl Ending {
    /// Ends it with `code` and `reason`, unless it ended already.
    fn close(&self, code: u32, reason: &str) {
        lock(&self.closed).get_or_insert_with(|| (code, reason.to_owned()));
    }

    fn closed(&self) -> Option<(u32, String)> {
        lock(&self.closed).clone()
    }
}

/// What a lost connection fails an operation with: the session's close
/// where it closed, else why the connection went.
fn lost(ending: Option<&Ending>, error: &ConnectionError) -> Error {
    if let Some((code, reason)) = ending.and_then(Ending::closed) {
        return Error::SessionClosed(code, reason);
    }
    let crypto = |code: quinn::TransportErrorCode| (0x100..0x200).contains(&u64::from(code));
    match error {
        // A server that closes the connection for the session, as some do,
        // closes it with the session's code.
        ConnectionError::ApplicationClosed(close) => {
            let code = match u64::from(close.error_code) {
                h3::H3_NO_ERROR => 0,
                code if h3::is_failure(code) => {
                    return Error::Connect(format!("the server broke the connection: {close}"));
                }
                code => u32::try_from(code).unwrap_or(0),
            };
            Error::SessionClosed(code, String::from_utf8_lossy(&close.reason).into_owned())
        }
        ConnectionError::LocallyClosed => Error::SessionClosed(0, String::new()),
        ConnectionError::TimedOut => Error::Timeout,
        ConnectionError::TransportError(error) if crypto(error.code) => {
            Error::Tls(error.to_string())
        }
        ConnectionError::ConnectionClosed(close) if crypto(close.error_code) => {
            Error::Tls(close.to_string())
        }
        other => Error::Connect(other.to_string()),
    }
}

/// `Ok(None)` where the session closed, else why it failed.
fn ended<T>(ending: &Ending, error: &ConnectionError) -> Result<Option<T>> {
    match lost(Some(ending), error) {
        Error::SessionClosed(..) => Ok(None),
        error => Err(error),
    }
}

fn write_error(ending: Option<&Ending>, error: WriteError) -> Error {
    match error {
        WriteError::Stopped(code) => Error::Reset(h3::from_http(code.into_inner())),
        WriteError::ConnectionLost(error) => lost(ending, &error),
        WriteError::ClosedStream => Error::Body("the stream was finished or reset".into()),
        WriteError::ZeroRttRejected => Error::Connect("the server refused early data".into()),
    }
}

fn read_error(ending: Option<&Ending>, error: ReadError) -> Error {
    match error {
        ReadError::Reset(code) => Error::Reset(h3::from_http(code.into_inner())),
        ReadError::ConnectionLost(error) => lost(ending, &error),
        ReadError::ClosedStream => Error::Body("the stream was stopped".into()),
        ReadError::IllegalOrderedRead => Error::Platform("the stream was read out of order".into()),
        ReadError::ZeroRttRejected => Error::Connect("the server refused early data".into()),
    }
}

/// An open session, the QUIC connection its own.
pub(crate) struct Session {
    connection: quinn::Connection,
    endpoint: quinn::Endpoint,
    id: u64,
    /// What each of its datagrams starts with.
    prefix: Vec<u8>,
    /// The client's control stream, open while the session lasts.
    control: Mutex<Option<quinn::SendStream>>,
    /// The CONNECT stream's sending side, which the close goes on.
    connect: Mutex<Option<quinn::SendStream>>,
    ending: Arc<Ending>,
    bi: tokio::sync::Mutex<Incoming<(quinn::SendStream, quinn::RecvStream)>>,
    uni: tokio::sync::Mutex<Incoming<quinn::RecvStream>>,
}

impl Session {
    fn send(&self, stream: quinn::SendStream) -> SendHalf {
        SendHalf {
            stream,
            ending: self.ending.clone(),
        }
    }

    fn recv(&self, stream: quinn::RecvStream) -> RecvHalf {
        RecvHalf {
            stream,
            ending: self.ending.clone(),
        }
    }

    async fn header(&self, stream: &mut quinn::SendStream, kind: u64) -> Result<()> {
        let mut header = Vec::with_capacity(16);
        h3::put_varint(&mut header, kind);
        h3::put_varint(&mut header, self.id);
        stream
            .write_all(&header)
            .await
            .map_err(|error| write_error(Some(&self.ending), error))
    }

    pub(crate) async fn open_bi(&self) -> Result<(SendHalf, RecvHalf)> {
        let (mut send, recv) = self
            .connection
            .open_bi()
            .await
            .map_err(|error| lost(Some(&self.ending), &error))?;
        self.header(&mut send, h3::STREAM_WEBTRANSPORT_BIDI).await?;
        Ok((self.send(send), self.recv(recv)))
    }

    pub(crate) async fn open_uni(&self) -> Result<SendHalf> {
        let mut send = self
            .connection
            .open_uni()
            .await
            .map_err(|error| lost(Some(&self.ending), &error))?;
        self.header(&mut send, h3::STREAM_WEBTRANSPORT_UNI).await?;
        Ok(self.send(send))
    }

    pub(crate) async fn accept_bi(&self) -> Result<Option<(SendHalf, RecvHalf)>> {
        match self.bi.lock().await.recv().await {
            Some((send, recv)) => Ok(Some((self.send(send), self.recv(recv)))),
            None => self.incoming_ended(),
        }
    }

    pub(crate) async fn accept_uni(&self) -> Result<Option<RecvHalf>> {
        match self.uni.lock().await.recv().await {
            Some(recv) => Ok(Some(self.recv(recv))),
            None => self.incoming_ended(),
        }
    }

    fn incoming_ended<T>(&self) -> Result<Option<T>> {
        match self.connection.close_reason() {
            Some(error) => ended(&self.ending, &error),
            None => Ok(None),
        }
    }

    pub(crate) fn send_datagram(&self, payload: &[u8]) -> Result<()> {
        let mut datagram = Vec::with_capacity(self.prefix.len() + payload.len());
        datagram.extend_from_slice(&self.prefix);
        datagram.extend_from_slice(payload);
        self.connection
            .send_datagram(Bytes::from(datagram))
            .map_err(|error| match error {
                SendDatagramError::UnsupportedByPeer | SendDatagramError::Disabled => {
                    Error::Unsupported
                }
                SendDatagramError::TooLarge => Error::Body(format!(
                    "a datagram of {} bytes is more than the path takes",
                    payload.len()
                )),
                SendDatagramError::ConnectionLost(error) => lost(Some(&self.ending), &error),
            })
    }

    pub(crate) async fn receive_datagram(&self) -> Result<Option<Vec<u8>>> {
        loop {
            match self.connection.read_datagram().await {
                Ok(datagram) => {
                    let mut payload = &datagram[..];
                    if h3::get_varint(&mut payload) == Some(self.id / 4) {
                        return Ok(Some(payload.to_vec()));
                    }
                }
                Err(error) => return ended(&self.ending, &error),
            }
        }
    }

    pub(crate) fn max_datagram_size(&self) -> Option<usize> {
        self.connection
            .max_datagram_size()
            .map(|size| size.saturating_sub(self.prefix.len()))
    }

    pub(crate) fn closed(&self) -> Option<(u32, String)> {
        self.ending
            .closed()
            .or_else(|| match lost(None, &self.connection.close_reason()?) {
                Error::SessionClosed(code, reason) => Some((code, reason)),
                _ => None,
            })
    }

    pub(crate) async fn close(&self, code: u32, reason: &str) -> Result<()> {
        match self.shut(code, reason) {
            Some(closing) => closing
                .await
                .map_err(|error| Error::Platform(error.to_string())),
            None => Ok(()),
        }
    }

    /// Closes it with `code` and `reason` on the QUIC thread: the capsule
    /// on the CONNECT stream, a while for the server to end the session in
    /// turn, then the connection.
    fn shut(&self, close: u32, reason: &str) -> Option<JoinHandle<()>> {
        let connect = lock(&self.connect).take()?;
        self.ending.close(close, reason);
        let capsule = h3::close_capsule(close, reason);
        let control = lock(&self.control).take();
        let connection = self.connection.clone();
        let endpoint = self.endpoint.clone();
        let runtime = runtime().ok()?;
        Some(runtime.spawn(async move {
            let mut connect = connect;
            let ended = async {
                if connect.write_all(&capsule).await.is_ok() && connect.finish().is_ok() {
                    connection.closed().await;
                }
            };
            let _ = tokio::time::timeout(CLOSING, ended).await;
            connection.close(code(h3::H3_NO_ERROR), b"");
            drop(control);
            let _ = tokio::time::timeout(CLOSING, endpoint.wait_idle()).await;
        }))
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        self.shut(0, "");
    }
}

/// A stream's sending side.
pub(crate) struct SendHalf {
    stream: quinn::SendStream,
    ending: Arc<Ending>,
}

impl SendHalf {
    pub(crate) async fn write(&mut self, bytes: &[u8]) -> Result<()> {
        self.stream
            .write_all(bytes)
            .await
            .map_err(|error| write_error(Some(&self.ending), error))
    }

    pub(crate) fn finish(mut self) -> Result<()> {
        self.stream
            .finish()
            .map_err(|_| Error::Body("the stream was finished or reset".into()))
    }

    pub(crate) fn reset(mut self, code: u32) {
        let _ = self.stream.reset(self::code(h3::to_http(code)));
    }

    pub(crate) fn set_priority(&self, priority: i32) {
        let _ = self.stream.set_priority(priority);
    }
}

/// A stream's receiving side.
pub(crate) struct RecvHalf {
    stream: quinn::RecvStream,
    ending: Arc<Ending>,
}

impl RecvHalf {
    pub(crate) async fn read(&mut self, buf: &mut [u8]) -> Result<Option<usize>> {
        self.stream
            .read(buf)
            .await
            .map_err(|error| read_error(Some(&self.ending), error))
    }

    pub(crate) async fn read_chunk(&mut self) -> Result<Option<Vec<u8>>> {
        let chunk = self
            .stream
            .read_chunk(usize::MAX, true)
            .await
            .map_err(|error| read_error(Some(&self.ending), error))?;
        Ok(chunk.map(|chunk| chunk.bytes.to_vec()))
    }

    pub(crate) async fn read_to_end(mut self, limit: usize) -> Result<Vec<u8>> {
        self.stream
            .read_to_end(limit)
            .await
            .map_err(|error| match error {
                quinn::ReadToEndError::TooLong => {
                    Error::Body(format!("the stream is longer than {limit} bytes"))
                }
                quinn::ReadToEndError::Read(error) => read_error(Some(&self.ending), error),
            })
    }

    pub(crate) fn stop(mut self, code: u32) {
        let _ = self.stream.stop(self::code(h3::to_http(code)));
    }
}

#[cfg(test)]
mod tests {
    use super::Target;

    #[test]
    fn targets_read_from_urls() {
        let target = Target::parse("https://example.com:4433/live?room=7#x").unwrap();
        assert_eq!(
            target,
            Target {
                host: "example.com".into(),
                port: 4433,
                authority: "example.com:4433".into(),
                path: "/live?room=7".into(),
            }
        );
        let target = Target::parse("HTTPS://[::1]?a=1").unwrap();
        assert_eq!((target.host.as_str(), target.port), ("::1", 443));
        assert_eq!(
            (target.authority.as_str(), target.path.as_str()),
            ("[::1]", "/?a=1")
        );
        assert_eq!(Target::parse("https://u:p@h").unwrap().authority, "h");
        assert!(Target::parse("http://example.com").is_err());
        assert!(Target::parse("https://:80/").is_err());
        assert!(Target::parse("https://h:port/").is_err());
    }
}
