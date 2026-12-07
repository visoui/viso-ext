//! `viso-net` — HTTP, WebSocket and WebTransport for Viso apps, over each
//! platform's own network stack.
//!
//! One client, set up once — a base URL, headers, timeouts, interceptors —
//! sends requests through URLSession on macOS and iOS, HttpURLConnection
//! on Android, libcurl on Linux and the BSDs, WinHTTP on Windows and
//! `fetch` on the web, and is built for the target alone, so an app
//! carries no other platform's code and gets the system's certificates,
//! proxies, VPN and cookies. Bodies go and come as bytes, text, a form,
//! JSON (the `json` feature) or ASUN (the `asun` feature, on by default),
//! and stream as they arrive, a list of ASUN rows decoded row by row; a file goes up read as it is sent, alone or
//! in a multipart [`Form`], and a body comes down into one with
//! [`Response::save`], each telling its progress. A [`WebSocket`] opens
//! through the same client and its interceptors, and sends and receives
//! text and binary messages, those the app has not taken holding the
//! connection back. With the `webtransport` feature a `WebTransport`
//! session opens the same way and carries streams each way and datagrams
//! over HTTP/3: the browser's own on the web, elsewhere QUIC the crate
//! carries, since no platform's stack has it.
//!
//! ```ignore
//! let api = viso_net::Client::builder()
//!     .base_url("https://api.example.com/v1")
//!     .timeout(Duration::from_secs(15))
//!     .asun(false)
//!     .interceptor(viso_net::Retry::new(2))
//!     .on_request(|request| {
//!         request.headers.set("Authorization", format!("Bearer {}", token()));
//!         Ok(())
//!     })
//!     .build();
//!
//! let users: Vec<User> = api.get("/users").query("page", 2).send().await?.asun().await?;
//! api.post("/users").asun(&new_user).send().await?;
//! let mut rows = api.get("/users").send().await?.asun_rows::<User>();
//! while let Some(user) = rows.next().await? {
//!     show(user);
//! }
//!
//! let form = viso_net::Form::new().text("title", "Trip").file("photo", &path, "image/jpeg");
//! api.post("/photos").multipart(form).on_send(|sent, of| show(sent, of)).send().await?;
//! api.get("/backup").send().await?.save(&backup_path).await?;
//!
//! let mut socket = api.websocket("/live").protocols(["v1"]).connect().await?;
//! socket.send("hello").await?;
//! while let Some(message) = socket.receive().await? {
//!     show(message);
//! }
//! ```
//!
//! ```ignore
//! let session = api.webtransport("/game").connect().await?;
//! let (mut send, recv) = session.open_bi().await?;
//! send.write(b"join").await?;
//! send.finish()?;
//! let welcome = recv.read_to_end(64 << 10).await?;
//! session.send_datagram(&position)?;
//! while let Some(datagram) = session.receive_datagram().await? {
//!     show(datagram);
//! }
//! ```
//!
//! The futures need no async runtime: the transport answers from its own
//! thread and wakes them, so the UI's tasks await them as they are
//! (`cx.spawn_then(api.get("/me").send(), |cx, me| …)`), and so does any
//! executor. Dropping a request's future cancels it, as does its
//! [`CancelToken`]; a status other than 2xx fails it with
//! [`Error::Status`], the response there to read. Tests answer from a
//! [`Mock`] instead of a server.
//!
//! An Android app declares the network in `Viso.toml`
//! (`[package.permissions] network`) to reach it in a release build, which
//! takes HTTPS alone; a dev build also takes plain HTTP, for a server on
//! the developer's machine.

#![forbid(unsafe_op_in_unsafe_fn)]

use std::sync::Arc;

mod address;
#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
mod block;
mod body;
mod cancel;
mod client;
mod clock;
mod error;
mod exchange;
#[cfg(any(target_os = "android", test))]
mod frames;
mod headers;
#[cfg(any(target_vendor = "apple", target_os = "android"))]
mod hold;
mod intercept;
mod mock;
mod request;
mod response;
#[cfg(feature = "asun")]
mod rows;
mod socket;
mod timer;
#[cfg(feature = "webtransport")]
mod webtransport;

#[cfg(target_vendor = "apple")]
mod apple;
#[cfg(target_vendor = "apple")]
use apple as platform;

#[cfg(target_os = "android")]
mod android;
#[cfg(target_os = "android")]
use android as platform;

#[cfg(all(unix, not(any(target_vendor = "apple", target_os = "android"))))]
mod curl;
#[cfg(all(unix, not(any(target_vendor = "apple", target_os = "android"))))]
use curl as platform;

#[cfg(windows)]
mod winhttp;
#[cfg(windows)]
use winhttp as platform;

#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
mod fetch;
#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
use fetch as platform;

#[cfg(not(any(unix, windows, all(target_arch = "wasm32", target_os = "unknown"))))]
mod unsupported;
#[cfg(not(any(unix, windows, all(target_arch = "wasm32", target_os = "unknown"))))]
use unsupported as platform;

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
pub use block::block_on;
pub use body::{Body, BodyReader, Form, Part};
pub use cancel::CancelToken;
pub use client::{Client, ClientBuilder, Pending};
pub use error::{Error, Result};
pub use exchange::{Exchange, Progress};
pub use headers::Headers;
pub use intercept::{BoxFuture, Interceptor, Recover, Retry};
pub use mock::{Mock, Reply};
pub use request::{Method, Request, RequestBuilder};
pub use response::Response;
#[cfg(feature = "asun")]
pub use rows::AsunRows;
pub use socket::{Channel, Connecting, Link, Message, Sent, SocketBuilder, WebSocket};
pub use timer::{Sleep, sleep};
#[cfg(feature = "webtransport")]
pub use webtransport::{
    RecvStream, SendStream, WebTransport, WebTransportBuilder, WebTransportConnecting,
};

/// ASUN's media type, as text.
pub const ASUN: &str = "application/asun";
/// ASUN's media type, binary.
pub const ASUN_BINARY: &str = "application/asun+binary";

/// What sends requests: the platform's stack by default, a [`Mock`] in
/// tests, or one of the app's own.
pub trait Transport: Send + Sync + 'static {
    /// Starts sending `request`, telling `exchange` what happens from any
    /// thread: the head, each chunk of the body, the end or the failure.
    /// It should not block; the exchange tells it when to stop.
    fn start(&self, request: &Request, exchange: Arc<Exchange>);

    /// Opens a WebSocket at `request`'s URL, offering `protocols`: gives
    /// `channel` its link first, then tells it what happens, from any
    /// thread. A transport without sockets fails it as unsupported.
    fn connect(&self, request: &Request, protocols: &[String], channel: Arc<Channel>) {
        let _ = (request, protocols);
        channel.fail(Error::Unsupported);
    }
}
