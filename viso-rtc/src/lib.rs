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
//! signal(&peer.create_offer().await?);
//! // ...the other side's answer comes back through the signaling:
//! # let answer = String::new();
//! peer.accept_answer(&answer).await?;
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
//! Windows, and pure Rust elsewhere. In the browser it is the browser's
//! `RTCPeerConnection`, its microphone and camera from `getUserMedia`, the
//! other side's sound played by the page.

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
mod audio;
mod channel;
mod config;
mod error;
mod media;
mod peer;
mod stats;
mod video;

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
mod native;
#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
use native as backend;

#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
mod web;
#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
use web as backend;

pub use channel::{DataChannel, Delivery, Message};
pub use config::{Config, IcePolicy, IceServer, VideoCodec};
pub use error::{Error, Result};
pub use media::{AudioSource, AudioStats, LocalAudio, RemoteAudio};
pub use peer::{Event, Peer, State};
pub use stats::{CandidateKind, Path, Quality, Stats};
#[cfg(feature = "camera")]
pub use video::CameraFeed;
#[cfg(feature = "view")]
pub use video::Showing;
pub use video::{LocalVideo, Matrix, Pixels, RemoteVideo, VideoFrame, VideoInput, VideoStats};

/// What the crate's tests change in it.
#[doc(hidden)]
pub mod testing {
    use std::net::IpAddr;

    /// Has the calls bind on `ips` in place of the device's addresses, or
    /// on its own again where `None`, as though its networks changed.
    pub fn set_interfaces(ips: Option<Vec<IpAddr>>) {
        #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
        super::native::set_interfaces(ips);
        #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
        let _ = ips;
    }

    /// Has TURN over TLS trust the certificate `der`, in DER, in place of
    /// the system's trust, from the next connection on.
    pub fn trust(der: Vec<u8>) {
        #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
        super::native::trust(der);
        #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
        let _ = der;
    }

    /// Keeps the other sides' tracks off the device, for the app to
    /// [`read`](crate::RemoteAudio::read), or plays them again.
    pub fn play_on_device(on: bool) {
        #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
        super::audio::engine::set_on_device(on);
        #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
        let _ = on;
    }
}
