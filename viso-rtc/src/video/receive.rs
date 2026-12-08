//! A remote track's pictures: what comes on its section decoded by the
//! platform's decoder for its codec on a thread of the track's own, a loss waited
//! out until a keyframe the other side is asked for, and each picture
//! held until the call's sound catches up with it.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use viso_video::{
    Codec, DecodedFrame, Packet, ParameterSets, StreamDecoder, StreamFormat, YuvMatrix,
};

use super::counters::Rate;
use super::scale::Planes;
use super::{Counters, Matrix, Pixels, VideoFrame};

/// The least time between two keyframes this side asks for.
const ASK_GAP: Duration = Duration::from_millis(500);

/// How long a picture is waited for from the decoder, once it has some.
const DECODING: Duration = Duration::from_millis(10);

/// How long the decoder may sit on pictures before they are taken as
/// lost in it.
const STUCK: Duration = Duration::from_millis(500);

/// The most pictures held for the sound, the oldest let go past them.
const HELD: usize = 16;

/// A frame as the call hands it on.
pub(crate) struct Incoming {
    /// Its RTP time, at 90 kHz.
    pub(crate) ts: u64,
    /// Whether it follows the last with nothing lost between.
    pub(crate) contiguous: bool,
    /// Its codec, and its NAL units in Annex B, AV1's OBUs, or a VP8
    /// frame.
    pub(crate) codec: Codec,
    pub(crate) data: Arc<[u8]>,
    /// When it is shown, for the call's sound; at once where `None`.
    pub(crate) due: Option<Instant>,
}

/// A picture decoded, waiting to be shown.
struct Decoded {
    picture: Picture,
    due: Option<Instant>,
}

/// A decoded picture, shared with the views that show it.
#[derive(Clone)]
pub(crate) struct Picture {
    pub(crate) planes: Arc<Planes>,
    pub(crate) matrix: Matrix,
    pub(crate) full_range: bool,
}

/// The pictures between the decoder and the app.
#[derive(Default)]
struct Shown {
    queue: VecDeque<Decoded>,
    /// The picture showing now, whether the app had it, and how many
    /// pictures have shown.
    current: Option<Picture>,
    fresh: bool,
    count: u64,
    /// Planes no one holds any more, to decode into.
    pool: Vec<Arc<Planes>>,
}

impl Shown {
    /// Makes the pictures due by `now` the one showing.
    fn advance(&mut self, now: Instant) {
        while self
            .queue
            .front()
            .is_some_and(|d| d.due.is_none_or(|due| due <= now))
        {
            let next = self.queue.pop_front().map(|d| d.picture);
            if let Some(old) = std::mem::replace(&mut self.current, next) {
                self.recycle(old.planes);
            }
            self.fresh = true;
            self.count += 1;
        }
    }

    /// Keeps `planes` to decode into, where nothing holds them.
    fn recycle(&mut self, mut planes: Arc<Planes>) {
        if Arc::get_mut(&mut planes).is_some() {
            self.pool.push(planes);
        }
    }
}

/// What a remote track's handles share with its thread.
#[derive(Default)]
pub(crate) struct ReceiveShared {
    pub(crate) ended: AtomicBool,
    pub(crate) counters: Counters,
    shown: Mutex<Shown>,
}

impl ReceiveShared {
    fn shown(&self) -> std::sync::MutexGuard<'_, Shown> {
        self.shown.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Hands `show` the picture due now, where it is not the one handed
    /// last.
    pub(crate) fn frame(&self, show: impl FnOnce(VideoFrame<'_>)) -> bool {
        let mut shown = self.shown();
        shown.advance(Instant::now());
        if !std::mem::take(&mut shown.fresh) {
            return false;
        }
        let Some(current) = &shown.current else {
            return false;
        };
        let planes = &current.planes;
        show(VideoFrame {
            width: planes.width,
            height: planes.height,
            pixels: Pixels::Nv12 {
                y: &planes.y,
                y_stride: planes.width as usize,
                uv: &planes.uv,
                uv_stride: planes.width as usize,
                matrix: current.matrix,
                full_range: current.full_range,
            },
            time: Duration::ZERO,
        });
        true
    }

    /// The picture due now, where it is not the one `seen` counts: for a
    /// view, which counts on its own.
    #[cfg_attr(not(feature = "view"), allow(dead_code))]
    pub(crate) fn latest(&self, seen: &mut u64) -> Option<Picture> {
        let mut shown = self.shown();
        shown.advance(Instant::now());
        if shown.count == *seen {
            return None;
        }
        *seen = shown.count;
        shown.current.clone()
    }

    /// The size pictures come at, once one is decoded.
    pub(crate) fn size(&self) -> Option<(u32, u32)> {
        let stats = self.counters.stats();
        (stats.frames > 0).then_some((stats.width, stats.height))
    }

    /// Takes in a decoded picture, due at `due`.
    fn decoded(&self, frame: &DecodedFrame<'_>, due: Option<Instant>) {
        let picture = &frame.picture;
        if picture.wide {
            return;
        }
        let mut shown = self.shown();
        let mut held = shown.pool.pop().unwrap_or_default();
        // Pooled planes are held by nothing else.
        let Some(planes) = Arc::get_mut(&mut held) else {
            return;
        };
        planes.resize(picture.width, picture.height);
        let (w, h) = (picture.width as usize, picture.height as usize);
        for (row, line) in planes.y.chunks_exact_mut(w).enumerate().take(h) {
            line.copy_from_slice(&picture.y[row * picture.y_stride..][..w]);
        }
        for (row, line) in planes.uv.chunks_exact_mut(w).enumerate().take(h / 2) {
            line.copy_from_slice(&picture.uv[row * picture.uv_stride..][..w]);
        }
        let matrix = match picture.matrix {
            YuvMatrix::Bt601 => Matrix::Bt601,
            YuvMatrix::Bt709 => Matrix::Bt709,
            YuvMatrix::Bt2020 => Matrix::Bt2020,
        };
        if shown.queue.len() >= HELD
            && let Some(old) = shown.queue.pop_front()
        {
            shown.recycle(old.picture.planes);
            self.counters.dropped.fetch_add(1, Ordering::Relaxed);
        }
        shown.queue.push_back(Decoded {
            picture: Picture {
                planes: held,
                matrix,
                full_range: picture.full_range,
            },
            due,
        });
    }
}

/// The decoder a track decodes with, for the parameter sets it began at.
struct Coder {
    decoder: StreamDecoder,
    sets: ParameterSets,
}

/// A track's decoding, as its thread keeps it.
struct Receiving<A> {
    shared: Arc<ReceiveShared>,
    coder: Option<Coder>,
    /// The codec frames last came in, and the parameter sets last come
    /// in it.
    codec: Option<Codec>,
    sets: Option<ParameterSets>,
    /// Whether frames are passed over until a keyframe.
    waiting: bool,
    /// When this side last asked for a keyframe.
    asked: Option<Instant>,
    ask: A,
    /// The first frame's RTP time.
    first: Option<u64>,
    /// When pictures pushed and not yet out are due, and since when the
    /// decoder sat on them.
    dues: VecDeque<(Duration, Option<Instant>)>,
    since: Option<Instant>,
    rate: Rate,
}

/// Decodes what comes on `incoming` until the call is done with it,
/// asking the other side for a keyframe through `ask` where a loss leaves
/// nothing to decode from.
pub(crate) fn run(shared: Arc<ReceiveShared>, incoming: Receiver<Incoming>, ask: impl FnMut()) {
    let mut receiving = Receiving {
        shared,
        coder: None,
        codec: None,
        sets: None,
        waiting: true,
        asked: None,
        ask,
        first: None,
        dues: VecDeque::new(),
        since: None,
        rate: Rate::default(),
    };
    loop {
        // While the decoder has pictures to give, frames are waited for
        // only as long as it takes to give one.
        let wait = if receiving.dues.is_empty() {
            Duration::from_secs(1)
        } else {
            DECODING
        };
        match incoming.recv_timeout(wait) {
            Ok(frame) => receiving.take(frame),
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => break,
        }
        if receiving.shared.ended.load(Ordering::Relaxed) {
            break;
        }
        receiving.drain();
    }
}

impl<A: FnMut()> Receiving<A> {
    /// Asks for a keyframe, where it was not just asked for.
    fn ask(&mut self) {
        let now = Instant::now();
        if self.asked.is_some_and(|at| now - at < ASK_GAP) {
            return;
        }
        self.asked = Some(now);
        self.shared
            .counters
            .keyframes_asked
            .fetch_add(1, Ordering::Relaxed);
        (self.ask)();
    }

    /// Passes over a frame, until a keyframe.
    fn pass_over(&mut self) {
        self.waiting = true;
        self.shared.counters.dropped.fetch_add(1, Ordering::Relaxed);
        self.ask();
    }

    fn take(&mut self, frame: Incoming) {
        let codec = frame.codec;
        if !frame.contiguous {
            self.waiting = true;
        }
        // A stream in another codec begins again at its keyframe.
        if self.codec.replace(codec).is_some_and(|was| was != codec) {
            self.sets = None;
            self.waiting = true;
        }
        let sets = match codec {
            Codec::Av1 => ParameterSets::from_obus(&frame.data),
            Codec::Vp8 => ParameterSets::from_vp8(&frame.data),
            _ => ParameterSets::from_annex_b(codec, &frame.data),
        };
        if let Some(sets) = sets {
            self.sets = Some(sets);
        }
        let first = *self.first.get_or_insert(frame.ts);
        let pts = Duration::from_micros(frame.ts.wrapping_sub(first) * 100 / 9);
        let packet = match codec {
            Codec::Av1 => Packet::from_obus(&frame.data, pts),
            Codec::Vp8 => Packet::from_vp8(&frame.data, pts),
            _ => Packet::from_annex_b(codec, &frame.data, pts),
        };
        if self.waiting && !packet.keyframe {
            self.pass_over();
            return;
        }
        // A decoder for the parameter sets the stream is at.
        let Some(sets) = self.sets.clone() else {
            self.pass_over();
            return;
        };
        if self.coder.as_ref().is_none_or(|c| c.sets != sets) {
            self.coder = None;
            self.dues.clear();
            let decoder =
                StreamFormat::from_parameter_sets(codec, sets.clone()).and_then(StreamDecoder::new);
            match decoder {
                Ok(decoder) => self.coder = Some(Coder { decoder, sets }),
                Err(error) => {
                    log::warn!("viso-rtc: no decoder for the other side's pictures: {error}");
                    self.pass_over();
                    return;
                }
            }
        }
        let Some(coder) = self.coder.as_mut() else {
            return;
        };
        match coder.decoder.push(&packet) {
            Ok(()) => {
                self.waiting = false;
                self.dues.push_back((pts, frame.due));
                self.since.get_or_insert_with(Instant::now);
            }
            Err(error) => {
                log::debug!("viso-rtc: a picture did not decode: {error}");
                self.coder = None;
                self.dues.clear();
                self.pass_over();
            }
        }
    }

    /// Takes the pictures the decoder has out.
    fn drain(&mut self) {
        let Some(coder) = self.coder.as_mut() else {
            return;
        };
        let mut wait = if self.dues.is_empty() {
            Duration::ZERO
        } else {
            DECODING
        };
        loop {
            match coder.decoder.wait_frame(wait) {
                Ok(Some(frame)) => {
                    // Pictures come in the order pushed, those the decoder
                    // gave up on left behind.
                    let mut due = None;
                    while let Some((pts, at)) = self.dues.pop_front() {
                        if pts >= frame.pts {
                            due = at;
                            break;
                        }
                    }
                    self.since = (!self.dues.is_empty()).then(Instant::now);
                    let picture = &frame.picture;
                    self.shared.counters.set_size(picture.width, picture.height);
                    self.shared.decoded(&frame, due);
                    self.shared.counters.count(&mut self.rate, Instant::now());
                    wait = Duration::ZERO;
                }
                Ok(None) => break,
                Err(error) => {
                    log::debug!("viso-rtc: the decoder failed: {error}");
                    self.coder = None;
                    self.dues.clear();
                    self.since = None;
                    self.pass_over();
                    return;
                }
            }
        }
        // A decoder sitting on pictures long gave them up.
        if self.since.is_some_and(|at| at.elapsed() > STUCK) {
            self.dues.clear();
            self.since = None;
        }
    }
}
