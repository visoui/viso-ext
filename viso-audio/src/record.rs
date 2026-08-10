//! Recording what an input captures, to a file or to memory, as WAV or AAC.
//!
//! The input's callback only queues what it captures, without locking or
//! allocating; a thread of the recording's own converts and encodes it, so
//! a slow disk or encoder never costs the input a block. In the browser,
//! which has no other thread, WAV is written as it comes on the page's
//! thread, and AAC by the browser's own recorder.
//!
//! An input following the default may move to a device of another rate or
//! channels as it records: the file keeps the format it began in, and what
//! comes after is converted to it.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use crate::encode::{Encode, Encoding, Target};
use crate::mixer::hermite;
use crate::{Captured, Config, Error, Format, Result, Stream};

/// Where a recording goes.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Destination {
    /// A file at this path, replaced if there. Not in the browser, which
    /// has no files.
    File(PathBuf),
    /// Bytes handed over when it finishes.
    Memory,
}

/// A finished recording.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Recorded {
    pub duration: Duration,
    /// The file's bytes, where it was recorded to memory.
    pub bytes: Option<Vec<u8>>,
}

type Done = Box<dyn FnOnce(Result<Recorded>) + Send>;

/// What the recording's sides share.
struct Shared {
    /// The loudest sample of the latest block, as bits.
    level: AtomicU32,
    /// The frames written to the file, and its rate once known.
    frames: AtomicU64,
    rate: AtomicU32,
    paused: AtomicBool,
    /// Why the file could not be written, if it could not.
    error: Mutex<Option<Error>>,
    /// What to call once finished.
    done: Mutex<Option<Done>>,
    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    finishing: AtomicBool,
}

impl Shared {
    fn new() -> Arc<Shared> {
        Arc::new(Shared {
            level: AtomicU32::new(0),
            frames: AtomicU64::new(0),
            rate: AtomicU32::new(0),
            paused: AtomicBool::new(false),
            error: Mutex::new(None),
            done: Mutex::new(None),
            #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
            finishing: AtomicBool::new(false),
        })
    }

    fn fail(&self, error: Error) {
        self.error
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get_or_insert(error);
    }

    fn duration(&self) -> Duration {
        let rate = self.rate.load(Ordering::Relaxed);
        if rate == 0 {
            return Duration::ZERO;
        }
        Duration::from_secs_f64(self.frames.load(Ordering::Relaxed) as f64 / f64::from(rate))
    }

    /// Calls what waits on the end with `result`, once.
    fn end(&self, result: Result<Option<Vec<u8>>>) {
        let result = match result {
            Ok(bytes) => Ok(Recorded {
                duration: self.duration(),
                bytes,
            }),
            Err(error) => {
                self.fail(error.clone());
                Err(error)
            }
        };
        let done = self.done.lock().unwrap_or_else(|e| e.into_inner()).take();
        if let Some(done) = done {
            done(result);
        }
    }
}

fn peak(samples: &[f32]) -> f32 {
    samples.iter().fold(0.0f32, |m, s| m.max(s.abs())).min(1.0)
}

/// Turns samples of one format into another's: channels mapped, the rate
/// changed by cubic interpolation.
struct Convert {
    from: Format,
    to: Format,
    /// Input frames per output frame.
    step: f64,
    /// Where the next output frame is, in frames of `held`.
    t: f64,
    /// Input frames mapped to the output's channels, not yet passed.
    held: Vec<f32>,
}

impl Convert {
    fn new(from: Format, to: Format) -> Convert {
        Convert {
            from,
            to,
            step: f64::from(from.sample_rate.max(1)) / f64::from(to.sample_rate.max(1)),
            t: 0.0,
            held: Vec::new(),
        }
    }

    /// Converts `input` into `out`, which it clears first.
    fn run(&mut self, input: &[f32], out: &mut Vec<f32>) {
        out.clear();
        let (from, to) = (
            usize::from(self.from.channels.max(1)),
            usize::from(self.to.channels.max(1)),
        );
        if from == to && self.from.sample_rate == self.to.sample_rate {
            out.extend_from_slice(input);
            return;
        }
        let mapped = if self.from.sample_rate == self.to.sample_rate {
            &mut *out
        } else {
            &mut self.held
        };
        for frame in input.chunks_exact(from) {
            for c in 0..to {
                mapped.push(match (from, to) {
                    (2, 1) => (frame[0] + frame[1]) * 0.5,
                    _ => frame[c.min(from - 1)],
                });
            }
        }
        if self.from.sample_rate == self.to.sample_rate {
            return;
        }
        let frames = self.held.len() / to;
        while (self.t as usize) + 2 < frames {
            let i = self.t as usize;
            let f = (self.t - i as f64) as f32;
            for c in 0..to {
                let at = |k: usize| self.held[k * to + c];
                out.push(hermite(
                    at(i.saturating_sub(1)),
                    at(i),
                    at(i + 1),
                    at(i + 2),
                    f,
                ));
            }
            self.t += self.step;
        }
        // Keeps the frame before the next one used.
        let passed = (self.t as usize).saturating_sub(1);
        self.held.drain(..passed * to);
        self.t -= passed as f64;
    }
}

/// What an input captures, being recorded.
pub struct Recording {
    stream: Option<Stream>,
    shared: Arc<Shared>,
    #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
    web: web::Recording,
}

impl Recording {
    /// How long it is so far.
    pub fn duration(&self) -> Duration {
        self.shared.duration()
    }

    /// The loudest sample of the latest block captured, from 0 to 1: for a
    /// meter. 0 while paused.
    pub fn level(&self) -> f32 {
        f32::from_bits(self.shared.level.load(Ordering::Relaxed))
    }

    /// Stops recording until resumed, the input left open so it goes on
    /// at once: the recording goes on from where it was, without a gap.
    pub fn pause(&self) {
        self.shared.paused.store(true, Ordering::Relaxed);
        self.shared.level.store(0, Ordering::Relaxed);
        #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
        self.web.pause();
    }

    pub fn resume(&self) {
        self.shared.paused.store(false, Ordering::Relaxed);
        #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
        self.web.resume();
    }

    pub fn is_paused(&self) -> bool {
        self.shared.paused.load(Ordering::Relaxed)
    }

    /// Why it stopped, if it did: its input stopped, or its file could not
    /// be written. What was recorded before an input stopped is kept.
    pub fn error(&self) -> Option<Error> {
        let file = self
            .shared
            .error
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        file.or_else(|| self.stream.as_ref()?.error())
    }

    /// Stops capturing and finishes the file: `done` is handed what was
    /// recorded once it is written, on a thread of the recording's own, or
    /// in the browser on the page's thread. A recording let go without
    /// this still finishes its file.
    pub fn finish(mut self, done: impl FnOnce(Result<Recorded>) + Send + 'static) {
        *self.shared.done.lock().unwrap_or_else(|e| e.into_inner()) = Some(Box::new(done));
        self.end();
    }

    fn end(&mut self) {
        // The input stops first, so nothing comes after the end.
        let Some(stream) = self.stream.take() else {
            return;
        };
        drop(stream);
        #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
        self.shared.finishing.store(true, Ordering::Release);
        #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
        self.web.finish(&self.shared);
    }
}

impl Drop for Recording {
    fn drop(&mut self) {
        self.end();
    }
}

impl std::fmt::Debug for Recording {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Recording")
            .field("duration", &self.duration())
            .field("paused", &self.is_paused())
            .field("error", &self.error())
            .finish()
    }
}

/// Records what the input `config` chooses captures, as `encoding`, to
/// `destination`, from now until [`Recording::finish`]. The input is asked
/// for as [`capture`](crate::capture) does; the file is opened off the
/// calling thread, and why it could not be is [`Recording::error`] and
/// what `finish` is handed.
pub fn record(config: &Config, encoding: Encoding, destination: Destination) -> Result<Recording> {
    let target = match destination {
        Destination::File(path) => Target::File(path),
        Destination::Memory => Target::Memory,
    };
    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    return native::record(config, encoding, target);
    #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
    return web::record(config, encoding, target);
}

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
mod native {
    use super::*;
    use crate::decode::BLOCK;
    use crate::ring::{Consumer, Samples, ring};

    /// The samples queued between the input and the thread: some seconds.
    const QUEUE: usize = 1 << 19;
    /// The changes of format that may wait for the thread.
    const CHANGES: usize = 16;
    /// How long the thread sleeps when nothing is queued.
    const NAP: Duration = Duration::from_millis(10);

    pub(super) fn record(config: &Config, encoding: Encoding, target: Target) -> Result<Recording> {
        let shared = Shared::new();
        let queue = Arc::new(Samples::new(QUEUE));
        let (mut announce, changes) = ring::<(usize, Format)>(CHANGES);
        let stream = {
            let shared = Arc::clone(&shared);
            let queue = Arc::clone(&queue);
            let mut last = None;
            crate::capture(config, move |block: Captured<'_>| {
                if shared.paused.load(Ordering::Relaxed) {
                    return;
                }
                let format = Format {
                    sample_rate: block.sample_rate,
                    channels: block.channels.max(1),
                };
                shared
                    .level
                    .store(peak(block.samples).to_bits(), Ordering::Relaxed);
                if last != Some(format) {
                    // Where the samples in the new format start; a change
                    // that cannot be told drops the block.
                    if announce.push((queue.tail(), format)).is_err() {
                        return;
                    }
                    last = Some(format);
                }
                queue.push(block.samples, usize::from(format.channels));
            })?
        };
        let start = stream.format();
        let theirs = Arc::clone(&shared);
        let spawned = std::thread::Builder::new()
            .name("viso-audio recording".into())
            .spawn(move || write_out(&theirs, &queue, changes, encoding, &target, start));
        if let Err(error) = spawned {
            return Err(Error::Platform(format!("no thread to record on: {error}")));
        }
        Ok(Recording {
            stream: Some(stream),
            shared,
        })
    }

    /// The thread: opens the file in the format the first block came in,
    /// converts and writes what is queued, and finishes once told to and
    /// all of it is written.
    pub(super) fn write_out(
        shared: &Shared,
        queue: &Samples,
        mut changes: Consumer<(usize, Format)>,
        encoding: Encoding,
        target: &Target,
        start: Format,
    ) {
        let mut file: Option<(Box<dyn Encode>, Format)> = None;
        let mut failed = false;
        let mut convert: Option<Convert> = None;
        let mut read = 0usize;
        let mut next = changes.pop();
        let mut block = vec![0.0f32; BLOCK * 8];
        let mut out = Vec::new();
        let open = |format: Format| {
            let format = crate::encode::written(encoding, format);
            match crate::encode::open(encoding, target, format) {
                Ok(encoder) => {
                    shared.rate.store(format.sample_rate, Ordering::Relaxed);
                    Some((encoder, format))
                }
                Err(error) => {
                    shared.fail(error);
                    None
                }
            }
        };
        loop {
            // What is queued now, then the changes: one told before samples
            // were queued is seen with them.
            let queued = queue.tail().wrapping_sub(read);
            if next.is_none() {
                next = changes.pop();
            }
            while let Some((at, format)) = next
                && at == read
            {
                if file.is_none() && !failed {
                    file = open(format);
                    failed = file.is_none();
                }
                if let Some((_, to)) = &file {
                    convert = Some(Convert::new(format, *to));
                }
                next = changes.pop();
            }
            let frame = convert.as_ref().map_or(1, |c| usize::from(c.from.channels));
            let room = next
                .map_or(queued, |(at, _)| at.wrapping_sub(read))
                .min(queued)
                .min(block.len());
            let n = queue.pop(&mut block[..room / frame * frame], frame);
            read = read.wrapping_add(n);
            if n > 0 {
                if let (Some((encoder, to)), Some(convert)) = (&mut file, &mut convert) {
                    convert.run(&block[..n], &mut out);
                    match encoder.write(&out) {
                        Ok(()) => {
                            let frames = (out.len() / usize::from(to.channels)) as u64;
                            shared.frames.fetch_add(frames, Ordering::Relaxed);
                        }
                        Err(error) => {
                            shared.fail(error);
                            failed = true;
                            file = None;
                        }
                    }
                }
                continue;
            }
            if shared.finishing.load(Ordering::Acquire) && queue.queued() == 0 && next.is_none() {
                break;
            }
            std::thread::sleep(NAP);
        }
        if !failed && file.is_none() {
            // Nothing was captured: an empty file still.
            file = open(start);
        }
        match file {
            Some((encoder, _)) if !failed => shared.end(encoder.finish()),
            _ => {
                let error = shared
                    .error
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .clone();
                shared.end(Err(error.unwrap_or(Error::File("not written".into()))));
            }
        }
    }
}

#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
mod web {
    use super::*;

    /// What the browser records with, besides the input.
    pub(super) enum Recording {
        /// WAV, written on the page's thread as each block comes.
        Wav(Arc<Mutex<Wav>>),
        /// AAC, by the browser's recorder.
        Aac(crate::web::Recorder),
    }

    pub(super) struct Wav {
        file: Option<(Box<dyn Encode>, Format)>,
        convert: Option<Convert>,
        out: Vec<f32>,
    }

    impl Recording {
        pub(super) fn pause(&self) {
            if let Recording::Aac(recorder) = self {
                recorder.pause();
            }
        }

        pub(super) fn resume(&self) {
            if let Recording::Aac(recorder) = self {
                recorder.resume();
            }
        }

        pub(super) fn finish(&self, shared: &Arc<Shared>) {
            match self {
                Recording::Wav(wav) => {
                    let file = wav.lock().unwrap_or_else(|e| e.into_inner()).file.take();
                    match file {
                        Some((encoder, _)) => shared.end(encoder.finish()),
                        None => shared.end(Ok(Some(Vec::new()))),
                    }
                }
                Recording::Aac(recorder) => {
                    let shared = Arc::clone(shared);
                    recorder.stop(Box::new(move |bytes| shared.end(bytes.map(Some))));
                }
            }
        }
    }

    pub(super) fn record(
        config: &Config,
        encoding: Encoding,
        target: Target,
    ) -> Result<super::Recording> {
        if let Target::File(_) = target {
            return Err(Error::Unsupported);
        }
        let shared = Shared::new();
        let web = match encoding {
            Encoding::Wav => Recording::Wav(Arc::new(Mutex::new(Wav {
                file: None,
                convert: None,
                out: Vec::new(),
            }))),
            Encoding::Aac { bitrate } => {
                Recording::Aac(crate::web::Recorder::start(config, bitrate)?)
            }
        };
        let wav = match &web {
            Recording::Wav(wav) => Some(Arc::clone(wav)),
            Recording::Aac(_) => None,
        };
        let stream = {
            let shared = Arc::clone(&shared);
            crate::capture(config, move |block: Captured<'_>| {
                if shared.paused.load(Ordering::Relaxed) {
                    return;
                }
                let format = Format {
                    sample_rate: block.sample_rate,
                    channels: block.channels.max(1),
                };
                shared
                    .level
                    .store(peak(block.samples).to_bits(), Ordering::Relaxed);
                let Some(wav) = &wav else {
                    // The recorder writes; the blocks count its length.
                    if shared.rate.load(Ordering::Relaxed) == 0 {
                        shared.rate.store(format.sample_rate, Ordering::Relaxed);
                    }
                    let frames = block.samples.len() / usize::from(format.channels);
                    shared.frames.fetch_add(frames as u64, Ordering::Relaxed);
                    return;
                };
                let mut wav = wav.lock().unwrap_or_else(|e| e.into_inner());
                let Wav { file, convert, out } = &mut *wav;
                if file.is_none() && shared.rate.load(Ordering::Relaxed) == 0 {
                    let format = crate::encode::written(Encoding::Wav, format);
                    match crate::encode::open(Encoding::Wav, &Target::Memory, format) {
                        Ok(encoder) => *file = Some((encoder, format)),
                        Err(error) => shared.fail(error),
                    }
                    shared.rate.store(format.sample_rate, Ordering::Relaxed);
                }
                let Some((encoder, to)) = file else {
                    return;
                };
                if convert.as_ref().is_none_or(|c| c.from != format) {
                    *convert = Some(Convert::new(format, *to));
                }
                if let Some(convert) = convert {
                    convert.run(block.samples, out);
                    match encoder.write(out) {
                        Ok(()) => {
                            let frames = out.len() / usize::from(to.channels);
                            shared.frames.fetch_add(frames as u64, Ordering::Relaxed);
                        }
                        Err(error) => {
                            shared.fail(error);
                            *file = None;
                        }
                    }
                }
            })?
        };
        Ok(super::Recording {
            stream: Some(stream),
            shared,
            web,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn format(sample_rate: u32, channels: u16) -> Format {
        Format {
            sample_rate,
            channels,
        }
    }

    /// The thread, fed by hand: a block at 48 kHz in stereo, then one at
    /// 24 kHz in mono, as an input moved to another device would give.
    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    #[test]
    fn the_thread_writes_all_in_the_first_format() {
        use crate::ring::{Samples, ring};
        let shared = Shared::new();
        let queue = Arc::new(Samples::new(1 << 16));
        let (mut announce, changes) = ring(4);
        let (tx, rx) = std::sync::mpsc::channel();
        *shared.done.lock().unwrap() = Some(Box::new(move |result| tx.send(result).unwrap()));
        let thread = {
            let shared = Arc::clone(&shared);
            let queue = Arc::clone(&queue);
            std::thread::spawn(move || {
                native::write_out(
                    &shared,
                    &queue,
                    changes,
                    Encoding::Wav,
                    &Target::Memory,
                    format(8_000, 1),
                )
            })
        };
        announce.push((queue.tail(), format(48_000, 2))).unwrap();
        queue.push(&[0.5; 9_600], 2);
        std::thread::sleep(Duration::from_millis(30));
        announce.push((queue.tail(), format(24_000, 1))).unwrap();
        queue.push(&[0.5; 2_400], 1);
        shared.finishing.store(true, Ordering::Release);
        let recorded = rx.recv().unwrap().unwrap();
        thread.join().unwrap();
        let sound = crate::Sound::decode(recorded.bytes.unwrap()).unwrap();
        assert_eq!((sound.channels(), sound.sample_rate()), (2, 48_000));
        // 0.1 s, then 0.1 s converted, but for the frames the cubic holds.
        assert!(
            (9_590..=9_600).contains(&sound.frames()),
            "{}",
            sound.frames()
        );
        assert_eq!(recorded.duration, sound.duration());
        assert!(
            sound.samples()[100..]
                .iter()
                .all(|s| (s - 0.5).abs() < 1e-3)
        );
    }

    #[test]
    fn channels_map_and_the_rate_converts() {
        let mut out = Vec::new();
        let mut convert = Convert::new(format(48_000, 1), format(48_000, 2));
        convert.run(&[0.1, 0.2], &mut out);
        assert_eq!(out, [0.1, 0.1, 0.2, 0.2]);
        let mut convert = Convert::new(format(48_000, 2), format(48_000, 1));
        convert.run(&[0.2, 0.4], &mut out);
        assert!(out.len() == 1 && (out[0] - 0.3).abs() < 1e-6);
        // A tone at 24 kHz to 48 kHz, in blocks, comes out twice as long
        // and still the tone.
        let tone: Vec<f32> = (0..2_400).map(|i| (i as f32 * 0.05).sin()).collect();
        let mut convert = Convert::new(format(24_000, 1), format(48_000, 1));
        let mut all = Vec::new();
        for block in tone.chunks(256) {
            convert.run(block, &mut out);
            all.extend_from_slice(&out);
        }
        assert!((4_790..=4_800).contains(&all.len()), "{}", all.len());
        for (i, got) in all.iter().enumerate().take(4_700).skip(4) {
            let want = (i as f32 * 0.025).sin();
            assert!((got - want).abs() < 1e-3, "frame {i}: {got} for {want}");
        }
    }
}
