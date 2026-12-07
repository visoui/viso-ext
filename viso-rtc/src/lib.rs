//! Calls for Viso apps over WebRTC: a peer connection to another app, or
//! to a browser, carrying data channels. The app brings the signaling — a
//! WebSocket of its own server's, say — and passes the descriptions and
//! candidates through it; the call itself goes peer to peer.
//!
//! ```no_run
//! # async fn call(signal: impl Fn(&str)) -> viso_rtc::Result<()> {
//! use viso_rtc::{Delivery, Event, Peer};
//!
//! let peer = Peer::new(Default::default())?;
//! let chat = peer.open_channel("chat", Delivery::Ordered)?;
//! signal(&peer.create_offer()?);
//! // ...the other side's answer comes back through the signaling:
//! # let answer = String::new();
//! peer.accept_answer(&answer)?;
//! while let Some(event) = peer.next_event().await {
//!     match event {
//!         Event::Candidate(candidate) => signal(&candidate),
//!         Event::State(state) => println!("{state:?}"),
//!         _ => {}
//!     }
//! }
//! chat.send("hello").await?;
//! # Ok(()) }
//! ```
//!
//! Natively the call is the crate's own WebRTC stack, on a network thread
//! of the crate's own: no async runtime is needed, the futures wake on
//! whatever polls them. Its crypto is the system's on Apple platforms and
//! Windows, and pure Rust elsewhere.

mod channel;
mod error;
mod peer;

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
mod native;
#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
use native as backend;

#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
mod unsupported;
#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
use unsupported as backend;

pub use channel::{DataChannel, Delivery, Message};
pub use error::{Error, Result};
pub use peer::{Config, Event, Peer, State};
