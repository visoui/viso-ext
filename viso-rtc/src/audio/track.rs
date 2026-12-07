//! A call's audio tracks, each side of them: what this side sends, framed
//! and encoded at the codec's rate, and what the other side sends, fed in
//! by the network thread and played out of its jitter buffer.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, AtomicU64, Ordering};
use std::time::Instant;

use super::jitter::{FRAME, Jitter, MAX_PACKET, RATE, Stats};
use super::opus::{Decoder, Encoder};
use super::resample::Resampler;
use super::ring::{Consumer, Producer, ring};

/// Packets on their way from the network thread to a player: more than
/// the jitter buffer holds, for a player not pulled for a while.
const FEED: usize = 128;

/// How fast a level falls once the sound does, per 10 ms.
const RELEASE: f32 = 0.85;

/// A packet as the network thread hands it on.
#[derive(Clone, Copy)]
pub(crate) struct Packet {
    ts: u32,
    arrival: Instant,
    len: u16,
    bytes: [u8; MAX_PACKET],
}

/// A float shared across threads, as its bits.
#[derive(Default)]
pub(crate) struct AtomicF32(AtomicU32);

impl AtomicF32 {
    pub(crate) fn new(value: f32) -> AtomicF32 {
        AtomicF32(AtomicU32::new(value.to_bits()))
    }

    pub(crate) fn get(&self) -> f32 {
        f32::from_bits(self.0.load(Ordering::Relaxed))
    }

    pub(crate) fn set(&self, value: f32) {
        self.0.store(value.to_bits(), Ordering::Relaxed);
    }
}

/// What a track's handle shares with the thread that plays or sends it.
pub(crate) struct TrackShared {
    pub(crate) muted: AtomicBool,
    pub(crate) volume: AtomicF32,
    /// How loud it is now, `0.0..=1.0`, falling slowly once it is quiet.
    pub(crate) level: AtomicF32,
    /// Whether the call is done with it.
    pub(crate) ended: AtomicBool,
    /// The share of a local track's packets the other side loses, in
    /// percent, as it reports.
    pub(crate) loss: AtomicU8,
    /// What a local track is encoded at, in bits a second.
    pub(crate) bitrate: AtomicU32,
    /// The jitter buffer's doings, for a remote track: frames decoded,
    /// concealed and recovered, packets late, the delay aimed at and had.
    pub(crate) decoded: AtomicU64,
    pub(crate) concealed: AtomicU64,
    pub(crate) recovered: AtomicU64,
    pub(crate) late: AtomicU64,
    pub(crate) target: AtomicF32,
    pub(crate) delay: AtomicF32,
}

impl TrackShared {
    pub(crate) fn new() -> Arc<TrackShared> {
        Arc::new(TrackShared {
            muted: AtomicBool::new(false),
            volume: AtomicF32::new(1.0),
            level: AtomicF32::new(0.0),
            ended: AtomicBool::new(false),
            loss: AtomicU8::new(0),
            bitrate: AtomicU32::new(32_000),
            decoded: AtomicU64::new(0),
            concealed: AtomicU64::new(0),
            recovered: AtomicU64::new(0),
            late: AtomicU64::new(0),
            target: AtomicF32::new(0.0),
            delay: AtomicF32::new(0.0),
        })
    }

    fn publish(&self, stats: &Stats) {
        self.decoded.store(stats.decoded, Ordering::Relaxed);
        self.concealed.store(stats.concealed, Ordering::Relaxed);
        self.recovered.store(stats.recovered, Ordering::Relaxed);
        self.late.store(stats.late, Ordering::Relaxed);
        self.target.set(stats.target);
        self.delay.set(stats.level);
    }
}

/// Follows how loud a sound is: its peak at once, falling slowly after.
#[derive(Default)]
struct Meter {
    level: f32,
}

impl Meter {
    fn measure(&mut self, samples: &[f32]) -> f32 {
        let peak = samples.iter().fold(0.0f32, |m, x| m.max(x.abs())).min(1.0);
        let blocks = samples.len() as f32 / (RATE as f32 / 100.0);
        self.level = peak.max(self.level * RELEASE.powf(blocks));
        self.level
    }
}

/// The side of a remote track the call holds: where its packets go in.
pub(crate) struct Feed {
    packets: Producer<Packet>,
}

impl Feed {
    /// Hands the player a packet with RTP timestamp `ts` that came at
    /// `arrival`; one with no room is lost, as on the path.
    pub(crate) fn deliver(&mut self, ts: u32, arrival: Instant, payload: &[u8]) {
        if payload.is_empty() || payload.len() > MAX_PACKET {
            return;
        }
        self.packets.push_with(|packet| {
            packet.ts = ts;
            packet.arrival = arrival;
            packet.len = payload.len() as u16;
            packet.bytes[..payload.len()].copy_from_slice(payload);
        });
    }
}

/// What plays a remote track: its packets put in order and decoded, at
/// the codec's rate. Pulled on the device's realtime thread, it neither
/// locks nor allocates.
pub(crate) struct Player {
    packets: Consumer<Packet>,
    jitter: Jitter<Decoder>,
    shared: Arc<TrackShared>,
    meter: Meter,
}

impl Player {
    /// Fills `out` with what plays now, at [`RATE`], mono.
    pub(crate) fn pull(&mut self, out: &mut [f32], now: Instant) {
        let Player {
            packets, jitter, ..
        } = self;
        while packets.pop_with(|p| jitter.insert(p.ts, p.arrival, &p.bytes[..usize::from(p.len)])) {
        }
        jitter.pull(out, now);
        let level = self.meter.measure(out);
        self.shared.level.set(level);
        self.shared.publish(&self.jitter.stats());
        let gain = if self.shared.muted.load(Ordering::Relaxed) {
            0.0
        } else {
            self.shared.volume.get()
        };
        if gain != 1.0 {
            out.iter_mut().for_each(|x| *x *= gain);
        }
    }
}

/// A remote track's two sides, sharing `shared`.
pub(crate) fn remote(shared: Arc<TrackShared>) -> (Feed, Player) {
    let empty = Packet {
        ts: 0,
        arrival: Instant::now(),
        len: 0,
        bytes: [0; MAX_PACKET],
    };
    let (packets, consumer) = ring(FEED, empty);
    let player = Player {
        packets: consumer,
        jitter: Jitter::new(Decoder::new()),
        shared,
        meter: Meter::default(),
    };
    (Feed { packets }, player)
}

/// A frame's level as its packet carries it (RFC 6464): how far its power
/// is below full scale, in dB, `0..=127`, `127` for silence.
fn dbov(samples: &[f32]) -> u8 {
    let power = samples.iter().map(|x| x * x).sum::<f32>() / samples.len().max(1) as f32;
    if power <= 1e-13 {
        return 127;
    }
    (-10.0 * power.log10()).round().clamp(0.0, 127.0) as u8
}

/// What sends a local track: its samples converted to the codec's rate,
/// framed, metered and encoded, each frame handed to `send` with its RTP
/// timestamp and its level (RFC 6464).
pub(crate) struct Sender {
    encoder: Encoder,
    rate: u32,
    resampler: Resampler,
    /// Samples at the codec's rate not yet a whole frame.
    pending: Vec<f32>,
    frame: Vec<f32>,
    /// The next frame's RTP timestamp, unwrapped.
    ts: u64,
    packet: Vec<u8>,
    shared: Arc<TrackShared>,
    meter: Meter,
}

impl Sender {
    pub(crate) fn new(shared: Arc<TrackShared>, first_ts: u64) -> Sender {
        Sender {
            encoder: Encoder::new(),
            rate: RATE,
            resampler: Resampler::new(RATE, RATE),
            pending: Vec::with_capacity(4 * FRAME),
            frame: vec![0.0; FRAME],
            ts: first_ts,
            packet: vec![0; MAX_PACKET],
            shared,
            meter: Meter::default(),
        }
    }

    /// Takes `samples`, mono at `rate`, handing each whole frame encoded
    /// to `send`.
    pub(crate) fn push(
        &mut self,
        samples: &[f32],
        rate: u32,
        mut send: impl FnMut(u64, &[u8], u8),
    ) {
        if rate != self.rate {
            self.rate = rate;
            self.resampler = Resampler::new(rate, RATE);
        }
        self.pending
            .reserve(self.resampler.output_for(samples.len()));
        self.resampler.process(samples, &mut self.pending);
        let mut start = 0;
        while self.pending.len() - start >= FRAME {
            self.frame
                .copy_from_slice(&self.pending[start..start + FRAME]);
            start += FRAME;
            self.encoder
                .set_loss(self.shared.loss.load(Ordering::Relaxed));
            self.encoder
                .set_bitrate(self.shared.bitrate.load(Ordering::Relaxed));
            let level = self.meter.measure(&self.frame);
            // Muted, the encoder hears silence: what it sends of it, next
            // to nothing, keeps the other side's comfort noise going.
            if self.shared.muted.load(Ordering::Relaxed) {
                self.frame.fill(0.0);
                self.shared.level.set(0.0);
            } else {
                self.shared.level.set(level);
            }
            let dbov = dbov(&self.frame);
            if let Some(len) = self.encoder.encode(&self.frame, &mut self.packet) {
                // Silence the encoder leaves out, a packet of its header
                // alone, goes unsent, its time passing all the same.
                if len > 2 {
                    send(self.ts, &self.packet[..len], dbov);
                }
            }
            self.ts += FRAME as u64;
        }
        self.pending.drain(..start);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_frames_level_is_its_power_below_full_scale() {
        let full: Vec<f32> = (0..FRAME)
            .map(|i| if i % 2 == 0 { 1.0 } else { -1.0 })
            .collect();
        assert_eq!(dbov(&full), 0);
        let tenth: Vec<f32> = full.iter().map(|x| x * 0.1).collect();
        assert_eq!(dbov(&tenth), 20);
        assert_eq!(dbov(&[0.0; FRAME]), 127);
    }
}
