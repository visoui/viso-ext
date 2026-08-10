//! `viso-xr-remote` — a headset shown frames a desktop draws.
//!
//! The headset runs a [`RemoteClient`]: each frame it sends where its head
//! and eyes will be when the frame is shown and what the user holds
//! ([`Tracking`]), and takes back the frames drawn for it, decoded in
//! hardware ([`RemoteClient::poll`]). The desktop runs a [`RemoteHost`]:
//! it draws both eyes side by side with the cameras of the latest tracking
//! ([`eye_cameras`]) and hands the picture to [`HostSession::send`], which
//! codes it (H.264 or HEVC, realtime, through `viso-video`) and sends it
//! back naming the tracking it was drawn for.
//!
//! Where the headset shows it through OpenXR (Linux and Android), a
//! [`Presenter`] draws each picture into the eyes and hands the compositor
//! the views it was drawn at, so the compositor reprojects it to where the
//! eyes are by the time it is shown: the link's latency is seen only as
//! the time the picture's content lags, not as the world swimming.
//!
//! The link is one TCP connection: a frame is skipped, never queued late,
//! while the link has not taken the ones before it, and a headset that
//! loses its picture asks for a keyframe.
//!
//! ```ignore
//! // The desktop.
//! let host = RemoteHost::bind("0.0.0.0:7350")?;
//! let mut session = host.accept(HostOptions::default())?;
//! let mut seen = None;
//! loop {
//!     let Some(t) = session.wait_tracking(seen, Duration::from_millis(100))? else { continue };
//!     seen = Some(t.seq);
//!     let cameras = eye_cameras(&t, 0.05);
//!     let bgra = draw_side_by_side(cameras, session.config().width, session.config().height);
//!     session.send(Picture::Bgra { data: &bgra, stride: session.config().width as usize * 4 }, &t)?;
//! }
//! ```

mod client;
mod host;
#[cfg(any(target_os = "linux", target_os = "android"))]
mod present;
mod wire;

use viso_render::scene3d::Camera;

pub use client::{ClientStats, RemoteClient, RemoteFrame};
pub use host::{HostOptions, HostSession, HostStats, RemoteHost, Sent};
#[cfg(any(target_os = "linux", target_os = "android"))]
pub use present::Presenter;
pub use wire::{Haptic, Hello, Tracking, VERSION, View};

/// Why the link failed.
#[derive(Debug)]
pub enum RemoteError {
    Io(std::io::Error),
    /// The coder failed, or the platform has none for the stream.
    Video(viso_video::VideoError),
    /// The peer sent what this side does not take.
    Protocol(String),
    /// The link closed, and why.
    Closed(String),
}

impl std::fmt::Display for RemoteError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            RemoteError::Io(e) => write!(f, "the link failed: {e}"),
            RemoteError::Video(e) => e.fmt(f),
            RemoteError::Protocol(why) => write!(f, "the peer is not understood: {why}"),
            RemoteError::Closed(why) => write!(f, "the link closed: {why}"),
        }
    }
}

impl std::error::Error for RemoteError {}

impl From<std::io::Error> for RemoteError {
    fn from(e: std::io::Error) -> Self {
        if e.kind() == std::io::ErrorKind::InvalidData {
            RemoteError::Protocol(e.to_string())
        } else {
            RemoteError::Io(e)
        }
    }
}

impl From<viso_video::VideoError> for RemoteError {
    fn from(e: viso_video::VideoError) -> Self {
        RemoteError::Video(e)
    }
}

/// The cameras the two eyes of `tracking` see with, `near` metres to their
/// near plane: draw the left into the picture's left half, the right into
/// its right.
pub fn eye_cameras(tracking: &Tracking, near: f32) -> [Camera; 2] {
    tracking
        .views
        .map(|v| viso_xr::eye_camera(v.pose, v.fov, near))
}
