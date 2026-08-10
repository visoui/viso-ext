//! Voices mixed into one output stream: sounds in memory, and files
//! decoded as they play.
//!
//! The realtime callback owns the voices; the app's threads reach them
//! through a bounded queue of commands, and the sounds the callback is done
//! with go back through another, to be let go off its thread: it never
//! locks, allocates or frees. A voice plays its sound at the stream's rate
//! (cubic interpolation where the rates differ or the voice is pitched),
//! glides to each new volume and pan, and fades out when stopped or paused
//! and in when resumed, so nothing clicks. The sum passes a limiter, so a
//! pile of voices compresses instead of clipping.
//!
//! A file played as it decodes has a thread of its own reading it ahead of
//! its voice ([`Feed`]), so a long piece of music never sits decoded in
//! memory; in the browser, which has no other thread, it is decoded whole
//! first.

use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use crate::feed::Feed;
use crate::ring::{Consumer, Producer, ring};
use crate::sound::Pcm;
use crate::{Config, Error, Format, Frames, Result, Sound, Stream};

/// The voices that play at once; past them, the least important and then
/// the oldest gives way.
pub const VOICES: usize = 64;
/// The commands that wait for the next block.
const COMMANDS: usize = 256;
/// How long a stopped or paused voice fades, in seconds.
const FADE: f32 = 0.005;
/// How quickly a voice reaches a new volume or pan, in seconds.
const GLIDE: f32 = 0.01;
/// How quickly the limiter lets go once the sum is quiet, in seconds.
const RELEASE: f32 = 0.2;
/// The channels of a file played as it decodes that are mixed.
const FEED_CHANNELS: usize = 8;
/// What a slot publishes for a length not known.
const UNKNOWN: u64 = u64::MAX;

/// How much a voice matters when every slot is taken.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Priority {
    /// Ambience, gone first.
    Low,
    #[default]
    Normal,
    /// What must be heard.
    High,
}

/// How a voice plays.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Playback {
    /// Its loudness: 1 as the sound is.
    pub volume: f32,
    /// Where it sits between the speakers: -1 left, 0 between, 1 right.
    pub pan: f32,
    /// Its speed, which shifts its pitch with it: 2 an octave up.
    pub rate: f32,
    /// Whether it plays again from the start when it ends.
    pub looping: bool,
    pub priority: Priority,
}

impl Default for Playback {
    fn default() -> Self {
        Playback {
            volume: 1.0,
            pan: 0.0,
            rate: 1.0,
            looping: false,
            priority: Priority::Normal,
        }
    }
}

/// A voice the mixer started; it names nothing once the voice ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct VoiceId(u32);

/// What a voice plays.
enum Source {
    Memory(Arc<Pcm>),
    #[cfg_attr(all(target_arch = "wasm32", target_os = "unknown"), allow(dead_code))]
    Feed(Arc<Feed>),
}

enum Command {
    Play {
        id: u32,
        source: Source,
        playback: Playback,
    },
    Volume(u32, f32),
    Pan(u32, f32),
    Rate(u32, f32),
    Looping(u32, bool),
    Paused(u32, bool),
    Seek(u32, f64),
    Stop(u32),
    StopAll,
    Master(f32),
}

/// What a slot tells the app's threads of its voice.
struct Slot {
    /// Its voice, 0 where none plays.
    id: AtomicU32,
    /// Where it plays and how long it is, in microseconds of its sound.
    position: AtomicU64,
    duration: AtomicU64,
}

fn slots() -> Arc<[Slot]> {
    (0..VOICES)
        .map(|_| Slot {
            id: AtomicU32::new(0),
            position: AtomicU64::new(0),
            duration: AtomicU64::new(UNKNOWN),
        })
        .collect()
}

/// The voices whose files could not be read that are remembered.
const FAILURES: usize = 16;

/// What the app's threads hold of the mixer.
struct Control {
    commands: Producer<Command>,
    retired: Consumer<Source>,
    next: u32,
    /// Why the latest voices that could not play did not.
    failed: Vec<(u32, Error)>,
}

impl Control {
    /// Lets go the sounds the callback is done with.
    fn collect(&mut self) {
        while let Some(source) = self.retired.pop() {
            if let Source::Feed(feed) = source {
                feed.finish();
            }
        }
    }

    fn send(&mut self, command: Command) -> bool {
        self.collect();
        match self.commands.push(command) {
            Ok(()) => true,
            Err(Command::Play {
                source: Source::Feed(feed),
                ..
            }) => {
                feed.finish();
                false
            }
            Err(_) => false,
        }
    }

    fn fail(&mut self, id: u32, error: Error) {
        if self.failed.len() == FAILURES {
            self.failed.remove(0);
        }
        self.failed.push((id, error));
    }

    fn id(&mut self) -> u32 {
        let id = self.next;
        self.next = self.next.wrapping_add(1).max(1);
        id
    }
}

fn lock(control: &Mutex<Control>) -> MutexGuard<'_, Control> {
    control.lock().unwrap_or_else(|e| e.into_inner())
}

/// Sounds played as voices into one output stream.
pub struct Mixer {
    stream: Stream,
    control: Arc<Mutex<Control>>,
    slots: Arc<[Slot]>,
}

impl Mixer {
    /// A mixer playing to the device `config` chooses.
    pub fn new(config: &Config) -> Result<Mixer> {
        let (commands, incoming) = ring(COMMANDS);
        // Every sound the callback holds came through a command or sits in a
        // voice, and the app's side lets the returned ones go before each
        // command: this never fills.
        let (retire, retired) = ring(COMMANDS + VOICES);
        let slots = slots();
        let mut engine = Engine::new(incoming, retire, Arc::clone(&slots));
        let stream = crate::play(config, move |frames| engine.render(frames))?;
        Ok(Mixer {
            stream,
            control: Arc::new(Mutex::new(Control {
                commands,
                retired,
                next: 1,
                failed: Vec::new(),
            })),
            slots,
        })
    }

    fn control(&self) -> MutexGuard<'_, Control> {
        lock(&self.control)
    }

    /// Plays `sound` as a new voice. When every slot holds a voice that
    /// matters more, or too much is asked at once, it does not play:
    /// [`is_playing`](Self::is_playing) says so.
    pub fn play(&self, sound: &Sound, playback: Playback) -> VoiceId {
        let mut control = self.control();
        let id = control.id();
        control.send(Command::Play {
            id,
            source: Source::Memory(Arc::clone(&sound.pcm)),
            playback,
        });
        VoiceId(id)
    }

    /// Plays a whole file's bytes as a new voice, decoding them as it
    /// plays: for music and long sounds, which would take much memory
    /// decoded whole. It reads what [`Sound::decode`] does, opened off the
    /// calling thread; its voice starts once enough is decoded to play on
    /// without a stutter. In the browser it is decoded whole first, and
    /// starts then. A file that cannot be read never plays:
    /// [`failure`](Self::failure) says why.
    pub fn play_encoded(&self, bytes: impl Into<Arc<[u8]>>, playback: Playback) -> VoiceId {
        let bytes = bytes.into();
        let id = self.control().id();
        let control = Arc::clone(&self.control);
        #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
        Sound::load(bytes, move |sound| match sound {
            Ok(sound) => {
                lock(&control).send(Command::Play {
                    id,
                    source: Source::Memory(sound.pcm),
                    playback,
                });
            }
            Err(error) => lock(&control).fail(id, error),
        });
        #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
        {
            let ready = move |feed: Result<Arc<Feed>>| match feed {
                Ok(feed) => {
                    lock(&control).send(Command::Play {
                        id,
                        source: Source::Feed(feed),
                        playback,
                    });
                }
                Err(error) => lock(&control).fail(id, error),
            };
            if let Err(error) = Feed::open(bytes, playback.looping, ready) {
                let error = Error::Platform(format!("no thread to decode on: {error}"));
                self.control().fail(id, error);
            }
        }
        VoiceId(id)
    }

    /// Why the voice never played, where its file could not be read: for
    /// the latest few.
    pub fn failure(&self, voice: VoiceId) -> Option<Error> {
        let control = self.control();
        let (_, error) = control.failed.iter().find(|(id, _)| *id == voice.0)?;
        Some(error.clone())
    }

    /// Glides the voice to `volume`.
    pub fn set_volume(&self, voice: VoiceId, volume: f32) {
        self.control().send(Command::Volume(voice.0, volume));
    }

    /// Glides the voice to `pan`.
    pub fn set_pan(&self, voice: VoiceId, pan: f32) {
        self.control().send(Command::Pan(voice.0, pan));
    }

    /// Plays the voice on at `rate`.
    pub fn set_rate(&self, voice: VoiceId, rate: f32) {
        self.control().send(Command::Rate(voice.0, rate));
    }

    /// Whether the voice plays again from the start when it ends.
    pub fn set_looping(&self, voice: VoiceId, looping: bool) {
        self.control().send(Command::Looping(voice.0, looping));
    }

    /// Fades the voice out and holds it where it is, or fades it back in.
    pub fn set_paused(&self, voice: VoiceId, paused: bool) {
        self.control().send(Command::Paused(voice.0, paused));
    }

    /// Plays the voice on from `time` into its sound, fading across. A file
    /// decoded as it plays lands on the frame, but for MP3 on Android, whose
    /// decoder seeks by an estimate, near it.
    pub fn seek(&self, voice: VoiceId, time: Duration) {
        self.control()
            .send(Command::Seek(voice.0, time.as_secs_f64()));
    }

    /// Fades the voice out and ends it.
    pub fn stop(&self, voice: VoiceId) {
        self.control().send(Command::Stop(voice.0));
    }

    /// Fades every voice out.
    pub fn stop_all(&self) {
        self.control().send(Command::StopAll);
    }

    /// Glides everything the mixer plays to `volume`.
    pub fn set_volume_all(&self, volume: f32) {
        self.control().send(Command::Master(volume));
    }

    fn slot(&self, voice: VoiceId) -> Option<&Slot> {
        self.slots
            .iter()
            .find(|slot| slot.id.load(Ordering::Acquire) == voice.0)
    }

    /// Whether the voice still plays, paused or not: it may not have
    /// started yet, until the next block.
    pub fn is_playing(&self, voice: VoiceId) -> bool {
        self.slot(voice).is_some()
    }

    /// Where the voice is in its sound, while it plays.
    pub fn position(&self, voice: VoiceId) -> Option<Duration> {
        let micros = self.slot(voice)?.position.load(Ordering::Relaxed);
        Some(Duration::from_micros(micros))
    }

    /// How long the voice's sound is, where that is known.
    pub fn duration(&self, voice: VoiceId) -> Option<Duration> {
        let micros = self.slot(voice)?.duration.load(Ordering::Relaxed);
        (micros != UNKNOWN).then(|| Duration::from_micros(micros))
    }

    /// The voices playing now.
    pub fn voices(&self) -> usize {
        self.slots
            .iter()
            .filter(|slot| slot.id.load(Ordering::Relaxed) != 0)
            .count()
    }

    /// What the stream plays in.
    pub fn format(&self) -> Format {
        self.stream.format()
    }

    /// Stops the stream, keeping the voices where they are.
    pub fn pause(&self) {
        self.stream.pause();
    }

    pub fn resume(&self) {
        self.stream.resume();
    }

    /// Why the stream stopped, if it did.
    pub fn error(&self) -> Option<Error> {
        self.stream.error()
    }
}

impl std::fmt::Debug for Mixer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Mixer")
            .field("stream", &self.stream)
            .field("voices", &self.voices())
            .finish()
    }
}

/// Where a voice of a file decoded as it plays is: the four frames around
/// it, for the interpolation.
struct Window {
    frames: [[f32; FEED_CHANNELS]; 4],
    /// Between the second and third frames.
    t: f64,
    /// Frames taken from the feed since the last seek.
    taken: u64,
    /// Where the last seek went, in frames.
    base: u64,
    /// Silent frames past the end shifted in.
    past_end: u8,
    /// The seek waited on, until the feed answers it.
    seeking: Option<u32>,
    primed: bool,
}

struct Voice {
    id: u32,
    source: Source,
    /// Where it plays in a sound in memory, in frames.
    position: f64,
    window: Window,
    rate: f32,
    looping: bool,
    priority: Priority,
    /// When it started, against the other voices.
    age: u64,
    volume: f32,
    pan: f32,
    /// Where volume and pan are on their glide.
    volume_now: f32,
    pan_now: f32,
    /// 1 while it plays; down to 0 once stopped or paused.
    fade: f32,
    paused: bool,
    stopping: bool,
    /// The frame it goes to once faded out.
    seek: Option<u64>,
}

impl Voice {
    fn sample_rate(&self) -> u32 {
        match &self.source {
            Source::Memory(pcm) => pcm.sample_rate,
            Source::Feed(feed) => feed.sample_rate,
        }
    }

    fn length(&self) -> Option<u64> {
        match &self.source {
            Source::Memory(pcm) => Some(pcm.frames() as u64),
            Source::Feed(feed) => feed.frames,
        }
    }

    /// Where it is, in frames of its sound.
    fn frame(&self) -> f64 {
        match &self.source {
            Source::Memory(_) => self.position,
            Source::Feed(_) => {
                let w = &self.window;
                // The second frame of the window is the one played from.
                let at = w.base as f64 + w.taken.saturating_sub(3) as f64 + w.t;
                match self.length() {
                    Some(length) if self.looping && length > 0 => at % length as f64,
                    _ => at,
                }
            }
        }
    }
}

/// The mixer's side on the realtime thread.
struct Engine {
    voices: Box<[Option<Voice>]>,
    slots: Arc<[Slot]>,
    commands: Consumer<Command>,
    retire: Producer<Source>,
    clock: u64,
    master: f32,
    master_now: f32,
    /// The limiter's gain.
    limit: f32,
}

/// The coefficient a one-pole glide of `seconds` takes each frame at `rate`.
fn glide(seconds: f32, rate: u32) -> f32 {
    1.0 - (-1.0 / (seconds * rate as f32).max(1.0)).exp()
}

/// The point between `b` and `c` at `t`, through `a` and `d` too.
pub(crate) fn hermite(a: f32, b: f32, c: f32, d: f32, t: f32) -> f32 {
    let c1 = 0.5 * (c - a);
    let c2 = a - 2.5 * b + 2.0 * c - 0.5 * d;
    let c3 = 0.5 * (d - a) + 1.5 * (b - c);
    ((c3 * t + c2) * t + c1) * t + b
}

fn micros(frames: f64, rate: u32) -> u64 {
    (frames.max(0.0) * 1_000_000.0 / f64::from(rate.max(1))) as u64
}

impl Engine {
    fn new(commands: Consumer<Command>, retire: Producer<Source>, slots: Arc<[Slot]>) -> Engine {
        Engine {
            voices: (0..VOICES).map(|_| None).collect(),
            slots,
            commands,
            retire,
            clock: 0,
            master: 1.0,
            master_now: 1.0,
            limit: 1.0,
        }
    }

    /// Hands a sound back to be let go off this thread; a feed's thread is
    /// told to stop at once.
    fn retire(&mut self, source: Source) {
        if let Source::Feed(feed) = &source {
            feed.finish();
        }
        // Never full: see `Mixer::new`. Were it, the sound would be let go
        // here, which is still correct.
        let _ = self.retire.push(source);
    }

    fn end(&mut self, slot: usize) {
        if let Some(voice) = self.voices[slot].take() {
            self.slots[slot].id.store(0, Ordering::Release);
            self.retire(voice.source);
        }
    }

    fn voice(&mut self, id: u32) -> Option<&mut Voice> {
        self.voices
            .iter_mut()
            .flatten()
            .find(|voice| voice.id == id)
    }

    /// A slot for a voice of `priority`: a free one, else the least
    /// important and oldest that does not matter more.
    fn slot_for(&mut self, priority: Priority) -> Option<usize> {
        if let Some(free) = self.voices.iter().position(Option::is_none) {
            return Some(free);
        }
        let (slot, _) = self
            .voices
            .iter()
            .enumerate()
            .filter_map(|(slot, voice)| Some((slot, voice.as_ref()?)))
            .filter(|(_, voice)| voice.priority <= priority)
            .min_by_key(|(_, voice)| (voice.priority, !voice.stopping, voice.age))?;
        self.end(slot);
        Some(slot)
    }

    fn apply(&mut self, command: Command) {
        match command {
            Command::Play {
                id,
                source,
                playback,
            } => {
                let Some(slot) = self.slot_for(playback.priority) else {
                    return self.retire(source);
                };
                self.clock += 1;
                let volume = playback.volume.max(0.0);
                let pan = playback.pan.clamp(-1.0, 1.0);
                let voice = Voice {
                    id,
                    source,
                    position: 0.0,
                    window: Window {
                        frames: [[0.0; FEED_CHANNELS]; 4],
                        t: 0.0,
                        taken: 0,
                        base: 0,
                        past_end: 0,
                        seeking: None,
                        primed: false,
                    },
                    rate: playback.rate.clamp(1.0 / 64.0, 64.0),
                    looping: playback.looping,
                    priority: playback.priority,
                    age: self.clock,
                    volume,
                    pan,
                    volume_now: volume,
                    pan_now: pan,
                    fade: 1.0,
                    paused: false,
                    stopping: false,
                    seek: None,
                };
                let duration = voice
                    .length()
                    .map_or(UNKNOWN, |n| micros(n as f64, voice.sample_rate()));
                let slots = &self.slots[slot];
                slots.position.store(0, Ordering::Relaxed);
                slots.duration.store(duration, Ordering::Relaxed);
                slots.id.store(id, Ordering::Release);
                self.voices[slot] = Some(voice);
            }
            Command::Volume(id, volume) => {
                if let Some(voice) = self.voice(id) {
                    voice.volume = volume.max(0.0);
                }
            }
            Command::Pan(id, pan) => {
                if let Some(voice) = self.voice(id) {
                    voice.pan = pan.clamp(-1.0, 1.0);
                }
            }
            Command::Rate(id, rate) => {
                if let Some(voice) = self.voice(id) {
                    voice.rate = rate.clamp(1.0 / 64.0, 64.0);
                }
            }
            Command::Looping(id, looping) => {
                if let Some(voice) = self.voice(id) {
                    voice.looping = looping;
                    if let Source::Feed(feed) = &voice.source {
                        feed.set_looping(looping);
                    }
                }
            }
            Command::Paused(id, paused) => {
                if let Some(voice) = self.voice(id) {
                    voice.paused = paused;
                }
            }
            Command::Seek(id, seconds) => {
                if let Some(voice) = self.voice(id) {
                    voice.seek = Some((seconds.max(0.0) * f64::from(voice.sample_rate())) as u64);
                }
            }
            Command::Stop(id) => {
                if let Some(voice) = self.voice(id) {
                    voice.stopping = true;
                }
            }
            Command::StopAll => {
                for voice in self.voices.iter_mut().flatten() {
                    voice.stopping = true;
                }
            }
            Command::Master(volume) => self.master = volume.max(0.0),
        }
    }

    fn render(&mut self, frames: Frames<'_>) {
        while let Some(command) = self.commands.pop() {
            self.apply(command);
        }
        let channels = usize::from(frames.channels.max(1));
        let rate = frames.sample_rate.max(1);
        let out = frames.samples;
        let smooth = glide(GLIDE, rate);
        let fade_step = 1.0 / (FADE * rate as f32).max(1.0);
        for slot in 0..self.voices.len() {
            let Some(voice) = self.voices[slot].as_mut() else {
                continue;
            };
            if voice.fade == 0.0
                && let Some(frame) = voice.seek.take()
            {
                go_to(voice, frame);
            }
            let ended = match voice.source {
                Source::Memory(_) => mix_memory(voice, out, channels, rate, smooth, fade_step),
                Source::Feed(_) => mix_feed(voice, out, channels, rate, smooth, fade_step),
            };
            if ended {
                self.end(slot);
            } else {
                let at = micros(voice.frame(), voice.sample_rate());
                self.slots[slot].position.store(at, Ordering::Relaxed);
            }
        }
        self.finish(out, smooth, glide(RELEASE, rate));
    }

    /// Scales the sum by the overall volume and the limiter.
    fn finish(&mut self, out: &mut [f32], smooth: f32, release: f32) {
        let mut peak = 0.0f32;
        for sample in out.iter_mut() {
            self.master_now += (self.master - self.master_now) * smooth;
            *sample *= self.master_now;
            if sample.is_finite() {
                peak = peak.max(sample.abs());
            } else {
                *sample = 0.0;
            }
        }
        let wanted = if peak > 1.0 { 1.0 / peak } else { 1.0 };
        let from = self.limit;
        if wanted < from {
            // Down at once, for the whole block, so none of it clips.
            self.limit = wanted;
            for sample in out.iter_mut() {
                *sample = (*sample * wanted).clamp(-1.0, 1.0);
            }
            return;
        }
        // Up slowly, over blocks.
        let to = from + (wanted - from) * (1.0 - (1.0 - release).powi(out.len() as i32));
        self.limit = to;
        if from == 1.0 && to == 1.0 {
            return;
        }
        let step = (to - from) / out.len().max(1) as f32;
        let mut gain = from;
        for sample in out.iter_mut() {
            gain += step;
            *sample = (*sample * gain).clamp(-1.0, 1.0);
        }
    }
}

/// Moves a faded-out voice to `frame`.
fn go_to(voice: &mut Voice, frame: u64) {
    let frame = match voice.length() {
        Some(length) if voice.looping && length > 0 => frame % length,
        _ => frame,
    };
    match &voice.source {
        Source::Memory(_) => voice.position = frame as f64,
        Source::Feed(feed) => {
            let w = &mut voice.window;
            w.seeking = Some(feed.seek(frame));
            w.base = frame;
            w.taken = 0;
            w.t = 0.0;
            w.past_end = 0;
            w.primed = false;
        }
    }
}

/// Moves the voice's glides and fade on a frame; its gain then, or `None`
/// once a stop has faded out. A voice paused, or about to seek, fades out
/// and then has gain 0.
fn step_gain(voice: &mut Voice, smooth: f32, fade_step: f32) -> Option<f32> {
    if voice.stopping || voice.paused || voice.seek.is_some() {
        voice.fade = (voice.fade - fade_step).max(0.0);
        if voice.fade == 0.0 && voice.stopping {
            return None;
        }
    } else {
        voice.fade = (voice.fade + fade_step).min(1.0);
    }
    voice.volume_now += (voice.volume - voice.volume_now) * smooth;
    voice.pan_now += (voice.pan - voice.pan_now) * smooth;
    Some(voice.volume_now * voice.fade)
}

/// Adds a frame of `source` channels, read through `read`, into `frame` of
/// the stream's channels.
fn route(frame: &mut [f32], source: usize, read: impl Fn(usize) -> f32, gain: f32, pan: f32) {
    match (source, frame.len()) {
        (1, 1) => frame[0] += read(0) * gain,
        (1, _) => {
            // Equal power: as loud wherever it sits.
            let angle = (pan + 1.0) * std::f32::consts::FRAC_PI_4;
            let s = read(0) * gain;
            frame[0] += s * angle.cos();
            frame[1] += s * angle.sin();
        }
        (_, 1) => frame[0] += (read(0) + read(1)) * 0.5 * gain,
        (2, _) => {
            // Balance: the far side quietens.
            frame[0] += read(0) * gain * (1.0 - pan.max(0.0));
            frame[1] += read(1) * gain * (1.0 + pan.min(0.0));
        }
        _ => {
            for (c, out) in frame.iter_mut().enumerate().take(source) {
                *out += read(c) * gain;
            }
        }
    }
}

/// Adds a voice of a sound in memory into `out`; whether it ended.
fn mix_memory(
    voice: &mut Voice,
    out: &mut [f32],
    channels: usize,
    rate: u32,
    smooth: f32,
    fade_step: f32,
) -> bool {
    let Source::Memory(pcm) = &voice.source else {
        return true;
    };
    let pcm = Arc::clone(pcm);
    let source = usize::from(pcm.channels);
    let length = pcm.frames();
    if length == 0 {
        return true;
    }
    let samples = &pcm.samples;
    let step = f64::from(voice.rate) * f64::from(pcm.sample_rate) / f64::from(rate);
    for frame in out.chunks_exact_mut(channels) {
        if voice.position >= length as f64 {
            if !voice.looping {
                return true;
            }
            voice.position %= length as f64;
        }
        let Some(gain) = step_gain(voice, smooth, fade_step) else {
            return true;
        };
        if voice.fade == 0.0 {
            // Paused and faded out: held where it is.
            continue;
        }
        let looping = voice.looping;
        let at = |i: isize, c: usize| -> f32 {
            let i = if looping {
                i.rem_euclid(length as isize) as usize
            } else if i < 0 || i as usize >= length {
                return 0.0;
            } else {
                i as usize
            };
            samples[i * source + c]
        };
        let whole = voice.position.floor();
        let i = whole as isize;
        let t = (voice.position - whole) as f32;
        let exact = t == 0.0;
        let read = |c: usize| {
            if exact {
                samples[i as usize * source + c]
            } else {
                hermite(at(i - 1, c), at(i, c), at(i + 1, c), at(i + 2, c), t)
            }
        };
        route(frame, source, read, gain, voice.pan_now);
        voice.position += step;
    }
    false
}

/// Adds a voice of a file decoded as it plays into `out`; whether it
/// ended. Short of decoded frames it holds where it is, silent.
fn mix_feed(
    voice: &mut Voice,
    out: &mut [f32],
    channels: usize,
    rate: u32,
    smooth: f32,
    fade_step: f32,
) -> bool {
    let Source::Feed(feed) = &voice.source else {
        return true;
    };
    let feed = Arc::clone(feed);
    let source = usize::from(feed.channels).min(FEED_CHANNELS);
    if let Some(seeks) = voice.window.seeking {
        if !feed.sought(seeks) {
            return voice.stopping;
        }
        voice.window.seeking = None;
    }
    let w = &mut voice.window;
    if !w.primed {
        if !feed.ready() {
            return voice.stopping;
        }
        // The frame before the start is silent; the next three are taken.
        w.frames[0] = [0.0; FEED_CHANNELS];
        while w.taken < 3 {
            let at = (w.taken + 1) as usize;
            if !feed.pop(&mut w.frames[at]) {
                if feed.drained() {
                    return true;
                }
                return voice.stopping;
            }
            w.taken += 1;
        }
        w.primed = true;
    }
    let step = f64::from(voice.rate) * f64::from(feed.sample_rate) / f64::from(rate);
    for frame in out.chunks_exact_mut(channels) {
        let Some(gain) = step_gain(voice, smooth, fade_step) else {
            return true;
        };
        if voice.fade == 0.0 {
            continue;
        }
        let w = &voice.window;
        let t = w.t as f32;
        let read = |c: usize| {
            hermite(
                w.frames[0][c],
                w.frames[1][c],
                w.frames[2][c],
                w.frames[3][c],
                t,
            )
        };
        route(frame, source, read, gain, voice.pan_now);
        let w = &mut voice.window;
        w.t += step;
        while w.t >= 1.0 {
            let mut next = [0.0; FEED_CHANNELS];
            if !feed.pop(&mut next) {
                if !feed.drained() {
                    // Not decoded yet: hold here until it is.
                    w.t = w.t.min(1.0 - f64::EPSILON);
                    return false;
                }
                w.past_end += 1;
                if w.past_end >= 2 {
                    return true;
                }
            }
            w.frames.rotate_left(1);
            w.frames[3] = next;
            w.taken += 1;
            w.t -= 1.0;
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::decode::Decode;

    struct Rig {
        engine: Engine,
        commands: Producer<Command>,
        retired: Consumer<Source>,
        next: u32,
    }

    impl Rig {
        fn new() -> Rig {
            let (commands, incoming) = ring(COMMANDS);
            let (retire, retired) = ring(COMMANDS + VOICES);
            Rig {
                engine: Engine::new(incoming, retire, slots()),
                commands,
                retired,
                next: 1,
            }
        }

        fn start(&mut self, source: Source, playback: Playback) -> u32 {
            let id = self.next;
            self.next += 1;
            let play = Command::Play {
                id,
                source,
                playback,
            };
            assert!(self.commands.push(play).is_ok());
            id
        }

        fn play(&mut self, sound: &Sound, playback: Playback) -> u32 {
            self.start(Source::Memory(Arc::clone(&sound.pcm)), playback)
        }

        fn send(&mut self, command: Command) {
            assert!(self.commands.push(command).is_ok());
        }

        fn render(&mut self, frames: usize, channels: u16, rate: u32) -> Vec<f32> {
            let mut out = vec![0.0; frames * usize::from(channels)];
            self.engine.render(Frames {
                samples: &mut out,
                channels,
                sample_rate: rate,
                position: 0,
            });
            out
        }

        fn slot(&self, id: u32) -> Option<&Slot> {
            self.engine
                .slots
                .iter()
                .find(|s| s.id.load(Ordering::Relaxed) == id)
        }

        fn playing(&self, id: u32) -> bool {
            self.slot(id).is_some()
        }

        fn position(&self, id: u32) -> u64 {
            self.slot(id)
                .map_or(0, |s| s.position.load(Ordering::Relaxed))
        }
    }

    fn tone(frames: usize, rate: u32) -> Sound {
        let samples: Vec<f32> = (0..frames)
            .map(|i| (i as f32 * 440.0 * std::f32::consts::TAU / rate as f32).sin() * 0.5)
            .collect();
        Sound::from_samples(samples, 1, rate)
    }

    /// A decoder reading a sound in memory, a few frames at a time.
    struct Slow {
        sound: Sound,
        at: usize,
    }

    impl Decode for Slow {
        fn channels(&self) -> u16 {
            self.sound.channels()
        }

        fn sample_rate(&self) -> u32 {
            self.sound.sample_rate()
        }

        fn frames(&self) -> Option<u64> {
            Some(self.sound.frames() as u64)
        }

        fn read(&mut self, out: &mut Vec<f32>, frames: usize) -> Result<usize> {
            let n = frames.min(300).min(self.sound.frames() - self.at);
            let ch = usize::from(self.sound.channels());
            out.extend_from_slice(&self.sound.samples()[self.at * ch..(self.at + n) * ch]);
            self.at += n;
            Ok(n)
        }

        fn seek(&mut self, frame: u64) -> Result<()> {
            self.at = (frame as usize).min(self.sound.frames());
            Ok(())
        }
    }

    fn feed(sound: &Sound, looping: bool) -> Arc<Feed> {
        let decoder = Slow {
            sound: sound.clone(),
            at: 0,
        };
        Feed::start(Box::new(decoder), looping).unwrap()
    }

    /// Renders until `done` or two seconds of blocks, letting the feed's
    /// thread run between blocks; all that was rendered.
    fn render_until(rig: &mut Rig, done: impl Fn(&Rig) -> bool) -> Vec<f32> {
        let mut all = Vec::new();
        for _ in 0..400 {
            all.extend(rig.render(256, 1, 48_000));
            if done(rig) {
                break;
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        all
    }

    #[test]
    fn a_one_shot_plays_once_and_lets_its_sound_go() {
        let sound = tone(1000, 48_000);
        let mut rig = Rig::new();
        let id = rig.play(&sound, Playback::default());
        let out = rig.render(800, 2, 48_000);
        assert!(rig.playing(id));
        // Mono at the middle, equal power: each side at cos 45°.
        let want = sound.samples()[100] * std::f32::consts::FRAC_1_SQRT_2;
        assert!((out[200] - want).abs() < 1e-5);
        rig.render(800, 2, 48_000);
        assert!(!rig.playing(id));
        assert!(rig.retired.pop().is_some());
        assert_eq!(Arc::strong_count(&sound.pcm), 1);
    }

    #[test]
    fn a_rate_twice_as_high_plays_in_half_the_time() {
        let sound = tone(48_000, 48_000);
        let mut rig = Rig::new();
        let fast = Playback {
            rate: 2.0,
            ..Default::default()
        };
        let id = rig.play(&sound, fast);
        rig.render(23_000, 1, 48_000);
        assert!(rig.playing(id));
        rig.render(2_000, 1, 48_000);
        assert!(!rig.playing(id));
        // At 24 kHz to a 48 kHz stream, it lasts twice as long.
        let slow = Sound::from_samples(sound.samples().to_vec(), 1, 24_000);
        let id = rig.play(&slow, Playback::default());
        rig.render(95_000, 1, 48_000);
        assert!(rig.playing(id));
        rig.render(2_000, 1, 48_000);
        assert!(!rig.playing(id));
    }

    #[test]
    fn interpolation_follows_the_waveform() {
        let sound = tone(4_800, 24_000);
        let mut rig = Rig::new();
        rig.play(&sound, Playback::default());
        let out = rig.render(4_000, 1, 48_000);
        for (i, got) in out.iter().enumerate().skip(4).take(3_000) {
            let want = (i as f32 * 0.5 * 440.0 * std::f32::consts::TAU / 24_000.0).sin() * 0.5;
            assert!((got - want).abs() < 2e-3, "frame {i}: {got} for {want}");
        }
    }

    #[test]
    fn stopping_fades_and_volume_glides() {
        let sound = Sound::from_samples(vec![0.5; 48_000], 1, 48_000);
        let mut rig = Rig::new();
        let id = rig.play(&sound, Playback::default());
        rig.render(100, 1, 48_000);
        rig.send(Command::Volume(id, 0.0));
        let out = rig.render(2_000, 1, 48_000);
        for pair in out.windows(2) {
            assert!(pair[1] <= pair[0] + 1e-6 && pair[0] - pair[1] < 0.01);
        }
        rig.send(Command::Volume(id, 1.0));
        rig.render(4_000, 1, 48_000);
        rig.send(Command::Stop(id));
        let out = rig.render(400, 1, 48_000);
        assert!(out[0] > 0.45 && out[100] < 0.45 && out[300] == 0.0);
        for pair in out.windows(2) {
            assert!((pair[0] - pair[1]).abs() < 0.01);
        }
        assert!(!rig.playing(id));
    }

    #[test]
    fn pausing_holds_the_place_and_seeking_moves_it() {
        let ramp: Vec<f32> = (0..48_000).map(|i| i as f32 / 48_000.0).collect();
        let sound = Sound::from_samples(ramp, 1, 48_000);
        let mut rig = Rig::new();
        let id = rig.play(&sound, Playback::default());
        rig.render(4_800, 1, 48_000);
        rig.send(Command::Paused(id, true));
        rig.render(4_800, 1, 48_000);
        let held = rig.position(id);
        let out = rig.render(4_800, 1, 48_000);
        assert!(out.iter().all(|&s| s == 0.0));
        assert_eq!(rig.position(id), held);
        // The fade out took 5 ms past the pause.
        assert!((100_000..106_000).contains(&held), "{held} µs");
        rig.send(Command::Paused(id, false));
        rig.send(Command::Seek(id, 0.5));
        let out = rig.render(480, 1, 48_000);
        assert!((out[479] - 0.51).abs() < 0.01, "{}", out[479]);
        let duration = rig.slot(id).unwrap().duration.load(Ordering::Relaxed);
        assert_eq!(duration, 1_000_000);
    }

    #[test]
    fn a_loop_goes_round_until_stopped() {
        let sound = tone(1_000, 48_000);
        let mut rig = Rig::new();
        let looping = Playback {
            looping: true,
            ..Default::default()
        };
        let id = rig.play(&sound, looping);
        let out = rig.render(3_500, 1, 48_000);
        assert!(rig.playing(id));
        assert!((out[2_100] - sound.samples()[100]).abs() < 1e-5);
        rig.send(Command::Stop(id));
        rig.render(1_000, 1, 48_000);
        assert!(!rig.playing(id));
    }

    #[test]
    fn stealing_spares_what_matters_more() {
        let sound = tone(48_000, 48_000);
        let mut rig = Rig::new();
        let at = |priority| Playback {
            priority,
            ..Default::default()
        };
        let high: Vec<u32> = (0..VOICES)
            .map(|_| rig.play(&sound, at(Priority::High)))
            .collect();
        rig.render(10, 1, 48_000);
        let low = rig.play(&sound, at(Priority::Low));
        rig.render(10, 1, 48_000);
        assert!(!rig.playing(low));
        assert!(high.iter().all(|&id| rig.playing(id)));
        let urgent = rig.play(&sound, at(Priority::High));
        rig.render(10, 1, 48_000);
        assert!(rig.playing(urgent));
        // The oldest went.
        assert!(!rig.playing(high[0]));
        assert!(high[1..].iter().all(|&id| rig.playing(id)));
    }

    #[test]
    fn the_sum_never_clips() {
        let sound = Sound::from_samples(vec![0.9; 4_800], 1, 48_000);
        let mut rig = Rig::new();
        for _ in 0..16 {
            rig.play(&sound, Playback::default());
        }
        let out = rig.render(1_024, 2, 48_000);
        assert!(out.iter().all(|s| s.is_finite() && s.abs() <= 1.0));
        assert!(out.iter().any(|s| s.abs() > 0.9));
    }

    #[test]
    fn stereo_balances_and_folds_to_mono() {
        let sound = Sound::from_samples([0.4, 0.2].repeat(100), 2, 48_000);
        let mut rig = Rig::new();
        let right = Playback {
            pan: 1.0,
            ..Default::default()
        };
        rig.play(&sound, right);
        let out = rig.render(10, 2, 48_000);
        assert_eq!((out[0], out[1]), (0.0, 0.2));
        let mut rig = Rig::new();
        rig.play(&sound, Playback::default());
        let out = rig.render(10, 1, 48_000);
        assert!((out[5] - 0.3).abs() < 1e-6);
    }

    #[test]
    fn a_feed_plays_all_of_its_sound_in_order() {
        let sound = tone(12_000, 48_000);
        let mut rig = Rig::new();
        let id = rig.start(Source::Feed(feed(&sound, false)), Playback::default());
        let out = render_until(&mut rig, |rig| !rig.playing(id));
        assert!(!rig.playing(id));
        // Silent while the first frames decode, then the sound, whole.
        let start = out.iter().position(|&s| s != 0.0).unwrap();
        let at = sound.samples().iter().position(|&s| s != 0.0).unwrap();
        let played = &out[start..start + 11_000];
        for (i, (got, want)) in played.iter().zip(&sound.samples()[at..]).enumerate() {
            assert!((got - want).abs() < 1e-5, "frame {i}: {got} for {want}");
        }
        assert!(matches!(rig.retired.pop(), Some(Source::Feed(_))));
    }

    #[test]
    fn a_feed_loops_seeks_and_resamples() {
        let sound = tone(2_400, 24_000);
        let mut rig = Rig::new();
        let looping = Playback {
            looping: true,
            ..Default::default()
        };
        let id = rig.start(Source::Feed(feed(&sound, true)), looping);
        // Round the end of a loop, which is 100 ms long.
        render_until(&mut rig, |rig| rig.position(id) > 80_000);
        render_until(&mut rig, |rig| rig.position(id) < 20_000);
        assert!(rig.playing(id), "a loop ended");
        rig.send(Command::Seek(id, 0.05));
        render_until(&mut rig, |rig| (52_000..62_000).contains(&rig.position(id)));
        let at = rig.position(id);
        assert!((52_000..62_000).contains(&at), "after the seek at {at} µs");
        // Upsampled twice, the waveform still follows the tone.
        let block = rig.render(480, 1, 48_000);
        let rising = block
            .windows(2)
            .filter(|p| p[0] < 0.0 && p[1] >= 0.0)
            .count();
        assert!(
            (3..=6).contains(&rising),
            "{rising} rising crossings in 10 ms"
        );
        rig.send(Command::Stop(id));
        render_until(&mut rig, |rig| !rig.playing(id));
        assert!(!rig.playing(id));
    }
}
