//! Linux and the BSDs: the PulseAudio protocol, which PipeWire speaks too,
//! through `libpulse` opened at run time; without it, or without a server,
//! there are no devices and streams are [`Error::Unsupported`].
//!
//! One context on a threaded main loop serves the process. An output
//! stream's write callback fills the memory the server hands out
//! (`pa_stream_begin_write`), so a block is written once, in place; an
//! input stream's read callback hands the app the server's own fragments.
//! Both run on the main loop's thread with its lock held, which is what
//! keeps a stream's callback and its teardown apart. A stream on no
//! particular device plays where the server's default goes and moves with
//! it; one on a chosen device is pinned there and fails once it goes.
//!
//! The context is made without spawning a server, and every wait on the
//! server is bounded, so a machine without sound, or a server that does not
//! answer, costs a few seconds once rather than a hang.

use std::cell::UnsafeCell;
use std::collections::HashMap;
use std::ffi::{CStr, CString, c_char, c_int, c_void};
use std::ptr;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{self, Sender};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use crate::{
    Captured, Config, Device, DeviceId, Direction, Error, Format, Frames, OnAudio, PermissionState,
    Render, Result, Session, Subscription,
};

/// How long the server gets to answer before it counts as gone.
const TIMEOUT: Duration = Duration::from_secs(3);

/// The block a stream asks for where the app does not say: a fiftieth of a
/// second, soon enough for a game, long enough not to underrun.
const DEFAULT_BLOCK_DIVISOR: u32 = 50;

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct SampleSpec {
    format: c_int,
    rate: u32,
    channels: u8,
}

const SAMPLE_FLOAT32LE: c_int = 5;

#[repr(C)]
struct BufferAttr {
    maxlength: u32,
    tlength: u32,
    prebuf: u32,
    minreq: u32,
    fragsize: u32,
}

#[repr(C)]
struct ChannelMap {
    channels: u8,
    map: [c_int; 32],
}

#[repr(C)]
struct CVolume {
    channels: u8,
    values: [u32; 32],
}

/// The head of `pa_server_info`, as far as it is read.
#[repr(C)]
struct ServerInfo {
    user_name: *const c_char,
    host_name: *const c_char,
    server_version: *const c_char,
    server_name: *const c_char,
    sample_spec: SampleSpec,
    default_sink_name: *const c_char,
    default_source_name: *const c_char,
}

/// The head of `pa_sink_info`, as far as it is read.
#[repr(C)]
struct SinkInfo {
    name: *const c_char,
    index: u32,
    description: *const c_char,
    sample_spec: SampleSpec,
}

/// The head of `pa_source_info`, as far as it is read.
#[repr(C)]
struct SourceInfo {
    name: *const c_char,
    index: u32,
    description: *const c_char,
    sample_spec: SampleSpec,
    channel_map: ChannelMap,
    owner_module: u32,
    volume: CVolume,
    mute: c_int,
    monitor_of_sink: u32,
}

const INVALID_INDEX: u32 = u32::MAX;

type Opaque = c_void;
type ContextNotify = unsafe extern "C" fn(*mut Opaque, *mut c_void);
type ServerInfoCallback = unsafe extern "C" fn(*mut Opaque, *const ServerInfo, *mut c_void);
type SinkInfoCallback = unsafe extern "C" fn(*mut Opaque, *const SinkInfo, c_int, *mut c_void);
type SourceInfoCallback = unsafe extern "C" fn(*mut Opaque, *const SourceInfo, c_int, *mut c_void);
type SubscribeCallback = unsafe extern "C" fn(*mut Opaque, u32, u32, *mut c_void);
type StreamNotify = unsafe extern "C" fn(*mut Opaque, *mut c_void);
type StreamRequest = unsafe extern "C" fn(*mut Opaque, usize, *mut c_void);

library! {
    /// libpulse's entry points, as used.
    struct Pa in "libpulse.so.0" {
    pa_threaded_mainloop_new: fn() -> *mut Opaque;
    pa_threaded_mainloop_get_api: fn(*mut Opaque) -> *mut Opaque;
    pa_threaded_mainloop_start: fn(*mut Opaque) -> c_int;
    pa_threaded_mainloop_lock: fn(*mut Opaque);
    pa_threaded_mainloop_unlock: fn(*mut Opaque);
    pa_threaded_mainloop_in_thread: fn(*mut Opaque) -> c_int;
    pa_context_new: fn(*mut Opaque, *const c_char) -> *mut Opaque;
    pa_context_connect: fn(*mut Opaque, *const c_char, c_int, *const c_void) -> c_int;
    pa_context_get_state: fn(*mut Opaque) -> c_int;
    pa_context_set_subscribe_callback: fn(*mut Opaque, Option<SubscribeCallback>, *mut c_void);
    pa_context_subscribe: fn(*mut Opaque, u32, Option<ContextNotify>, *mut c_void) -> *mut Opaque;
    pa_context_get_server_info: fn(*mut Opaque, ServerInfoCallback, *mut c_void) -> *mut Opaque;
    pa_context_get_sink_info_list: fn(*mut Opaque, SinkInfoCallback, *mut c_void) -> *mut Opaque;
    pa_context_get_source_info_list: fn(*mut Opaque, SourceInfoCallback, *mut c_void) -> *mut Opaque;
    pa_operation_get_state: fn(*mut Opaque) -> c_int;
    pa_operation_cancel: fn(*mut Opaque);
    pa_operation_unref: fn(*mut Opaque);
    pa_proplist_new: fn() -> *mut Opaque;
    pa_proplist_sets: fn(*mut Opaque, *const c_char, *const c_char) -> c_int;
    pa_proplist_free: fn(*mut Opaque);
    pa_stream_new_with_proplist: fn(*mut Opaque, *const c_char, *const SampleSpec, *const c_void, *mut Opaque) -> *mut Opaque;
    pa_stream_set_state_callback: fn(*mut Opaque, Option<StreamNotify>, *mut c_void);
    pa_stream_set_write_callback: fn(*mut Opaque, Option<StreamRequest>, *mut c_void);
    pa_stream_set_read_callback: fn(*mut Opaque, Option<StreamRequest>, *mut c_void);
    pa_stream_connect_playback: fn(*mut Opaque, *const c_char, *const BufferAttr, c_int, *const c_void, *mut Opaque) -> c_int;
    pa_stream_connect_record: fn(*mut Opaque, *const c_char, *const BufferAttr, c_int) -> c_int;
    pa_stream_get_state: fn(*mut Opaque) -> c_int;
    pa_stream_get_sample_spec: fn(*mut Opaque) -> *const SampleSpec;
    pa_stream_begin_write: fn(*mut Opaque, *mut *mut c_void, *mut usize) -> c_int;
    pa_stream_write: fn(*mut Opaque, *const c_void, usize, *const c_void, i64, c_int) -> c_int;
    pa_stream_peek: fn(*mut Opaque, *mut *const c_void, *mut usize) -> c_int;
    pa_stream_drop: fn(*mut Opaque) -> c_int;
    pa_stream_cork: fn(*mut Opaque, c_int, *const c_void, *mut c_void) -> *mut Opaque;
    pa_stream_disconnect: fn(*mut Opaque) -> c_int;
    pa_stream_unref: fn(*mut Opaque);
    }
}

const CONTEXT_NOAUTOSPAWN: c_int = 1;
const CONTEXT_READY: c_int = 4;
const CONTEXT_FAILED: c_int = 5;
const CONTEXT_TERMINATED: c_int = 6;
const OPERATION_RUNNING: c_int = 0;
const STREAM_CREATING: c_int = 1;
const STREAM_READY: c_int = 2;
const STREAM_FAILED: c_int = 3;
const STREAM_TERMINATED: c_int = 4;
const STREAM_DONT_MOVE: c_int = 0x0200;
const STREAM_ADJUST_LATENCY: c_int = 0x2000;
const SEEK_RELATIVE: c_int = 0;
const SUBSCRIPTION_MASK_SINK: u32 = 0x1;
const SUBSCRIPTION_MASK_SOURCE: u32 = 0x2;
const SUBSCRIPTION_MASK_SERVER: u32 = 0x80;
const EVENT_FACILITY_MASK: u32 = 0x0F;
const EVENT_TYPE_MASK: u32 = 0x30;
const EVENT_CHANGE: u32 = 0x10;
const EVENT_SERVER: u32 = 0x07;

/// The process's connection to the server: its main loop and context,
/// both valid for as long as the connection is kept.
struct Pulse {
    pa: &'static Pa,
    main_loop: *mut Opaque,
    context: *mut Opaque,
    /// What the server's notices are posted to, by watch.
    watches: Mutex<HashMap<usize, Sender<()>>>,
}

// SAFETY: the main loop and context are used under the main loop's lock,
// which libpulse makes safe from any thread.
unsafe impl Send for Pulse {}
// SAFETY: as above.
unsafe impl Sync for Pulse {}

/// The main loop's lock, held while this lives; not taken on the main loop's
/// own thread, which holds it already when it calls back.
struct Locked<'a>(&'a Pulse, bool);

impl Pulse {
    fn lock(&self) -> Locked<'_> {
        // SAFETY: the main loop is live; it is locked once here and unlocked
        // once when the guard drops.
        let inside = unsafe { (self.pa.pa_threaded_mainloop_in_thread)(self.main_loop) != 0 };
        if !inside {
            // SAFETY: as above.
            unsafe { (self.pa.pa_threaded_mainloop_lock)(self.main_loop) };
        }
        Locked(self, !inside)
    }

    fn ready(&self) -> bool {
        let _locked = self.lock();
        // SAFETY: the context is live; read under the lock.
        unsafe { (self.pa.pa_context_get_state)(self.context) == CONTEXT_READY }
    }

    /// Waits for `op`, unlocked, until it is done or the server stops
    /// answering; it is released either way.
    fn finish(&self, op: *mut Opaque) -> bool {
        if op.is_null() {
            return false;
        }
        let start = Instant::now();
        loop {
            let running = {
                let _locked = self.lock();
                // SAFETY: the operation is live until unreferenced below.
                unsafe { (self.pa.pa_operation_get_state)(op) == OPERATION_RUNNING }
            };
            if !running {
                break;
            }
            if start.elapsed() > TIMEOUT {
                let _locked = self.lock();
                // SAFETY: as above; a cancelled operation calls back no more.
                unsafe { (self.pa.pa_operation_cancel)(op) };
                break;
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        let _locked = self.lock();
        // SAFETY: the operation's one reference, released once.
        let done = unsafe { (self.pa.pa_operation_get_state)(op) != OPERATION_RUNNING };
        // SAFETY: as above.
        unsafe { (self.pa.pa_operation_unref)(op) };
        done
    }

    fn connect() -> Option<Pulse> {
        static PA: OnceLock<Option<Pa>> = OnceLock::new();
        let pa = PA.get_or_init(Pa::load).as_ref()?;
        // SAFETY: the main loop and context are made here and kept for the
        // life of the process, or of the connection; the context is asked
        // not to spawn a server.
        let pulse = unsafe {
            let main_loop = (pa.pa_threaded_mainloop_new)();
            if main_loop.is_null() {
                return None;
            }
            let api = (pa.pa_threaded_mainloop_get_api)(main_loop);
            let context = (pa.pa_context_new)(api, c"viso".as_ptr());
            if context.is_null()
                || (pa.pa_context_connect)(context, ptr::null(), CONTEXT_NOAUTOSPAWN, ptr::null())
                    != 0
                || (pa.pa_threaded_mainloop_start)(main_loop) != 0
            {
                return None;
            }
            Pulse {
                pa,
                main_loop,
                context,
                watches: Mutex::new(HashMap::new()),
            }
        };
        let start = Instant::now();
        loop {
            let state = {
                let _locked = pulse.lock();
                // SAFETY: the context is live; read under the lock.
                unsafe { (pa.pa_context_get_state)(pulse.context) }
            };
            match state {
                CONTEXT_READY => break,
                CONTEXT_FAILED | CONTEXT_TERMINATED => return None,
                _ if start.elapsed() > TIMEOUT => return None,
                _ => std::thread::sleep(Duration::from_millis(1)),
            }
        }
        Some(pulse)
    }

    /// Posts the server's notices of devices and defaults to the watches,
    /// once the connection is where it stays.
    fn subscribe(&'static self) {
        let _locked = self.lock();
        // SAFETY: the context is live; the callback's data is the
        // connection, which is never freed once connected.
        unsafe {
            (self.pa.pa_context_set_subscribe_callback)(
                self.context,
                Some(noticed),
                ptr::from_ref(self).cast_mut().cast(),
            );
            let op = (self.pa.pa_context_subscribe)(
                self.context,
                SUBSCRIPTION_MASK_SINK | SUBSCRIPTION_MASK_SOURCE | SUBSCRIPTION_MASK_SERVER,
                None,
                ptr::null_mut(),
            );
            if !op.is_null() {
                (self.pa.pa_operation_unref)(op);
            }
        }
    }
}

impl Drop for Locked<'_> {
    fn drop(&mut self) {
        if self.1 {
            // SAFETY: the lock this guard took.
            unsafe { (self.0.pa.pa_threaded_mainloop_unlock)(self.0.main_loop) };
        }
    }
}

/// A server notice: devices that came or went, or the server's defaults.
unsafe extern "C" fn noticed(_context: *mut Opaque, event: u32, _index: u32, pulse: *mut c_void) {
    let facility = event & EVENT_FACILITY_MASK;
    if event & EVENT_TYPE_MASK == EVENT_CHANGE && facility != EVENT_SERVER {
        return;
    }
    // SAFETY: the connection, which outlives its context's callbacks.
    let pulse = unsafe { &*pulse.cast::<Pulse>() };
    if let Ok(watches) = pulse.watches.lock() {
        for watch in watches.values() {
            let _ = watch.send(());
        }
    }
}

/// The connection, made on first use and again once the server went.
fn pulse() -> Option<&'static Pulse> {
    static PULSE: Mutex<Option<&'static Pulse>> = Mutex::new(None);
    let mut slot = PULSE.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(pulse) = *slot
        && pulse.ready()
    {
        return Some(pulse);
    }
    // A connection that went is kept, never freed: streams made on it may
    // still hold it, and its callbacks may still be running.
    let pulse: &'static Pulse = Box::leak(Box::new(Pulse::connect()?));
    pulse.subscribe();
    *slot = Some(pulse);
    Some(pulse)
}

fn text(name: *const c_char) -> String {
    if name.is_null() {
        return String::new();
    }
    // SAFETY: a NUL-terminated string libpulse handed over, valid during
    // its callback.
    unsafe { CStr::from_ptr(name) }
        .to_string_lossy()
        .into_owned()
}

/// What a listing gathers, from the main loop's thread.
#[derive(Default)]
struct Listing {
    default_sink: String,
    default_source: String,
    devices: Vec<Device>,
}

unsafe extern "C" fn server_listed(_c: *mut Opaque, info: *const ServerInfo, out: *mut c_void) {
    // SAFETY: the listing is the caller's, alive until its operation is
    // done; the info is valid during the call.
    unsafe {
        let (Some(info), Some(out)) = (info.as_ref(), out.cast::<Listing>().as_mut()) else {
            return;
        };
        out.default_sink = text(info.default_sink_name);
        out.default_source = text(info.default_source_name);
    }
}

unsafe extern "C" fn sink_listed(
    _c: *mut Opaque,
    info: *const SinkInfo,
    _eol: c_int,
    out: *mut c_void,
) {
    // SAFETY: as in `server_listed`.
    unsafe {
        let (Some(info), Some(out)) = (info.as_ref(), out.cast::<Listing>().as_mut()) else {
            return;
        };
        out.devices.push(device(
            info.name,
            info.description,
            info.sample_spec,
            Direction::Output,
        ));
    }
}

unsafe extern "C" fn source_listed(
    _c: *mut Opaque,
    info: *const SourceInfo,
    _eol: c_int,
    out: *mut c_void,
) {
    // SAFETY: as in `server_listed`. A monitor of an output is no input.
    unsafe {
        let (Some(info), Some(out)) = (info.as_ref(), out.cast::<Listing>().as_mut()) else {
            return;
        };
        if info.monitor_of_sink == INVALID_INDEX {
            out.devices.push(device(
                info.name,
                info.description,
                info.sample_spec,
                Direction::Input,
            ));
        }
    }
}

fn device(
    name: *const c_char,
    description: *const c_char,
    spec: SampleSpec,
    direction: Direction,
) -> Device {
    let id = text(name);
    let description = text(description);
    Device {
        name: if description.is_empty() {
            id.clone()
        } else {
            description
        },
        id: DeviceId(id),
        direction,
        is_default: false,
        channels: u16::from(spec.channels),
        sample_rate: spec.rate,
    }
}

pub(crate) fn devices() -> Vec<Device> {
    let Some(pulse) = pulse() else {
        return Vec::new();
    };
    let mut listing = Listing::default();
    let out: *mut c_void = ptr::from_mut(&mut listing).cast();
    let pa = pulse.pa;
    // SAFETY: each request is made under the lock and its callbacks write
    // only into `listing`, which outlives every operation: `finish` waits
    // for each, or cancels it.
    unsafe {
        let ops = {
            let _locked = pulse.lock();
            [
                (pa.pa_context_get_server_info)(pulse.context, server_listed, out),
                (pa.pa_context_get_sink_info_list)(pulse.context, sink_listed, out),
                (pa.pa_context_get_source_info_list)(pulse.context, source_listed, out),
            ]
        };
        for op in ops {
            pulse.finish(op);
        }
    }
    for device in &mut listing.devices {
        device.is_default = match device.direction {
            Direction::Output => device.id.0 == listing.default_sink,
            Direction::Input => device.id.0 == listing.default_source,
        };
    }
    listing.devices
}

pub(crate) fn watch_devices(mut on_change: Box<dyn FnMut() + Send>) -> Result<Subscription> {
    static NEXT: AtomicUsize = AtomicUsize::new(1);
    let pulse = pulse().ok_or(Error::Unsupported)?;
    let (sender, notices) = mpsc::channel();
    let key = NEXT.fetch_add(1, Ordering::Relaxed);
    pulse
        .watches
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(key, sender);
    // The app is told off the main loop's thread, where it may list the
    // devices; a burst of notices is told once.
    std::thread::Builder::new()
        .name("viso-audio watch".into())
        .spawn(move || {
            while notices.recv().is_ok() {
                while notices.try_recv().is_ok() {}
                on_change();
            }
        })
        .map_err(|e| Error::Platform(e.to_string()))?;
    Ok(Subscription::new(move || {
        pulse
            .watches
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&key);
    }))
}

/// The desktop does not ask: a refusal of its own, such as a sandbox's,
/// shows as the stream failing to open.
pub(crate) fn permission() -> viso_common::Reply<PermissionState> {
    viso_common::Reply::ready(Ok(PermissionState::Granted))
}

pub(crate) fn request_permission() -> viso_common::Reply<PermissionState> {
    permission()
}

/// Nothing to set up: streams are tagged as they open.
pub(crate) fn apply_session(_session: Session) -> Result<()> {
    Ok(())
}

/// Nothing takes the sound away here.
pub(crate) fn resume_session() -> Result<()> {
    Ok(())
}

enum Callback {
    Render(Render),
    Capture(OnAudio),
}

/// What a stream's callbacks touch: on the main loop's thread, which holds
/// its lock while it calls back, and elsewhere only under that lock.
struct Io {
    pulse: &'static Pulse,
    callback: Callback,
    sample_rate: u32,
    channels: u16,
    position: u64,
    error: Option<Error>,
}

/// A stream to or from the server.
pub(crate) struct Stream {
    pulse: &'static Pulse,
    stream: *mut Opaque,
    io: Box<UnsafeCell<Io>>,
    format: Format,
}

// SAFETY: the stream and what its callbacks touch are used only under the
// main loop's lock; the callbacks in it are `Send`.
unsafe impl Send for Stream {}
// SAFETY: as above.
unsafe impl Sync for Stream {}

/// The write callback: the app fills the memory the server handed out.
unsafe extern "C" fn wanted(stream: *mut Opaque, bytes: usize, io: *mut c_void) {
    // SAFETY: `io` is the stream's, alive until its callbacks are cleared
    // under the lock this thread holds; the server's memory holds `bytes`.
    unsafe {
        let io = &mut *io.cast::<Io>();
        let pa = io.pulse.pa;
        let frame = 4 * usize::from(io.channels);
        let mut size = bytes - bytes % frame;
        let mut data: *mut c_void = ptr::null_mut();
        if size == 0
            || (pa.pa_stream_begin_write)(stream, &mut data, &mut size) != 0
            || data.is_null()
        {
            return;
        }
        size -= size % frame;
        let samples = std::slice::from_raw_parts_mut(data.cast::<f32>(), size / 4);
        samples.fill(0.0);
        if let Callback::Render(render) = &mut io.callback {
            render(Frames {
                samples,
                channels: io.channels,
                sample_rate: io.sample_rate,
                position: io.position,
            });
        }
        io.position += (size / frame) as u64;
        (pa.pa_stream_write)(stream, data, size, ptr::null(), 0, SEEK_RELATIVE);
    }
}

/// The read callback: the server's fragments, handed to the app.
unsafe extern "C" fn arrived(stream: *mut Opaque, _bytes: usize, io: *mut c_void) {
    // SAFETY: as in `wanted`; a peeked fragment is valid until dropped.
    unsafe {
        let io = &mut *io.cast::<Io>();
        let pa = io.pulse.pa;
        let frame = 4 * usize::from(io.channels);
        loop {
            let mut data: *const c_void = ptr::null();
            let mut size = 0;
            if (pa.pa_stream_peek)(stream, &mut data, &mut size) != 0 || size == 0 {
                return;
            }
            if !data.is_null() {
                let samples =
                    std::slice::from_raw_parts(data.cast::<f32>(), (size - size % frame) / 4);
                if let Callback::Capture(on_audio) = &mut io.callback {
                    on_audio(Captured {
                        samples,
                        channels: io.channels,
                        sample_rate: io.sample_rate,
                        position: io.position,
                    });
                }
            }
            io.position += (size / frame) as u64;
            (pa.pa_stream_drop)(stream);
        }
    }
}

/// The state callback: a stream that failed or was ended by the server has
/// lost its device.
unsafe extern "C" fn changed(stream: *mut Opaque, io: *mut c_void) {
    // SAFETY: as in `wanted`.
    unsafe {
        let io = &mut *io.cast::<Io>();
        let state = (io.pulse.pa.pa_stream_get_state)(stream);
        if matches!(state, STREAM_FAILED | STREAM_TERMINATED) {
            io.error.get_or_insert(Error::DeviceLost);
        }
    }
}

impl Stream {
    pub(crate) fn output(config: &Config, render: Render) -> Result<Stream> {
        Stream::open(Direction::Output, config, Callback::Render(render))
    }

    pub(crate) fn input(config: &Config, on_audio: OnAudio) -> Result<Stream> {
        Stream::open(Direction::Input, config, Callback::Capture(on_audio))
    }

    fn open(direction: Direction, config: &Config, callback: Callback) -> Result<Stream> {
        let pulse = pulse().ok_or(Error::Unsupported)?;
        let pa = pulse.pa;
        let device = devices()
            .into_iter()
            .filter(|d| d.direction == direction)
            .find(|d| match &config.device {
                Some(id) => d.id == *id,
                None => d.is_default,
            });
        // Where the server's default input is a monitor of an output, what
        // it captures is everything the machine plays: never taken unasked.
        // A device named outright is the server's to find, a monitor too.
        if device.is_none() && config.device.is_none() && direction == Direction::Input {
            return Err(Error::NoDevice);
        }
        let spec = SampleSpec {
            format: SAMPLE_FLOAT32LE,
            rate: config
                .sample_rate
                .or(device.as_ref().map(|d| d.sample_rate))
                .unwrap_or(48_000)
                .clamp(1, 384_000),
            channels: crate::channels_for(config, device.as_ref().map_or(2, |d| d.channels)).min(32)
                as u8,
        };
        let frame = 4 * u32::from(spec.channels);
        let block = config
            .buffer_frames
            .unwrap_or(spec.rate / DEFAULT_BLOCK_DIVISOR)
            .max(1)
            * frame;
        let attr = match direction {
            Direction::Output => BufferAttr {
                maxlength: u32::MAX,
                tlength: block * 2,
                prebuf: u32::MAX,
                minreq: block,
                fragsize: u32::MAX,
            },
            Direction::Input => BufferAttr {
                maxlength: u32::MAX,
                tlength: u32::MAX,
                prebuf: u32::MAX,
                minreq: u32::MAX,
                fragsize: block,
            },
        };
        let mut flags = STREAM_ADJUST_LATENCY;
        if config.device.is_some() {
            flags |= STREAM_DONT_MOVE;
        }
        let target = config
            .device
            .as_ref()
            .map(|id| CString::new(id.0.as_str()).map_err(|_| Error::NoDevice))
            .transpose()?;
        let io = Box::new(UnsafeCell::new(Io {
            pulse,
            callback,
            sample_rate: spec.rate,
            channels: u16::from(spec.channels),
            position: 0,
            error: None,
        }));
        let data: *mut c_void = io.get().cast();
        let locked = pulse.lock();
        // SAFETY: the stream is made and connected under the lock; its
        // callbacks get `io`, which the stream frees only after clearing
        // them under the lock.
        let stream = unsafe {
            let properties = (pa.pa_proplist_new)();
            let call = crate::session() == Session::Call;
            let role = match (direction, crate::session()) {
                (Direction::Input, _) if call || config.echo_cancellation => c"phone",
                (Direction::Input, _) => c"production",
                (Direction::Output, Session::Ambient) => c"game",
                (Direction::Output, Session::Playback) => c"music",
                (Direction::Output, Session::Prompt) => c"a11y",
                (Direction::Output, Session::Call) => c"phone",
            };
            (pa.pa_proplist_sets)(properties, c"media.role".as_ptr(), role.as_ptr());
            if direction == Direction::Input && config.echo_cancellation {
                (pa.pa_proplist_sets)(properties, c"filter.want".as_ptr(), c"echo-cancel".as_ptr());
            }
            let name = match direction {
                Direction::Output => c"output",
                Direction::Input => c"input",
            };
            let stream = (pa.pa_stream_new_with_proplist)(
                pulse.context,
                name.as_ptr(),
                &spec,
                ptr::null(),
                properties,
            );
            (pa.pa_proplist_free)(properties);
            if stream.is_null() {
                return Err(Error::Platform("making the stream failed".into()));
            }
            (pa.pa_stream_set_state_callback)(stream, Some(changed), data);
            match direction {
                Direction::Output => (pa.pa_stream_set_write_callback)(stream, Some(wanted), data),
                Direction::Input => (pa.pa_stream_set_read_callback)(stream, Some(arrived), data),
            }
            let target = target.as_ref().map_or(ptr::null(), |t| t.as_ptr());
            let connected = match direction {
                Direction::Output => (pa.pa_stream_connect_playback)(
                    stream,
                    target,
                    &attr,
                    flags,
                    ptr::null(),
                    ptr::null_mut(),
                ),
                Direction::Input => (pa.pa_stream_connect_record)(stream, target, &attr, flags),
            };
            if connected != 0 {
                (pa.pa_stream_unref)(stream);
                return Err(Error::NoDevice);
            }
            stream
        };
        drop(locked);
        let mut opened = Stream {
            pulse,
            stream,
            io,
            format: Format {
                sample_rate: spec.rate,
                channels: u16::from(spec.channels),
            },
        };
        let start = Instant::now();
        loop {
            let state = {
                let _locked = pulse.lock();
                // SAFETY: the stream is live; read under the lock.
                unsafe { (pa.pa_stream_get_state)(stream) }
            };
            match state {
                STREAM_READY => break,
                STREAM_CREATING if start.elapsed() < TIMEOUT => {
                    std::thread::sleep(Duration::from_millis(1));
                }
                _ => return Err(Error::NoDevice),
            }
        }
        {
            let _locked = pulse.lock();
            // SAFETY: a ready stream's sample spec, read under the lock.
            if let Some(got) = unsafe { (pa.pa_stream_get_sample_spec)(stream).as_ref() } {
                opened.format = Format {
                    sample_rate: got.rate,
                    channels: u16::from(got.channels),
                };
            }
        }
        Ok(opened)
    }

    pub(crate) fn format(&self) -> Format {
        self.format
    }

    fn cork(&self, cork: bool) {
        let _locked = self.pulse.lock();
        // SAFETY: the stream is live; corked or not under the lock, its
        // operation released at once.
        unsafe {
            let op = (self.pulse.pa.pa_stream_cork)(
                self.stream,
                c_int::from(cork),
                ptr::null(),
                ptr::null_mut(),
            );
            if !op.is_null() {
                (self.pulse.pa.pa_operation_unref)(op);
            }
        }
    }

    pub(crate) fn pause(&self) {
        self.cork(true);
    }

    pub(crate) fn resume(&self) {
        self.cork(false);
    }

    pub(crate) fn error(&self) -> Option<Error> {
        let _locked = self.pulse.lock();
        // SAFETY: read under the lock the callbacks run under.
        unsafe { (*self.io.get()).error.clone() }
    }
}

impl Drop for Stream {
    fn drop(&mut self) {
        let pa = self.pulse.pa;
        let _locked = self.pulse.lock();
        // SAFETY: under the lock no callback runs; once cleared none will,
        // so `io` may go after this.
        unsafe {
            (pa.pa_stream_set_state_callback)(self.stream, None, ptr::null_mut());
            (pa.pa_stream_set_write_callback)(self.stream, None, ptr::null_mut());
            (pa.pa_stream_set_read_callback)(self.stream, None, ptr::null_mut());
            (pa.pa_stream_disconnect)(self.stream);
            (pa.pa_stream_unref)(self.stream);
        }
    }
}

pub(crate) use crate::gst::decoder;
pub(crate) use crate::gst::encoder;

/// The rates its AAC encoder takes, where not all of AAC's.
pub(crate) const AAC_RATES: Option<&[u32]> = None;
