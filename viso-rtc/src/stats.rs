//! How a call is doing: what it carries each way, and how its path
//! fares.

use std::net::SocketAddr;
use std::time::Duration;

use crate::State;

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

/// The path a call carries over: the pair of addresses ICE chose. An
/// address a browser withholds (the other side's, learned from its
/// packets) is the unspecified one.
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

/// The loss and round trip a call stays good, and poor, below.
const GOOD_LOSS: f32 = 0.05;
const GOOD_RTT: Duration = Duration::from_millis(400);
const POOR_LOSS: f32 = 0.15;
const POOR_RTT: Duration = Duration::from_millis(800);

/// The reports in a row a better or worse quality needs, to be told.
const STEADY: u32 = 2;

/// The quality `loss` and `rtt` make.
fn quality_of(loss: f32, rtt: Option<Duration>) -> Quality {
    let rtt = rtt.unwrap_or_default();
    if loss >= POOR_LOSS || rtt >= POOR_RTT {
        Quality::Bad
    } else if loss >= GOOD_LOSS || rtt >= GOOD_RTT {
        Quality::Poor
    } else {
        Quality::Good
    }
}

/// Weighs a call's quality from the reports of its losses and round trip,
/// a change told once some reports in a row point to it.
#[derive(Debug, Default)]
pub(crate) struct Judge {
    /// The loss either way, smoothed.
    loss: f32,
    /// A quality the reports point to, and how many in a row.
    coming: Option<(Quality, u32)>,
}

impl Judge {
    /// The quality to tell, from the report `stats` of a call in `state`,
    /// where it differs from the one `stats` holds and held for long
    /// enough; a call not through yet has nothing to judge.
    pub(crate) fn judge(&mut self, stats: &Stats, state: State) -> Option<Quality> {
        let loss = stats
            .sent_loss
            .unwrap_or(0.0)
            .max(stats.received_loss.unwrap_or(0.0));
        self.loss += (loss - self.loss) * 0.5;
        let quality = match state {
            State::Connected => quality_of(self.loss, stats.rtt),
            State::New | State::Connecting => return None,
            _ => Quality::Bad,
        };
        if quality == stats.quality {
            self.coming = None;
            return None;
        }
        let seen = match self.coming {
            Some((coming, seen)) if coming == quality => seen + 1,
            _ => 1,
        };
        self.coming = Some((quality, seen));
        (seen >= STEADY).then(|| {
            self.coming = None;
            quality
        })
    }

    /// Forgets the quality coming: the call's was told outright.
    pub(crate) fn reset(&mut self) {
        self.coming = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quality_follows_loss_and_round_trip() {
        let ms = |n| Some(Duration::from_millis(n));
        assert_eq!(quality_of(0.01, ms(50)), Quality::Good);
        assert_eq!(quality_of(0.08, ms(50)), Quality::Poor);
        assert_eq!(quality_of(0.01, ms(500)), Quality::Poor);
        assert_eq!(quality_of(0.2, ms(50)), Quality::Bad);
        assert_eq!(quality_of(0.0, ms(900)), Quality::Bad);
    }

    #[test]
    fn a_quality_is_told_once_it_holds() {
        let mut judge = Judge::default();
        let mut stats = Stats {
            rtt: Some(Duration::from_millis(900)),
            ..Stats::default()
        };
        assert_eq!(judge.judge(&stats, State::Connecting), None);
        assert_eq!(judge.judge(&stats, State::Connected), None);
        assert_eq!(judge.judge(&stats, State::Connected), Some(Quality::Bad));
        stats.quality = Quality::Bad;
        assert_eq!(judge.judge(&stats, State::Connected), None);
        assert_eq!(judge.judge(&stats, State::Failed), None);
    }
}
