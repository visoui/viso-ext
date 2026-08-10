//! AAudio streams: low-latency, shared, `f32`, calling back on AAudio's own
//! realtime thread with the block to fill or the block captured, in place.
//!
//! A stream on no particular device follows the system's routing; when its
//! device goes (headphones pulled) AAudio disconnects it, and it is opened
//! again on what the system routes to now, off the callback thread as
//! AAudio requires. One on a chosen device fails then instead. Echo
//! cancellation, and a call, capture through the voice-communication
//! preset, which turns on the platform's echo canceller. An output plays as
//! the app's session says, as music, a game's sound, a prompt or a call,
//! opened again when the session changes.

use std::cell::UnsafeCell;
use std::ffi::c_void;
use std::mem::ManuallyDrop;
use std::ptr;
use std::sync::atomic::{AtomicU16, AtomicU32, Ordering};
use std::sync::{Arc, Mutex, OnceLock, Weak};

use crate::{
    Captured, Config, Direction, Error, Format, Frames, OnAudio, PermissionState, Render, Result,
    Session,
};

type Builder = c_void;
type AStream = c_void;
type DataCallback = unsafe extern "C" fn(*mut AStream, *mut c_void, *mut c_void, i32) -> i32;
type ErrorCallback = unsafe extern "C" fn(*mut AStream, *mut c_void, i32);

library! {
    /// AAudio's entry points, as used; those after API 26 optional.
    struct AAudio in "libaaudio.so" {
        AAudio_createStreamBuilder: fn(*mut *mut Builder) -> i32;
        AAudioStreamBuilder_setDeviceId: fn(*mut Builder, i32);
        AAudioStreamBuilder_setDirection: fn(*mut Builder, i32);
        AAudioStreamBuilder_setSharingMode: fn(*mut Builder, i32);
        AAudioStreamBuilder_setSampleRate: fn(*mut Builder, i32);
        AAudioStreamBuilder_setChannelCount: fn(*mut Builder, i32);
        AAudioStreamBuilder_setFormat: fn(*mut Builder, i32);
        AAudioStreamBuilder_setPerformanceMode: fn(*mut Builder, i32);
        AAudioStreamBuilder_setFramesPerDataCallback: fn(*mut Builder, i32);
        AAudioStreamBuilder_setDataCallback: fn(*mut Builder, DataCallback, *mut c_void);
        AAudioStreamBuilder_setErrorCallback: fn(*mut Builder, ErrorCallback, *mut c_void);
        AAudioStreamBuilder_openStream: fn(*mut Builder, *mut *mut AStream) -> i32;
        AAudioStreamBuilder_delete: fn(*mut Builder) -> i32;
        AAudioStream_requestStart: fn(*mut AStream) -> i32;
        AAudioStream_requestPause: fn(*mut AStream) -> i32;
        AAudioStream_requestStop: fn(*mut AStream) -> i32;
        AAudioStream_waitForStateChange: fn(*mut AStream, i32, *mut i32, i64) -> i32;
        AAudioStream_getState: fn(*mut AStream) -> i32;
        AAudioStream_close: fn(*mut AStream) -> i32;
        AAudioStream_getSampleRate: fn(*mut AStream) -> i32;
        AAudioStream_getChannelCount: fn(*mut AStream) -> i32;
        AAudio_convertResultToText: fn(i32) -> *const std::ffi::c_char;
    }
    optional {
        AAudioStreamBuilder_setUsage: fn(*mut Builder, i32);
        AAudioStreamBuilder_setContentType: fn(*mut Builder, i32);
        AAudioStreamBuilder_setInputPreset: fn(*mut Builder, i32);
    }
}

const DIRECTION_OUTPUT: i32 = 0;
const DIRECTION_INPUT: i32 = 1;
const SHARING_MODE_SHARED: i32 = 1;
const FORMAT_PCM_FLOAT: i32 = 2;
const PERFORMANCE_MODE_LOW_LATENCY: i32 = 12;
const CALLBACK_CONTINUE: i32 = 0;
const ERROR_DISCONNECTED: i32 = -899;
const STATE_STARTING: i32 = 3;
const STATE_PAUSING: i32 = 5;
const STATE_STOPPING: i32 = 9;
const INPUT_PRESET_VOICE_COMMUNICATION: i32 = 7;
const INPUT_PRESET_VOICE_RECOGNITION: i32 = 6;

fn aaudio() -> Option<&'static AAudio> {
    static AAUDIO: OnceLock<Option<AAudio>> = OnceLock::new();
    AAUDIO.get_or_init(AAudio::load).as_ref()
}

fn check(aaudio: &AAudio, result: i32, what: &str) -> Result<()> {
    if result >= 0 {
        return Ok(());
    }
    // SAFETY: AAudio's own static text for its result codes.
    let text = unsafe {
        let text = (aaudio.AAudio_convertResultToText)(result);
        if text.is_null() {
            String::new()
        } else {
            std::ffi::CStr::from_ptr(text)
                .to_string_lossy()
                .into_owned()
        }
    };
    Err(Error::Platform(format!("{what} failed: {text} ({result})")))
}

enum Callback {
    Render(Render),
    Capture(OnAudio),
}

/// What the realtime thread touches: only while a stream runs, and
/// elsewhere only once it is stopped or closed.
struct Io {
    callback: Callback,
    sample_rate: u32,
    channels: u16,
    position: u64,
}

/// What steers the stream, off the realtime thread.
struct Control {
    /// Null before it is opened and once dropped.
    stream: *mut AStream,
    paused: bool,
    /// Whether it waits for the user's leave to capture.
    waiting: bool,
    dropped: bool,
    /// What it was opened as: an output's usage and content type, an
    /// input's preset.
    tag: (i32, i32),
}

pub(crate) struct Shared {
    aaudio: &'static AAudio,
    direction: Direction,
    config: Config,
    control: Mutex<Control>,
    io: UnsafeCell<Io>,
    sample_rate: AtomicU32,
    channels: AtomicU16,
    error: Mutex<Option<Error>>,
}

// SAFETY: `io` is touched by the realtime thread only while the stream
// runs and by the control paths only under `control` with it stopped; the
// stream handle may be used from any thread.
unsafe impl Send for Shared {}
// SAFETY: as above; every other field is a lock or an atomic.
unsafe impl Sync for Shared {}

impl Shared {
    fn fail(&self, error: Error) {
        self.error
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get_or_insert(error);
    }

    fn failed(&self) -> bool {
        self.error.lock().map_or(true, |e| e.is_some())
    }

    /// What the stream opens as in the app's session now.
    fn tag(&self) -> (i32, i32) {
        let session = crate::session();
        match self.direction {
            Direction::Output => super::session::attributes(session),
            Direction::Input if self.config.echo_cancellation || session == Session::Call => {
                (INPUT_PRESET_VOICE_COMMUNICATION, 0)
            }
            Direction::Input => (INPUT_PRESET_VOICE_RECOGNITION, 0),
        }
    }

    /// Opens the stream on what the config chooses, its callbacks on this
    /// `Shared`, and starts it unless paused.
    fn open(self: &Arc<Shared>, control: &mut Control) -> Result<()> {
        let aaudio = self.aaudio;
        let config = &self.config;
        let mut builder: *mut Builder = ptr::null_mut();
        let data: *mut c_void = Arc::as_ptr(self).cast_mut().cast();
        let tag = self.tag();
        // SAFETY: the builder is made and deleted here; the callbacks' data
        // is this `Shared`, which outlives the stream: the stream is closed
        // before the last `Arc` goes.
        let stream = unsafe {
            check(
                aaudio,
                (aaudio.AAudio_createStreamBuilder)(&mut builder),
                "making the stream",
            )?;
            if let Some(id) = &config.device {
                let id = id.0.parse().map_err(|_| Error::NoDevice)?;
                (aaudio.AAudioStreamBuilder_setDeviceId)(builder, id);
            }
            let (direction, callback): (i32, DataCallback) = match self.direction {
                Direction::Output => (DIRECTION_OUTPUT, render),
                Direction::Input => (DIRECTION_INPUT, captured),
            };
            (aaudio.AAudioStreamBuilder_setDirection)(builder, direction);
            (aaudio.AAudioStreamBuilder_setSharingMode)(builder, SHARING_MODE_SHARED);
            (aaudio.AAudioStreamBuilder_setFormat)(builder, FORMAT_PCM_FLOAT);
            (aaudio.AAudioStreamBuilder_setPerformanceMode)(builder, PERFORMANCE_MODE_LOW_LATENCY);
            if let Some(rate) = config.sample_rate {
                (aaudio.AAudioStreamBuilder_setSampleRate)(
                    builder,
                    rate.min(i32::MAX as u32) as i32,
                );
            }
            if let Some(channels) = config.channels {
                (aaudio.AAudioStreamBuilder_setChannelCount)(builder, i32::from(channels));
            } else if self.direction == Direction::Output {
                (aaudio.AAudioStreamBuilder_setChannelCount)(builder, 2);
            }
            if let Some(frames) = config.buffer_frames {
                (aaudio.AAudioStreamBuilder_setFramesPerDataCallback)(
                    builder,
                    frames.min(i32::MAX as u32) as i32,
                );
            }
            match self.direction {
                Direction::Output => {
                    if let Some(usage) = aaudio.AAudioStreamBuilder_setUsage {
                        usage(builder, tag.0);
                    }
                    if let Some(content) = aaudio.AAudioStreamBuilder_setContentType {
                        content(builder, tag.1);
                    }
                }
                Direction::Input => {
                    if let Some(preset) = aaudio.AAudioStreamBuilder_setInputPreset {
                        preset(builder, tag.0);
                    }
                }
            }
            (aaudio.AAudioStreamBuilder_setDataCallback)(builder, callback, data);
            (aaudio.AAudioStreamBuilder_setErrorCallback)(builder, disconnected, data);
            let mut stream: *mut AStream = ptr::null_mut();
            let opened = (aaudio.AAudioStreamBuilder_openStream)(builder, &mut stream);
            (aaudio.AAudioStreamBuilder_delete)(builder);
            check(aaudio, opened, "opening the stream")?;
            stream
        };
        // SAFETY: the stream is open and not started, so the realtime
        // thread is out of `io`.
        unsafe {
            let rate = (aaudio.AAudioStream_getSampleRate)(stream).max(1) as u32;
            let channels = (aaudio.AAudioStream_getChannelCount)(stream).clamp(1, 64) as u16;
            let io = &mut *self.io.get();
            io.sample_rate = rate;
            io.channels = channels;
            self.sample_rate.store(rate, Ordering::Relaxed);
            self.channels.store(channels, Ordering::Relaxed);
        }
        control.stream = stream;
        control.tag = tag;
        self.start(control);
        Ok(())
    }

    /// Starts the stream unless paused, waiting, held for the focus, or
    /// failed.
    fn start(&self, control: &mut Control) {
        let held = super::session::held();
        if control.stream.is_null() || control.paused || control.waiting || held || self.failed() {
            return;
        }
        // SAFETY: an open stream.
        let result = unsafe { (self.aaudio.AAudioStream_requestStart)(control.stream) };
        if let Err(error) = check(self.aaudio, result, "starting the stream") {
            self.fail(error);
        }
    }

    /// Stops the stream, waiting until its callback has returned.
    fn stop(&self, control: &mut Control) {
        if control.stream.is_null() {
            return;
        }
        let aaudio = self.aaudio;
        // SAFETY: an open stream; stopped from off its callback thread.
        unsafe {
            if self.direction == Direction::Output && !control.dropped {
                (aaudio.AAudioStream_requestPause)(control.stream);
            } else {
                (aaudio.AAudioStream_requestStop)(control.stream);
            }
            let mut state = (aaudio.AAudioStream_getState)(control.stream);
            while matches!(state, STATE_STARTING | STATE_PAUSING | STATE_STOPPING) {
                let mut next = state;
                let waited = (aaudio.AAudioStream_waitForStateChange)(
                    control.stream,
                    state,
                    &mut next,
                    100_000_000,
                );
                if waited < 0 {
                    break;
                }
                state = next;
            }
        }
    }

    /// Closes the stream, stopped first.
    fn close(&self, control: &mut Control) {
        if control.stream.is_null() {
            return;
        }
        // SAFETY: an open stream, stopped from off its callback thread, and
        // closed once.
        unsafe {
            (self.aaudio.AAudioStream_requestStop)(control.stream);
            (self.aaudio.AAudioStream_close)(control.stream);
        }
        control.stream = ptr::null_mut();
    }

    /// Stops the stream while the focus is not had.
    pub(super) fn hold(&self) {
        let mut control = self.control.lock().unwrap_or_else(|e| e.into_inner());
        self.stop(&mut control);
    }

    /// Starts the stream again as the focus comes back.
    pub(super) fn release(&self) {
        let mut control = self.control.lock().unwrap_or_else(|e| e.into_inner());
        self.start(&mut control);
    }

    /// Opens the stream again where the session tags it otherwise now.
    pub(super) fn retag(self: &Arc<Shared>) {
        let mut control = self.control.lock().unwrap_or_else(|e| e.into_inner());
        if control.dropped || control.stream.is_null() || control.tag == self.tag() {
            return;
        }
        self.close(&mut control);
        if let Err(error) = self.open(&mut control) {
            self.fail(error);
        }
    }

    /// Opens again what went, on the system's routing now; one on a chosen
    /// device has lost it.
    fn reopen(self: &Arc<Shared>, gone: *mut AStream) {
        let mut control = self.control.lock().unwrap_or_else(|e| e.into_inner());
        if control.stream != gone || control.dropped {
            return;
        }
        self.close(&mut control);
        if self.config.device.is_some() {
            return self.fail(Error::DeviceLost);
        }
        if let Err(error) = self.open(&mut control) {
            self.fail(error);
        }
    }

    /// Answers the user's leave to capture.
    fn allowed(self: &Arc<Shared>, granted: bool) {
        let mut control = self.control.lock().unwrap_or_else(|e| e.into_inner());
        control.waiting = false;
        if !granted {
            return self.fail(Error::Denied);
        }
        if control.dropped {
            return;
        }
        if let Err(error) = self.open(&mut control) {
            self.fail(error);
        }
    }
}

/// The output callback: the app fills AAudio's buffer.
unsafe extern "C" fn render(
    _stream: *mut AStream,
    data: *mut c_void,
    audio: *mut c_void,
    frames: i32,
) -> i32 {
    // SAFETY: `data` is the stream's `Shared`, alive while the stream is
    // open; the realtime thread alone touches `io` while it runs. AAudio's
    // buffer holds `frames` frames of the channels it was opened with.
    unsafe {
        let shared = &*data.cast::<Shared>();
        let io = &mut *shared.io.get();
        let frames = frames.max(0) as usize;
        let samples =
            std::slice::from_raw_parts_mut(audio.cast::<f32>(), frames * usize::from(io.channels));
        samples.fill(0.0);
        if let Callback::Render(render) = &mut io.callback {
            render(Frames {
                samples,
                channels: io.channels,
                sample_rate: io.sample_rate,
                position: io.position,
            });
        }
        io.position += frames as u64;
    }
    CALLBACK_CONTINUE
}

/// The input callback: AAudio's buffer of what it captured.
unsafe extern "C" fn captured(
    _stream: *mut AStream,
    data: *mut c_void,
    audio: *mut c_void,
    frames: i32,
) -> i32 {
    // SAFETY: as in `render`.
    unsafe {
        let shared = &*data.cast::<Shared>();
        let io = &mut *shared.io.get();
        let frames = frames.max(0) as usize;
        let samples =
            std::slice::from_raw_parts(audio.cast::<f32>(), frames * usize::from(io.channels));
        if let Callback::Capture(on_audio) = &mut io.callback {
            on_audio(Captured {
                samples,
                channels: io.channels,
                sample_rate: io.sample_rate,
                position: io.position,
            });
        }
        io.position += frames as u64;
    }
    CALLBACK_CONTINUE
}

/// The error callback: a disconnected stream is opened again on a thread of
/// its own, as AAudio forbids from here.
unsafe extern "C" fn disconnected(stream: *mut AStream, data: *mut c_void, error: i32) {
    if error != ERROR_DISCONNECTED {
        return;
    }
    // SAFETY: `data` came from `Arc::as_ptr` of the stream's `Shared`, alive
    // while the stream is open; a weak reference is taken without giving up
    // the strong one the stream holds.
    let shared = unsafe { ManuallyDrop::new(Arc::from_raw(data.cast::<Shared>().cast_const())) };
    let shared: Weak<Shared> = Arc::downgrade(&shared);
    let gone = stream as usize;
    let _ = std::thread::Builder::new()
        .name("viso-audio reopen".into())
        .spawn(move || {
            if let Some(shared) = shared.upgrade() {
                shared.reopen(gone as *mut AStream);
            }
        });
}

/// A stream through AAudio.
pub(crate) struct Stream {
    shared: Arc<Shared>,
}

impl Stream {
    pub(crate) fn output(config: &Config, render: Render) -> Result<Stream> {
        Stream::open(Direction::Output, config, Callback::Render(render))
    }

    pub(crate) fn input(config: &Config, on_audio: OnAudio) -> Result<Stream> {
        Stream::open(Direction::Input, config, Callback::Capture(on_audio))
    }

    fn open(direction: Direction, config: &Config, callback: Callback) -> Result<Stream> {
        let aaudio = aaudio().ok_or(Error::Unsupported)?;
        let waiting =
            direction == Direction::Input && super::microphone_access() != PermissionState::Granted;
        let shared = Arc::new(Shared {
            aaudio,
            direction,
            config: config.clone(),
            control: Mutex::new(Control {
                stream: ptr::null_mut(),
                paused: false,
                waiting,
                dropped: false,
                tag: (0, 0),
            }),
            io: UnsafeCell::new(Io {
                callback,
                sample_rate: config.sample_rate.unwrap_or(48_000),
                channels: config.channels.unwrap_or(if direction == Direction::Input {
                    1
                } else {
                    2
                }),
                position: 0,
            }),
            sample_rate: AtomicU32::new(config.sample_rate.unwrap_or(48_000)),
            channels: AtomicU16::new(config.channels.unwrap_or(2)),
            error: Mutex::new(None),
        });
        super::session::opened(&shared);
        if waiting {
            // The stream opens once the user allows it: AAudio refuses to
            // capture before.
            let weak = Arc::downgrade(&shared);
            super::request_microphone(Box::new(move |granted| {
                if let Some(shared) = weak.upgrade() {
                    shared.allowed(granted);
                }
            }));
        } else {
            let mut control = shared.control.lock().unwrap_or_else(|e| e.into_inner());
            if let Err(error) = shared.open(&mut control) {
                drop(control);
                super::session::closed(&shared);
                return Err(error);
            }
        }
        Ok(Stream { shared })
    }

    pub(crate) fn format(&self) -> Format {
        Format {
            sample_rate: self.shared.sample_rate.load(Ordering::Relaxed),
            channels: self.shared.channels.load(Ordering::Relaxed),
        }
    }

    pub(crate) fn pause(&self) {
        let mut control = self
            .shared
            .control
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        control.paused = true;
        self.shared.stop(&mut control);
    }

    pub(crate) fn resume(&self) {
        let mut control = self
            .shared
            .control
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        control.paused = false;
        self.shared.start(&mut control);
    }

    pub(crate) fn error(&self) -> Option<Error> {
        self.shared
            .error
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }
}

impl Drop for Stream {
    fn drop(&mut self) {
        let mut control = self
            .shared
            .control
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        control.dropped = true;
        self.shared.stop(&mut control);
        self.shared.close(&mut control);
        drop(control);
        super::session::closed(&self.shared);
    }
}
