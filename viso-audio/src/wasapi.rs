//! Windows: WASAPI in shared mode, event-driven, `f32` interleaved at the
//! rate and channels asked — the audio engine converts to the device's mix
//! format — written straight into the engine's buffer and read straight out
//! of it.
//!
//! Each stream runs on a thread of its own, in the COM multithreaded
//! apartment and registered with MMCSS as pro audio, which owns every COM
//! object the stream uses and waits on the engine's buffer event and on a
//! wake event the stream's controls set. A stream on no particular device
//! opens again on the new default when the user changes it, or when its
//! device goes; one on a chosen device fails then. The devices' comings and
//! goings are heard by one notification client, registered on a thread kept
//! for it; device ids are the endpoint ids, stable while plugged in.

use std::sync::atomic::{AtomicBool, AtomicU16, AtomicU32, AtomicU64, Ordering};
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread::JoinHandle;

use viso_common::{Reply, ServiceError};
use windows::Security::Authorization::AppCapabilityAccess::{
    AppCapability, AppCapabilityAccessStatus,
};
use windows::Win32::Devices::FunctionDiscovery::PKEY_Device_FriendlyName;
use windows::Win32::Foundation::{CloseHandle, E_ACCESSDENIED, HANDLE, PROPERTYKEY, WAIT_OBJECT_0};
use windows::Win32::Media::Audio::{
    AUDCLNT_BUFFERFLAGS_SILENT, AUDCLNT_E_DEVICE_INVALIDATED, AUDCLNT_SHAREMODE_SHARED,
    AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM, AUDCLNT_STREAMFLAGS_EVENTCALLBACK,
    AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY, AudioCategory_Communications,
    AudioCategory_GameEffects, AudioCategory_Media, AudioCategory_Speech, AudioClientProperties,
    DEVICE_STATE, DEVICE_STATE_ACTIVE, EDataFlow, ERole, IAudioCaptureClient, IAudioClient,
    IAudioClient2, IAudioRenderClient, IMMDevice, IMMDeviceEnumerator, IMMNotificationClient,
    IMMNotificationClient_Impl, MMDeviceEnumerator, WAVEFORMATEX, WAVEFORMATEXTENSIBLE,
    WAVEFORMATEXTENSIBLE_0, eCapture, eConsole, eRender,
};
use windows::Win32::System::Com::{
    CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree,
    CoUninitialize, STGM_READ,
};
use windows::Win32::System::Threading::{
    AvRevertMmThreadCharacteristics, AvSetMmThreadCharacteristicsW, CreateEventW, SetEvent,
    WaitForMultipleObjects,
};
use windows::core::{GUID, HSTRING, Interface, PCWSTR, implement, w};

use crate::{
    Captured, Config, Device, DeviceId, Direction, Error, Format, Frames, OnAudio, PermissionState,
    Render, Result, Subscription,
};

const WAVE_FORMAT_EXTENSIBLE: u16 = 0xFFFE;
/// `KSDATAFORMAT_SUBTYPE_IEEE_FLOAT`.
const SUBTYPE_FLOAT: GUID = GUID::from_u128(0x00000003_0000_0010_8000_00aa00389b71);
/// The engine's buffer where the app does not say: 20 ms, in 100 ns units.
const BUFFER: i64 = 200_000;

fn failed(what: &str) -> impl Fn(windows::core::Error) -> Error + '_ {
    move |e| {
        if e.code() == E_ACCESSDENIED {
            Error::Denied
        } else if e.code() == AUDCLNT_E_DEVICE_INVALIDATED {
            Error::DeviceLost
        } else {
            Error::Platform(format!("{what}: {e}"))
        }
    }
}

fn flow(direction: Direction) -> EDataFlow {
    match direction {
        Direction::Output => eRender,
        Direction::Input => eCapture,
    }
}

/// Runs `f` on a fresh thread inside the multithreaded apartment.
fn in_apartment<R: Send + 'static>(f: impl FnOnce() -> R + Send + 'static) -> Option<R> {
    std::thread::spawn(move || {
        // SAFETY: initializes COM on this new thread, undone below.
        if unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.is_err() {
            return None;
        }
        let result = f();
        // SAFETY: balances the initialization above.
        unsafe { CoUninitialize() };
        Some(result)
    })
    .join()
    .ok()
    .flatten()
}

/// The device enumerator.
///
/// # Safety
///
/// COM is initialized on this thread.
unsafe fn enumerator() -> Result<IMMDeviceEnumerator> {
    // SAFETY: the caller's contract.
    unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL) }
        .map_err(failed("listing the audio devices"))
}

/// A COM string, read and freed.
///
/// # Safety
///
/// `text` is a string COM allocated, handed over.
unsafe fn taken(text: windows::core::PWSTR) -> String {
    // SAFETY: the caller's contract; freed once with COM's allocator.
    unsafe {
        let read = text.to_string().unwrap_or_default();
        CoTaskMemFree(Some(text.0.cast()));
        read
    }
}

/// The endpoint's id.
///
/// # Safety
///
/// COM is initialized on this thread.
unsafe fn id_of(device: &IMMDevice) -> Option<String> {
    // SAFETY: the caller's contract; the id is COM's to free, and is.
    unsafe { device.GetId().ok().map(|id| taken(id)) }
}

/// The endpoint's mix format: its rate and channels.
///
/// # Safety
///
/// COM is initialized on this thread.
unsafe fn mix_of(device: &IMMDevice) -> Option<(u32, u16)> {
    // SAFETY: the caller's contract; the mix format is read and freed with
    // COM's allocator.
    unsafe {
        let client: IAudioClient = device.Activate(CLSCTX_ALL, None).ok()?;
        let mix = client.GetMixFormat().ok()?;
        let found = ((*mix).nSamplesPerSec, (*mix).nChannels);
        CoTaskMemFree(Some(mix.cast()));
        Some(found)
    }
}

pub(crate) fn devices() -> Vec<Device> {
    in_apartment(|| {
        let mut out = Vec::new();
        // SAFETY: COM is initialized on this thread; each object is used
        // with its own interface's methods.
        unsafe {
            let Ok(devices) = enumerator() else {
                return out;
            };
            for direction in [Direction::Output, Direction::Input] {
                let default = devices
                    .GetDefaultAudioEndpoint(flow(direction), eConsole)
                    .ok()
                    .and_then(|d| id_of(&d));
                let Ok(all) = devices.EnumAudioEndpoints(flow(direction), DEVICE_STATE_ACTIVE)
                else {
                    continue;
                };
                for i in 0..all.GetCount().unwrap_or(0) {
                    let Ok(device) = all.Item(i) else {
                        continue;
                    };
                    let Some(id) = id_of(&device) else {
                        continue;
                    };
                    let name = device
                        .OpenPropertyStore(STGM_READ)
                        .and_then(|store| store.GetValue(&PKEY_Device_FriendlyName))
                        .map(|value| value.to_string())
                        .unwrap_or_else(|_| id.clone());
                    let (sample_rate, channels) = mix_of(&device).unwrap_or((48_000, 2));
                    out.push(Device {
                        is_default: default.as_deref() == Some(id.as_str()),
                        id: DeviceId(id),
                        name,
                        direction,
                        channels,
                        sample_rate,
                    });
                }
            }
        }
        out
    })
    .unwrap_or_default()
}

/// What the notification client tells: devices changed, or the default of
/// a direction did.
#[derive(Clone, Copy, PartialEq)]
enum Notice {
    Devices,
    Default(Direction),
}

/// Who hears the notices, by key.
static LISTENERS: Mutex<Vec<(u64, Sender<Notice>)>> = Mutex::new(Vec::new());
static NEXT_KEY: AtomicU64 = AtomicU64::new(1);

fn tell(notice: Notice) {
    if let Ok(listeners) = LISTENERS.lock() {
        for (_, listener) in listeners.iter() {
            let _ = listener.send(notice);
        }
    }
}

#[implement(IMMNotificationClient)]
struct Notifier;

impl IMMNotificationClient_Impl for Notifier_Impl {
    fn OnDeviceStateChanged(
        &self,
        _id: &PCWSTR,
        _state: DEVICE_STATE,
    ) -> windows::core::Result<()> {
        tell(Notice::Devices);
        Ok(())
    }

    fn OnDeviceAdded(&self, _id: &PCWSTR) -> windows::core::Result<()> {
        tell(Notice::Devices);
        Ok(())
    }

    fn OnDeviceRemoved(&self, _id: &PCWSTR) -> windows::core::Result<()> {
        tell(Notice::Devices);
        Ok(())
    }

    fn OnDefaultDeviceChanged(
        &self,
        flow: EDataFlow,
        role: ERole,
        _id: &PCWSTR,
    ) -> windows::core::Result<()> {
        if role == eConsole {
            tell(Notice::Devices);
            tell(Notice::Default(if flow == eCapture {
                Direction::Input
            } else {
                Direction::Output
            }));
        }
        Ok(())
    }

    fn OnPropertyValueChanged(
        &self,
        _id: &PCWSTR,
        _key: &PROPERTYKEY,
    ) -> windows::core::Result<()> {
        Ok(())
    }
}

/// Registers the notification client once, on a thread kept in the
/// apartment for as long as the process runs; whether it is.
fn hub() -> bool {
    static HUB: OnceLock<bool> = OnceLock::new();
    *HUB.get_or_init(|| {
        let (ready, registered) = mpsc::channel();
        let spawned = std::thread::Builder::new()
            .name("viso-audio devices".into())
            .spawn(move || {
                // SAFETY: COM is initialized on this thread, which then parks
                // for good, keeping the enumerator and the client registered.
                unsafe {
                    if CoInitializeEx(None, COINIT_MULTITHREADED).is_err() {
                        let _ = ready.send(false);
                        return;
                    }
                    let Ok(devices) = enumerator() else {
                        let _ = ready.send(false);
                        return;
                    };
                    let client: IMMNotificationClient = Notifier.into();
                    let ok = devices
                        .RegisterEndpointNotificationCallback(&client)
                        .is_ok();
                    let _ = ready.send(ok);
                    loop {
                        std::thread::park();
                    }
                }
            });
        spawned.is_ok() && registered.recv().unwrap_or(false)
    })
}

/// Hears the notices until the key is forgotten.
fn listen() -> Option<(u64, mpsc::Receiver<Notice>)> {
    if !hub() {
        return None;
    }
    let key = NEXT_KEY.fetch_add(1, Ordering::Relaxed);
    let (sender, notices) = mpsc::channel();
    LISTENERS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .push((key, sender));
    Some((key, notices))
}

fn forget(key: u64) {
    LISTENERS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .retain(|(k, _)| *k != key);
}

pub(crate) fn watch_devices(mut on_change: Box<dyn FnMut() + Send>) -> Result<Subscription> {
    let (key, notices) = listen().ok_or(Error::Unsupported)?;
    std::thread::Builder::new()
        .name("viso-audio watch".into())
        .spawn(move || {
            while let Ok(notice) = notices.recv() {
                let mut devices = notice == Notice::Devices;
                while let Ok(more) = notices.try_recv() {
                    devices |= more == Notice::Devices;
                }
                if devices {
                    on_change();
                }
            }
        })
        .map_err(|e| Error::Platform(e.to_string()))?;
    Ok(Subscription::new(move || forget(key)))
}

/// The app's standing in the microphone's privacy setting. A Windows too
/// old to tell (before 10 1903) answers granted: the stream opening tells.
fn capability() -> Option<AppCapability> {
    AppCapability::Create(&HSTRING::from("microphone")).ok()
}

/// A privacy setting's status as a permission state.
fn capability_state(status: AppCapabilityAccessStatus) -> PermissionState {
    match status {
        AppCapabilityAccessStatus::Allowed => PermissionState::Granted,
        AppCapabilityAccessStatus::UserPromptRequired => PermissionState::Prompt,
        _ => PermissionState::Denied,
    }
}

pub(crate) fn permission() -> Reply<PermissionState> {
    let state = capability()
        .and_then(|capability| capability.CheckAccess().ok())
        .map_or(PermissionState::Granted, capability_state);
    Reply::ready(Ok(state))
}

/// Asks where Windows would prompt (a packaged app, or a Windows that
/// prompts desktop apps), else answers the setting as it stands.
pub(crate) fn request_permission() -> Reply<PermissionState> {
    let Some(capability) = capability() else {
        return Reply::ready(Ok(PermissionState::Granted));
    };
    match capability.CheckAccess().map(capability_state) {
        Ok(PermissionState::Prompt) => {}
        Ok(state) => return Reply::ready(Ok(state)),
        Err(_) => return Reply::ready(Ok(PermissionState::Granted)),
    }
    let (completer, reply) = viso_common::reply();
    let asked = capability.RequestAccessAsync().and_then(|operation| {
        operation.when(move |status| {
            completer.complete(
                status
                    .map(capability_state)
                    .map_err(|e| ServiceError::Failed(e.message())),
            )
        })
    });
    match asked {
        Ok(()) => reply,
        Err(error) => Reply::err(ServiceError::Failed(error.message())),
    }
}

/// Nothing to set up: streams are tagged as they open.
pub(crate) fn apply_session(_session: crate::Session) -> Result<()> {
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

/// A kernel event, set from any thread.
#[derive(Clone, Copy)]
struct Event(HANDLE);

// SAFETY: an event handle may be set and waited on from any thread.
unsafe impl Send for Event {}
// SAFETY: as above.
unsafe impl Sync for Event {}

/// What the stream's controls and its thread share.
struct Shared {
    paused: AtomicBool,
    stop: AtomicBool,
    /// Set when the default it follows changed.
    moved: AtomicBool,
    wake: Event,
    sample_rate: AtomicU32,
    channels: AtomicU16,
    error: Mutex<Option<Error>>,
}

impl Shared {
    fn fail(&self, error: Error) {
        self.error
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get_or_insert(error);
    }

    fn poke(&self) {
        // SAFETY: the stream's own event, closed only once this is dropped.
        let _ = unsafe { SetEvent(self.wake.0) };
    }
}

impl Drop for Shared {
    fn drop(&mut self) {
        // SAFETY: the wake event is this `Shared`'s, closed once, after the
        // last holder is gone.
        let _ = unsafe { CloseHandle(self.wake.0) };
    }
}

/// A stream through WASAPI, on its thread.
pub(crate) struct Stream {
    shared: Arc<Shared>,
    thread: Option<JoinHandle<()>>,
    /// The default changes it follows, forgotten first.
    listening: Option<u64>,
}

/// One opened endpoint's client, as the stream's thread runs it.
struct Session {
    client: IAudioClient,
    render: Option<IAudioRenderClient>,
    capture: Option<IAudioCaptureClient>,
    buffer: Event,
    frames: u32,
    channels: u16,
}

/// Opens what `config` chooses in `direction`, its client initialized and
/// its buffer event set, stopped.
///
/// # Safety
///
/// COM is initialized on this thread.
unsafe fn session(direction: Direction, config: &Config) -> Result<(Session, u32)> {
    // SAFETY: the caller's contract; the mix format is read and freed with
    // COM's allocator, the format handed to `Initialize` lives through it.
    unsafe {
        let devices = enumerator()?;
        let device = match &config.device {
            Some(id) => {
                let wide: Vec<u16> = id.0.encode_utf16().chain([0]).collect();
                devices
                    .GetDevice(PCWSTR(wide.as_ptr()))
                    .map_err(|_| Error::NoDevice)?
            }
            None => devices
                .GetDefaultAudioEndpoint(flow(direction), eConsole)
                .map_err(|_| Error::NoDevice)?,
        };
        let client: IAudioClient = device
            .Activate(CLSCTX_ALL, None)
            .map_err(failed("activating the device"))?;
        let mix = client
            .GetMixFormat()
            .map_err(failed("reading the mix format"))?;
        let (mix_rate, mix_channels) = ((*mix).nSamplesPerSec, (*mix).nChannels);
        CoTaskMemFree(Some(mix.cast()));
        let rate = config.sample_rate.unwrap_or(mix_rate).max(1);
        let channels = crate::channels_for(config, mix_channels);
        let call = crate::session() == crate::Session::Call;
        let category = match (direction, crate::session()) {
            (Direction::Input, _) if call || config.echo_cancellation => {
                Some(AudioCategory_Communications)
            }
            (Direction::Input, _) => None,
            (Direction::Output, crate::Session::Ambient) => Some(AudioCategory_GameEffects),
            (Direction::Output, crate::Session::Playback) => Some(AudioCategory_Media),
            (Direction::Output, crate::Session::Prompt) => Some(AudioCategory_Speech),
            (Direction::Output, crate::Session::Call) => Some(AudioCategory_Communications),
        };
        if let Some(category) = category
            && let Ok(client) = client.cast::<IAudioClient2>()
        {
            let properties = AudioClientProperties {
                cbSize: size_of::<AudioClientProperties>() as u32,
                bIsOffload: false.into(),
                eCategory: category,
                Options: Default::default(),
            };
            let _ = client.SetClientProperties(&properties);
        }
        let align = 4 * channels;
        let format = WAVEFORMATEXTENSIBLE {
            Format: WAVEFORMATEX {
                wFormatTag: WAVE_FORMAT_EXTENSIBLE,
                nChannels: channels,
                nSamplesPerSec: rate,
                nAvgBytesPerSec: rate * u32::from(align),
                nBlockAlign: align,
                wBitsPerSample: 32,
                cbSize: (size_of::<WAVEFORMATEXTENSIBLE>() - size_of::<WAVEFORMATEX>()) as u16,
            },
            Samples: WAVEFORMATEXTENSIBLE_0 {
                wValidBitsPerSample: 32,
            },
            dwChannelMask: match channels {
                1 => 0x4,
                2 => 0x3,
                _ => 0,
            },
            SubFormat: SUBTYPE_FLOAT,
        };
        let duration = config.buffer_frames.map_or(BUFFER, |frames| {
            (i64::from(frames) * 10_000_000 / i64::from(rate)).max(1)
        });
        client
            .Initialize(
                AUDCLNT_SHAREMODE_SHARED,
                AUDCLNT_STREAMFLAGS_EVENTCALLBACK
                    | AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM
                    | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY,
                duration,
                0,
                (&raw const format).cast(),
                None,
            )
            .map_err(failed("initializing the stream"))?;
        let buffer =
            CreateEventW(None, false, false, None).map_err(failed("making the buffer event"))?;
        let opened = client
            .SetEventHandle(buffer)
            .map_err(failed("setting the buffer event"))
            .and_then(|()| {
                client
                    .GetBufferSize()
                    .map_err(failed("reading the buffer size"))
            })
            .and_then(|frames| {
                let (render, capture) = match direction {
                    Direction::Output => (
                        Some(
                            client
                                .GetService()
                                .map_err(failed("opening the renderer"))?,
                        ),
                        None,
                    ),
                    Direction::Input => (
                        None,
                        Some(
                            client
                                .GetService()
                                .map_err(failed("opening the capturer"))?,
                        ),
                    ),
                };
                Ok(Session {
                    client: client.clone(),
                    render,
                    capture,
                    buffer: Event(buffer),
                    frames,
                    channels,
                })
            });
        match opened {
            Ok(session) => Ok((session, rate)),
            Err(error) => {
                let _ = CloseHandle(buffer);
                Err(error)
            }
        }
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        // SAFETY: the session's own client and event, stopped and closed
        // once, on the thread that made them.
        unsafe {
            let _ = self.client.Stop();
            let _ = CloseHandle(self.buffer.0);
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
        // SAFETY: an auto-reset event, closed when `Shared` is dropped.
        let wake = unsafe { CreateEventW(None, false, false, None) }
            .map_err(failed("making the wake event"))?;
        let shared = Arc::new(Shared {
            paused: AtomicBool::new(false),
            stop: AtomicBool::new(false),
            moved: AtomicBool::new(false),
            wake: Event(wake),
            sample_rate: AtomicU32::new(0),
            channels: AtomicU16::new(0),
            error: Mutex::new(None),
        });
        let listening = if config.device.is_none() {
            listen().map(|(key, notices)| {
                let shared = Arc::downgrade(&shared);
                std::thread::spawn(move || {
                    while let Ok(notice) = notices.recv() {
                        let Some(shared) = shared.upgrade() else {
                            return;
                        };
                        if notice == Notice::Default(direction) {
                            shared.moved.store(true, Ordering::Release);
                            shared.poke();
                        }
                    }
                });
                key
            })
        } else {
            None
        };
        let (opened, outcome) = mpsc::channel();
        let config = config.clone();
        let running = Arc::clone(&shared);
        let thread = std::thread::Builder::new()
            .name("viso-audio stream".into())
            .spawn(move || run(direction, &config, callback, &running, opened))
            .map_err(|e| Error::Platform(e.to_string()))?;
        let stream = Stream {
            shared,
            thread: Some(thread),
            listening,
        };
        match outcome.recv() {
            Ok(Ok(())) => Ok(stream),
            Ok(Err(error)) => Err(error),
            Err(_) => Err(Error::Platform("the audio thread ended".into())),
        }
    }

    pub(crate) fn format(&self) -> Format {
        Format {
            sample_rate: self.shared.sample_rate.load(Ordering::Relaxed),
            channels: self.shared.channels.load(Ordering::Relaxed),
        }
    }

    pub(crate) fn pause(&self) {
        self.shared.paused.store(true, Ordering::Release);
        self.shared.poke();
    }

    pub(crate) fn resume(&self) {
        self.shared.paused.store(false, Ordering::Release);
        self.shared.poke();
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
        if let Some(key) = self.listening.take() {
            forget(key);
        }
        self.shared.stop.store(true, Ordering::Release);
        self.shared.poke();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// The stream's thread: opens the session, tells how that went, then fills
/// or drains the engine's buffer each time it signals, opening again when
/// the default moves or the device goes.
fn run(
    direction: Direction,
    config: &Config,
    mut callback: Callback,
    shared: &Shared,
    opened: Sender<Result<()>>,
) {
    // SAFETY: COM is initialized on this thread and undone at its end; every
    // COM object the stream uses is made, used and released here. The
    // engine's buffers are valid between `GetBuffer` and `ReleaseBuffer`.
    unsafe {
        if CoInitializeEx(None, COINIT_MULTITHREADED).is_err() {
            let _ = opened.send(Err(Error::Platform("initializing COM failed".into())));
            return;
        }
        let mut task = 0;
        let mmcss = AvSetMmThreadCharacteristicsW(w!("Pro Audio"), &mut task).ok();
        let mut opened = Some(opened);
        let mut position = 0u64;
        let mut silence: Vec<f32> = Vec::new();
        'sessions: while !shared.stop.load(Ordering::Acquire) {
            let (session, rate) = match session(direction, config) {
                Ok(found) => found,
                Err(error) => {
                    match opened.take() {
                        Some(opened) => drop(opened.send(Err(error))),
                        None => shared.fail(error),
                    }
                    break;
                }
            };
            shared.sample_rate.store(rate, Ordering::Relaxed);
            shared.channels.store(session.channels, Ordering::Relaxed);
            if direction == Direction::Input {
                silence = vec![0.0; session.frames as usize * usize::from(session.channels)];
            }
            if let Some(opened) = opened.take() {
                let _ = opened.send(Ok(()));
            }
            let mut running = false;
            let channels = usize::from(session.channels);
            loop {
                if shared.stop.load(Ordering::Acquire) {
                    break 'sessions;
                }
                if shared.moved.swap(false, Ordering::AcqRel) {
                    continue 'sessions;
                }
                let paused = shared.paused.load(Ordering::Acquire);
                if paused && running {
                    let _ = session.client.Stop();
                    running = false;
                } else if !paused && !running {
                    if let Err(error) = session.client.Start() {
                        shared.fail(failed("starting the stream")(error));
                        break 'sessions;
                    }
                    running = true;
                }
                let waited = WaitForMultipleObjects(&[session.buffer.0, shared.wake.0], false, 200);
                if waited != WAIT_OBJECT_0 || !running {
                    continue;
                }
                let step = match &mut callback {
                    Callback::Render(render) => (|| -> windows::core::Result<()> {
                        let renderer = session.render.as_ref().expect("a renderer");
                        let padding = session.client.GetCurrentPadding()?;
                        let free = session.frames.saturating_sub(padding);
                        if free == 0 {
                            return Ok(());
                        }
                        let data = renderer.GetBuffer(free)?;
                        let samples = std::slice::from_raw_parts_mut(
                            data.cast::<f32>(),
                            free as usize * channels,
                        );
                        samples.fill(0.0);
                        render(Frames {
                            samples,
                            channels: session.channels,
                            sample_rate: rate,
                            position,
                        });
                        position += u64::from(free);
                        renderer.ReleaseBuffer(free, 0)
                    })(),
                    Callback::Capture(on_audio) => (|| -> windows::core::Result<()> {
                        let capturer = session.capture.as_ref().expect("a capturer");
                        while capturer.GetNextPacketSize()? > 0 {
                            let mut data = std::ptr::null_mut();
                            let (mut frames, mut flags) = (0, 0);
                            capturer.GetBuffer(&mut data, &mut frames, &mut flags, None, None)?;
                            let len = frames as usize * channels;
                            let samples = if flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32 != 0
                                || data.is_null()
                            {
                                &silence[..len.min(silence.len())]
                            } else {
                                std::slice::from_raw_parts(data.cast::<f32>(), len)
                            };
                            on_audio(Captured {
                                samples,
                                channels: session.channels,
                                sample_rate: rate,
                                position,
                            });
                            position += u64::from(frames);
                            capturer.ReleaseBuffer(frames)?;
                        }
                        Ok(())
                    })(),
                };
                if let Err(error) = step {
                    let lost = error.code() == AUDCLNT_E_DEVICE_INVALIDATED;
                    if lost && config.device.is_none() {
                        continue 'sessions;
                    }
                    shared.fail(if lost {
                        Error::DeviceLost
                    } else {
                        failed("running the stream")(error)
                    });
                    break 'sessions;
                }
            }
        }
        if let Some(opened) = opened.take() {
            let _ = opened.send(Err(Error::Platform("the stream stopped".into())));
        }
        if let Some(mmcss) = mmcss {
            let _ = AvRevertMmThreadCharacteristics(mmcss);
        }
        CoUninitialize();
    }
}

pub(crate) use crate::mf::{decoder, encoder};

/// The rates Media Foundation's AAC encoder takes.
pub(crate) const AAC_RATES: Option<&[u32]> = Some(&[44_100, 48_000]);
