//! How a call is doing: what it carries each way, and how its path
//! fares.

use std::net::SocketAddr;
use std::time::Duration;

/// How a call's path fares, for its UI: from the loss and the round trip
/// the call sees, steadied over a few seconds.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Default)]
pub enum Quality {
    /// Little loss, a short round trip: the call sounds as it should.
    #[default]
    Good,
    /// Some loss, or a long round trip: speech is still clear, though
    /// talking over each other may come.
    Poor,
    /// Much loss, a very long round trip, or no path at the moment:
    /// speech breaks up.
    Bad,
}

/// What kind of address one end of a call's path is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum CandidateKind {
    /// The device's own address on its network.
    Host,
    /// The address its network shows the world, learned from STUN.
    ServerReflexive,
    /// An address the other side was first heard from.
    PeerReflexive,
    /// A TURN server's, relaying the call.
    Relay,
}

/// The path a call carries over: the pair of addresses ICE chose.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub struct Path {
    pub local: SocketAddr,
    pub local_kind: CandidateKind,
    pub remote: SocketAddr,
    pub remote_kind: CandidateKind,
    /// Whether it goes over TCP, to a TURN server.
    pub tcp: bool,
}

impl Path {
    /// Whether a TURN server relays the call, at either end.
    pub fn is_relayed(&self) -> bool {
        self.local_kind == CandidateKind::Relay || self.remote_kind == CandidateKind::Relay
    }
}

/// How a call is doing, from [`Peer::stats`](crate::Peer::stats): as of
/// the last second, the losses as the two sides last reported them.
#[derive(Debug, Clone, Default, PartialEq)]
#[non_exhaustive]
pub struct Stats {
    /// The round trip to the other side and back.
    pub rtt: Option<Duration>,
    /// The share of what this side sends that the other side loses,
    /// `0.0..=1.0`, and of what the other side sends that this side does.
    pub sent_loss: Option<f32>,
    pub received_loss: Option<f32>,
    /// How unevenly the other side's sound comes.
    pub jitter: Option<Duration>,
    /// What the call sends and receives, everything in it, in bits a
    /// second.
    pub send_bitrate: u64,
    pub receive_bitrate: u64,
    /// What this side's sound is encoded at now, in bits a second.
    pub audio_bitrate: u32,
    /// How far behind the other side's sound plays: its jitter buffer's
    /// delay.
    pub audio_delay: Option<Duration>,
    /// The path the call carries over, once it found one.
    pub path: Option<Path>,
    /// The codecs it sends and receives, as media types: `audio/opus`.
    pub codecs: Vec<String>,
    pub quality: Quality,
}
