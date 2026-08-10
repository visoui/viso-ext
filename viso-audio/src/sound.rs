//! Sounds held whole in memory, decoded once: what a [`Mixer`](crate::Mixer)
//! plays, as many times and as many at once as asked.

use std::sync::Arc;
#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
use std::sync::Mutex;
use std::time::Duration;

use crate::Result;

/// Decoded samples, interleaved, `channels` to a frame.
#[derive(Debug)]
pub(crate) struct Pcm {
    pub(crate) samples: Box<[f32]>,
    pub(crate) channels: u16,
    pub(crate) sample_rate: u32,
}

impl Pcm {
    pub(crate) fn frames(&self) -> usize {
        self.samples.len() / usize::from(self.channels)
    }
}

/// A sound in memory: cheap to clone, shared by every voice playing it.
#[derive(Clone, Debug)]
pub struct Sound {
    pub(crate) pcm: Arc<Pcm>,
}

impl Sound {
    /// The sound `samples` make: interleaved, `channels` to a frame, at
    /// `sample_rate`; a frame left part-filled at the end is dropped.
    pub fn from_samples(samples: impl Into<Vec<f32>>, channels: u16, sample_rate: u32) -> Sound {
        let channels = channels.max(1);
        let mut samples = samples.into();
        samples.truncate(samples.len() / usize::from(channels) * usize::from(channels));
        Sound {
            pcm: Arc::new(Pcm {
                samples: samples.into_boxed_slice(),
                channels,
                sample_rate: sample_rate.max(1),
            }),
        }
    }

    /// Decodes a whole file's bytes: WAV, and the compressed formats the
    /// platform's decoders read (MP3, AAC, FLAC, Ogg Vorbis and more). In
    /// the browser, which decodes only asynchronously, these need
    /// [`load`](Self::load).
    pub fn decode(bytes: impl Into<Arc<[u8]>>) -> Result<Sound> {
        crate::decode::whole(crate::decode::open(bytes.into())?)
    }

    /// Decodes a whole file's bytes off the caller's thread and hands the
    /// sound to `done` there; in the browser, through its own decoders,
    /// answering on the page's thread.
    pub fn load(bytes: impl Into<Arc<[u8]>>, done: impl FnOnce(Result<Sound>) + Send + 'static) {
        #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
        crate::web::load(bytes.into(), Box::new(done));
        #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
        {
            let job = Arc::new(Mutex::new(Some((bytes.into(), done))));
            let theirs = Arc::clone(&job);
            let spawned = std::thread::Builder::new()
                .name("viso-audio decode".into())
                .spawn(move || run(&theirs));
            if spawned.is_err() {
                run(&job);
            }
        }
    }

    /// Its samples, interleaved.
    pub fn samples(&self) -> &[f32] {
        &self.pcm.samples
    }

    pub fn channels(&self) -> u16 {
        self.pcm.channels
    }

    pub fn sample_rate(&self) -> u32 {
        self.pcm.sample_rate
    }

    /// Its length in frames.
    pub fn frames(&self) -> usize {
        self.pcm.frames()
    }

    /// How long it plays at its own rate.
    pub fn duration(&self) -> Duration {
        Duration::from_secs_f64(self.frames() as f64 / f64::from(self.pcm.sample_rate))
    }
}

/// The bytes to decode and who to answer, until taken.
#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
type Job<F> = Mutex<Option<(Arc<[u8]>, F)>>;

/// Decodes the job's bytes and answers, unless that was done.
#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
fn run<F: FnOnce(Result<Sound>)>(job: &Job<F>) {
    let taken = job.lock().unwrap_or_else(|e| e.into_inner()).take();
    if let Some((bytes, done)) = taken {
        done(Sound::decode(bytes));
    }
}
