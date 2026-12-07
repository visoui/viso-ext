//! The jitter buffer: what came from the other side, held just long enough
//! to play it out evenly. Packets come late, early, out of order or not at
//! all; the buffer puts them in order, waits for them as long as their
//! spread asks, conceals what is lost (or recovers it from the packet
//! after), and keeps its delay on target by playing speech a little faster
//! or slower, a pitch period at a time.

use std::time::Instant;

use super::stretch;

/// The codec's rate: samples a second, mono.
pub(crate) const RATE: u32 = 48_000;

/// A frame of 20 ms, as packets usually hold.
pub(crate) const FRAME: usize = 960;

/// The most a packet decodes to: 120 ms.
const LONGEST_PACKET: usize = 6 * FRAME;

/// The longest packet taken.
pub(crate) const MAX_PACKET: usize = 1500;

/// Packets held at the most: a second and more of 20 ms ones.
const SLOTS: usize = 64;

/// What is played while there is nothing to play: 10 ms.
const WAIT: usize = FRAME / 2;

/// Frames concealed in a row with nothing to come before the buffer stops
/// and waits anew: longer than the gaps of a sender in discontinuous
/// transmission, whose comfort noise plays on meanwhile.
const MAX_CONCEALED: u32 = 25;

/// The target delay's bounds, in milliseconds.
const LEAST: f32 = 20.0;
const MOST: f32 = 200.0;

/// Arrivals the delay is estimated from: some 2.5 s of 20 ms packets.
const WINDOW: usize = 128;

/// The share of packets the target delay waits for.
const QUANTILE: f32 = 0.95;

/// How fast the target comes down once the spread does, per packet.
const EASE: f32 = 0.02;

/// How long the buffer waits a frame more after one was lost, in ms: for
/// the packet after a lost one to be there in time to recover it from.
const LOSSY: f64 = 3000.0;

/// How much of each frame's level the smoothed level takes.
const SMOOTHING: f32 = 0.1;

/// How far above its target the buffer may run before speech is played
/// faster, and below before it is played slower, in milliseconds.
const ABOVE: f32 = 20.0;
const BELOW: f32 = 10.0;

/// What the buffer decodes with.
pub(crate) trait Decoder: Send {
    /// Decodes `packet` into `pcm`, answering the samples it gave.
    fn decode(&mut self, packet: &[u8], pcm: &mut [f32]) -> Option<usize>;
    /// Conceals a lost frame of `pcm.len()` samples.
    fn conceal(&mut self, pcm: &mut [f32]);
    /// Recovers the frame lost before `next` from what `next` carries of
    /// it, where it carries any.
    fn recover(&mut self, next: &[u8], pcm: &mut [f32]) -> bool;
}

/// What the buffer did, for the call's statistics.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub(crate) struct Stats {
    /// Frames played from their packets.
    pub(crate) decoded: u64,
    /// Frames concealed, their packets lost or late.
    pub(crate) concealed: u64,
    /// Frames recovered from the packet after them.
    pub(crate) recovered: u64,
    /// Packets that came after their time, or twice.
    pub(crate) late: u64,
    /// Samples taken out and played twice to keep the delay on target.
    pub(crate) shortened: u64,
    pub(crate) lengthened: u64,
    /// The delay aimed at, and the one there is, in milliseconds.
    pub(crate) target: f32,
    pub(crate) level: f32,
}

struct Slot {
    ts: u64,
    len: usize,
    bytes: [u8; MAX_PACKET],
}

/// How late packets come, against how they were sent.
struct Delays {
    /// Each arrival's lateness against the first packet's, in ms.
    window: [f32; WINDOW],
    count: usize,
    at: usize,
    /// The packet lateness is reckoned against: its timestamp and arrival.
    base: Option<(u64, f64)>,
    target: f32,
}

impl Delays {
    fn new() -> Delays {
        Delays {
            window: [0.0; WINDOW],
            count: 0,
            at: 0,
            base: None,
            target: LEAST,
        }
    }

    fn arrived(&mut self, ts: u64, arrival: f64) {
        let (base_ts, base_arrival) = *self.base.get_or_insert((ts, arrival));
        let sent = (ts as f64 - base_ts as f64) * 1000.0 / f64::from(RATE);
        let late = (arrival - base_arrival - sent) as f32;
        // A sender starting over: what came before tells nothing.
        let last = self.window[(self.at + WINDOW - 1) % WINDOW];
        if self.count > 0 && (late - last).abs() > 2000.0 {
            *self = Delays::new();
            return self.arrived(ts, arrival);
        }
        self.window[self.at] = late;
        self.at = (self.at + 1) % WINDOW;
        self.count = (self.count + 1).min(WINDOW);
        let mut sorted = [0.0f32; WINDOW];
        let seen = &mut sorted[..self.count];
        seen.copy_from_slice(&self.window[..self.count]);
        seen.sort_unstable_by(f32::total_cmp);
        let at = ((self.count - 1) as f32 * QUANTILE).round() as usize;
        let spread = seen[at] - seen[0];
        let wanted = (spread + LEAST).clamp(LEAST, MOST);
        self.target = if wanted > self.target {
            wanted
        } else {
            self.target + (wanted - self.target) * EASE
        };
    }
}

pub(crate) struct Jitter<D> {
    decoder: D,
    slots: Vec<Slot>,
    /// The slots in use, by timestamp.
    order: Vec<usize>,
    /// The highest timestamp seen, extended past the 32 bits it wraps at.
    highest: Option<u64>,
    /// The timestamp of what plays next, once playing.
    next: Option<u64>,
    /// What was made and not yet played, from `played` on.
    out: Vec<f32>,
    played: usize,
    pcm: Vec<f32>,
    stretched: Vec<f32>,
    delays: Delays,
    epoch: Instant,
    concealed_run: u32,
    /// Until when a frame was lost lately, in ms.
    lossy_until: f64,
    /// The level, smoothed over some frames: what it does, not each
    /// packet's spread, decides playing faster or slower.
    smoothed: f32,
    stats: Stats,
}

impl<D: Decoder> Jitter<D> {
    pub(crate) fn new(decoder: D) -> Jitter<D> {
        Jitter {
            decoder,
            slots: (0..SLOTS)
                .map(|_| Slot {
                    ts: 0,
                    len: 0,
                    bytes: [0; MAX_PACKET],
                })
                .collect(),
            order: Vec::with_capacity(SLOTS),
            highest: None,
            next: None,
            out: Vec::with_capacity(4 * LONGEST_PACKET),
            played: 0,
            pcm: vec![0.0; LONGEST_PACKET],
            stretched: Vec::with_capacity(4 * LONGEST_PACKET),
            delays: Delays::new(),
            epoch: Instant::now(),
            concealed_run: 0,
            lossy_until: f64::MIN,
            smoothed: 0.0,
            stats: Stats {
                target: LEAST,
                ..Stats::default()
            },
        }
    }

    pub(crate) fn stats(&self) -> Stats {
        self.stats
    }

    fn ms(&self, at: Instant) -> f64 {
        at.saturating_duration_since(self.epoch).as_secs_f64() * 1000.0
    }

    /// The RTP timestamp `ts`, extended past where it wraps.
    fn extend(&mut self, ts: u32) -> u64 {
        let Some(highest) = self.highest else {
            // Far enough from zero that what comes a little before it fits.
            let ts = u64::from(ts) + (1 << 32);
            self.highest = Some(ts);
            return ts;
        };
        let step = i64::from(ts.wrapping_sub(highest as u32) as i32);
        let ts = (highest as i64 + step).max(0) as u64;
        self.highest = Some(highest.max(ts));
        ts
    }

    /// Takes a packet with RTP timestamp `ts` that came at `arrival`.
    pub(crate) fn insert(&mut self, ts: u32, arrival: Instant, payload: &[u8]) {
        if payload.is_empty() || payload.len() > MAX_PACKET {
            return;
        }
        let ts = self.extend(ts);
        let arrival = self.ms(arrival);
        self.delays.arrived(ts, arrival);
        let held = self.order.iter().any(|&slot| self.slots[slot].ts == ts);
        if self.next.is_some_and(|next| ts < next) || held {
            self.stats.late += 1;
            return;
        }
        let slot = match (0..SLOTS).find(|s| !self.order.contains(s)) {
            Some(free) => free,
            // Full: the oldest gives way.
            None => self.order.remove(0),
        };
        self.slots[slot].ts = ts;
        self.slots[slot].len = payload.len();
        self.slots[slot].bytes[..payload.len()].copy_from_slice(payload);
        let at = self
            .order
            .iter()
            .position(|&s| self.slots[s].ts > ts)
            .unwrap_or(self.order.len());
        self.order.insert(at, slot);
    }

    /// How much there is to play, in milliseconds: the packets held and
    /// what was made of them.
    fn level(&self) -> f32 {
        let unplayed = (self.out.len() - self.played) as f32;
        let held = match (self.next, self.order.last()) {
            (Some(next), Some(&last)) => {
                (self.slots[last].ts + FRAME as u64).saturating_sub(next) as f32
            }
            _ => 0.0,
        };
        (unplayed + held) * 1000.0 / RATE as f32
    }

    /// The delay aimed at, in ms: what the packets' spread asks, and a
    /// frame more while they are lost, for the next to recover from.
    fn target(&self, now: f64) -> f32 {
        let lossy = if now < self.lossy_until {
            FRAME as f32 * 1000.0 / RATE as f32
        } else {
            0.0
        };
        (self.delays.target + lossy).min(MOST)
    }

    /// Fills `out` with what plays now, at [`RATE`].
    pub(crate) fn pull(&mut self, out: &mut [f32], now: Instant) {
        let mut written = 0;
        while written < out.len() {
            if self.played == self.out.len() {
                self.out.clear();
                self.played = 0;
                self.produce(now);
            }
            let n = (out.len() - written).min(self.out.len() - self.played);
            out[written..written + n].copy_from_slice(&self.out[self.played..self.played + n]);
            written += n;
            self.played += n;
        }
        self.stats.level = self.level();
        self.stats.target = self.target(self.ms(now));
    }

    fn drop_late(&mut self, next: u64) {
        while let Some(&first) = self.order.first() {
            if self.slots[first].ts >= next {
                break;
            }
            self.order.remove(0);
            self.stats.late += 1;
        }
    }

    /// Makes what plays next: a frame decoded, recovered or concealed, or
    /// a wait.
    fn produce(&mut self, now: Instant) {
        let next = match self.next {
            Some(next) => next,
            None => {
                // The first packet waits out the target delay.
                let Some(&first) = self.order.first() else {
                    self.out.resize(WAIT, 0.0);
                    return;
                };
                if !self.ready(first, now) {
                    self.out.resize(WAIT, 0.0);
                    return;
                }
                self.slots[first].ts
            }
        };
        self.next = Some(next);
        self.drop_late(next);
        let Some(&first) = self.order.first() else {
            // Nothing to come yet.
            if self.concealed_run >= MAX_CONCEALED {
                self.next = None;
                self.out.resize(WAIT, 0.0);
                return;
            }
            return self.conceal(next, now);
        };
        let first_ts = self.slots[first].ts;
        if first_ts == next {
            self.order.remove(0);
            let slot = &self.slots[first];
            match self.decoder.decode(&slot.bytes[..slot.len], &mut self.pcm) {
                Some(samples) if samples > 0 => {
                    self.stats.decoded += 1;
                    self.concealed_run = 0;
                    self.next = Some(next + samples as u64);
                    self.play(samples, now);
                }
                // A packet that does not decode is as one lost.
                _ => self.conceal(next, now),
            }
        } else if first_ts == next + FRAME as u64 {
            let slot = &self.slots[first];
            let pcm = &mut self.pcm[..FRAME];
            if self.decoder.recover(&slot.bytes[..slot.len], pcm) {
                self.stats.recovered += 1;
                self.concealed_run = 0;
                self.next = Some(next + FRAME as u64);
                self.play(FRAME, now);
            } else {
                self.conceal(next, now);
            }
        } else if first_ts - next > (MAX_CONCEALED as u64) * FRAME as u64 {
            // The sender jumped ahead: play on from where it is.
            self.next = Some(first_ts);
            self.produce(now);
        } else {
            self.conceal(next, now);
        }
    }

    /// Whether the first packet, `slot`, waited long enough to start on.
    fn ready(&self, slot: usize, now: Instant) -> bool {
        let held = match self.order.last() {
            Some(&last) => (self.slots[last].ts + FRAME as u64 - self.slots[slot].ts) as f32,
            None => 0.0,
        } * 1000.0
            / RATE as f32;
        // Packets enough for the target and a frame, or the target waited
        // out since the first came, for one sent before it to come too.
        let target = self.target(self.ms(now));
        let frame = FRAME as f32 * 1000.0 / RATE as f32;
        held >= target + frame || self.ms(now) - self.first_arrival() >= f64::from(target)
    }

    /// When the packet the delay is reckoned against came, in ms.
    fn first_arrival(&self) -> f64 {
        self.delays.base.map_or(0.0, |(_, at)| at)
    }

    fn conceal(&mut self, next: u64, now: Instant) {
        // A frame lost while the sender sends: wait a frame more for a
        // while, for the next loss to be recovered.
        if self.concealed_run == 0 {
            self.lossy_until = self.ms(now) + LOSSY;
        }
        let pcm = &mut self.pcm[..FRAME];
        self.decoder.conceal(pcm);
        self.stats.concealed += 1;
        self.concealed_run += 1;
        self.next = Some(next + FRAME as u64);
        self.out.extend_from_slice(&self.pcm[..FRAME]);
    }

    /// Plays the `samples` just decoded, a little faster or slower where
    /// the buffer runs above or below its target.
    fn play(&mut self, samples: usize, now: Instant) {
        self.out.extend_from_slice(&self.pcm[..samples]);
        let level = self.level();
        self.smoothed += (level - self.smoothed) * SMOOTHING;
        let level = self.smoothed;
        let target = self.target(self.ms(now));
        let unplayed = &self.out[self.played..];
        let unplayed_len = unplayed.len();
        self.stretched.clear();
        let changed = if level > target + ABOVE {
            let n = stretch::shorten(unplayed, &mut self.stretched);
            self.stats.shortened += n as u64;
            n
        } else if level < target - BELOW {
            let n = stretch::lengthen(unplayed, &mut self.stretched);
            self.stats.lengthened += n as u64;
            n
        } else {
            0
        };
        if changed > 0 {
            self.out.truncate(self.played);
            self.out.extend_from_slice(&self.stretched);
            // What was taken out or added is the level's change.
            let ms = changed as f32 * 1000.0 / RATE as f32;
            self.smoothed += if self.stretched.len() < unplayed_len {
                -ms
            } else {
                ms
            };
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use super::{Decoder, FRAME, Jitter, RATE, Stats};

    /// A tone whose phase follows the timestamp the packet names, so that
    /// what plays shows where it came from; concealment is silence,
    /// recovery the tone again.
    struct Tone;

    fn tone(ts: u32, pcm: &mut [f32]) {
        for (i, x) in pcm.iter_mut().enumerate() {
            let t = (u64::from(ts) + i as u64) as f32 / RATE as f32;
            *x = 0.3 * (std::f32::consts::TAU * 200.0 * t).sin();
        }
    }

    impl Decoder for Tone {
        fn decode(&mut self, packet: &[u8], pcm: &mut [f32]) -> Option<usize> {
            let ts = u32::from_le_bytes(packet[..4].try_into().unwrap());
            tone(ts, &mut pcm[..FRAME]);
            Some(FRAME)
        }

        fn conceal(&mut self, pcm: &mut [f32]) {
            pcm.fill(0.0);
        }

        fn recover(&mut self, next: &[u8], pcm: &mut [f32]) -> bool {
            let ts = u32::from_le_bytes(next[..4].try_into().unwrap());
            tone(ts.wrapping_sub(FRAME as u32), pcm);
            next[4] == 1
        }
    }

    /// A run of `seconds` of 20 ms packets sent every 20 ms from `start`,
    /// each arriving as `delay` says (`None` for lost), played out 10 ms at
    /// a time. Answers what the buffer did by the end of the run, and the
    /// longest silence played meanwhile, in ms.
    fn run(
        seconds: u32,
        first_ts: u32,
        fec: bool,
        mut delay: impl FnMut(usize) -> Option<Duration>,
    ) -> (Stats, f32) {
        let start = Instant::now();
        let mut jitter = Jitter::new(Tone);
        let packets = (seconds * 50) as usize;
        let mut arrivals: Vec<(Instant, u32)> = (0..packets)
            .filter_map(|n| {
                let sent = start + Duration::from_millis(20 * n as u64);
                delay(n).map(|d| (sent + d, first_ts.wrapping_add((n * FRAME) as u32)))
            })
            .collect();
        arrivals.sort_by_key(|(at, _)| *at);
        let mut arrivals = arrivals.into_iter().peekable();
        let mut silent = 0usize;
        let mut longest_silence = 0usize;
        let mut started = false;
        let mut out = [0.0f32; FRAME / 2];
        let mut at_end = None;
        for tick in 0..(seconds * 100 + 50) {
            if tick == seconds * 100 {
                at_end = Some(jitter.stats());
            }
            let now = start + Duration::from_millis(10 * u64::from(tick));
            while let Some((at, ts)) = arrivals.next_if(|(at, _)| *at <= now) {
                let mut payload = ts.to_le_bytes().to_vec();
                payload.push(u8::from(fec));
                jitter.insert(ts, at, &payload);
            }
            jitter.pull(&mut out, now);
            for x in out {
                if x.abs() < 1e-6 {
                    silent += 1;
                } else {
                    started = true;
                    silent = 0;
                }
                if started && u64::from(tick) < u64::from(seconds) * 100 {
                    longest_silence = longest_silence.max(silent);
                }
            }
        }
        (
            at_end.unwrap(),
            longest_silence as f32 * 1000.0 / RATE as f32,
        )
    }

    /// A deterministic stream of numbers in `0..1`.
    fn random(seed: &mut u64) -> f64 {
        *seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
        (*seed >> 11) as f64 / (1u64 << 53) as f64
    }

    #[test]
    fn an_even_stream_plays_whole_at_the_least_delay() {
        let (stats, gap) = run(4, 1234, false, |_| Some(Duration::from_millis(30)));
        assert_eq!(stats.concealed, 0, "{stats:?}");
        assert_eq!(stats.late, 0);
        assert!(gap < 1.0, "{gap} ms silent");
        assert!(stats.target <= 21.0, "{stats:?}");
        assert!(stats.level <= 45.0, "{stats:?}");
    }

    #[test]
    fn packets_out_of_order_are_put_back_in_it() {
        // Every fifth packet comes after the next.
        let (stats, _) = run(4, 0, false, |n| {
            Some(Duration::from_millis(if n % 5 == 0 { 35 } else { 10 }))
        });
        assert_eq!(stats.concealed, 0, "{stats:?}");
        assert!(stats.decoded >= 195, "{stats:?}");
    }

    #[test]
    fn timestamps_wrap_without_a_break() {
        let (stats, gap) = run(2, u32::MAX - 10 * FRAME as u32, false, |_| {
            Some(Duration::from_millis(5))
        });
        assert_eq!(stats.concealed, 0, "{stats:?}");
        assert!(gap < 1.0);
    }

    #[test]
    fn loss_is_concealed_or_recovered() {
        let mut seed = 7;
        let mut lost = 0;
        let (stats, gap) = run(10, 99, true, |_| {
            if random(&mut seed) < 0.1 {
                lost += 1;
                None
            } else {
                Some(Duration::from_millis(5))
            }
        });
        // A lost packet with the next one there is recovered from it; the
        // rest are concealed.
        assert_eq!(stats.recovered + stats.concealed, lost, "{stats:?}");
        assert!(stats.recovered > stats.concealed, "{stats:?}");
        // Concealment here is silence: no run of it longer than the losses
        // in a row.
        assert!(gap <= 60.0, "{gap} ms silent");
    }

    #[test]
    fn jitter_raises_the_target_and_late_packets_are_few() {
        let mut seed = 3;
        let (stats, gap) = run(10, 5, false, |_| {
            Some(Duration::from_secs_f64(0.050 * random(&mut seed)))
        });
        assert!(
            (45.0..=80.0).contains(&stats.target),
            "target {:?}",
            stats.target
        );
        // Some 1–3 % of packets come past the target's quantile.
        assert!(stats.late < 15 && stats.concealed < 15, "{stats:?}");
        // The level's swings are not chased: little is stretched.
        assert!(
            stats.shortened + stats.lengthened < 10 * 48_000 / 10,
            "{stats:?}"
        );
        assert!(gap <= 60.0, "{gap} ms silent");
    }

    #[test]
    fn a_burst_is_played_down_to_the_target() {
        // A second of packets held back, then all at once: the level comes
        // down by playing faster, not by dropping.
        let (stats, _) = run(6, 0, false, |n| {
            Some(if n < 50 {
                Duration::from_millis(1000 - 20 * n as u64)
            } else {
                Duration::from_millis(5)
            })
        });
        assert!(stats.shortened > 0, "{stats:?}");
        assert!(stats.level < stats.target + 40.0, "{stats:?}");
    }
}
