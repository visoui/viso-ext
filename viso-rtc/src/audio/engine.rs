//! The device's side of calls' sound, one for the process: a microphone
//! stream every local track taking the microphone is sent from, and an
//! output stream every remote track playing is mixed into. Each opens with
//! its first track and closes with its last; the app's sound is a call's
//! meanwhile, its echo cancelled.

use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use super::jitter::RATE;
use super::resample::Resampler;
use super::ring::ring;
use super::track::{Player, Sender};
use crate::{Error, Result};

/// The microphone's samples held for the encoding thread: a second at the
/// highest rates.
const CAPTURED: usize = 1 << 17;

/// The most samples a device hands over or asks for at once, per channel,
/// that the streams make room for ahead.
const BLOCK: usize = 8192;

/// What the remote tracks are pulled in: 10 ms at the codec's rate.
const MIX: usize = RATE as usize / 100;

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

/// Where a frame encoded goes, with its RTP timestamp and level.
pub(crate) type SendFrame = Box<dyn FnMut(u64, &[u8], u8) + Send>;

/// A local track taking the microphone: what sends it, and where.
pub(crate) struct Mic {
    pub(crate) key: u64,
    pub(crate) sender: Sender,
    pub(crate) send: SendFrame,
}

struct Capture {
    _stream: viso_audio::Stream,
    mics: Arc<Mutex<Vec<Mic>>>,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Drop for Capture {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(thread) = self.thread.take() {
            thread.thread().unpark();
            let _ = thread.join();
        }
    }
}

struct Playout {
    _stream: viso_audio::Stream,
    players: Arc<Mutex<Vec<(u64, Player)>>>,
}

static CAPTURE: Mutex<Option<Capture>> = Mutex::new(None);
/// Whether remote tracks play on the device: the tests keep them off.
static ON_DEVICE: AtomicBool = AtomicBool::new(true);

pub(crate) fn set_on_device(on: bool) {
    ON_DEVICE.store(on, Ordering::Relaxed);
}

pub(crate) fn on_device() -> bool {
    ON_DEVICE.load(Ordering::Relaxed)
}
static PLAYOUT: Mutex<Option<Playout>> = Mutex::new(None);

fn audio_error(error: viso_audio::Error) -> Error {
    Error::Audio(error.to_string())
}

/// The app's sound is a call's while either stream is open.
fn as_call() {
    if let Err(error) = viso_audio::set_session(viso_audio::Session::Call) {
        log::debug!("viso-rtc: the call's sound session: {error}");
    }
}

/// Sends `mic` from the microphone, opening it for the first.
pub(crate) fn add_mic(mic: Mic) -> Result<()> {
    let mut capture = lock(&CAPTURE);
    if let Some(capture) = &*capture {
        lock(&capture.mics).push(mic);
        return Ok(());
    }
    as_call();
    let mics = Arc::new(Mutex::new(vec![mic]));
    let stop = Arc::new(AtomicBool::new(false));
    let rate = Arc::new(AtomicU32::new(RATE));
    let (mut producer, mut consumer) = ring(CAPTURED, 0.0f32);
    let thread = {
        let (mics, stop, rate) = (mics.clone(), stop.clone(), rate.clone());
        std::thread::Builder::new()
            .name("viso-rtc-audio".into())
            .spawn(move || {
                let mut samples = vec![0.0f32; BLOCK];
                while !stop.load(Ordering::Relaxed) {
                    std::thread::park_timeout(Duration::from_millis(20));
                    loop {
                        let n = consumer.pop_slice(&mut samples);
                        if n == 0 {
                            break;
                        }
                        let rate = rate.load(Ordering::Relaxed);
                        for mic in lock(&mics).iter_mut() {
                            mic.sender.push(&samples[..n], rate, &mut mic.send);
                        }
                    }
                }
            })
            .map_err(|e| Error::Audio(e.to_string()))?
    };
    let encoding = thread.thread().clone();
    let mut mono = vec![0.0f32; BLOCK];
    let config = viso_audio::Config {
        channels: Some(1),
        sample_rate: Some(RATE),
        echo_cancellation: true,
        ..viso_audio::Config::default()
    };
    let stream = viso_audio::capture(&config, move |captured| {
        rate.store(captured.sample_rate, Ordering::Relaxed);
        let channels = usize::from(captured.channels.max(1));
        for block in captured.samples.chunks(channels * BLOCK) {
            let frames = block.len() / channels;
            for (frame, out) in block.chunks_exact(channels).zip(&mut mono[..frames]) {
                *out = frame.iter().sum::<f32>() / channels as f32;
            }
            producer.push_slice(&mono[..frames]);
        }
        encoding.unpark();
    })
    .map_err(audio_error);
    let stream = match stream {
        Ok(stream) => stream,
        Err(error) => {
            stop.store(true, Ordering::Relaxed);
            thread.thread().unpark();
            let _ = thread.join();
            return Err(error);
        }
    };
    *capture = Some(Capture {
        _stream: stream,
        mics,
        stop,
        thread: Some(thread),
    });
    Ok(())
}

/// Stops sending the local track `key` from the microphone, closing it
/// after the last.
pub(crate) fn remove_mic(key: u64) {
    let mut capture = lock(&CAPTURE);
    let gone = match &*capture {
        Some(open) => {
            let mut mics = lock(&open.mics);
            mics.retain(|mic| mic.key != key);
            mics.is_empty()
        }
        None => false,
    };
    if gone {
        let closing = capture.take();
        drop(capture);
        drop(closing);
    }
}

/// Plays `player` on the device, opening it for the first; hands it back
/// where the device cannot.
pub(crate) fn play(key: u64, player: Player) -> std::result::Result<(), (Error, Box<Player>)> {
    let mut playout = lock(&PLAYOUT);
    if let Some(playout) = &*playout {
        lock(&playout.players).push((key, player));
        return Ok(());
    }
    as_call();
    // The player goes in once the stream is there, to be handed back
    // where it cannot be.
    let players: Arc<Mutex<Vec<(u64, Player)>>> = Arc::new(Mutex::new(Vec::with_capacity(4)));
    let mixing = players.clone();
    let mut mix = vec![0.0f32; MIX];
    let mut one = vec![0.0f32; MIX];
    let mut fifo: Vec<f32> = Vec::with_capacity(4 * BLOCK);
    let mut resampler = Resampler::new(RATE, RATE);
    let mut device_rate = RATE;
    let config = viso_audio::Config {
        sample_rate: Some(RATE),
        ..viso_audio::Config::default()
    };
    let stream = viso_audio::play(&config, move |frames| {
        if frames.sample_rate != device_rate {
            device_rate = frames.sample_rate;
            resampler = Resampler::new(RATE, device_rate);
            fifo.clear();
        }
        let channels = usize::from(frames.channels.max(1));
        let wanted = frames.samples.len() / channels;
        while fifo.len() < wanted {
            mix.fill(0.0);
            // A track being added or taken off meanwhile: this block plays
            // silent rather than wait.
            if let Ok(mut players) = mixing.try_lock() {
                let now = Instant::now();
                for (_, player) in players.iter_mut() {
                    player.pull(&mut one, now);
                    mix.iter_mut().zip(&one).for_each(|(m, x)| *m += x);
                }
            }
            if fifo.capacity() - fifo.len() < resampler.output_for(MIX) {
                break;
            }
            resampler.process(&mix, &mut fifo);
        }
        let ready = wanted.min(fifo.len());
        for (frame, x) in frames
            .samples
            .chunks_exact_mut(channels)
            .zip(&fifo[..ready])
        {
            frame.fill(x.clamp(-1.0, 1.0));
        }
        fifo.drain(..ready);
    });
    let stream = match stream {
        Ok(stream) => stream,
        Err(error) => return Err((audio_error(error), Box::new(player))),
    };
    lock(&players).push((key, player));
    *playout = Some(Playout {
        _stream: stream,
        players,
    });
    Ok(())
}

/// Takes the remote track `key` off the device, closing it after the
/// last; answers its player.
pub(crate) fn take(key: u64) -> Option<Player> {
    let mut playout = lock(&PLAYOUT);
    let open = playout.as_ref()?;
    let (player, gone) = {
        let mut players = lock(&open.players);
        let player = players
            .iter()
            .position(|(k, _)| *k == key)
            .map(|at| players.remove(at).1);
        (player, players.is_empty())
    };
    if gone {
        let closing = playout.take();
        drop(playout);
        drop(closing);
    }
    player
}
