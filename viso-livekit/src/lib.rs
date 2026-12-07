//! LiveKit rooms for Viso apps: group calls and live streams through a
//! LiveKit server, the SFU that forwards each participant's tracks to the
//! others.
//!
//! ```no_run
//! # async fn join(token: &str) -> viso_livekit::Result<()> {
//! use viso_livekit::{PublishOptions, RemoteTrack, Room, RoomEvent, RoomOptions};
//! use viso_rtc::AudioSource;
//!
//! let room = Room::connect("wss://example.livekit.cloud", token, RoomOptions::default()).await?;
//! let mic = room
//!     .publish_audio(AudioSource::Microphone, PublishOptions::default())
//!     .await?;
//! while let Some(event) = room.next_event().await {
//!     match event {
//!         RoomEvent::ParticipantJoined(who) => println!("{} came", who.identity),
//!         RoomEvent::TrackSubscribed { track: RemoteTrack::Audio(_), .. } => {}
//!         RoomEvent::Disconnected(why) => println!("left: {why:?}"),
//!         _ => {}
//!     }
//! }
//! # Ok(()) }
//! ```
//!
//! The client is the crate's own, on `viso-rtc`'s WebRTC: LiveKit's
//! signaling over a WebSocket, and two peer connections to the server, one
//! this side publishes on, one it subscribes on.

// On the web the room's driver does not run yet: `viso-rtc` has no
// connections there.
#![cfg_attr(all(target_arch = "wasm32", target_os = "unknown"), allow(dead_code))]

mod engine;
mod error;
mod participant;
mod queue;
mod room;
mod signal;
#[cfg(feature = "token")]
mod token;

pub use error::{Error, Result};
pub use participant::{
    ConnectionQuality, Participant, Speaker, TrackKind, TrackPublication, TrackSource,
};
pub use room::{
    ConnectionState, DataMessage, DataOptions, DisconnectReason, LocalAudioTrack, LocalVideoTrack,
    PublishOptions, RemoteTrack, Room, RoomEvent, RoomOptions,
};
#[cfg(feature = "token")]
pub use token::{AccessToken, VideoGrants};
