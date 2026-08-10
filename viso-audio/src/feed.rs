//! A sound decoded as it plays: a thread of its own opens the file, then
//! reads it a block at a time into a bounded queue of samples, which a mixer
//! voice drains on the realtime thread without locking. A seek is asked of
//! the thread, which marks where the samples after it start; the voice drops
//! what came before the mark.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::time::Duration;

use crate::decode::{BLOCK, Decode};
use crate::ring::Samples;

/// How long the queue holds, in seconds of the sound.
const AHEAD: f64 = 0.5;
/// How long the thread sleeps while the queue is full.
const NAP: Duration = Duration::from_millis(10);
/// How much is queued, in seconds, before a voice starts or goes on after
/// a seek, so a decoder slow to start does not stutter.
const CUSHION: f64 = 0.1;

pub(crate) struct Feed {
    /// Pushed by the thread, popped by the voice.
    queue: Samples,
    /// The samples `CUSHION` holds.
    cushion: usize,
    pub(crate) channels: u16,
    pub(crate) sample_rate: u32,
    pub(crate) frames: Option<u64>,
    looping: AtomicBool,
    /// Set by the thread once the sound has ended and all of it is queued.
    ended: AtomicBool,
    /// Set once the voice is gone, so the thread stops.
    done: AtomicBool,
    /// The frame the last seek asked for, and how many were asked.
    seek_to: AtomicU64,
    seeks: AtomicU32,
    /// Where the samples after the last seek the thread answered start, and
    /// which seek that was.
    mark: AtomicUsize,
    marked: AtomicU32,
}

impl Feed {
    /// Opens `bytes` on a thread of its own, which goes on to decode them:
    /// `ready` is handed the feed once open, or why it could not be.
    pub(crate) fn open(
        bytes: Arc<[u8]>,
        looping: bool,
        ready: impl FnOnce(crate::Result<Arc<Feed>>) + Send + 'static,
    ) -> std::io::Result<()> {
        std::thread::Builder::new()
            .name("viso-audio feed".into())
            .spawn(move || match crate::decode::open(bytes) {
                Ok(decoder) => {
                    let feed = Feed::new(&*decoder, looping);
                    ready(Ok(Arc::clone(&feed)));
                    feed.run(decoder);
                }
                Err(error) => ready(Err(error)),
            })
            .map(drop)
    }

    /// Starts decoding `decoder` on a thread of its own.
    #[cfg(test)]
    pub(crate) fn start(decoder: Box<dyn Decode>, looping: bool) -> std::io::Result<Arc<Feed>> {
        let feed = Feed::new(&*decoder, looping);
        let theirs = Arc::clone(&feed);
        std::thread::Builder::new()
            .name("viso-audio feed".into())
            .spawn(move || theirs.run(decoder))?;
        Ok(feed)
    }

    fn new(decoder: &dyn Decode, looping: bool) -> Arc<Feed> {
        let channels = decoder.channels().max(1);
        let sample_rate = decoder.sample_rate().max(1);
        let capacity = ((f64::from(sample_rate) * AHEAD) as usize * usize::from(channels))
            .max(BLOCK * usize::from(channels) * 2)
            .next_power_of_two();
        let cushion = (f64::from(sample_rate) * CUSHION) as usize * usize::from(channels);
        Arc::new(Feed {
            queue: Samples::new(capacity),
            cushion,
            channels,
            sample_rate,
            frames: decoder.frames(),
            looping: AtomicBool::new(looping),
            ended: AtomicBool::new(false),
            done: AtomicBool::new(false),
            seek_to: AtomicU64::new(0),
            seeks: AtomicU32::new(0),
            mark: AtomicUsize::new(0),
            marked: AtomicU32::new(0),
        })
    }

    /// The thread: decodes ahead of the voice, seeks when asked, and goes
    /// round again at the end of a loop, until the voice is done with it or
    /// it is held nowhere else.
    fn run(self: &Arc<Self>, mut decoder: Box<dyn Decode>) {
        let channels = usize::from(self.channels);
        let mut pending: Vec<f32> = Vec::with_capacity(BLOCK * channels);
        let mut sent = 0;
        let mut answered = 0;
        let mut finished = false;
        while !self.done.load(Ordering::Acquire) && Arc::strong_count(self) > 1 {
            let seeks = self.seeks.load(Ordering::Acquire);
            if seeks != answered {
                let frame = self.seek_to.load(Ordering::Relaxed);
                let frame = match self.frames {
                    Some(length) if length > 0 && self.looping.load(Ordering::Relaxed) => {
                        frame % length
                    }
                    _ => frame,
                };
                finished = decoder.seek(frame).is_err();
                pending.clear();
                sent = 0;
                self.ended.store(false, Ordering::Relaxed);
                self.mark.store(self.queue.tail(), Ordering::Relaxed);
                self.marked.store(seeks, Ordering::Release);
                answered = seeks;
                if finished {
                    self.ended.store(true, Ordering::Release);
                }
            }
            if sent == pending.len() && !finished {
                pending.clear();
                sent = 0;
                match decoder.read(&mut pending, BLOCK) {
                    Ok(0) | Err(_) => {
                        // A sound that read nothing at all would go round
                        // without end.
                        let any = self.frames.is_none_or(|n| n > 0);
                        if self.looping.load(Ordering::Relaxed) && any && decoder.seek(0).is_ok() {
                            continue;
                        }
                        finished = true;
                        self.ended.store(true, Ordering::Release);
                    }
                    Ok(_) => {}
                }
            }
            sent += self.queue.push(&pending[sent..], channels);
            if sent == pending.len() && !finished {
                continue;
            }
            std::thread::sleep(NAP);
        }
    }

    /// Asks the thread to read on from `frame`.
    pub(crate) fn seek(&self, frame: u64) -> u32 {
        self.seek_to.store(frame, Ordering::Relaxed);
        self.seeks.fetch_add(1, Ordering::Release).wrapping_add(1)
    }

    /// Whether the thread has answered seek `seeks`; if so, the samples
    /// queued before it are dropped.
    pub(crate) fn sought(&self, seeks: u32) -> bool {
        if self.marked.load(Ordering::Acquire) != seeks {
            return false;
        }
        self.queue.skip_to(self.mark.load(Ordering::Relaxed));
        true
    }

    /// Takes the next frame into `frame`, if one is queued.
    pub(crate) fn pop(&self, frame: &mut [f32]) -> bool {
        let channels = usize::from(self.channels);
        self.queue.pop(&mut frame[..channels], channels) == channels
    }

    /// Whether enough is queued to start on without stuttering, or all
    /// there is.
    pub(crate) fn ready(&self) -> bool {
        self.queue.queued() >= self.cushion || self.ended.load(Ordering::Acquire)
    }

    /// Whether all of the sound has been taken.
    pub(crate) fn drained(&self) -> bool {
        self.ended.load(Ordering::Acquire) && self.queue.queued() == 0
    }

    pub(crate) fn set_looping(&self, looping: bool) {
        self.looping.store(looping, Ordering::Relaxed);
    }

    /// Lets the thread go.
    pub(crate) fn finish(&self) {
        self.done.store(true, Ordering::Release);
    }
}
