//! `viso-audio` — sound for Viso apps.
//!
//! The devices the platform has, and streams to and from them: an output
//! stream asks the app for each block of samples it is about to play, an
//! input stream hands the app each block it captured. Both run on the
//! platform's realtime audio thread, in interleaved `f32` samples at the
//! device's rate, through CoreAudio's I/O units on macOS and iOS, AAudio on
//! Android, WASAPI on Windows, the PulseAudio protocol (PulseAudio or
//! PipeWire) on Linux and the BSDs, and Web Audio in the browser, where the
//! callbacks run on the page's thread.
//!
//! ```ignore
//! let mut phase = 0.0f32;
//! let stream = viso_audio::play(&viso_audio::Config::default(), move |frames| {
//!     let step = 440.0 * std::f32::consts::TAU / frames.sample_rate as f32;
//!     for frame in frames.samples.chunks_mut(usize::from(frames.channels)) {
//!         frame.fill(phase.sin() * 0.2);
//!         phase = (phase + step) % std::f32::consts::TAU;
//!     }
//! })?;
//! ```
//!
//! A stream plays until dropped. One opened on no particular device follows
//! the default as the user changes it; one opened on a device stops when
//! that device goes, reporting [`Error::DeviceLost`]. The block callbacks
//! run where the platform calls them, against a deadline: they must not
//! block, lock or allocate. [`watch_devices`] calls its closure on a
//! background thread.
//!
//! Sounds held in memory ([`Sound`]) play as voices of a [`Mixer`], which
//! mixes them into one output stream: as many at once as [`VOICES`], each
//! at its own volume, pan and speed, looping or not, paused and sought.
//! Music plays through it too, from a file's bytes decoded a little ahead
//! as it plays ([`Mixer::play_encoded`]), so it never sits decoded whole.
//!
//! What an input captures records to a file or to memory ([`record`]), as
//! WAV or AAC ([`Encoding`]), encoded on a thread of its own so the input
//! never waits on the disk; decoding and encoding go through the
//! platform's codecs.
//!
//! What the app's sound is ([`Session`]) tells the platform how it mixes
//! with other apps' and what silences it; the crate sets the platform's
//! session up as the first stream opens and gives it up as the last one
//! closes. When a call or another app takes the sound, every stream is held
//! until it is given back ([`watch_session`]).
//!
//! A call's sound goes through a route ([`routes`], [`set_route`],
//! [`watch_routes`]): the earpiece, the speaker, a wired or Bluetooth
//! headset, which phones choose among for [`Session::Call`]; elsewhere the
//! system's default devices serve. Where the system's call integration
//! owns the session (CallKit, through `viso-call`), the session is handed
//! to it ([`hand_session_to_system`]): streams wait, held, until the system
//! activates it.
//!
//! Capturing needs the user's leave: the app's package names why it
//! records (`[package.permissions] microphone` in `Viso.toml`), which the
//! OS shows when it asks. [`permission`] tells where it stands and
//! [`request_permission`] asks ahead of capturing, each a [`Reply`] that
//! needs no async runtime: macOS and iOS ask through `AVCaptureDevice`,
//! Android for `RECORD_AUDIO` through the app's activity, the web through
//! `getUserMedia` (the Permissions API telling where it stands); Windows
//! answers from the microphone's privacy setting, and Linux never asks.

#![forbid(unsafe_op_in_unsafe_fn)]

mod decode;
mod encode;
mod error;
// The browser gives the mixer no thread to decode on.
#[cfg_attr(all(target_arch = "wasm32", target_os = "unknown"), allow(dead_code))]
mod feed;
mod mixer;
mod record;
mod ring;
mod route;
mod session;
mod sound;
mod wav;

#[cfg(any(
    target_os = "android",
    target_os = "linux",
    target_os = "freebsd",
    target_os = "openbsd",
    target_os = "netbsd",
    target_os = "dragonfly"
))]
#[macro_use]
mod dl;

#[cfg(target_vendor = "apple")]
mod apple;
#[cfg(target_vendor = "apple")]
use apple as imp;

#[cfg(target_os = "android")]
mod android;
#[cfg(target_os = "android")]
use android as imp;

#[cfg(any(
    target_os = "linux",
    target_os = "freebsd",
    target_os = "openbsd",
    target_os = "netbsd",
    target_os = "dragonfly"
))]
mod gst;
#[cfg(any(
    target_os = "linux",
    target_os = "freebsd",
    target_os = "openbsd",
    target_os = "netbsd",
    target_os = "dragonfly"
))]
mod pulse;
#[cfg(any(
    target_os = "linux",
    target_os = "freebsd",
    target_os = "openbsd",
    target_os = "netbsd",
    target_os = "dragonfly"
))]
use pulse as imp;

#[cfg(target_os = "windows")]
mod mf;
#[cfg(target_os = "windows")]
mod wasapi;
#[cfg(target_os = "windows")]
use wasapi as imp;

#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
mod web;
#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
use web as imp;

#[cfg(not(any(
    target_vendor = "apple",
    target_os = "windows",
    all(target_arch = "wasm32", target_os = "unknown"),
    target_os = "android",
    target_os = "linux",
    target_os = "freebsd",
    target_os = "openbsd",
    target_os = "netbsd",
    target_os = "dragonfly"
)))]
mod unsupported;
#[cfg(not(any(
    target_vendor = "apple",
    target_os = "windows",
    all(target_arch = "wasm32", target_os = "unknown"),
    target_os = "android",
    target_os = "linux",
    target_os = "freebsd",
    target_os = "openbsd",
    target_os = "netbsd",
    target_os = "dragonfly"
)))]
use unsupported as imp;

pub use encode::Encoding;
pub use error::{Error, Result};
pub use mixer::{Mixer, Playback, Priority, VOICES, VoiceId};
pub use record::{Destination, Recorded, Recording, record};
pub use route::{
    Route, RouteKind, hand_session_to_system, route, routes, set_route, system_session_active,
    watch_routes,
};
pub use session::{Session, SessionEvent, resume_session, session, set_session, watch_session};
pub use sound::Sound;
pub use viso_common::{PermissionState, Reply, ServiceError, ServiceResult};

/// Which way a device's sound goes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Direction {
    /// A speaker, headphones, a line out.
    Output,
    /// A microphone, a line in.
    Input,
}

/// What names a device, stable while it is plugged in.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct DeviceId(pub(crate) String);

impl DeviceId {
    /// The device the platform names `id`, as [`as_str`](Self::as_str)
    /// gave it: one kept from an earlier run, or one the listing leaves
    /// out, such as a PulseAudio monitor.
    pub fn new(id: impl Into<String>) -> DeviceId {
        DeviceId(id.into())
    }

    /// The platform's name for the device: a CoreAudio UID, an iOS port
    /// UID, a PulseAudio sink or source name.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// A device the platform has.
#[derive(Clone, Debug, PartialEq)]
pub struct Device {
    pub id: DeviceId,
    /// Its name, for people.
    pub name: String,
    pub direction: Direction,
    /// Whether the platform plays to or captures from it unless told
    /// otherwise.
    pub is_default: bool,
    /// The channels it has, in this direction.
    pub channels: u16,
    /// The rate it runs at, in frames a second.
    pub sample_rate: u32,
}

/// The devices the platform has now, outputs and inputs.
pub fn devices() -> Vec<Device> {
    imp::devices()
}

/// Calls `on_change` on a background thread whenever a device comes or
/// goes or the default changes; [`devices`] then tells what is there.
/// Dropping the [`Subscription`] stops the watch.
pub fn watch_devices(on_change: impl FnMut() + Send + 'static) -> Result<Subscription> {
    imp::watch_devices(Box::new(on_change))
}

/// What a stream is opened with. Each choice is a wish: the device's
/// nearest is taken, and [`Stream::format`] tells what it is.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct Config {
    /// The device, else the default, followed as it changes.
    pub device: Option<DeviceId>,
    /// The channels wanted, else the device's, at most two.
    pub channels: Option<u16>,
    /// The rate wanted, else the device's. An input takes its device's
    /// rate where the platform cannot convert it.
    pub sample_rate: Option<u32>,
    /// The frames in each block, else the platform's: fewer is sooner,
    /// more is safer.
    pub buffer_frames: Option<u32>,
    /// Takes what the outputs play out of the input, where the platform
    /// can: a call's echo, an assistant hearing itself. The platform may
    /// capture fewer channels then.
    pub echo_cancellation: bool,
}

/// The samples a stream runs in: interleaved, `channels` to a frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Format {
    pub sample_rate: u32,
    pub channels: u16,
}

/// A block to fill with what plays next, silent unless written.
#[derive(Debug)]
pub struct Frames<'a> {
    /// Interleaved samples, `channels` to a frame, in `-1.0..=1.0`.
    pub samples: &'a mut [f32],
    pub channels: u16,
    pub sample_rate: u32,
    /// The frames the stream played before this block.
    pub position: u64,
}

/// A block just captured.
#[derive(Debug)]
pub struct Captured<'a> {
    /// Interleaved samples, `channels` to a frame.
    pub samples: &'a [f32],
    pub channels: u16,
    pub sample_rate: u32,
    /// The frames the stream captured before this block.
    pub position: u64,
}

/// Plays what `render` writes into each block, on the device `config`
/// chooses, from now until the stream is dropped.
pub fn play(config: &Config, render: impl FnMut(Frames<'_>) + Send + 'static) -> Result<Stream> {
    imp::Stream::output(config, Box::new(render)).map(|imp| Stream { imp })
}

/// Hands each block the device `config` chooses captures to `on_audio`,
/// from now until the stream is dropped. Where the user has not been
/// asked yet, they are asked now and capture starts once they allow it;
/// a refusal is [`Error::Denied`], at once or from [`Stream::error`].
pub fn capture(
    config: &Config,
    on_audio: impl FnMut(Captured<'_>) + Send + 'static,
) -> Result<Stream> {
    imp::Stream::input(config, Box::new(on_audio)).map(|imp| Stream { imp })
}

/// A stream to or from a device, running until dropped.
pub struct Stream {
    imp: imp::Stream,
}

impl Stream {
    /// What its blocks hold; it may change when a stream following the
    /// default moves to a new device.
    pub fn format(&self) -> Format {
        self.imp.format()
    }

    /// Stops calling for blocks, keeping the device.
    pub fn pause(&self) {
        self.imp.pause();
    }

    /// Calls for blocks again.
    pub fn resume(&self) {
        self.imp.resume();
    }

    /// Why it stopped, if it did: its device went, or the user refused.
    pub fn error(&self) -> Option<Error> {
        self.imp.error()
    }
}

impl std::fmt::Debug for Stream {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Stream")
            .field("format", &self.format())
            .field("error", &self.error())
            .finish()
    }
}

/// Where the user's leave to capture sound stands, asking no one. A
/// platform that never asks answers [`PermissionState::Granted`]; one with
/// no audio here, [`ServiceError::Unsupported`].
pub fn permission() -> Reply<PermissionState> {
    imp::permission()
}

/// Asks the user to let the app capture sound, if they have not decided,
/// and answers where the permission stands after; a decided permission
/// answers at once, asking no one. Opening an input asks too, so a call is
/// needed only to ask ahead of capturing.
pub fn request_permission() -> Reply<PermissionState> {
    imp::request_permission()
}

/// The answer to a permission request on a platform that asks through a
/// callback telling whether the user allowed it: a decided `state` answers
/// at once, an undecided one asks through `ask`.
#[cfg(any(target_vendor = "apple", target_os = "android"))]
pub(crate) fn asked(
    state: PermissionState,
    ask: fn(Box<dyn FnOnce(bool) + Send>),
) -> Reply<PermissionState> {
    if state != PermissionState::Prompt {
        return Reply::ready(Ok(state));
    }
    let (completer, reply) = viso_common::reply();
    ask(Box::new(move |granted| {
        completer.complete(Ok(if granted {
            PermissionState::Granted
        } else {
            PermissionState::Denied
        }))
    }));
    reply
}

/// A watch made by [`watch_devices`], stopped when dropped.
#[must_use = "dropping the Subscription stops the watch"]
pub struct Subscription {
    cancel: Option<Box<dyn FnOnce() + Send + 'static>>,
}

impl Subscription {
    #[cfg_attr(
        not(any(target_vendor = "apple", unix, windows, target_arch = "wasm32")),
        allow(dead_code)
    )]
    pub(crate) fn new(cancel: impl FnOnce() + Send + 'static) -> Self {
        Self {
            cancel: Some(Box::new(cancel)),
        }
    }

    /// Stops the watch now.
    pub fn cancel(mut self) {
        if let Some(cancel) = self.cancel.take() {
            cancel();
        }
    }
}

impl Drop for Subscription {
    fn drop(&mut self) {
        if let Some(cancel) = self.cancel.take() {
            cancel();
        }
    }
}

impl std::fmt::Debug for Subscription {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Subscription")
            .field("active", &self.cancel.is_some())
            .finish()
    }
}

/// The callback an output stream fills each block through.
pub(crate) type Render = Box<dyn FnMut(Frames<'_>) + Send>;
/// The callback an input stream hands each block to.
pub(crate) type OnAudio = Box<dyn FnMut(Captured<'_>) + Send>;

/// The channels to run in: those asked, else the device's, at most two.
#[cfg_attr(
    not(any(target_vendor = "apple", windows, target_arch = "wasm32")),
    allow(dead_code)
)]
pub(crate) fn channels_for(config: &Config, device: u16) -> u16 {
    config.channels.unwrap_or_else(|| device.clamp(1, 2)).max(1)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_stream_takes_the_channels_asked_else_the_devices_at_most_two() {
        let config = Config::default();
        assert_eq!(channels_for(&config, 1), 1);
        assert_eq!(channels_for(&config, 2), 2);
        assert_eq!(channels_for(&config, 16), 2);
        assert_eq!(channels_for(&config, 0), 1);
        let six = Config {
            channels: Some(6),
            ..Config::default()
        };
        assert_eq!(channels_for(&six, 2), 6);
    }
}
