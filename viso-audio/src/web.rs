//! The web: Web Audio, one `AudioContext` per stream, and an
//! `AudioWorklet` that moves blocks between the audio thread and the page.
//!
//! The callbacks run on the page's thread, as the module has no other: the
//! worklet hands the page an emptied block of the stream's interleaved
//! samples to fill, or a filled one to read, and takes it back, each block
//! moved rather than copied and the same few going round for the stream's
//! life. An output keeps a few blocks queued ahead of the audio thread, so
//! a busy frame on the page does not starve it.
//!
//! An output on no particular device plays where the browser does, which
//! follows the system's default; one on a device goes there through
//! `setSinkId`, where the browser has it, and fails when the device goes.
//! An input captures the stream `getUserMedia` gives, with the browser's
//! echo cancellation, noise suppression and gain control together when
//! echo cancellation is asked; one on no particular device opens again on
//! the new default when it changes. The browser asks the user the first
//! time an input opens, and lets a stream sound only after the user has
//! touched the page: until then a stream waits, and starts on the first
//! touch or key.
//!
//! The devices and the permission answer later: [`devices`] and
//! [`microphone_access`] tell what was last heard, and the browser names
//! the devices only once the user let the page capture.

use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};
use std::sync::atomic::{AtomicU8, AtomicU16, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use js_sys::{Array, Float32Array, Function, Object, Promise, Reflect};
use viso_common::{Reply, ServiceError, ServiceResult, reply};
use wasm_bindgen::JsCast;
use wasm_bindgen::prelude::*;
use wasm_bindgen_futures::{JsFuture, spawn_local};

use crate::{
    Captured, Config, Device, DeviceId, Direction, Error, Format, Frames, OnAudio, PermissionState,
    Render, Sound, Subscription,
};

#[wasm_bindgen]
extern "C" {
    #[derive(Clone)]
    type AudioContext;
    #[wasm_bindgen(constructor, catch)]
    fn new(options: &Object) -> Result<AudioContext, JsValue>;
    #[wasm_bindgen(method, getter = sampleRate)]
    fn sample_rate(this: &AudioContext) -> f64;
    #[wasm_bindgen(method, getter)]
    fn state(this: &AudioContext) -> String;
    #[wasm_bindgen(method, getter)]
    fn destination(this: &AudioContext) -> AudioNode;
    #[wasm_bindgen(method, getter = audioWorklet)]
    fn audio_worklet(this: &AudioContext) -> Option<Worklet>;
    #[wasm_bindgen(method)]
    fn resume(this: &AudioContext) -> Promise;
    #[wasm_bindgen(method)]
    fn suspend(this: &AudioContext) -> Promise;
    #[wasm_bindgen(method)]
    fn close(this: &AudioContext) -> Promise;
    #[wasm_bindgen(method, catch, js_name = createMediaStreamSource)]
    fn create_media_stream_source(
        this: &AudioContext,
        stream: &MediaStream,
    ) -> Result<AudioNode, JsValue>;

    type Worklet;
    #[wasm_bindgen(method, js_name = addModule)]
    fn add_module(this: &Worklet, url: &str) -> Promise;

    type AudioNode;
    #[wasm_bindgen(method, catch)]
    fn connect(this: &AudioNode, destination: &AudioNode) -> Result<JsValue, JsValue>;
    #[wasm_bindgen(method)]
    fn disconnect(this: &AudioNode);
    #[wasm_bindgen(method, getter = maxChannelCount)]
    fn max_channel_count(this: &AudioNode) -> u32;
    #[wasm_bindgen(method, setter = channelCount)]
    fn set_channel_count(this: &AudioNode, count: u32);

    #[wasm_bindgen(extends = AudioNode)]
    type AudioWorkletNode;
    #[wasm_bindgen(constructor, catch)]
    fn new(
        context: &AudioContext,
        name: &str,
        options: &Object,
    ) -> Result<AudioWorkletNode, JsValue>;
    #[wasm_bindgen(method, getter)]
    fn port(this: &AudioWorkletNode) -> MessagePort;

    type MessagePort;
    #[wasm_bindgen(method, setter)]
    fn set_onmessage(this: &MessagePort, handler: Option<&Function>);
    #[wasm_bindgen(method, js_name = postMessage)]
    fn post_message(this: &MessagePort, message: &JsValue, transfer: &Array);

    type MessageEvent;
    #[wasm_bindgen(method, getter)]
    fn data(this: &MessageEvent) -> JsValue;

    #[derive(Clone)]
    type MediaStream;
    #[wasm_bindgen(method, js_name = getAudioTracks)]
    fn get_audio_tracks(this: &MediaStream) -> Array;
    #[wasm_bindgen(method, js_name = getTracks)]
    fn get_tracks(this: &MediaStream) -> Array;

    type MediaStreamTrack;
    #[wasm_bindgen(method)]
    fn stop(this: &MediaStreamTrack);
    #[wasm_bindgen(method, js_name = getSettings)]
    fn get_settings(this: &MediaStreamTrack) -> JsValue;
    #[wasm_bindgen(method, setter)]
    fn set_onended(this: &MediaStreamTrack, handler: Option<&Function>);

    type MediaDevices;
    #[wasm_bindgen(thread_local_v2, js_namespace = navigator, js_name = mediaDevices)]
    static MEDIA_DEVICES: Option<MediaDevices>;
    #[wasm_bindgen(method, catch, js_name = getUserMedia)]
    fn get_user_media(this: &MediaDevices, constraints: &Object) -> Result<Promise, JsValue>;
    #[wasm_bindgen(method, catch, js_name = enumerateDevices)]
    fn enumerate_devices(this: &MediaDevices) -> Result<Promise, JsValue>;
    #[wasm_bindgen(method, js_name = addEventListener)]
    fn add_event_listener(this: &MediaDevices, kind: &str, handler: &Function);

    type Permissions;
    #[wasm_bindgen(thread_local_v2, js_namespace = navigator, js_name = permissions)]
    static PERMISSIONS: Option<Permissions>;
    #[wasm_bindgen(method, catch)]
    fn query(this: &Permissions, descriptor: &Object) -> Result<Promise, JsValue>;

    #[derive(Clone)]
    type PermissionStatus;
    #[wasm_bindgen(method, getter)]
    fn state(this: &PermissionStatus) -> String;
    #[wasm_bindgen(method, setter)]
    fn set_onchange(this: &PermissionStatus, handler: Option<&Function>);

    type OfflineAudioContext;
    #[wasm_bindgen(constructor, catch)]
    fn new(channels: u32, length: u32, rate: f32) -> Result<OfflineAudioContext, JsValue>;
    #[wasm_bindgen(method, catch, js_name = decodeAudioData)]
    fn decode_audio_data(
        this: &OfflineAudioContext,
        data: &js_sys::ArrayBuffer,
    ) -> Result<Promise, JsValue>;

    type AudioBuffer;
    #[wasm_bindgen(method, getter = numberOfChannels)]
    fn number_of_channels(this: &AudioBuffer) -> u32;
    #[wasm_bindgen(method, getter)]
    fn length(this: &AudioBuffer) -> u32;
    #[wasm_bindgen(method, getter = sampleRate)]
    fn sample_rate(this: &AudioBuffer) -> f32;
    #[wasm_bindgen(method, js_name = getChannelData)]
    fn get_channel_data(this: &AudioBuffer, channel: u32) -> Float32Array;

    type Blob;
    #[wasm_bindgen(constructor, catch)]
    fn new(parts: &Array, options: &Object) -> Result<Blob, JsValue>;
    #[wasm_bindgen(js_namespace = URL, js_name = createObjectURL, catch)]
    fn create_object_url(blob: &Blob) -> Result<String, JsValue>;

    #[wasm_bindgen(js_namespace = globalThis, js_name = addEventListener)]
    fn listen_globally(kind: &str, handler: &Function, options: &Object);
}

/// The worklet: an output's processor plays the blocks the page filled,
/// handing each back as it empties; an input's fills the blocks the page
/// handed back, sending each as it fills. Both interleave, so the page sees
/// the samples as the crate gives them.
const WORKLET: &str = r#"
class VisoOut extends AudioWorkletProcessor {
    constructor(options) {
        super();
        const { channels, block, ahead } = options.processorOptions;
        this.channels = channels;
        this.queue = [];
        this.current = null;
        this.at = 0;
        this.port.onmessage = (event) => this.queue.push(event.data);
        for (let i = 0; i < ahead; i++) {
            const buffer = new Float32Array(block * channels);
            this.port.postMessage(buffer, [buffer.buffer]);
        }
    }

    process(inputs, outputs) {
        const out = outputs[0];
        const frames = out[0].length;
        const channels = this.channels;
        for (let i = 0; i < frames; i++) {
            if (this.current === null) {
                if (this.queue.length === 0) {
                    return true;
                }
                this.current = this.queue.shift();
                this.at = 0;
            }
            const buffer = this.current;
            const base = this.at * channels;
            for (let c = 0; c < channels; c++) {
                out[c][i] = buffer[base + c];
            }
            this.at++;
            if (base + channels >= buffer.length) {
                this.port.postMessage(buffer, [buffer.buffer]);
                this.current = null;
            }
        }
        return true;
    }
}

class VisoIn extends AudioWorkletProcessor {
    constructor(options) {
        super();
        const { channels, block, ahead } = options.processorOptions;
        this.channels = channels;
        this.free = [];
        this.current = null;
        this.at = 0;
        for (let i = 0; i < ahead; i++) {
            this.free.push(new Float32Array(block * channels));
        }
        this.port.onmessage = (event) => this.free.push(event.data);
    }

    process(inputs) {
        const input = inputs[0];
        if (input.length === 0) {
            return true;
        }
        const frames = input[0].length;
        const channels = this.channels;
        const last = input.length - 1;
        for (let i = 0; i < frames; i++) {
            if (this.current === null) {
                if (this.free.length === 0) {
                    return true;
                }
                this.current = this.free.pop();
                this.at = 0;
            }
            const buffer = this.current;
            const base = this.at * channels;
            for (let c = 0; c < channels; c++) {
                buffer[base + c] = input[c > last ? last : c][i];
            }
            this.at++;
            if (base + channels >= buffer.length) {
                this.port.postMessage(buffer, [buffer.buffer]);
                this.current = null;
            }
        }
        return true;
    }
}

registerProcessor("viso-audio-out", VisoOut);
registerProcessor("viso-audio-in", VisoIn);
"#;

/// The frames in a block where the app does not say.
const BLOCK: u32 = 512;
/// The blocks an output keeps going round: what is queued ahead of the
/// audio thread, about 40 ms at 48 kHz.
const OUTPUT_AHEAD: u32 = 4;
/// The blocks an input has to fill while the page reads the others.
const INPUT_AHEAD: u32 = 8;

fn set(object: &Object, key: &str, value: &JsValue) {
    let _ = Reflect::set(object, &JsValue::from_str(key), value);
}

fn get(object: &JsValue, key: &str) -> JsValue {
    Reflect::get(object, &JsValue::from_str(key)).unwrap_or(JsValue::UNDEFINED)
}

fn said(error: &JsValue) -> String {
    let message = get(error, "message").as_string();
    message
        .or_else(|| error.as_string())
        .unwrap_or_else(|| format!("{error:?}"))
}

/// The error a refused `getUserMedia` stands for.
fn refusal(error: &JsValue) -> Error {
    match get(error, "name").as_string().as_deref() {
        Some("NotAllowedError" | "SecurityError") => Error::Denied,
        Some("NotFoundError" | "OverconstrainedError") => Error::NoDevice,
        _ => Error::Platform(said(error)),
    }
}

/// The worklet's module, as a URL every context can load.
fn worklet_url() -> Option<String> {
    thread_local! {
        static URL: Option<String> = {
            let options = Object::new();
            set(&options, "type", &JsValue::from_str("text/javascript"));
            Blob::new(&Array::of1(&JsValue::from_str(WORKLET)), &options)
                .and_then(|blob| create_object_url(&blob))
                .ok()
        };
    }
    URL.with(Clone::clone)
}

/// The user's leave to capture, as last heard: 0 not asked, 1 given, 2
/// refused.
static ACCESS: AtomicU8 = AtomicU8::new(0);

fn heard(access: PermissionState) {
    ACCESS.store(
        match access {
            PermissionState::Prompt => 0,
            PermissionState::Granted => 1,
            PermissionState::Denied => 2,
        },
        Ordering::Relaxed,
    );
}

/// The devices as last listed.
static DEVICES: Mutex<Vec<Device>> = Mutex::new(Vec::new());

/// A device as `enumerateDevices` lists it.
struct Listed {
    kind: String,
    id: String,
    group: String,
    label: String,
    channels: Option<u16>,
    sample_rate: Option<u32>,
}

thread_local! {
    /// The devices as last listed, as the browser said.
    static LISTED: RefCell<Vec<Listed>> = const { RefCell::new(Vec::new()) };
    /// Whether the page's device and permission changes are heard.
    static HEARING: Cell<bool> = const { Cell::new(false) };
    /// Whether a touch or key resumes the streams waiting for one.
    static TOUCHING: Cell<bool> = const { Cell::new(false) };
}

/// The most a capability's range reaches, where the browser says.
fn most(capabilities: &JsValue, key: &str) -> Option<f64> {
    get(&get(capabilities, key), "max").as_f64()
}

fn listed(devices: &Array) -> Vec<Listed> {
    devices
        .iter()
        .filter_map(|device| {
            let kind = get(&device, "kind").as_string()?;
            if kind != "audioinput" && kind != "audiooutput" {
                return None;
            }
            let capabilities = get(&device, "getCapabilities")
                .dyn_into::<Function>()
                .ok()
                .and_then(|f| f.call0(&device).ok())
                .unwrap_or(JsValue::UNDEFINED);
            Some(Listed {
                kind,
                id: get(&device, "deviceId").as_string().unwrap_or_default(),
                group: get(&device, "groupId").as_string().unwrap_or_default(),
                label: get(&device, "label").as_string().unwrap_or_default(),
                channels: most(&capabilities, "channelCount").map(|n| n.clamp(1.0, 64.0) as u16),
                sample_rate: most(&capabilities, "sampleRate").map(|n| n.max(1.0) as u32),
            })
        })
        .collect()
}

/// The entries the browser keeps for whichever device is the default.
fn stands_in(id: &str) -> bool {
    id == "default" || id == "communications"
}

/// The devices `listed` names: the browser's stand-ins for the default left
/// out, the default marked by sharing their group, else the first listed;
/// an output the browser does not list stands for wherever it plays.
fn devices_in(listed: &[Listed]) -> Vec<Device> {
    let mut out = Vec::new();
    for (kind, direction) in [
        ("audiooutput", Direction::Output),
        ("audioinput", Direction::Input),
    ] {
        let of_kind: Vec<&Listed> = listed.iter().filter(|d| d.kind == kind).collect();
        let default_group = of_kind
            .iter()
            .find(|d| d.id == "default")
            .map(|d| d.group.as_str());
        let start = out.len();
        for device in of_kind.iter().filter(|d| !stands_in(&d.id)) {
            out.push(Device {
                id: DeviceId(device.id.clone()),
                name: device.label.clone(),
                direction,
                is_default: default_group.is_some_and(|g| g == device.group),
                channels: device.channels.unwrap_or(match direction {
                    Direction::Output => 2,
                    Direction::Input => 1,
                }),
                sample_rate: device.sample_rate.unwrap_or(48_000),
            });
        }
        if out.len() == start && direction == Direction::Output {
            out.push(Device {
                id: DeviceId(String::new()),
                name: String::new(),
                direction,
                is_default: true,
                channels: 2,
                sample_rate: 48_000,
            });
        }
        if !out[start..].iter().any(|d| d.is_default)
            && let Some(first) = out.get_mut(start)
        {
            first.is_default = true;
        }
    }
    out
}

/// Lists the devices again, then tells the streams and the watches.
fn relist() {
    let promise =
        MEDIA_DEVICES.with(|devices| devices.as_ref().and_then(|d| d.enumerate_devices().ok()));
    let Some(promise) = promise else {
        return;
    };
    spawn_local(async move {
        let Ok(found) = JsFuture::from(promise).await else {
            return;
        };
        let found = listed(found.unchecked_ref());
        let devices = devices_in(&found);
        LISTED.with(|listed| *listed.borrow_mut() = found);
        let changed = {
            let mut known = DEVICES.lock().unwrap_or_else(|e| e.into_inner());
            let changed = *known != devices;
            *known = devices;
            changed
        };
        for graph in streams() {
            Graph::devices_changed(&graph);
        }
        if changed {
            tell_watchers();
        }
    });
}

/// Hears the page's device changes and the user's leave, once.
fn hear() {
    if HEARING.replace(true) {
        return;
    }
    MEDIA_DEVICES.with(|devices| {
        if let Some(devices) = devices {
            let changed = Closure::<dyn FnMut()>::new(relist);
            devices.add_event_listener("devicechange", changed.as_ref().unchecked_ref());
            changed.forget();
        }
    });
    let asked = PERMISSIONS.with(|permissions| {
        let descriptor = Object::new();
        set(&descriptor, "name", &JsValue::from_str("microphone"));
        permissions.as_ref()?.query(&descriptor).ok()
    });
    if let Some(asked) = asked {
        spawn_local(async move {
            let Ok(status) = JsFuture::from(asked).await else {
                return;
            };
            let status: PermissionStatus = status.unchecked_into();
            let read = |status: &PermissionStatus| {
                heard(match status.state().as_str() {
                    "granted" => PermissionState::Granted,
                    "denied" => PermissionState::Denied,
                    _ => PermissionState::Prompt,
                });
            };
            read(&status);
            let watched = status.clone();
            let changed = Closure::<dyn FnMut()>::new(move || {
                read(&watched);
                relist();
            });
            status.set_onchange(Some(changed.as_ref().unchecked_ref()));
            changed.forget();
        });
    }
    relist();
}

pub(crate) fn devices() -> Vec<Device> {
    hear();
    DEVICES.lock().unwrap_or_else(|e| e.into_inner()).clone()
}

type Watcher = Arc<Mutex<Box<dyn FnMut() + Send>>>;

static WATCHERS: Mutex<Vec<(u64, Watcher)>> = Mutex::new(Vec::new());
static NEXT_WATCH: AtomicU64 = AtomicU64::new(1);

fn tell_watchers() {
    let watchers: Vec<Watcher> = WATCHERS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .iter()
        .map(|(_, watcher)| Arc::clone(watcher))
        .collect();
    for watcher in watchers {
        if let Ok(mut on_change) = watcher.try_lock() {
            on_change();
        }
    }
}

pub(crate) fn watch_devices(on_change: Box<dyn FnMut() + Send>) -> crate::Result<Subscription> {
    if MEDIA_DEVICES.with(Option::is_none) {
        return Err(Error::Unsupported);
    }
    hear();
    let key = NEXT_WATCH.fetch_add(1, Ordering::Relaxed);
    WATCHERS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .push((key, Arc::new(Mutex::new(on_change))));
    Ok(Subscription::new(move || {
        WATCHERS
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .retain(|(k, _)| *k != key);
    }))
}

pub(crate) fn microphone_access() -> PermissionState {
    hear();
    match ACCESS.load(Ordering::Relaxed) {
        1 => PermissionState::Granted,
        2 => PermissionState::Denied,
        _ => PermissionState::Prompt,
    }
}

/// Where the leave to capture stands, as the Permissions API tells it;
/// where the browser cannot tell (no `microphone` permission to query), as
/// last heard.
pub(crate) fn permission() -> Reply<PermissionState> {
    hear();
    let asked = PERMISSIONS.with(|permissions| {
        let descriptor = Object::new();
        set(&descriptor, "name", &JsValue::from_str("microphone"));
        permissions.as_ref()?.query(&descriptor).ok()
    });
    let Some(asked) = asked else {
        return Reply::ready(Ok(microphone_access()));
    };
    let (completer, reply) = reply();
    spawn_local(async move {
        let state = match JsFuture::from(asked).await {
            Ok(status) => {
                let state = match status.unchecked_into::<PermissionStatus>().state().as_str() {
                    "granted" => PermissionState::Granted,
                    "denied" => PermissionState::Denied,
                    _ => PermissionState::Prompt,
                };
                heard(state);
                state
            }
            Err(_) => microphone_access(),
        };
        completer.complete(Ok(state));
    });
    reply
}

/// Asks through `getUserMedia`, whose stream is stopped at once: the
/// browser prompts while the leave is undecided, and only from a page the
/// user has touched where it insists on that.
pub(crate) fn request_permission() -> Reply<PermissionState> {
    if MEDIA_DEVICES.with(Option::is_none) {
        return Reply::err(ServiceError::Unsupported);
    }
    let (completer, reply) = reply();
    spawn_local(async move {
        let state = match permission().await {
            Ok(PermissionState::Prompt) => ask().await,
            settled => settled,
        };
        completer.complete(state);
    });
    reply
}

/// Asks for a microphone's stream and stops it, answering what the user
/// let the page do.
async fn ask() -> ServiceResult<PermissionState> {
    let constraints = Object::new();
    set(&constraints, "audio", &JsValue::TRUE);
    let asked = MEDIA_DEVICES.with(|devices| {
        devices
            .as_ref()
            .map(|devices| devices.get_user_media(&constraints))
    });
    let asked = match asked {
        Some(Ok(asked)) => asked,
        Some(Err(error)) => return Err(ServiceError::Failed(said(&error))),
        None => return Err(ServiceError::Unsupported),
    };
    match JsFuture::from(asked).await {
        Ok(stream) => {
            end(stream.unchecked_ref());
            heard(PermissionState::Granted);
            relist();
            Ok(PermissionState::Granted)
        }
        Err(error) => match refusal(&error) {
            Error::Denied => {
                heard(PermissionState::Denied);
                Ok(PermissionState::Denied)
            }
            Error::NoDevice => Err(ServiceError::Unsupported),
            _ => Err(ServiceError::Failed(said(&error))),
        },
    }
}

/// Stops each track of `stream`.
fn end(stream: &MediaStream) {
    for track in stream.get_tracks().iter() {
        track.unchecked_into::<MediaStreamTrack>().stop();
    }
}

/// Nothing to set up: the browser mixes the page's sound with the rest.
pub(crate) fn apply_session(_session: crate::Session) -> crate::Result<()> {
    Ok(())
}

/// Nothing takes the sound away here.
pub(crate) fn resume_session() -> crate::Result<()> {
    Ok(())
}

/// Resumes the streams waiting for the user's first touch or key, on each.
fn resume_on_touch() {
    if TOUCHING.replace(true) {
        return;
    }
    let touched = Closure::<dyn FnMut()>::new(|| {
        for graph in streams() {
            if let Ok(graph) = graph.try_borrow() {
                graph.start();
            }
        }
    });
    let options = Object::new();
    set(&options, "capture", &JsValue::TRUE);
    set(&options, "passive", &JsValue::TRUE);
    for kind in ["pointerdown", "pointerup", "keydown", "touchend"] {
        listen_globally(kind, touched.as_ref().unchecked_ref(), &options);
    }
    touched.forget();
}

/// What `getUserMedia` is asked for an input on `config`.
fn constraints(config: &Config) -> Object {
    let audio = Object::new();
    if let Some(id) = config.device.as_ref().filter(|id| !id.0.is_empty()) {
        let exact = Object::new();
        set(&exact, "exact", &JsValue::from_str(&id.0));
        set(&audio, "deviceId", &exact);
    }
    let processing = JsValue::from_bool(config.echo_cancellation);
    for key in ["echoCancellation", "noiseSuppression", "autoGainControl"] {
        set(&audio, key, &processing);
    }
    let ideal = |key: &str, value: f64| {
        let ideal = Object::new();
        set(&ideal, "ideal", &JsValue::from_f64(value));
        set(&audio, key, &ideal);
    };
    if let Some(channels) = config.channels {
        ideal("channelCount", f64::from(channels));
    }
    if let Some(rate) = config.sample_rate {
        ideal("sampleRate", f64::from(rate));
    }
    let constraints = Object::new();
    set(&constraints, "audio", &audio);
    set(&constraints, "video", &JsValue::FALSE);
    constraints
}

enum Callback {
    Render(Render),
    Capture(OnAudio),
}

/// What the stream's controls share, from any thread.
struct Shared {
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
}

/// What a block's arrival touches: the app's callback and what it is
/// handed.
struct Io {
    callback: Callback,
    /// The block as the app sees it, kept for the stream's life.
    scratch: Vec<f32>,
    channels: u16,
    sample_rate: u32,
    position: u64,
    /// The worklet's end, which takes each block back.
    port: Option<MessagePort>,
    /// The one-entry list each block is moved back through.
    transfer: Array,
}

impl Io {
    /// Fills or reads `block`, then moves it back to the worklet.
    fn serve(&mut self, block: Float32Array) {
        let Io {
            callback,
            scratch,
            channels,
            sample_rate,
            position,
            port,
            transfer,
        } = self;
        let len = block.length() as usize;
        if scratch.len() < len {
            scratch.resize(len, 0.0);
        }
        let samples = &mut scratch[..len];
        match callback {
            Callback::Render(render) => {
                samples.fill(0.0);
                render(Frames {
                    samples,
                    channels: *channels,
                    sample_rate: *sample_rate,
                    position: *position,
                });
                block.copy_from(samples);
            }
            Callback::Capture(on_audio) => {
                block.copy_to(samples);
                on_audio(Captured {
                    samples,
                    channels: *channels,
                    sample_rate: *sample_rate,
                    position: *position,
                });
            }
        }
        *position += (len / usize::from((*channels).max(1))) as u64;
        if let Some(port) = port {
            transfer.set(0, block.buffer().into());
            port.post_message(&block, transfer);
        }
    }
}

/// What an input captures, in the graph.
struct Media {
    stream: MediaStream,
    source: AudioNode,
    track: Option<MediaStreamTrack>,
}

impl Media {
    fn end(self) {
        if let Some(track) = &self.track {
            track.set_onended(None);
        }
        self.source.disconnect();
        end(&self.stream);
    }

    /// The physical device the track captures from, as its group.
    fn group(&self) -> Option<String> {
        get(&self.track.as_ref()?.get_settings(), "groupId").as_string()
    }
}

/// A stream's graph, on the page's thread.
struct Graph {
    shared: Arc<Shared>,
    direction: Direction,
    config: Config,
    block: u32,
    context: AudioContext,
    node: Option<AudioWorkletNode>,
    media: Option<Media>,
    paused: bool,
    closed: bool,
    /// Counts the inputs opened, so an answer for an earlier one is let go.
    opening: u32,
    io: Rc<RefCell<Io>>,
    on_message: Closure<dyn FnMut(MessageEvent)>,
    on_ended: Closure<dyn FnMut()>,
}

thread_local! {
    static STREAMS: RefCell<Vec<(u32, Rc<RefCell<Graph>>)>> = const { RefCell::new(Vec::new()) };
    static NEXT_STREAM: Cell<u32> = const { Cell::new(1) };
}

fn streams() -> Vec<Rc<RefCell<Graph>>> {
    STREAMS.with(|streams| {
        streams
            .borrow()
            .iter()
            .map(|(_, graph)| Rc::clone(graph))
            .collect()
    })
}

impl Graph {
    /// The chosen device, if one is; the browser's empty id stands for the
    /// default.
    fn device(&self) -> Option<&str> {
        self.config
            .device
            .as_ref()
            .map(|id| id.0.as_str())
            .filter(|id| !id.is_empty())
    }

    /// A worklet node of `name`, its blocks served by this graph.
    fn node(&self, name: &str, channels: u16, ahead: u32) -> crate::Result<AudioWorkletNode> {
        let processor = Object::new();
        set(&processor, "channels", &JsValue::from(channels));
        set(&processor, "block", &JsValue::from(self.block));
        set(&processor, "ahead", &JsValue::from(ahead));
        let options = Object::new();
        set(&options, "processorOptions", &processor);
        set(&options, "numberOfOutputs", &JsValue::from(1));
        match self.direction {
            Direction::Output => {
                set(&options, "numberOfInputs", &JsValue::from(0));
                set(
                    &options,
                    "outputChannelCount",
                    &Array::of1(&JsValue::from(channels)),
                );
            }
            Direction::Input => {
                set(&options, "numberOfInputs", &JsValue::from(1));
                set(
                    &options,
                    "outputChannelCount",
                    &Array::of1(&JsValue::from(1)),
                );
                set(&options, "channelCount", &JsValue::from(channels));
                set(&options, "channelCountMode", &JsValue::from_str("explicit"));
                set(
                    &options,
                    "channelInterpretation",
                    &JsValue::from_str("speakers"),
                );
            }
        }
        let node = AudioWorkletNode::new(&self.context, name, &options)
            .map_err(|e| Error::Platform(said(&e)))?;
        node.port()
            .set_onmessage(Some(self.on_message.as_ref().unchecked_ref()));
        {
            let mut io = self.io.borrow_mut();
            io.port = Some(node.port());
            io.channels = channels;
            io.sample_rate = self.context.sample_rate() as u32;
        }
        self.shared.channels.store(channels, Ordering::Relaxed);
        Ok(node)
    }

    /// Runs the context, unless paused, closed or not yet built; the
    /// browser may hold it until the user touches the page.
    fn start(&self) {
        if self.paused || self.closed || self.node.is_none() {
            return;
        }
        if self.context.state() != "running" {
            let _ = self.context.resume();
        }
    }

    fn fail(&mut self, error: Error) {
        self.shared.fail(error);
        self.close();
    }

    /// Takes the input out of the graph.
    fn detach(&mut self) {
        if let Some(node) = self.node.take() {
            node.port().set_onmessage(None);
            node.disconnect();
        }
        self.io.borrow_mut().port = None;
        if let Some(media) = self.media.take() {
            media.end();
        }
    }

    fn close(&mut self) {
        if self.closed {
            return;
        }
        self.closed = true;
        self.detach();
        let _ = self.context.close();
    }

    /// Puts `stream` into the graph, through a new input node.
    fn attach(&mut self, stream: MediaStream) -> crate::Result<()> {
        let track: Option<MediaStreamTrack> = Some(stream.get_audio_tracks().get(0))
            .filter(|track| !track.is_undefined())
            .map(JsCast::unchecked_into);
        let has = track
            .as_ref()
            .and_then(|track| get(&track.get_settings(), "channelCount").as_f64())
            .map_or(1, |n| n.clamp(1.0, 64.0) as u16);
        let channels = crate::channels_for(&self.config, has);
        let source = match self.context.create_media_stream_source(&stream) {
            Ok(source) => source,
            Err(error) => {
                end(&stream);
                return Err(Error::Platform(said(&error)));
            }
        };
        let media = Media {
            stream,
            source,
            track,
        };
        let node = match self.node("viso-audio-in", channels, INPUT_AHEAD) {
            Ok(node) => node,
            Err(error) => {
                media.end();
                return Err(error);
            }
        };
        let _ = media.source.connect(&node);
        let _ = node.connect(&self.context.destination());
        if let Some(track) = &media.track {
            track.set_onended(Some(self.on_ended.as_ref().unchecked_ref()));
        }
        self.node = Some(node);
        self.media = Some(media);
        self.start();
        Ok(())
    }

    /// Builds the output once the worklet is loaded, on the chosen device.
    async fn open_output(graph: Weak<RefCell<Graph>>, loaded: Promise, url_failed: bool) {
        let loaded = JsFuture::from(loaded).await;
        let Some(graph) = graph.upgrade() else {
            return;
        };
        let sink = {
            let mut g = graph.borrow_mut();
            if g.closed {
                return;
            }
            if url_failed {
                return g.fail(Error::Platform("the worklet could not be made".into()));
            }
            if let Err(error) = loaded {
                return g.fail(Error::Platform(said(&error)));
            }
            let channels = g.shared.channels.load(Ordering::Relaxed);
            let node = match g.node("viso-audio-out", channels, OUTPUT_AHEAD) {
                Ok(node) => node,
                Err(error) => return g.fail(error),
            };
            let _ = node.connect(&g.context.destination());
            g.node = Some(node);
            g.device().map(|id| {
                get(&g.context, "setSinkId")
                    .unchecked_into::<Function>()
                    .call1(&g.context, &JsValue::from_str(id))
            })
        };
        if let Some(sink) = sink {
            let set = match sink {
                Ok(promise) => JsFuture::from(promise.unchecked_into::<Promise>())
                    .await
                    .map(drop),
                Err(error) => Err(error),
            };
            if let Err(error) = set {
                let mut g = graph.borrow_mut();
                return g.fail(match get(&error, "name").as_string().as_deref() {
                    Some("NotFoundError") => Error::NoDevice,
                    Some("NotAllowedError") => Error::Denied,
                    _ => Error::Platform(said(&error)),
                });
            }
        }
        graph.borrow().start();
    }

    /// Opens the input afresh: the worklet loaded, the user asked.
    async fn open_input(graph: Weak<RefCell<Graph>>, loaded: Option<Promise>) {
        let Some(asked) = graph.upgrade().and_then(|graph| {
            let mut g = graph.borrow_mut();
            if g.closed {
                return None;
            }
            g.detach();
            g.opening += 1;
            let asked =
                MEDIA_DEVICES.with(|d| d.as_ref()?.get_user_media(&constraints(&g.config)).ok());
            Some((asked, g.opening))
        }) else {
            return;
        };
        let (asked, opening) = asked;
        if let Some(loaded) = loaded
            && let Err(error) = JsFuture::from(loaded).await
        {
            if let Some(graph) = graph.upgrade() {
                graph.borrow_mut().fail(Error::Platform(said(&error)));
            }
            return;
        }
        let answer = match asked {
            Some(asked) => JsFuture::from(asked).await,
            None => Err(JsValue::from_str("NotFoundError")),
        };
        let Some(graph) = graph.upgrade() else {
            if let Ok(stream) = answer {
                end(stream.unchecked_ref());
            }
            return;
        };
        let mut g = graph.borrow_mut();
        match answer {
            Ok(stream) => {
                let stream: MediaStream = stream.unchecked_into();
                if g.closed || g.opening != opening {
                    return end(&stream);
                }
                heard(PermissionState::Granted);
                if let Err(error) = g.attach(stream) {
                    g.fail(error);
                }
            }
            Err(error) => {
                if g.opening != opening {
                    return;
                }
                let error = refusal(&error);
                if error == Error::Denied {
                    heard(PermissionState::Denied);
                }
                g.fail(error);
            }
        }
    }

    /// The input's device went: a chosen one is lost, the default is
    /// opened again on what is default now.
    fn ended(graph: &Rc<RefCell<Graph>>) {
        let mut g = graph.borrow_mut();
        if g.closed {
            return;
        }
        if g.device().is_some() {
            return g.fail(Error::DeviceLost);
        }
        drop(g);
        spawn_local(Graph::open_input(Rc::downgrade(graph), None));
    }

    /// After a listing: a chosen output that is gone is lost; an input on
    /// the default follows it to another device.
    fn devices_changed(graph: &Rc<RefCell<Graph>>) {
        let Ok(mut g) = graph.try_borrow_mut() else {
            return;
        };
        if g.closed {
            return;
        }
        match g.direction {
            Direction::Output => {
                let gone = g.device().is_some_and(|id| {
                    LISTED.with(|listed| {
                        let listed = listed.borrow();
                        let outputs: Vec<&Listed> = listed
                            .iter()
                            .filter(|d| d.kind == "audiooutput" && !d.id.is_empty())
                            .collect();
                        !outputs.is_empty() && !outputs.iter().any(|d| d.id == id)
                    })
                });
                if gone {
                    g.fail(Error::DeviceLost);
                }
            }
            Direction::Input => {
                if g.device().is_some() {
                    return;
                }
                let default = LISTED.with(|listed| {
                    listed
                        .borrow()
                        .iter()
                        .find(|d| d.kind == "audioinput" && d.id == "default")
                        .map(|d| d.group.clone())
                });
                let moved = match (default, g.media.as_ref().and_then(Media::group)) {
                    (Some(default), Some(group)) => default != group,
                    _ => false,
                };
                if moved {
                    drop(g);
                    spawn_local(Graph::open_input(Rc::downgrade(graph), None));
                }
            }
        }
    }
}

/// A stream through Web Audio. Its graph lives on the page's thread, where
/// it must be dropped.
pub(crate) struct Stream {
    key: u32,
    shared: Arc<Shared>,
}

impl Stream {
    pub(crate) fn output(config: &Config, render: Render) -> crate::Result<Stream> {
        Stream::open(Direction::Output, config, Callback::Render(render))
    }

    pub(crate) fn input(config: &Config, on_audio: OnAudio) -> crate::Result<Stream> {
        Stream::open(Direction::Input, config, Callback::Capture(on_audio))
    }

    fn open(direction: Direction, config: &Config, callback: Callback) -> crate::Result<Stream> {
        if !Reflect::has(&js_sys::global(), &JsValue::from_str("AudioContext")).unwrap_or(false)
            || (direction == Direction::Input && MEDIA_DEVICES.with(Option::is_none))
        {
            return Err(Error::Unsupported);
        }
        hear();
        resume_on_touch();
        let options = Object::new();
        set(&options, "latencyHint", &JsValue::from_str("interactive"));
        if let Some(rate) = config.sample_rate {
            set(&options, "sampleRate", &JsValue::from(rate));
        }
        let context = AudioContext::new(&options).map_err(|e| Error::Platform(said(&e)))?;
        let Some(worklet) = context.audio_worklet() else {
            let _ = context.close();
            return Err(Error::Unsupported);
        };
        let pinned = config.device.as_ref().is_some_and(|id| !id.0.is_empty());
        if direction == Direction::Output
            && pinned
            && !Reflect::has(&context, &JsValue::from_str("setSinkId")).unwrap_or(false)
        {
            let _ = context.close();
            return Err(Error::Unsupported);
        }
        let sample_rate = context.sample_rate() as u32;
        let channels = match direction {
            Direction::Output => {
                let destination = context.destination();
                let most = destination.max_channel_count().clamp(1, 64) as u16;
                let channels = crate::channels_for(config, most);
                if channels > 2 {
                    destination.set_channel_count(u32::from(channels.min(most)));
                }
                channels
            }
            Direction::Input => crate::channels_for(config, 1),
        };
        let shared = Arc::new(Shared {
            sample_rate: AtomicU32::new(sample_rate),
            channels: AtomicU16::new(channels),
            error: Mutex::new(None),
        });
        let io = Rc::new(RefCell::new(Io {
            callback,
            scratch: Vec::new(),
            channels,
            sample_rate,
            position: 0,
            port: None,
            transfer: Array::new_with_length(1),
        }));
        let on_message = {
            let io = Rc::clone(&io);
            Closure::<dyn FnMut(MessageEvent)>::new(move |event: MessageEvent| {
                if let Ok(mut io) = io.try_borrow_mut() {
                    io.serve(event.data().unchecked_into());
                }
            })
        };
        let key = NEXT_STREAM.with(|next| next.replace(next.get().wrapping_add(1)));
        let graph = Rc::new_cyclic(|weak: &Weak<RefCell<Graph>>| {
            let weak = weak.clone();
            RefCell::new(Graph {
                shared: Arc::clone(&shared),
                direction,
                config: config.clone(),
                block: config.buffer_frames.unwrap_or(BLOCK).clamp(128, 1 << 15),
                context,
                node: None,
                media: None,
                paused: false,
                closed: false,
                opening: 0,
                io,
                on_message,
                on_ended: Closure::<dyn FnMut()>::new(move || {
                    if let Some(graph) = weak.upgrade() {
                        Graph::ended(&graph);
                    }
                }),
            })
        });
        STREAMS.with(|streams| streams.borrow_mut().push((key, Rc::clone(&graph))));
        let url = worklet_url();
        let loaded = worklet.add_module(url.as_deref().unwrap_or(""));
        let weak = Rc::downgrade(&graph);
        match direction {
            Direction::Output => spawn_local(Graph::open_output(weak, loaded, url.is_none())),
            Direction::Input => spawn_local(Graph::open_input(weak, Some(loaded))),
        }
        Ok(Stream { key, shared })
    }

    fn graph(&self) -> Option<Rc<RefCell<Graph>>> {
        STREAMS.with(|streams| {
            streams
                .borrow()
                .iter()
                .find(|(key, _)| *key == self.key)
                .map(|(_, graph)| Rc::clone(graph))
        })
    }

    pub(crate) fn format(&self) -> Format {
        Format {
            sample_rate: self.shared.sample_rate.load(Ordering::Relaxed),
            channels: self.shared.channels.load(Ordering::Relaxed),
        }
    }

    pub(crate) fn pause(&self) {
        if let Some(graph) = self.graph()
            && let Ok(mut g) = graph.try_borrow_mut()
        {
            g.paused = true;
            if !g.closed {
                let _ = g.context.suspend();
            }
        }
    }

    pub(crate) fn resume(&self) {
        if let Some(graph) = self.graph()
            && let Ok(mut g) = graph.try_borrow_mut()
        {
            g.paused = false;
            g.start();
        }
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
        let graph = STREAMS.with(|streams| {
            let mut streams = streams.borrow_mut();
            let at = streams.iter().position(|(key, _)| *key == self.key)?;
            Some(streams.swap_remove(at).1)
        });
        if let Some(graph) = graph {
            let closed = graph.try_borrow_mut().map(|mut g| g.close()).is_ok();
            if !closed {
                // Dropped from inside the graph's own handler: closed once
                // that returns.
                spawn_local(async move { graph.borrow_mut().close() });
            }
        }
    }
}

/// The browser decodes only asynchronously, through [`load`].
pub(crate) fn decoder(_bytes: Arc<[u8]>) -> crate::Result<Box<dyn crate::decode::Decode>> {
    Err(Error::Format(
        "the browser decodes compressed sounds only through `Sound::load`".into(),
    ))
}

/// The rate the browser decodes to: what outputs mostly run at, so the
/// mixer seldom has to convert.
const DECODE_RATE: f32 = 48_000.0;

/// Decodes the bytes through `decodeAudioData`, and answers on this thread
/// once the browser has.
pub(crate) fn load(bytes: Arc<[u8]>, done: Box<dyn FnOnce(crate::Result<Sound>) + Send>) {
    if crate::wav::is_wav(&bytes) {
        return done(Sound::decode(bytes));
    }
    let context = match OfflineAudioContext::new(1, 1, DECODE_RATE) {
        Ok(context) => context,
        Err(_) => return done(Err(Error::Unsupported)),
    };
    let data = js_sys::Uint8Array::from(&bytes[..]).buffer();
    let decoding = match context.decode_audio_data(&data) {
        Ok(decoding) => decoding,
        Err(error) => return done(Err(Error::Format(said(&error)))),
    };
    spawn_local(async move {
        let decoded = match JsFuture::from(decoding).await {
            Ok(decoded) => decoded.unchecked_into::<AudioBuffer>(),
            Err(error) => return done(Err(Error::Format(said(&error)))),
        };
        let channels = decoded.number_of_channels().clamp(1, u32::from(u16::MAX)) as usize;
        let frames = decoded.length() as usize;
        let mut samples = vec![0.0; frames * channels];
        let mut plane = vec![0.0; frames];
        for c in 0..channels {
            decoded.get_channel_data(c as u32).copy_to(&mut plane);
            for (frame, &sample) in plane.iter().enumerate() {
                samples[frame * channels + c] = sample;
            }
        }
        done(Ok(Sound::from_samples(
            samples,
            channels as u16,
            decoded.sample_rate() as u32,
        )))
    });
}

/// The rates its AAC encoder takes, where not all of AAC's.
pub(crate) const AAC_RATES: Option<&[u32]> = None;

#[wasm_bindgen]
extern "C" {
    type MediaRecorder;
    #[wasm_bindgen(constructor, catch)]
    fn new(stream: &MediaStream, options: &Object) -> Result<MediaRecorder, JsValue>;
    #[wasm_bindgen(static_method_of = MediaRecorder, js_name = isTypeSupported)]
    fn is_type_supported(kind: &str) -> bool;
    #[wasm_bindgen(method, catch)]
    fn start(this: &MediaRecorder) -> Result<(), JsValue>;
    #[wasm_bindgen(method, catch)]
    fn stop(this: &MediaRecorder) -> Result<(), JsValue>;
    #[wasm_bindgen(method, catch)]
    fn pause(this: &MediaRecorder) -> Result<(), JsValue>;
    #[wasm_bindgen(method, catch)]
    fn resume(this: &MediaRecorder) -> Result<(), JsValue>;
    #[wasm_bindgen(method, setter)]
    fn set_ondataavailable(this: &MediaRecorder, handler: Option<&Function>);
    #[wasm_bindgen(method, setter)]
    fn set_onstop(this: &MediaRecorder, handler: Option<&Function>);
    #[wasm_bindgen(method, setter)]
    fn set_onerror(this: &MediaRecorder, handler: Option<&Function>);

    #[wasm_bindgen(method, js_name = arrayBuffer)]
    fn array_buffer(this: &Blob) -> Promise;
}

/// The MPEG-4 kinds the browser's recorder may write, best first.
const MP4_KINDS: [&str; 2] = ["audio/mp4;codecs=mp4a.40.2", "audio/mp4"];

type Recorded = Box<dyn FnOnce(crate::Result<Vec<u8>>) + Send>;

/// A recorder's side on the page's thread.
struct Recording {
    kind: &'static str,
    bitrate: u32,
    recorder: Option<MediaRecorder>,
    media: Option<MediaStream>,
    /// What it has written so far, as blobs.
    chunks: Array,
    paused: bool,
    error: Option<Error>,
    /// What waits for the bytes, once asked to stop.
    done: Option<Recorded>,
    handlers: Vec<Closure<dyn FnMut(JsValue)>>,
}

thread_local! {
    static RECORDINGS: RefCell<Vec<(u32, Rc<RefCell<Recording>>)>> = const { RefCell::new(Vec::new()) };
}

/// The browser's recorder writing AAC in MPEG-4 from an input of its own.
pub(crate) struct Recorder {
    key: u32,
}

fn recording(key: u32) -> Option<Rc<RefCell<Recording>>> {
    RECORDINGS.with(|all| {
        let all = all.borrow();
        all.iter()
            .find(|(k, _)| *k == key)
            .map(|(_, r)| Rc::clone(r))
    })
}

fn forget(key: u32) {
    RECORDINGS.with(|all| all.borrow_mut().retain(|(k, _)| *k != key));
}

impl Recording {
    /// Hands over what was written, or why nothing was, and lets the input
    /// go.
    fn conclude(this: &Rc<RefCell<Recording>>, key: u32) {
        let mut r = this.borrow_mut();
        if let Some(media) = r.media.take() {
            for track in media.get_tracks().iter() {
                track.unchecked_into::<MediaStreamTrack>().stop();
            }
        }
        let Some(done) = r.done.take() else {
            return;
        };
        if let Some(error) = r.error.clone() {
            drop(r);
            forget(key);
            return done(Err(error));
        }
        let options = Object::new();
        set(&options, "type", &JsValue::from_str(r.kind));
        let blob = Blob::new(&r.chunks, &options);
        drop(r);
        forget(key);
        let blob = match blob {
            Ok(blob) => blob,
            Err(e) => return done(Err(Error::File(said(&e)))),
        };
        spawn_local(async move {
            match JsFuture::from(blob.array_buffer()).await {
                Ok(buffer) => done(Ok(js_sys::Uint8Array::new(&buffer).to_vec())),
                Err(e) => done(Err(Error::File(said(&e)))),
            }
        });
    }

    /// Starts recording `media`, once the browser gave it.
    fn begin(this: &Rc<RefCell<Recording>>, key: u32, media: MediaStream) {
        let mut r = this.borrow_mut();
        r.media = Some(media.clone());
        if r.done.is_some() {
            // Stopped before the input came: nothing was recorded.
            drop(r);
            return Recording::conclude(this, key);
        }
        let options = Object::new();
        set(&options, "mimeType", &JsValue::from_str(r.kind));
        set(&options, "audioBitsPerSecond", &JsValue::from(r.bitrate));
        let recorder = match MediaRecorder::new(&media, &options) {
            Ok(recorder) => recorder,
            Err(e) => {
                r.error = Some(Error::Platform(said(&e)));
                return;
            }
        };
        let weak = Rc::downgrade(this);
        let on_data = Closure::<dyn FnMut(JsValue)>::new({
            let weak = weak.clone();
            move |event: JsValue| {
                if let Some(r) = weak.upgrade() {
                    let data = get(&event, "data");
                    if !data.is_undefined() {
                        r.borrow().chunks.push(&data);
                    }
                }
            }
        });
        let on_stop = Closure::<dyn FnMut(JsValue)>::new({
            let weak = weak.clone();
            move |_| {
                if let Some(r) = weak.upgrade() {
                    Recording::conclude(&r, key);
                }
            }
        });
        let on_error = Closure::<dyn FnMut(JsValue)>::new(move |event: JsValue| {
            if let Some(r) = weak.upgrade() {
                let error = get(&event, "error");
                r.borrow_mut()
                    .error
                    .get_or_insert(Error::Platform(said(&error)));
            }
        });
        recorder.set_ondataavailable(Some(on_data.as_ref().unchecked_ref()));
        recorder.set_onstop(Some(on_stop.as_ref().unchecked_ref()));
        recorder.set_onerror(Some(on_error.as_ref().unchecked_ref()));
        r.handlers = vec![on_data, on_stop, on_error];
        if let Err(e) = recorder.start() {
            r.error = Some(Error::Platform(said(&e)));
            return;
        }
        if r.paused {
            let _ = recorder.pause();
        }
        r.recorder = Some(recorder);
    }
}

impl Recorder {
    pub(crate) fn start(config: &Config, bitrate: u32) -> crate::Result<Recorder> {
        let global = js_sys::global();
        if !Reflect::has(&global, &JsValue::from_str("MediaRecorder")).unwrap_or(false) {
            return Err(Error::Unsupported);
        }
        let kind = MP4_KINDS
            .into_iter()
            .find(|kind| MediaRecorder::is_type_supported(kind))
            .ok_or(Error::Unsupported)?;
        let asked = MEDIA_DEVICES
            .with(|devices| devices.as_ref()?.get_user_media(&constraints(config)).ok())
            .ok_or(Error::Unsupported)?;
        let key = NEXT_STREAM.with(|next| next.replace(next.get().wrapping_add(1)));
        let this = Rc::new(RefCell::new(Recording {
            kind,
            bitrate,
            recorder: None,
            media: None,
            chunks: Array::new(),
            paused: false,
            error: None,
            done: None,
            handlers: Vec::new(),
        }));
        RECORDINGS.with(|all| all.borrow_mut().push((key, Rc::clone(&this))));
        let weak = Rc::downgrade(&this);
        spawn_local(async move {
            let given = JsFuture::from(asked).await;
            let Some(this) = weak.upgrade() else {
                return;
            };
            match given {
                Ok(media) => Recording::begin(&this, key, media.unchecked_into()),
                Err(e) => {
                    this.borrow_mut().error = Some(refusal(&e));
                    if this.borrow().done.is_some() {
                        Recording::conclude(&this, key);
                    }
                }
            }
        });
        Ok(Recorder { key })
    }

    pub(crate) fn pause(&self) {
        if let Some(r) = recording(self.key) {
            let mut r = r.borrow_mut();
            r.paused = true;
            if let Some(recorder) = &r.recorder {
                let _ = recorder.pause();
            }
        }
    }

    pub(crate) fn resume(&self) {
        if let Some(r) = recording(self.key) {
            let mut r = r.borrow_mut();
            r.paused = false;
            if let Some(recorder) = &r.recorder {
                let _ = recorder.resume();
            }
        }
    }

    /// Stops recording: `done` is handed the file's bytes once written.
    pub(crate) fn stop(&self, done: Recorded) {
        let Some(this) = recording(self.key) else {
            return done(Err(Error::File("already finished".into())));
        };
        let mut r = this.borrow_mut();
        r.done = Some(done);
        let stopped = r.recorder.as_ref().map(|recorder| recorder.stop().is_ok());
        let failed = r.error.is_some();
        drop(r);
        // A recorder stopping hands over its last data, then says so; one
        // not started yet concludes as its input comes, or failed.
        if stopped == Some(false) || (stopped.is_none() && failed) {
            Recording::conclude(&this, self.key);
        }
    }
}

/// AAC is written by the browser's recorder, from an input of its own.
pub(crate) fn encoder(
    _path: &std::path::Path,
    _format: Format,
    _bitrate: u32,
) -> crate::Result<Box<dyn crate::encode::Encode>> {
    Err(Error::Unsupported)
}
