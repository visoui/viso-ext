//! A local track's pictures sent: each the app hands in brought to the
//! size the path carries and coded by the platform's encoder, in the codec
//! the call negotiated, on a thread of the track's own, its packets handed
//! to the call.

use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, Ordering};
use std::sync::{Arc, Condvar, Mutex, Weak};
use std::time::{Duration, Instant};

use viso_video::{
    Codec, EncoderConfig, H264Profile, Nv12, Packet, Picture, StreamEncoder, Transfer, YuvMatrix,
};

use super::counters::Rate;
use super::scale::{Planes, Scaler};
use super::{Counters, VideoFrame, VideoInput};
use crate::VideoCodec;

/// The shorter side a camera's pictures go at, and the bitrate each
/// wants in H.264, best first.
const RUNGS: [(u32, u32); 5] = [
    (720, 1_200_000),
    (540, 700_000),
    (360, 300_000),
    (270, 180_000),
    (180, 0),
];

/// A rung is climbed to once the bitrate passes what it wants by this
/// much, for this long; it is left at once.
const CLIMB_MARGIN: f64 = 1.3;
const CLIMB_AFTER: Duration = Duration::from_secs(3);

/// The most pictures a camera sends a second, and what a thin path keeps
/// of them.
const MOST_RATE: f64 = 30.0;
const THIN_RATE: f64 = 15.0;
const THIN: u32 = 100_000;

/// The largest a shared screen goes at, and its frame rates by bitrate.
const SCREEN_MOST: (u32, u32) = (1920, 1080);
const SCREEN_RATES: [(u32, f64); 4] =
    [(1_000_000, 15.0), (500_000, 10.0), (250_000, 5.0), (0, 2.0)];

/// The least time between two keyframes the other side asks for.
const KEYFRAME_GAP: Duration = Duration::from_millis(300);

/// Keyframes otherwise, in seconds of pictures: the other side asks for
/// one where it needs it.
const KEYFRAME_SECONDS: f64 = 60.0;

/// How long a coded picture is waited for.
const CODING: Duration = Duration::from_millis(100);

/// The most a picture's bits go above or below the bitrate set before
/// the encoder is told, as a share of it.
const RETUNE: f64 = 0.05;

/// What a track's pictures are coded as.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Format {
    H264(H264Profile),
    Hevc,
    Av1,
}

impl Format {
    pub(crate) fn codec(self) -> Codec {
        match self {
            Format::H264(_) => Codec::H264,
            Format::Hevc => Codec::Hevc,
            Format::Av1 => Codec::Av1,
        }
    }

    /// What a bit of it is worth in H.264's: the better codecs show as
    /// much in fewer, so their pictures go larger on the same path.
    fn worth(self) -> f64 {
        match self {
            Format::H264(_) => 1.0,
            Format::Hevc => 1.3,
            Format::Av1 => 1.5,
        }
    }

    /// The format as a track keeps it: none is 0.
    fn code(format: Option<Format>) -> u8 {
        match format {
            None => 0,
            Some(Format::H264(H264Profile::ConstrainedBaseline)) => 1,
            Some(Format::H264(H264Profile::Main)) => 2,
            Some(Format::H264(H264Profile::High)) => 3,
            Some(Format::Hevc) => 4,
            Some(Format::Av1) => 5,
        }
    }

    fn from_code(code: u8) -> Option<Format> {
        Some(match code {
            1 => Format::H264(H264Profile::ConstrainedBaseline),
            2 => Format::H264(H264Profile::Main),
            3 => Format::H264(H264Profile::High),
            4 => Format::Hevc,
            5 => Format::Av1,
            _ => return None,
        })
    }
}

/// A coded picture, for the call to send.
pub(crate) struct Coded {
    /// When it is shown, from the track's first picture.
    pub(crate) pts: Duration,
    /// When it was taken, on this side's clock.
    pub(crate) taken: Instant,
    /// Its codec; for H.264 its `profile_idc`, as its parameter sets give
    /// it.
    pub(crate) codec: Codec,
    pub(crate) profile: u8,
    /// Its NAL units in Annex B, a keyframe's led by its parameter sets;
    /// AV1's OBUs, a keyframe's led by its sequence header.
    pub(crate) data: Vec<u8>,
}

/// A picture scaled and waiting to be coded.
struct Pending {
    planes: Planes,
    pts: Duration,
    rate: f64,
}

/// What a track's pushes leave for its thread.
struct Slot {
    waiting: Option<Pending>,
    /// Planes to scale the next picture into.
    spare: Planes,
    scaler: Scaler,
    /// The rung a camera's pictures go at, once the first came, and since
    /// when the rung above could be climbed to.
    rung: Option<usize>,
    climbing: Option<Instant>,
    /// When the next picture is due to be taken in, and when the last
    /// came.
    due: Option<Instant>,
    came: Option<Instant>,
    /// The time between pictures as they come, smoothed, in seconds.
    interval: f64,
    /// The app's clock and the track's at a picture, the one following
    /// the other while the two agree.
    clock: Option<(Duration, Duration)>,
    last_pts: Option<Duration>,
}

/// What a local track's handles share with its thread and the call.
pub(crate) struct VideoShared {
    pub(crate) input: VideoInput,
    /// The codecs it may go in, the call's where empty.
    pub(crate) codecs: Vec<VideoCodec>,
    pub(crate) muted: AtomicBool,
    /// Whether it is held back: no pictures coded, none sent, the other
    /// side not told.
    pub(crate) paused: AtomicBool,
    /// Whether the call is done with it.
    pub(crate) ended: AtomicBool,
    /// What the call allots it, in bits a second.
    pub(crate) bitrate: AtomicU32,
    /// Whether the other side asked for a keyframe.
    pub(crate) keyframe: AtomicBool,
    /// What its section negotiated it be coded as, as [`Format::code`]
    /// gives it: none until it is.
    format: AtomicU8,
    pub(crate) counters: Counters,
    start: Instant,
    slot: Mutex<Slot>,
    ready: Condvar,
    /// The tracks carrying its pictures too, each coding them its own way.
    copies: Mutex<Vec<Weak<VideoShared>>>,
}

impl VideoShared {
    pub(crate) fn new(input: VideoInput, bitrate: u32, codecs: &[VideoCodec]) -> Arc<VideoShared> {
        Arc::new(VideoShared {
            input,
            codecs: codecs.to_vec(),
            muted: AtomicBool::new(false),
            paused: AtomicBool::new(false),
            ended: AtomicBool::new(false),
            bitrate: AtomicU32::new(bitrate),
            keyframe: AtomicBool::new(false),
            format: AtomicU8::new(0),
            counters: Counters::default(),
            start: Instant::now(),
            slot: Mutex::new(Slot::new()),
            ready: Condvar::new(),
            copies: Mutex::new(Vec::new()),
        })
    }

    /// Whether it may go in `codec`.
    pub(crate) fn allows(&self, codec: VideoCodec) -> bool {
        self.codecs.is_empty() || self.codecs.contains(&codec)
    }

    /// Hands the pictures it takes to `copy` too, from now.
    pub(crate) fn copy_to(&self, copy: &Arc<VideoShared>) {
        lock(&self.copies).push(Arc::downgrade(copy));
    }

    /// Codes pictures as `format` from now, or none until one is
    /// negotiated.
    pub(crate) fn set_format(&self, format: Option<Format>) {
        self.format.store(Format::code(format), Ordering::Relaxed);
    }

    pub(crate) fn format(&self) -> Option<Format> {
        Format::from_code(self.format.load(Ordering::Relaxed))
    }

    fn slot(&self) -> std::sync::MutexGuard<'_, Slot> {
        self.slot.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Ends the track: its thread stops.
    pub(crate) fn end(&self) {
        self.ended.store(true, Ordering::Relaxed);
        let _slot = self.slot();
        self.ready.notify_all();
    }

    /// Whether pictures were pushed lately and it is not held back: a
    /// track sending none takes no share of the path.
    pub(crate) fn is_active(&self) -> bool {
        !self.paused.load(Ordering::Relaxed)
            && self
                .slot()
                .came
                .is_some_and(|at| at.elapsed() < Duration::from_secs(1))
    }

    /// The most a track wants, in bits a second, for the path to be
    /// probed toward.
    pub(crate) fn wants(&self) -> u32 {
        match self.input {
            VideoInput::Screen => 2_500_000,
            _ => 2_000_000,
        }
    }

    /// What a camera's track would send at the rung above its own, in its
    /// codec's bits: the path is kept carrying that much (padded where the
    /// pictures come to less), for its estimate to hold and the climb to be
    /// seen to fit. Nothing at the top rung, or for a screen.
    pub(crate) fn climbs_at(&self) -> u32 {
        let Some(format) = self.format() else {
            return 0;
        };
        if self.input == VideoInput::Screen {
            return 0;
        }
        match self.slot().rung {
            Some(rung) if rung > 0 => {
                (f64::from(RUNGS[rung - 1].1) * CLIMB_MARGIN / format.worth()) as u32
            }
            _ => 0,
        }
    }

    /// Takes `frame` in, and hands it to the tracks carrying it too,
    /// unless it is muted.
    pub(crate) fn push(&self, frame: &VideoFrame<'_>) {
        if self.muted.load(Ordering::Relaxed) || self.ended.load(Ordering::Relaxed) {
            return;
        }
        let copies: Vec<Arc<VideoShared>> = {
            let mut copies = lock(&self.copies);
            copies.retain(|c| {
                c.upgrade()
                    .is_some_and(|c| !c.ended.load(Ordering::Relaxed))
            });
            copies.iter().filter_map(Weak::upgrade).collect()
        };
        for copy in copies {
            copy.push(frame);
        }
        self.take(frame);
    }

    /// Takes `frame` in, scaled for the path, unless the track sends no
    /// more pictures than it does now.
    fn take(&self, frame: &VideoFrame<'_>) {
        let Some(format) = self.format() else {
            return;
        };
        if self.paused.load(Ordering::Relaxed) {
            return;
        }
        let Some(frame) = &frame.even() else {
            return;
        };
        let now = Instant::now();
        // The size and rate go by what the bits show, in H.264's.
        let bitrate = (f64::from(self.bitrate.load(Ordering::Relaxed)) * format.worth()) as u32;
        let (size, rate, pts, mut planes, mut scaler) = {
            let mut slot = self.slot();
            if let Some(came) = slot.came.replace(now) {
                let gap = (now - came).as_secs_f64().clamp(1.0 / 120.0, 1.0);
                slot.interval += (gap - slot.interval) * 0.1;
            }
            let (size, rate) = slot.shape(self.input, frame, bitrate, now);
            // Pictures coming faster than the rate are left out: each is
            // due a period after the last, give or take half the time
            // between those that come, as they come unevenly.
            let period = Duration::from_secs_f64(1.0 / rate);
            let slack = Duration::from_secs_f64(slot.interval / 2.0);
            if slot.due.is_some_and(|due| now + slack < due) {
                self.counters.dropped.fetch_add(1, Ordering::Relaxed);
                return;
            }
            let due = slot
                .due
                .map_or(now, |due| due.max(now - period.min(now - self.start)));
            slot.due = Some(due + period);
            let pts = slot.pts(frame.time, now - self.start);
            let planes = std::mem::take(&mut slot.spare);
            let scaler = std::mem::take(&mut slot.scaler);
            (size, rate, pts, planes, scaler)
        };
        planes.resize(size.0, size.1);
        scaler.scale(frame, &mut planes);
        let mut slot = self.slot();
        slot.scaler = scaler;
        let pending = Pending { planes, pts, rate };
        if let Some(late) = slot.waiting.replace(pending) {
            // The thread had not taken the last yet: it is left out.
            self.counters.dropped.fetch_add(1, Ordering::Relaxed);
            slot.spare = late.planes;
        }
        self.ready.notify_one();
    }

    /// The picture waiting to be coded, once there is one; `None` once
    /// the track ended.
    fn next(&self) -> Option<Pending> {
        let mut slot = self.slot();
        loop {
            if self.ended.load(Ordering::Relaxed) {
                return None;
            }
            if let Some(pending) = slot.waiting.take() {
                return Some(pending);
            }
            slot = self.ready.wait(slot).unwrap_or_else(|e| e.into_inner());
        }
    }

    /// Gives back planes coded, for the next picture.
    fn give_back(&self, planes: Planes) {
        let mut slot = self.slot();
        if slot.spare.y.capacity() < planes.y.capacity() {
            slot.spare = planes;
        }
    }
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

/// `width × height` scaled to `scale`, each side even and at least 2.
fn scaled(width: u32, height: u32, scale: f64) -> (u32, u32) {
    let side = |n: u32| (((f64::from(n) * scale / 2.0).round() as u32) * 2).clamp(2, n & !1);
    (side(width), side(height))
}

impl Slot {
    fn new() -> Slot {
        Slot {
            waiting: None,
            spare: Planes::default(),
            scaler: Scaler::default(),
            rung: None,
            climbing: None,
            due: None,
            came: None,
            interval: 1.0 / MOST_RATE,
            clock: None,
            last_pts: None,
        }
    }

    /// The size and rate a picture of `frame`'s goes at, for `bitrate`.
    fn shape(
        &mut self,
        input: VideoInput,
        frame: &VideoFrame<'_>,
        bitrate: u32,
        now: Instant,
    ) -> ((u32, u32), f64) {
        let came = (1.0 / self.interval).clamp(1.0, MOST_RATE);
        let (w, h) = (frame.width, frame.height);
        match input {
            VideoInput::Screen => {
                let scale = (f64::from(SCREEN_MOST.0) / f64::from(w))
                    .min(f64::from(SCREEN_MOST.1) / f64::from(h))
                    .min(1.0);
                let rate = SCREEN_RATES
                    .iter()
                    .find(|(need, _)| bitrate >= *need)
                    .map_or(2.0, |(_, rate)| *rate);
                (scaled(w, h, scale), rate.min(came))
            }
            _ => {
                let rung = self.climb(bitrate, now);
                let short = w.min(h);
                let scale = (f64::from(RUNGS[rung].0) / f64::from(short)).min(1.0);
                let rate = if bitrate < THIN {
                    came.min(THIN_RATE)
                } else {
                    came
                };
                (scaled(w, h, scale), rate)
            }
        }
    }

    /// The rung `bitrate` lets a camera's pictures go at: down at once,
    /// up a rung once it held for a while.
    fn climb(&mut self, bitrate: u32, now: Instant) -> usize {
        let fits = RUNGS
            .iter()
            .position(|(_, need)| bitrate >= *need)
            .unwrap_or(RUNGS.len() - 1);
        let rung = match self.rung {
            None => fits,
            Some(rung) if fits > rung => {
                self.climbing = None;
                fits
            }
            Some(rung) if fits < rung => {
                let need = f64::from(RUNGS[rung - 1].1) * CLIMB_MARGIN;
                if f64::from(bitrate) < need {
                    self.climbing = None;
                    rung
                } else {
                    let since = *self.climbing.get_or_insert(now);
                    if now - since >= CLIMB_AFTER {
                        self.climbing = None;
                        rung - 1
                    } else {
                        rung
                    }
                }
            }
            Some(rung) => {
                self.climbing = None;
                rung
            }
        };
        self.rung = Some(rung);
        rung
    }

    /// When a picture the app took at `time` is shown, from the track's
    /// first: the app's clock while it keeps with the track's, the track's
    /// (`now`) else; always after the last.
    fn pts(&mut self, time: Duration, now: Duration) -> Duration {
        let by_app = self
            .clock
            .and_then(|(app, ours)| Some(ours + time.checked_sub(app)?))
            .filter(|pts| pts.abs_diff(now) < Duration::from_millis(200));
        let pts = match by_app {
            Some(pts) => pts,
            None => {
                self.clock = Some((time, now));
                now
            }
        };
        let pts = match self.last_pts {
            Some(last) if pts <= last => last + Duration::from_millis(1),
            _ => pts,
        };
        self.last_pts = Some(pts);
        pts
    }
}

/// The encoder a track codes with, as set up.
struct Coder {
    encoder: StreamEncoder,
    format: Format,
    bitrate: u32,
    rate: f64,
}

/// Codes the track's pictures as they are pushed, handing each packet to
/// `send`, until the track ends or `send` answers the call is gone.
pub(crate) fn run(shared: Arc<VideoShared>, mut send: impl FnMut(Coded) -> bool) {
    let mut coder: Option<Coder> = None;
    let mut last_key: Option<Instant> = None;
    let mut rate = Rate::default();
    let mut failed = false;
    while let Some(pending) = shared.next() {
        let now = Instant::now();
        let (w, h) = (pending.planes.width, pending.planes.height);
        let bitrate = shared.bitrate.load(Ordering::Relaxed);
        let Some(format) = shared.format() else {
            shared.give_back(pending.planes);
            continue;
        };
        let fresh = coder.as_ref().is_none_or(|c| {
            (c.encoder.config().width, c.encoder.config().height) != (w, h) || c.format != format
        });
        if fresh {
            let mut config = EncoderConfig::new(w, h, pending.rate)
                .codec(format.codec())
                .bitrate(bitrate)
                .keyframe_interval((pending.rate * KEYFRAME_SECONDS) as u32)
                .realtime(true);
            if let Format::H264(profile) = format {
                config = config.profile(profile);
            }
            coder = match StreamEncoder::new(config) {
                Ok(encoder) => {
                    failed = false;
                    Some(Coder {
                        encoder,
                        format,
                        bitrate,
                        rate: pending.rate,
                    })
                }
                Err(error) => {
                    if !failed {
                        log::warn!(
                            "viso-rtc: no {:?} encoder for a {w}×{h} picture: {error}",
                            format.codec()
                        );
                    }
                    failed = true;
                    shared.counters.dropped.fetch_add(1, Ordering::Relaxed);
                    shared.give_back(pending.planes);
                    continue;
                }
            };
            shared.counters.set_size(w, h);
        }
        let Some(c) = coder.as_mut() else {
            continue;
        };
        if f64::from(c.bitrate.abs_diff(bitrate)) > f64::from(c.bitrate) * RETUNE {
            match c.encoder.set_bitrate(bitrate) {
                Ok(()) => c.bitrate = bitrate,
                Err(error) => log::debug!("viso-rtc: the encoder kept its bitrate: {error}"),
            }
        }
        if (c.rate - pending.rate).abs() > c.rate * 0.1 {
            match c.encoder.set_frame_rate(pending.rate) {
                Ok(()) => c.rate = pending.rate,
                Err(error) => log::debug!("viso-rtc: the encoder kept its frame rate: {error}"),
            }
        }
        shared.counters.bitrate.store(c.bitrate, Ordering::Relaxed);
        let asked = shared.keyframe.load(Ordering::Relaxed)
            && last_key.is_none_or(|t| now - t >= KEYFRAME_GAP);
        if asked {
            shared.keyframe.store(false, Ordering::Relaxed);
        }
        let planes = &pending.planes;
        let picture = Picture::Nv12(Nv12 {
            width: w,
            height: h,
            y: &planes.y,
            y_stride: w as usize,
            uv: &planes.uv,
            uv_stride: w as usize,
            matrix: YuvMatrix::Bt709,
            full_range: false,
            left_chroma: true,
            wide: false,
            transfer: Transfer::Sdr,
        });
        let pushed = if fresh || asked {
            last_key = Some(now);
            c.encoder.push_keyframe(picture, pending.pts)
        } else {
            c.encoder.push(picture, pending.pts)
        };
        shared.give_back(pending.planes);
        if let Err(error) = pushed {
            log::debug!("viso-rtc: a picture was not coded: {error}");
            coder = None;
            continue;
        }
        let mut wait = CODING;
        loop {
            let packet = match c.encoder.wait_packet(wait) {
                Ok(Some(packet)) => packet,
                Ok(None) => break,
                Err(error) => {
                    log::debug!("viso-rtc: the encoder failed: {error}");
                    coder = None;
                    break;
                }
            };
            wait = Duration::ZERO;
            let Some(coded) = coded(&c.encoder, &packet, shared.start) else {
                continue;
            };
            if !send(coded) {
                return;
            }
            shared.counters.count(&mut rate, Instant::now());
        }
    }
}

/// `packet` as the call sends it.
fn coded(encoder: &StreamEncoder, packet: &Packet, start: Instant) -> Option<Coded> {
    let codec = encoder.config().codec;
    let (profile, data) = match codec {
        Codec::Av1 => (0, packet.data.clone()),
        _ => {
            let sets = encoder.parameter_sets()?;
            let profile = if codec == Codec::H264 {
                *sets.sps.get(1)?
            } else {
                0
            };
            (profile, packet.annex_b(&sets))
        }
    };
    Some(Coded {
        pts: packet.pts,
        taken: start + packet.pts,
        codec,
        profile,
        data,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::video::{Matrix, Pixels};

    fn frame(width: u32, height: u32, data: &[u8], time: Duration) -> VideoFrame<'_> {
        VideoFrame {
            width,
            height,
            pixels: Pixels::Nv12 {
                y: data,
                y_stride: width as usize,
                uv: data,
                uv_stride: width as usize,
                matrix: Matrix::Bt709,
                full_range: false,
            },
            time,
        }
    }

    #[test]
    fn a_camera_steps_down_at_once_and_up_slowly() {
        let data = vec![0u8; 1280 * 720];
        let picture = frame(1280, 720, &data, Duration::ZERO);
        let mut slot = Slot::new();
        let start = Instant::now();
        let at = |ms: u64| start + Duration::from_millis(ms);
        let shape = |slot: &mut Slot, bitrate, ms| {
            slot.shape(VideoInput::Pictures, &picture, bitrate, at(ms))
        };
        assert_eq!(shape(&mut slot, 2_000_000, 0).0, (1280, 720));
        assert_eq!(shape(&mut slot, 400_000, 100).0, (640, 360));
        // Enough for 540p, but not by the margin: it stays.
        assert_eq!(shape(&mut slot, 800_000, 200).0, (640, 360));
        // By the margin, but not yet for long.
        assert_eq!(shape(&mut slot, 1_000_000, 300).0, (640, 360));
        assert_eq!(shape(&mut slot, 1_000_000, 2_000).0, (640, 360));
        assert_eq!(shape(&mut slot, 1_000_000, 3_400).0, (960, 540));
        // A thin path keeps half the pictures of a 30 fps camera.
        slot.interval = 1.0 / 30.0;
        let (size, rate) = shape(&mut slot, 50_000, 3_500);
        assert_eq!((size, rate), ((320, 180), THIN_RATE));
    }

    #[test]
    fn a_screen_keeps_its_size_and_gives_up_frames() {
        let data = vec![0u8; 2560 * 1440];
        let picture = frame(2560, 1440, &data, Duration::ZERO);
        let mut slot = Slot::new();
        let now = Instant::now();
        let (size, rate) = slot.shape(VideoInput::Screen, &picture, 2_000_000, now);
        assert_eq!((size, rate), ((1920, 1080), 15.0));
        let (size, rate) = slot.shape(VideoInput::Screen, &picture, 300_000, now);
        assert_eq!((size, rate), ((1920, 1080), 5.0));
    }

    #[test]
    fn pictures_keep_the_apps_clock_while_it_agrees() {
        let mut slot = Slot::new();
        let ms = Duration::from_millis;
        assert_eq!(slot.pts(ms(5_000), ms(10)), ms(10));
        // The app's 33 ms apart, though they came 40 ms apart.
        assert_eq!(slot.pts(ms(5_033), ms(50)), ms(43));
        // An app clock gone far from the track's is let go of.
        assert_eq!(slot.pts(ms(9_000), ms(90)), ms(90));
        // Never at or before the last.
        assert_eq!(slot.pts(ms(9_000), ms(90)), ms(91));
    }
}
