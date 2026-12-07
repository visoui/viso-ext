//! The call's routes, from the audio session: the phone's receiver and
//! speaker, and the headsets among the inputs it can capture from and in
//! the route its sound takes now. The speaker is chosen by overriding the
//! route's output, the receiver by the session leaving the speaker out of
//! its default, a headset by preferring its input.

use std::ffi::{CStr, c_char, c_int, c_void};
use std::ptr;
use std::sync::OnceLock;

use objc2::rc::Retained;
use objc2_avf_audio::{
    AVAudioSessionPort, AVAudioSessionPortBluetoothA2DP, AVAudioSessionPortBluetoothHFP,
    AVAudioSessionPortBluetoothLE, AVAudioSessionPortBuiltInMic, AVAudioSessionPortBuiltInReceiver,
    AVAudioSessionPortBuiltInSpeaker, AVAudioSessionPortDescription, AVAudioSessionPortHeadphones,
    AVAudioSessionPortHeadsetMic, AVAudioSessionPortOverride, AVAudioSessionPortUSBAudio,
};

use super::ios::{platform, prefer_receiver, session, watch_devices};
use crate::route::{Route, RouteKind};
use crate::{Error, Result, Subscription};

pub(crate) use super::ios::{hand_session_to_system, system_session_active};

/// The ids of the phone's own routes, which have no port of their own
/// while the sound takes another.
const EARPIECE: &str = "earpiece";
const SPEAKER: &str = "speaker";

/// The phone's receiver or speaker.
fn built_in(kind: RouteKind) -> Route {
    let (id, name) = match kind {
        RouteKind::Earpiece => (EARPIECE, "iPhone"),
        _ => (SPEAKER, "Speaker"),
    };
    Route {
        id: id.to_owned(),
        kind,
        name: name.to_owned(),
    }
}

/// Whether the device has a receiver to hold to the ear: whether it is an
/// iPhone, the simulator telling which device it plays.
fn has_receiver() -> bool {
    static PHONE: OnceLock<bool> = OnceLock::new();
    *PHONE.get_or_init(|| {
        std::env::var("SIMULATOR_MODEL_IDENTIFIER")
            .ok()
            .or_else(machine)
            .is_some_and(|model| model.starts_with("iPhone"))
    })
}

/// The device's model identifier: `iPhone17,1`, say.
fn machine() -> Option<String> {
    unsafe extern "C" {
        fn sysctlbyname(
            name: *const c_char,
            old: *mut c_void,
            old_len: *mut usize,
            new: *const c_void,
            new_len: usize,
        ) -> c_int;
    }
    let mut buffer = [0u8; 64];
    let mut len = buffer.len();
    // SAFETY: the name is a C string; the system writes at most `len`
    // bytes into the buffer and the length it wrote into `len`.
    let status = unsafe {
        sysctlbyname(
            c"hw.machine".as_ptr(),
            buffer.as_mut_ptr().cast(),
            &mut len,
            ptr::null(),
            0,
        )
    };
    if status != 0 {
        return None;
    }
    let model = CStr::from_bytes_until_nul(&buffer[..len.min(buffer.len())]).ok()?;
    Some(model.to_string_lossy().into_owned())
}

/// What a port is as a route: `None` for the phone's microphone, which
/// the receiver and the speaker share.
fn port_kind(port: &AVAudioSessionPortDescription) -> Option<RouteKind> {
    // SAFETY: a plain read of the port.
    let port_type = unsafe { port.portType() };
    let is =
        |known: Option<&AVAudioSessionPort>| known.is_some_and(|k| k.isEqualToString(&port_type));
    // SAFETY: the port types are framework constants.
    unsafe {
        Some(if is(AVAudioSessionPortBuiltInMic) {
            return None;
        } else if is(AVAudioSessionPortBuiltInReceiver) {
            RouteKind::Earpiece
        } else if is(AVAudioSessionPortBuiltInSpeaker) {
            RouteKind::Speaker
        } else if is(AVAudioSessionPortHeadphones)
            || is(AVAudioSessionPortHeadsetMic)
            || is(AVAudioSessionPortUSBAudio)
        {
            RouteKind::Wired
        } else if is(AVAudioSessionPortBluetoothHFP)
            || is(AVAudioSessionPortBluetoothA2DP)
            || is(AVAudioSessionPortBluetoothLE)
        {
            RouteKind::Bluetooth
        } else {
            RouteKind::Other
        })
    }
}

/// The route a port is: the phone's own for its receiver and speaker.
fn port_route(port: &AVAudioSessionPortDescription) -> Option<Route> {
    let kind = port_kind(port)?;
    if matches!(kind, RouteKind::Earpiece | RouteKind::Speaker) {
        return Some(built_in(kind));
    }
    // SAFETY: plain reads of the port.
    let (id, name) = unsafe { (port.UID().to_string(), port.portName().to_string()) };
    Some(Route { id, kind, name })
}

/// Whether two routes are one: one port, or a headset's input and output
/// (a device has one wired headset at most).
fn same(a: &Route, b: &Route) -> bool {
    a.id == b.id || (a.kind == b.kind && (a.kind == RouteKind::Wired || a.name == b.name))
}

/// The inputs the session can capture from.
fn inputs() -> Vec<Retained<AVAudioSessionPortDescription>> {
    // SAFETY: a plain read of the session.
    unsafe { session().availableInputs() }.map_or_else(Vec::new, |inputs| inputs.to_vec())
}

pub(crate) fn routes() -> Vec<Route> {
    let mut out = Vec::new();
    if has_receiver() {
        out.push(built_in(RouteKind::Earpiece));
    }
    out.push(built_in(RouteKind::Speaker));
    // SAFETY: a plain read of the session's route.
    let outputs = unsafe { session().currentRoute().outputs() }.to_vec();
    // Inputs first, so a headset is chosen by its input.
    for port in inputs().into_iter().chain(outputs) {
        if let Some(route) = port_route(&port)
            && !out.iter().any(|known| same(known, &route))
        {
            out.push(route);
        }
    }
    out
}

pub(crate) fn route() -> Option<Route> {
    // SAFETY: a plain read of the session's route.
    let output = unsafe { session().currentRoute().outputs() }.firstObject()?;
    let current = port_route(&output)?;
    // As the list names it, where it is there by another of its ports.
    Some(
        routes()
            .into_iter()
            .find(|route| same(route, &current))
            .unwrap_or(current),
    )
}

pub(crate) fn set_route(route: &Route) -> Result<()> {
    let session = session();
    match route.kind {
        RouteKind::Speaker => {
            prefer_receiver(false)?;
            // SAFETY: overriding the output of the process's session.
            unsafe { session.overrideOutputAudioPort_error(AVAudioSessionPortOverride::Speaker) }
                .map_err(platform)
        }
        RouteKind::Earpiece => {
            if !has_receiver() {
                return Err(Error::NoDevice);
            }
            prefer_receiver(true)?;
            // SAFETY: the port types are framework constants.
            let mic = unsafe { AVAudioSessionPortBuiltInMic };
            let mic = inputs().into_iter().find(|port| {
                // SAFETY: a plain read of the port.
                mic.is_some_and(|mic| unsafe { port.portType() }.isEqualToString(mic))
            });
            // SAFETY: routing the process's session: the output back to
            // the category's default, the input to the phone's own.
            unsafe {
                session
                    .overrideOutputAudioPort_error(AVAudioSessionPortOverride::None)
                    .map_err(platform)?;
                session
                    .setPreferredInput_error(mic.as_deref())
                    .map_err(platform)
            }
        }
        RouteKind::Wired | RouteKind::Bluetooth | RouteKind::Other => {
            if !routes().iter().any(|known| same(known, route)) {
                return Err(Error::NoDevice);
            }
            // A headset with no input, there, takes the sound itself once
            // the speaker is not forced.
            // SAFETY: a plain read of the port.
            let input = inputs()
                .into_iter()
                .find(|port| unsafe { port.UID() }.to_string() == route.id);
            // SAFETY: routing the process's session, to a port it offers.
            unsafe {
                session
                    .overrideOutputAudioPort_error(AVAudioSessionPortOverride::None)
                    .map_err(platform)?;
                session
                    .setPreferredInput_error(input.as_deref())
                    .map_err(platform)
            }
        }
    }
}

pub(crate) fn watch_routes(on_change: Box<dyn FnMut() + Send>) -> Result<Subscription> {
    // The session tells of routes as it does of devices: as one comes or
    // goes, or the sound takes another.
    watch_devices(on_change)
}
