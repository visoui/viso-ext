//! What the stack reports of a call each second, kept for the app: its
//! path, rates and losses; and from them the call's quality, and the rate
//! its sound is sent at.

use std::net::SocketAddr;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use str0m::media::MediaKind;
use str0m::stats::{MediaEgressStats, MediaIngressStats, PeerStats};
use str0m::{Candidate, CandidateKind as Kind};

use super::{Inner, Told};
use crate::{CandidateKind, Path, Quality, State, Stats};

/// The least a track of sound is sent at.
const LEAST_BITRATE: u32 = 16_000;

/// How much the rate falls at once on congestion, and climbs back each
/// clear report.
const BACK_OFF: f32 = 0.8;
const CLIMB: u32 = 2_000;

/// Loss the path sees as congestion, and loss it is clear below.
const CONGESTED_LOSS: f32 = 0.10;
const CLEAR_LOSS: f32 = 0.02;

/// The round trip grown past the path's least by this much is a queue
/// filling, and below this one draining.
const QUEUED: Duration = Duration::from_millis(100);
const DRAINED: Duration = Duration::from_millis(40);

/// The loss and round trip a call stays good, and poor, below.
const GOOD_LOSS: f32 = 0.05;
const GOOD_RTT: Duration = Duration::from_millis(400);
const POOR_LOSS: f32 = 0.15;
const POOR_RTT: Duration = Duration::from_millis(800);

/// The reports in a row a better or worse quality needs, to be told.
const STEADY: u32 = 2;

/// The rate a call's sound is sent at: falling at once as the other
/// side's reports show the path congested, by loss or a round trip
/// grown with a queue, and climbing back slowly as they show it clear.
pub(super) struct Rate {
    pub(super) bitrate: u32,
    most: u32,
    /// The least round trip seen on the path.
    least_rtt: Option<Duration>,
    /// When it last fell: it falls again only once that fall can show.
    fell: Option<Instant>,
}

impl Rate {
    fn new(most: u32) -> Rate {
        Rate {
            bitrate: most,
            most,
            least_rtt: None,
            fell: None,
        }
    }

    /// A new path: its round trip is learned again.
    fn new_path(&mut self) {
        self.least_rtt = None;
    }

    /// Takes the other side's report of `loss` and the round trip `rtt`;
    /// answers whether the rate changed.
    fn report(&mut self, loss: Option<f32>, rtt: Option<Duration>, now: Instant) -> bool {
        if let Some(rtt) = rtt {
            self.least_rtt = Some(self.least_rtt.map_or(rtt, |least| least.min(rtt)));
        }
        let queue = match (rtt, self.least_rtt) {
            (Some(rtt), Some(least)) => rtt.saturating_sub(least),
            _ => Duration::ZERO,
        };
        let loss = loss.unwrap_or(0.0);
        let was = self.bitrate;
        if loss > CONGESTED_LOSS || queue > QUEUED {
            let settled = self
                .fell
                .is_none_or(|at| now - at >= rtt.unwrap_or_default() + Duration::from_secs(1));
            if settled {
                self.bitrate = ((self.bitrate as f32 * BACK_OFF) as u32).max(LEAST_BITRATE);
                self.fell = Some(now);
            }
        } else if loss < CLEAR_LOSS && queue < DRAINED {
            self.bitrate = (self.bitrate + CLIMB).min(self.most);
        }
        self.bitrate != was
    }
}

/// The call's reports, as last made.
pub(super) struct Reports {
    stats: Stats,
    /// The bytes sent and received at the last report, and when.
    counted: Option<(Instant, u64, u64)>,
    /// The loss either way, smoothed, for the quality.
    loss: f32,
    /// A quality the reports point to, and how many in a row.
    coming: Option<(Quality, u32)>,
    pub(super) rate: Rate,
    /// The other side's candidates, as it described them.
    remotes: Vec<(SocketAddr, Kind)>,
}

impl Reports {
    pub(super) fn new(most_bitrate: u32) -> Reports {
        Reports {
            stats: Stats::default(),
            counted: None,
            loss: 0.0,
            coming: None,
            rate: Rate::new(most_bitrate),
            remotes: Vec::new(),
        }
    }

    /// A candidate of the other side's.
    pub(super) fn remote(&mut self, candidate: &Candidate) {
        let entry = (candidate.addr(), candidate.kind());
        if !self.remotes.contains(&entry) {
            self.remotes.push(entry);
        }
    }
}

fn kind_of(kind: Kind) -> CandidateKind {
    match kind {
        Kind::Host => CandidateKind::Host,
        Kind::ServerReflexive => CandidateKind::ServerReflexive,
        Kind::PeerReflexive => CandidateKind::PeerReflexive,
        Kind::Relayed => CandidateKind::Relay,
    }
}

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

impl Inner {
    /// The call's report of the last second.
    pub(super) fn peer_stats(&mut self, report: PeerStats) {
        let now = report.timestamp;
        let (tx, rx) = (report.peer_bytes_tx, report.peer_bytes_rx);
        if let Some((at, sent, received)) = self.reports.counted {
            let seconds = (now - at).as_secs_f64();
            if seconds > 0.0 {
                let rate = |bytes: u64| (bytes as f64 * 8.0 / seconds) as u64;
                self.reports.stats.send_bitrate = rate(tx.saturating_sub(sent));
                self.reports.stats.receive_bitrate = rate(rx.saturating_sub(received));
            }
        }
        self.reports.counted = Some((now, tx, rx));
        let pair = report.selected_candidate_pair.as_ref();
        // The path's own checks time the round trip as it is; the stack's
        // other measure waits on batched feedback.
        let rtt = pair
            .and_then(|pair| pair.current_round_trip_time)
            .or(report.rtt);
        if rtt.is_some() {
            self.reports.stats.rtt = rtt;
        }
        if let Some(loss) = report.egress_loss_fraction {
            self.reports.stats.sent_loss = Some(loss);
        }
        if let Some(loss) = report.ingress_loss_fraction {
            self.reports.stats.received_loss = Some(loss);
        }
        let path = pair.map(|pair| self.path(pair.local.addr, pair.remote.addr));
        if path.map(|p| (p.local, p.remote)) != self.reports.stats.path.map(|p| (p.local, p.remote))
        {
            self.reports.rate.new_path();
        }
        self.reports.stats.path = path;
        self.judge();
        // Tracks of pictures begun or stopped since are counted again.
        self.allocate(None);
    }

    /// The path between `local` and `remote`, its ends' kinds as the two
    /// sides described them.
    fn path(&self, local: SocketAddr, remote: SocketAddr) -> Path {
        let relay = self.relays.iter().find(|r| r.relayed == Some(local));
        let local_kind = match relay {
            Some(_) => CandidateKind::Relay,
            None => self
                .locals
                .iter()
                .find(|c| c.addr() == local)
                .map_or(CandidateKind::Host, |c| kind_of(c.kind())),
        };
        let remote_kind = self
            .reports
            .remotes
            .iter()
            .find(|(addr, _)| *addr == remote)
            .map_or(CandidateKind::PeerReflexive, |(_, kind)| kind_of(*kind));
        Path {
            local,
            local_kind,
            remote,
            remote_kind,
            tcp: relay.is_some_and(|r| r.link.is_some()),
        }
    }

    /// Weighs the call's quality from its losses and round trip, telling
    /// it once it changed for some reports in a row.
    fn judge(&mut self) {
        let stats = &self.reports.stats;
        let loss = stats
            .sent_loss
            .unwrap_or(0.0)
            .max(stats.received_loss.unwrap_or(0.0));
        self.reports.loss += (loss - self.reports.loss) * 0.5;
        let quality = match self.state {
            State::Connected => quality_of(self.reports.loss, stats.rtt),
            // A call not through yet has nothing to judge.
            State::New | State::Connecting => return,
            _ => Quality::Bad,
        };
        if quality == self.reports.stats.quality {
            self.reports.coming = None;
            return;
        }
        let seen = match self.reports.coming {
            Some((coming, seen)) if coming == quality => seen + 1,
            _ => 1,
        };
        self.reports.coming = Some((quality, seen));
        if seen >= STEADY {
            self.set_quality(quality);
        }
    }

    /// Tells the call's quality is `quality` now.
    pub(super) fn set_quality(&mut self, quality: Quality) {
        self.reports.coming = None;
        if self.reports.stats.quality != quality {
            self.reports.stats.quality = quality;
            self.tell(Told::Quality(quality));
        }
    }

    /// What this side lost of a section's packets, and how unevenly the
    /// other side's sound comes.
    pub(super) fn media_ingress(&mut self, report: MediaIngressStats) {
        if let Some(loss) = report.loss {
            self.reports.stats.received_loss = Some(loss);
        }
        let audio = self
            .rtc
            .media(report.mid)
            .is_some_and(|m| m.kind() == MediaKind::Audio);
        if audio {
            let seconds = f64::from(report.jitter) / 48_000.0;
            self.reports.stats.jitter = Some(Duration::from_secs_f64(seconds));
        }
    }

    /// The other side's report on a section this side sends on: the rate
    /// the call's sound is sent at follows it.
    pub(super) fn sound_report(&mut self, report: &MediaEgressStats) {
        if let Some(loss) = report.loss {
            self.reports.stats.sent_loss = Some(loss);
        }
        // One section's reports steer it, for the path they share.
        let first = self
            .audio
            .iter()
            .find(|a| a.has_local() && a.mid.is_some())
            .and_then(|a| a.mid);
        if first != Some(report.mid) {
            return;
        }
        if self
            .reports
            .rate
            .report(report.loss, report.rtt, report.timestamp)
        {
            let bitrate = self.reports.rate.bitrate;
            for track in self.audio.iter().filter_map(|a| a.local()) {
                track.bitrate.store(bitrate, Ordering::Relaxed);
            }
        }
    }

    /// The call's stats, as of its last report.
    pub(super) fn stats(&mut self) -> Stats {
        let mut stats = self.reports.stats.clone();
        stats.audio_bitrate = self.reports.rate.bitrate;
        stats.audio_delay = self.audio.iter().find_map(|a| a.delay());
        stats.codecs = self.codecs();
        stats
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_rate_falls_on_congestion_and_climbs_back() {
        let start = Instant::now();
        let mut rate = Rate::new(32_000);
        let rtt = Some(Duration::from_millis(40));
        let at = |s: u64| start + Duration::from_secs(s);
        assert!(!rate.report(Some(0.0), rtt, at(1)));
        // A queue: the round trip grows.
        assert!(rate.report(Some(0.0), Some(Duration::from_millis(300)), at(2)));
        assert_eq!(rate.bitrate, 25_600);
        // Not again until that fall can show.
        assert!(!rate.report(Some(0.2), Some(Duration::from_millis(300)), at(2)));
        assert!(rate.report(Some(0.2), Some(Duration::from_millis(300)), at(4)));
        assert_eq!(rate.bitrate, 20_480);
        for s in 5..20 {
            rate.report(Some(0.3), rtt, at(s * 2));
        }
        assert_eq!(rate.bitrate, LEAST_BITRATE);
        // Random loss within reason holds it; a clear path lifts it.
        assert!(!rate.report(Some(0.05), rtt, at(50)));
        for s in 51..60 {
            rate.report(Some(0.0), rtt, at(s));
        }
        assert_eq!(rate.bitrate, 32_000);
    }

    #[test]
    fn quality_follows_loss_and_round_trip() {
        let ms = |n| Some(Duration::from_millis(n));
        assert_eq!(quality_of(0.01, ms(50)), Quality::Good);
        assert_eq!(quality_of(0.08, ms(50)), Quality::Poor);
        assert_eq!(quality_of(0.01, ms(500)), Quality::Poor);
        assert_eq!(quality_of(0.2, ms(50)), Quality::Bad);
        assert_eq!(quality_of(0.0, ms(900)), Quality::Bad);
    }
}
