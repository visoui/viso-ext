//! macOS and iOS: CoreAudio's I/O units, called straight through the C API.
//!
//! An output stream is an output unit — the HAL's on macOS, RemoteIO on iOS
//! — whose render callback hands the app the unit's own buffer to fill; an
//! input stream is the same unit with its input bus enabled, whose input
//! callback renders the captured block into a buffer made when the unit was
//! set up, sized for the most frames the unit asks at once. Echo
//! cancellation swaps in the voice-processing unit. Both run in interleaved
//! `f32`. Nothing on the realtime thread locks or allocates: the callback
//! and its buffer are touched there only while the unit runs, and
//! everywhere else only once it has stopped.
//!
//! The devices and which one is the default come from the HAL on macOS
//! ([`mac`]), from the audio session's route on iOS ([`ios`]). A stream on
//! no particular device follows the default: on macOS it moves its unit to
//! the new one, on iOS RemoteIO follows the route itself.

use std::cell::UnsafeCell;
use std::ffi::c_void;
use std::ptr;
use std::sync::atomic::{AtomicU16, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};

use block2::RcBlock;
use objc2::runtime::Bool;
use objc2_av_foundation::{AVAuthorizationStatus, AVCaptureDevice, AVMediaTypeAudio};

use viso_common::Reply;

use crate::{
    Captured, Config, Direction, Error, Format, Frames, OnAudio, PermissionState, Render, Result,
};

mod decode;
mod encode;
#[cfg(target_os = "ios")]
mod ios;
#[cfg(target_os = "ios")]
pub(crate) mod route;
#[cfg(target_os = "ios")]
use ios as host;
#[cfg(target_os = "macos")]
mod mac;
#[cfg(target_os = "macos")]
use mac as host;

pub(crate) use decode::decoder;
pub(crate) use encode::encoder;

/// The rates its AAC encoder takes, where not all of AAC's.
pub(crate) const AAC_RATES: Option<&[u32]> = None;
pub(crate) use host::{apply_session, devices, resume_session, watch_devices};

/// A four-character code, as CoreAudio spells its constants.
const fn code(name: &[u8; 4]) -> u32 {
    u32::from_be_bytes(*name)
}

type OSStatus = i32;
type AudioUnit = *mut c_void;
type AudioComponent = *mut c_void;

#[repr(C)]
struct AudioComponentDescription {
    component_type: u32,
    component_sub_type: u32,
    component_manufacturer: u32,
    component_flags: u32,
    component_flags_mask: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct AudioStreamBasicDescription {
    sample_rate: f64,
    format_id: u32,
    format_flags: u32,
    bytes_per_packet: u32,
    frames_per_packet: u32,
    bytes_per_frame: u32,
    channels_per_frame: u32,
    bits_per_channel: u32,
    reserved: u32,
}

#[repr(C)]
struct AudioBuffer {
    number_channels: u32,
    data_byte_size: u32,
    data: *mut c_void,
}

/// An `AudioBufferList` of one buffer: interleaved samples need no more.
#[repr(C)]
struct AudioBufferList {
    number_buffers: u32,
    buffers: [AudioBuffer; 1],
}

#[repr(C)]
struct SmpteTime {
    subframes: i16,
    subframe_divisor: i16,
    counter: u32,
    kind: u32,
    flags: u32,
    hours: i16,
    minutes: i16,
    seconds: i16,
    frames: i16,
}

#[repr(C)]
struct AudioTimeStamp {
    sample_time: f64,
    host_time: u64,
    rate_scalar: f64,
    word_clock_time: u64,
    smpte_time: SmpteTime,
    flags: u32,
    reserved: u32,
}

type RenderCallback = unsafe extern "C" fn(
    refcon: *mut c_void,
    flags: *mut u32,
    time: *const AudioTimeStamp,
    bus: u32,
    frames: u32,
    data: *mut AudioBufferList,
) -> OSStatus;

#[repr(C)]
struct AURenderCallbackStruct {
    input_proc: RenderCallback,
    input_proc_ref_con: *mut c_void,
}

#[link(name = "AudioToolbox", kind = "framework")]
unsafe extern "C" {
    fn AudioComponentFindNext(
        component: AudioComponent,
        description: *const AudioComponentDescription,
    ) -> AudioComponent;
    fn AudioComponentInstanceNew(component: AudioComponent, unit: *mut AudioUnit) -> OSStatus;
    fn AudioComponentInstanceDispose(unit: AudioUnit) -> OSStatus;
    fn AudioUnitInitialize(unit: AudioUnit) -> OSStatus;
    fn AudioUnitUninitialize(unit: AudioUnit) -> OSStatus;
    fn AudioUnitSetProperty(
        unit: AudioUnit,
        id: u32,
        scope: u32,
        element: u32,
        data: *const c_void,
        size: u32,
    ) -> OSStatus;
    fn AudioUnitGetProperty(
        unit: AudioUnit,
        id: u32,
        scope: u32,
        element: u32,
        data: *mut c_void,
        size: *mut u32,
    ) -> OSStatus;
    fn AudioOutputUnitStart(unit: AudioUnit) -> OSStatus;
    fn AudioOutputUnitStop(unit: AudioUnit) -> OSStatus;
    fn AudioUnitRender(
        unit: AudioUnit,
        flags: *mut u32,
        time: *const AudioTimeStamp,
        bus: u32,
        frames: u32,
        data: *mut AudioBufferList,
    ) -> OSStatus;
}

const TYPE_OUTPUT: u32 = code(b"auou");
#[cfg(target_os = "macos")]
const SUB_TYPE_HAL: u32 = code(b"ahal");
#[cfg(target_os = "ios")]
const SUB_TYPE_REMOTE_IO: u32 = code(b"rioc");
const SUB_TYPE_VOICE_PROCESSING: u32 = code(b"vpio");
const MANUFACTURER_APPLE: u32 = code(b"appl");

const SCOPE_GLOBAL: u32 = 0;
const SCOPE_INPUT: u32 = 1;
const SCOPE_OUTPUT: u32 = 2;
/// The bus the unit plays out of.
const BUS_OUTPUT: u32 = 0;
/// The bus the unit captures into.
const BUS_INPUT: u32 = 1;

const PROPERTY_STREAM_FORMAT: u32 = 8;
const PROPERTY_MAXIMUM_FRAMES_PER_SLICE: u32 = 14;
const PROPERTY_SET_RENDER_CALLBACK: u32 = 23;
#[cfg(target_os = "macos")]
const PROPERTY_CURRENT_DEVICE: u32 = 2000;
const PROPERTY_ENABLE_IO: u32 = 2003;
/// `kAudioUnitRenderAction_OutputIsSilence`.
const RENDER_OUTPUT_IS_SILENCE: u32 = 1 << 4;
const PROPERTY_SET_INPUT_CALLBACK: u32 = 2005;
#[cfg(target_os = "macos")]
const PROPERTY_BUFFER_FRAME_SIZE: u32 = code(b"fsiz");

const FORMAT_LINEAR_PCM: u32 = code(b"lpcm");
const FLAG_IS_FLOAT: u32 = 1;
const FLAG_IS_PACKED: u32 = 8;

/// The most frames a block holds where the unit does not say: what the
/// system asks with the screen locked.
const MAXIMUM_FRAMES: u32 = 4096;

/// Turns a status into a result, naming what failed.
fn check(status: OSStatus, what: &str) -> Result<()> {
    if status == 0 {
        Ok(())
    } else {
        Err(Error::Platform(format!("{what} failed ({status})")))
    }
}

/// Sets property `id` of `unit` to `value`.
///
/// # Safety
///
/// `unit` is a live unit and `T` the type the property holds.
unsafe fn set<T>(unit: AudioUnit, id: u32, scope: u32, element: u32, value: &T) -> OSStatus {
    // SAFETY: the caller's contract; the value is read for its size only.
    unsafe {
        AudioUnitSetProperty(
            unit,
            id,
            scope,
            element,
            ptr::from_ref(value).cast(),
            size_of::<T>() as u32,
        )
    }
}

/// Reads property `id` of `unit`.
///
/// # Safety
///
/// `unit` is a live unit and `T` the type the property holds.
unsafe fn get<T: Default>(unit: AudioUnit, id: u32, scope: u32, element: u32) -> Option<T> {
    let mut value = T::default();
    let mut size = size_of::<T>() as u32;
    // SAFETY: the caller's contract; the unit writes at most `size` bytes.
    let status = unsafe {
        AudioUnitGetProperty(
            unit,
            id,
            scope,
            element,
            ptr::from_mut(&mut value).cast(),
            &mut size,
        )
    };
    (status == 0).then_some(value)
}

/// Interleaved `f32` at `rate`, `channels` to a frame.
fn interleaved(rate: u32, channels: u16) -> AudioStreamBasicDescription {
    let frame = 4 * u32::from(channels);
    AudioStreamBasicDescription {
        sample_rate: f64::from(rate),
        format_id: FORMAT_LINEAR_PCM,
        format_flags: FLAG_IS_FLOAT | FLAG_IS_PACKED,
        bytes_per_packet: frame,
        frames_per_packet: 1,
        bytes_per_frame: frame,
        channels_per_frame: u32::from(channels),
        bits_per_channel: 32,
        reserved: 0,
    }
}

/// A device a stream runs on, as the host names it, and how it runs.
pub(crate) struct Target {
    /// The HAL's device on macOS; nothing on iOS, where the route decides.
    device: u32,
    sample_rate: u32,
    channels: u16,
}

/// What the realtime thread touches: only while the unit runs, and
/// elsewhere only once it has stopped.
struct Io {
    unit: AudioUnit,
    callback: Callback,
    /// Where an input renders what it captured.
    scratch: Vec<f32>,
    position: u64,
    sample_rate: u32,
    channels: u16,
}

enum Callback {
    Render(Render),
    Capture(OnAudio),
}

/// What steers a unit, off the realtime thread.
struct Control {
    /// `None` once the stream is dropped.
    unit: Option<AudioUnit>,
    /// The device the unit runs on.
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    device: u32,
    /// Whether the app paused it.
    paused: bool,
    /// Whether it waits for the user's leave to capture.
    waiting: bool,
    /// Whether the unit is running.
    running: bool,
}

/// One stream's unit and callback, shared with what moves it to a new
/// default and with the permission's answer.
pub(crate) struct Shared {
    direction: Direction,
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    config: Config,
    control: Mutex<Control>,
    io: UnsafeCell<Io>,
    sample_rate: AtomicU32,
    channels: AtomicU16,
    error: Mutex<Option<Error>>,
}

// SAFETY: `io` is touched by the realtime thread only while the unit runs,
// and by the control paths only under `control` with the unit stopped; the
// callbacks in it are `Send`. The unit handle may be used from any thread.
unsafe impl Send for Shared {}
// SAFETY: as above; every other field is a lock or an atomic.
unsafe impl Sync for Shared {}

impl Shared {
    fn fail(&self, error: Error) {
        let mut slot = self.error.lock().unwrap_or_else(|e| e.into_inner());
        slot.get_or_insert(error);
    }

    /// Stops the unit, if it runs.
    fn stop(&self, control: &mut Control) {
        if let (Some(unit), true) = (control.unit, control.running) {
            // SAFETY: a live unit; stopping waits for its callback to return.
            unsafe { AudioOutputUnitStop(unit) };
            control.running = false;
        }
    }

    /// Starts the unit unless paused, waiting, held by an interruption, or
    /// failed.
    fn start(&self, control: &mut Control) {
        let failed = self.error.lock().map_or(true, |e| e.is_some());
        if control.running || control.paused || control.waiting || host::held() || failed {
            return;
        }
        if let Some(unit) = control.unit {
            // SAFETY: a live, initialized unit.
            let status = unsafe { AudioOutputUnitStart(unit) };
            match check(status, "starting the audio unit") {
                Ok(()) => control.running = true,
                Err(error) => self.fail(error),
            }
        }
    }

    /// Moves the stream to `target`'s device, in its format.
    #[cfg(target_os = "macos")]
    fn retarget(&self, target: &Target) {
        let mut control = self.control.lock().unwrap_or_else(|e| e.into_inner());
        let Some(unit) = control.unit else {
            return;
        };
        if control.device == target.device {
            return;
        }
        self.stop(&mut control);
        // SAFETY: the unit is stopped, so the realtime thread is out of
        // `io`; it is reconfigured as it was set up.
        let result = unsafe {
            AudioUnitUninitialize(unit);
            let result = configure(unit, self.direction, &self.config, target, false)
                .and_then(|()| check(AudioUnitInitialize(unit), "initializing the audio unit"));
            let io = &mut *self.io.get();
            self.resize(io, unit, target);
            result
        };
        control.device = target.device;
        match result {
            Ok(()) => self.start(&mut control),
            Err(error) => self.fail(error),
        }
    }

    /// Makes `io` run in `target`'s format, its buffer sized for the most
    /// frames the unit asks at once.
    ///
    /// # Safety
    ///
    /// The unit is stopped and live.
    unsafe fn resize(&self, io: &mut Io, unit: AudioUnit, target: &Target) {
        io.sample_rate = target.sample_rate;
        io.channels = target.channels;
        self.sample_rate
            .store(target.sample_rate, Ordering::Relaxed);
        self.channels.store(target.channels, Ordering::Relaxed);
        if self.direction == Direction::Input {
            // SAFETY: the caller's contract.
            let most =
                unsafe { get::<u32>(unit, PROPERTY_MAXIMUM_FRAMES_PER_SLICE, SCOPE_GLOBAL, 0) }
                    .unwrap_or(MAXIMUM_FRAMES)
                    .max(MAXIMUM_FRAMES);
            io.scratch = vec![0.0; most as usize * usize::from(target.channels)];
        }
    }

    /// Answers the user's leave to capture.
    fn allowed(&self, granted: bool) {
        let mut control = self.control.lock().unwrap_or_else(|e| e.into_inner());
        control.waiting = false;
        if granted {
            self.start(&mut control);
        } else {
            self.fail(Error::Denied);
        }
    }
}

/// Points `unit` at `target` — its device, its format, its block size —
/// and, when `first`, enables its buses.
///
/// # Safety
///
/// `unit` is a live, uninitialized I/O unit.
unsafe fn configure(
    unit: AudioUnit,
    direction: Direction,
    config: &Config,
    target: &Target,
    first: bool,
) -> Result<()> {
    let format = interleaved(target.sample_rate, target.channels);
    // SAFETY: the caller's contract; each property is set with its type.
    unsafe {
        if first && direction == Direction::Input {
            let (on, off) = (1u32, 0u32);
            check(
                set(unit, PROPERTY_ENABLE_IO, SCOPE_INPUT, BUS_INPUT, &on),
                "enabling the input",
            )?;
            // The voice-processing unit cancels what its output plays from
            // what its input hears, so its output stays on, silent.
            if !config.echo_cancellation {
                check(
                    set(unit, PROPERTY_ENABLE_IO, SCOPE_OUTPUT, BUS_OUTPUT, &off),
                    "disabling the output",
                )?;
            }
        }
        host::bind(unit, direction, config, target)?;
        let (scope, bus) = match direction {
            Direction::Output => (SCOPE_INPUT, BUS_OUTPUT),
            Direction::Input => (SCOPE_OUTPUT, BUS_INPUT),
        };
        check(
            set(unit, PROPERTY_STREAM_FORMAT, scope, bus, &format),
            "setting the stream format",
        )?;
        let most = config.buffer_frames.unwrap_or(0).max(MAXIMUM_FRAMES);
        set(
            unit,
            PROPERTY_MAXIMUM_FRAMES_PER_SLICE,
            SCOPE_GLOBAL,
            0,
            &most,
        );
        #[cfg(target_os = "macos")]
        if let Some(frames) = config.buffer_frames {
            set(unit, PROPERTY_BUFFER_FRAME_SIZE, SCOPE_GLOBAL, 0, &frames);
        }
    }
    Ok(())
}

/// The render callback: the app fills the unit's buffer.
unsafe extern "C" fn render(
    refcon: *mut c_void,
    _flags: *mut u32,
    _time: *const AudioTimeStamp,
    _bus: u32,
    frames: u32,
    data: *mut AudioBufferList,
) -> OSStatus {
    // SAFETY: `refcon` is the stream's `Shared`, alive while its unit is;
    // the realtime thread alone touches `io` while the unit runs. The unit
    // hands one interleaved buffer of `frames` frames in the format set.
    unsafe {
        let shared = &*refcon.cast::<Shared>();
        let io = &mut *shared.io.get();
        let Some(list) = data.as_mut() else {
            return 0;
        };
        let buffer = &mut list.buffers[0];
        let len = (buffer.data_byte_size / 4) as usize;
        if list.number_buffers != 1 || buffer.data.is_null() {
            return 0;
        }
        let samples = std::slice::from_raw_parts_mut(buffer.data.cast::<f32>(), len);
        samples.fill(0.0);
        if let Callback::Render(render) = &mut io.callback {
            render(Frames {
                samples,
                channels: io.channels,
                sample_rate: io.sample_rate,
                position: io.position,
            });
        }
        io.position += u64::from(frames);
    }
    0
}

/// The voice-processing unit's output: silence, so it plays nothing while
/// it cancels what the system plays from what its input hears.
unsafe extern "C" fn silent(
    _refcon: *mut c_void,
    flags: *mut u32,
    _time: *const AudioTimeStamp,
    _bus: u32,
    _frames: u32,
    data: *mut AudioBufferList,
) -> OSStatus {
    // SAFETY: the unit hands a list of `number_buffers` buffers laid out
    // one after another from `buffers`, each `data_byte_size` bytes long.
    unsafe {
        if let Some(list) = data.as_mut() {
            let first = list.buffers.as_mut_ptr();
            for i in 0..list.number_buffers as usize {
                let buffer = &mut *first.add(i);
                if !buffer.data.is_null() {
                    ptr::write_bytes(buffer.data.cast::<u8>(), 0, buffer.data_byte_size as usize);
                }
            }
        }
        if let Some(flags) = flags.as_mut() {
            *flags |= RENDER_OUTPUT_IS_SILENCE;
        }
    }
    0
}

/// The input callback: the captured block is rendered into the buffer made
/// for it and handed to the app.
unsafe extern "C" fn captured(
    refcon: *mut c_void,
    flags: *mut u32,
    time: *const AudioTimeStamp,
    bus: u32,
    frames: u32,
    _data: *mut AudioBufferList,
) -> OSStatus {
    // SAFETY: as in `render`; the buffer list points into `scratch`, which
    // holds the most frames the unit asks at once.
    unsafe {
        let shared = &*refcon.cast::<Shared>();
        let io = &mut *shared.io.get();
        let len = frames as usize * usize::from(io.channels);
        if len > io.scratch.len() {
            return 0;
        }
        let mut list = AudioBufferList {
            number_buffers: 1,
            buffers: [AudioBuffer {
                number_channels: u32::from(io.channels),
                data_byte_size: (len * 4) as u32,
                data: io.scratch.as_mut_ptr().cast(),
            }],
        };
        let status = AudioUnitRender(io.unit, flags, time, bus, frames, &mut list);
        if status != 0 {
            return status;
        }
        let got = (list.buffers[0].data_byte_size / 4) as usize;
        if let Callback::Capture(on_audio) = &mut io.callback {
            on_audio(Captured {
                samples: &io.scratch[..got.min(len)],
                channels: io.channels,
                sample_rate: io.sample_rate,
                position: io.position,
            });
        }
        io.position += u64::from(frames);
    }
    0
}

/// A stream through an I/O unit.
pub(crate) struct Stream {
    shared: Arc<Shared>,
    /// What moves the stream with the default device, or keeps it in the
    /// session, stopped once its unit is gone.
    _follow: Option<crate::Subscription>,
}

impl Stream {
    pub(crate) fn output(config: &Config, render: Render) -> Result<Stream> {
        Stream::open(Direction::Output, config, Callback::Render(render))
    }

    pub(crate) fn input(config: &Config, on_audio: OnAudio) -> Result<Stream> {
        let access = microphone_access();
        if access == PermissionState::Denied {
            return Err(Error::Denied);
        }
        let stream = Stream::open(Direction::Input, config, Callback::Capture(on_audio))?;
        if access == PermissionState::Prompt {
            let shared = Arc::downgrade(&stream.shared);
            request_microphone(Box::new(move |granted| {
                if let Some(shared) = shared.upgrade() {
                    shared.allowed(granted);
                }
            }));
        }
        Ok(stream)
    }

    fn open(direction: Direction, config: &Config, callback: Callback) -> Result<Stream> {
        host::prepare(direction, config)?;
        let mut target = host::target(direction, config)?;
        let voice = direction == Direction::Input && config.echo_cancellation;
        let description = AudioComponentDescription {
            component_type: TYPE_OUTPUT,
            component_sub_type: if voice {
                SUB_TYPE_VOICE_PROCESSING
            } else {
                #[cfg(target_os = "macos")]
                {
                    SUB_TYPE_HAL
                }
                #[cfg(target_os = "ios")]
                {
                    SUB_TYPE_REMOTE_IO
                }
            },
            component_manufacturer: MANUFACTURER_APPLE,
            component_flags: 0,
            component_flags_mask: 0,
        };
        let mut unit: AudioUnit = ptr::null_mut();
        // SAFETY: the description is the system's own I/O unit; the unit
        // made is owned by the stream and disposed of once, on drop.
        unsafe {
            let component = AudioComponentFindNext(ptr::null_mut(), &description);
            if component.is_null() {
                return Err(Error::Unsupported);
            }
            check(
                AudioComponentInstanceNew(component, &mut unit),
                "making the audio unit",
            )?;
        }
        if voice {
            // The voice-processing unit hands over its input at its own
            // rate alone, whatever the device's.
            // SAFETY: the unit is live; the property holds a stream format.
            let own = unsafe {
                get::<AudioStreamBasicDescription>(
                    unit,
                    PROPERTY_STREAM_FORMAT,
                    SCOPE_OUTPUT,
                    BUS_INPUT,
                )
            };
            if let Some(own) = own.filter(|f| f.sample_rate >= 1.0) {
                target.sample_rate = own.sample_rate as u32;
            }
        }
        let shared = Arc::new(Shared {
            direction,
            config: config.clone(),
            control: Mutex::new(Control {
                unit: Some(unit),
                device: target.device,
                paused: false,
                waiting: direction == Direction::Input
                    && microphone_access() == PermissionState::Prompt,
                running: false,
            }),
            io: UnsafeCell::new(Io {
                unit,
                callback,
                scratch: Vec::new(),
                position: 0,
                sample_rate: target.sample_rate,
                channels: target.channels,
            }),
            sample_rate: AtomicU32::new(target.sample_rate),
            channels: AtomicU16::new(target.channels),
            error: Mutex::new(None),
        });
        let refcon = AURenderCallbackStruct {
            input_proc: match direction {
                Direction::Output => render,
                Direction::Input => captured,
            },
            input_proc_ref_con: Arc::as_ptr(&shared).cast_mut().cast(),
        };
        // SAFETY: the unit is fresh and stopped, so nothing else touches
        // `io`; the callback's refcon outlives the unit, which the stream
        // disposes of before dropping its `Shared`.
        let configured = unsafe {
            configure(unit, direction, config, &target, true).and_then(|()| {
                let (id, scope, bus) = match direction {
                    Direction::Output => (PROPERTY_SET_RENDER_CALLBACK, SCOPE_INPUT, BUS_OUTPUT),
                    Direction::Input => (PROPERTY_SET_INPUT_CALLBACK, SCOPE_GLOBAL, 0),
                };
                check(set(unit, id, scope, bus, &refcon), "setting the callback")?;
                if voice {
                    let quiet = AURenderCallbackStruct {
                        input_proc: silent,
                        input_proc_ref_con: ptr::null_mut(),
                    };
                    check(
                        set(
                            unit,
                            PROPERTY_SET_RENDER_CALLBACK,
                            SCOPE_INPUT,
                            BUS_OUTPUT,
                            &quiet,
                        ),
                        "silencing the output",
                    )?;
                }
                check(AudioUnitInitialize(unit), "initializing the audio unit")?;
                shared.resize(&mut *shared.io.get(), unit, &target);
                Ok(())
            })
        };
        let follow = match configured {
            Ok(()) => host::follow(direction, config, Arc::downgrade(&shared))?,
            Err(error) => {
                // SAFETY: the unit never started; it is disposed of here
                // and forgotten.
                unsafe { AudioComponentInstanceDispose(unit) };
                shared
                    .control
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .unit = None;
                return Err(error);
            }
        };
        {
            let mut control = shared.control.lock().unwrap_or_else(|e| e.into_inner());
            shared.start(&mut control);
        }
        if let Some(error) = shared
            .error
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
        {
            return Err(error);
        }
        Ok(Stream {
            shared,
            _follow: follow,
        })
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
        {
            let mut control = self
                .shared
                .control
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            self.shared.stop(&mut control);
            if let Some(unit) = control.unit.take() {
                // SAFETY: the unit is stopped, so its callbacks have
                // returned and will not run again; it is disposed of once.
                unsafe {
                    AudioUnitUninitialize(unit);
                    AudioComponentInstanceDispose(unit);
                }
            }
        }
        // What follows the stream finds no unit to move from here on, and
        // lets the session go only once the unit has.
        self._follow.take();
    }
}

pub(crate) fn microphone_access() -> PermissionState {
    // SAFETY: a class method reading the app's standing; the media type is
    // a framework constant.
    let status = unsafe {
        let Some(audio) = AVMediaTypeAudio else {
            return PermissionState::Denied;
        };
        AVCaptureDevice::authorizationStatusForMediaType(audio)
    };
    match status {
        AVAuthorizationStatus::Authorized => PermissionState::Granted,
        AVAuthorizationStatus::NotDetermined => PermissionState::Prompt,
        _ => PermissionState::Denied,
    }
}

pub(crate) fn permission() -> Reply<PermissionState> {
    Reply::ready(Ok(microphone_access()))
}

pub(crate) fn request_permission() -> Reply<PermissionState> {
    crate::asked(microphone_access(), request_microphone)
}

pub(crate) fn request_microphone(done: Box<dyn FnOnce(bool) + Send>) {
    match microphone_access() {
        PermissionState::Granted => return done(true),
        PermissionState::Denied => return done(false),
        PermissionState::Prompt => {}
    }
    let done = Mutex::new(Some(done));
    let handler = RcBlock::new(move |granted: Bool| {
        if let Some(done) = done.lock().ok().and_then(|mut d| d.take()) {
            done(granted.as_bool());
        }
    });
    // SAFETY: the media type is a framework constant; the block is copied
    // by the call and called once, on a queue of the system's.
    unsafe {
        if let Some(audio) = AVMediaTypeAudio {
            AVCaptureDevice::requestAccessForMediaType_completionHandler(audio, &handler);
        }
    }
}
