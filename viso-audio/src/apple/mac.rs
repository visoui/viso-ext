//! macOS: the devices as the HAL lists them, named by their UIDs, and the
//! HAL's notices of devices coming and going and of the default changing.
//!
//! A listener's client data is a key into a table of watches rather than a
//! pointer: the HAL may still be inside a listener as it is removed, and a
//! key whose watch is gone is only ignored. Notices are delivered on the
//! HAL's own thread, so an app without a run loop hears them too.

use std::collections::HashMap;
use std::ffi::{CStr, c_char, c_void};
use std::ptr;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, Once, Weak};

use super::{
    AudioUnit, OSStatus, PROPERTY_CURRENT_DEVICE, SCOPE_GLOBAL, Shared, Target, code, set,
};
use crate::{Config, Device, DeviceId, Direction, Error, Result, Subscription};

type AudioObjectId = u32;
type CFStringRef = *const c_void;

#[repr(C)]
#[derive(Clone, Copy)]
struct PropertyAddress {
    selector: u32,
    scope: u32,
    element: u32,
}

type ListenerProc = unsafe extern "C" fn(
    object: AudioObjectId,
    count: u32,
    addresses: *const PropertyAddress,
    client: *mut c_void,
) -> OSStatus;

#[link(name = "CoreAudio", kind = "framework")]
unsafe extern "C" {
    fn AudioObjectGetPropertyDataSize(
        object: AudioObjectId,
        address: *const PropertyAddress,
        qualifier_size: u32,
        qualifier: *const c_void,
        size: *mut u32,
    ) -> OSStatus;
    fn AudioObjectGetPropertyData(
        object: AudioObjectId,
        address: *const PropertyAddress,
        qualifier_size: u32,
        qualifier: *const c_void,
        size: *mut u32,
        data: *mut c_void,
    ) -> OSStatus;
    fn AudioObjectSetPropertyData(
        object: AudioObjectId,
        address: *const PropertyAddress,
        qualifier_size: u32,
        qualifier: *const c_void,
        size: u32,
        data: *const c_void,
    ) -> OSStatus;
    fn AudioObjectAddPropertyListener(
        object: AudioObjectId,
        address: *const PropertyAddress,
        listener: ListenerProc,
        client: *mut c_void,
    ) -> OSStatus;
    fn AudioObjectRemovePropertyListener(
        object: AudioObjectId,
        address: *const PropertyAddress,
        listener: ListenerProc,
        client: *mut c_void,
    ) -> OSStatus;
}

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    fn CFStringGetLength(string: CFStringRef) -> isize;
    fn CFStringGetMaximumSizeForEncoding(length: isize, encoding: u32) -> isize;
    fn CFStringGetCString(
        string: CFStringRef,
        buffer: *mut c_char,
        size: isize,
        encoding: u32,
    ) -> u8;
    fn CFRelease(object: *const c_void);
}

const ENCODING_UTF8: u32 = 0x0800_0100;

const SYSTEM_OBJECT: AudioObjectId = 1;
const SCOPE_ANY: u32 = code(b"glob");
const SCOPE_IN: u32 = code(b"inpt");
const SCOPE_OUT: u32 = code(b"outp");
const ELEMENT_MAIN: u32 = 0;

const DEVICES: u32 = code(b"dev#");
const DEFAULT_INPUT: u32 = code(b"dIn ");
const DEFAULT_OUTPUT: u32 = code(b"dOut");
const RUN_LOOP: u32 = code(b"rnlp");
const NAME: u32 = code(b"lnam");
const UID: u32 = code(b"uid ");
const STREAM_CONFIGURATION: u32 = code(b"slay");
const NOMINAL_SAMPLE_RATE: u32 = code(b"nsrt");
const IS_ALIVE: u32 = code(b"livn");

fn address(selector: u32, scope: u32) -> PropertyAddress {
    PropertyAddress {
        selector,
        scope,
        element: ELEMENT_MAIN,
    }
}

/// Reads a value of `object`'s.
fn value<T: Copy + Default>(object: AudioObjectId, selector: u32, scope: u32) -> Option<T> {
    let mut value = T::default();
    let mut size = size_of::<T>() as u32;
    // SAFETY: the HAL writes at most `size` bytes of the property's type.
    let status = unsafe {
        AudioObjectGetPropertyData(
            object,
            &address(selector, scope),
            0,
            ptr::null(),
            &mut size,
            ptr::from_mut(&mut value).cast(),
        )
    };
    (status == 0).then_some(value)
}

/// Reads a property of `object`'s that is a run of bytes, as many as it
/// has.
fn bytes(object: AudioObjectId, selector: u32, scope: u32) -> Option<Vec<u64>> {
    let at = address(selector, scope);
    let mut size = 0;
    // SAFETY: asks the size, then reads that many bytes into a buffer of
    // at least as many, aligned for any of the HAL's structures.
    unsafe {
        if AudioObjectGetPropertyDataSize(object, &at, 0, ptr::null(), &mut size) != 0 {
            return None;
        }
        let mut buffer = vec![0u64; (size as usize).div_ceil(8)];
        let status = AudioObjectGetPropertyData(
            object,
            &at,
            0,
            ptr::null(),
            &mut size,
            buffer.as_mut_ptr().cast(),
        );
        (status == 0).then_some(buffer)
    }
}

/// Reads a string of `object`'s.
fn text(object: AudioObjectId, selector: u32) -> Option<String> {
    let string: usize = value(object, selector, SCOPE_ANY)?;
    let string = string as CFStringRef;
    if string.is_null() {
        return None;
    }
    // SAFETY: the HAL hands a retained string, read and released once.
    unsafe {
        let size = CFStringGetMaximumSizeForEncoding(CFStringGetLength(string), ENCODING_UTF8) + 1;
        let mut buffer = vec![0 as c_char; size.max(1) as usize];
        let read = CFStringGetCString(string, buffer.as_mut_ptr(), size, ENCODING_UTF8) != 0;
        CFRelease(string);
        read.then(|| {
            CStr::from_ptr(buffer.as_ptr())
                .to_string_lossy()
                .into_owned()
        })
    }
}

/// The channels `device` has in `scope`, across its streams.
fn channels(device: AudioObjectId, scope: u32) -> u16 {
    let Some(buffer) = bytes(device, STREAM_CONFIGURATION, scope) else {
        return 0;
    };
    // An `AudioBufferList`: a count, then that many `{ channels, size,
    // data }` buffers of 16 bytes, after 8 bytes of count and padding.
    let words: &[u32] = {
        let len = buffer.len() * 2;
        // SAFETY: a `u64` buffer read as twice as many `u32`s.
        unsafe { std::slice::from_raw_parts(buffer.as_ptr().cast(), len) }
    };
    let count = words.first().copied().unwrap_or(0) as usize;
    (0..count)
        .filter_map(|i| words.get(2 + i * 4).copied())
        .sum::<u32>()
        .try_into()
        .unwrap_or(u16::MAX)
}

/// The HAL's devices.
fn device_ids() -> Vec<AudioObjectId> {
    let Some(buffer) = bytes(SYSTEM_OBJECT, DEVICES, SCOPE_ANY) else {
        return Vec::new();
    };
    let len = buffer.len() * 2;
    // SAFETY: a `u64` buffer read as twice as many `u32` device ids; a
    // trailing half-word left by an odd count is zero, never a device.
    let ids: &[u32] = unsafe { std::slice::from_raw_parts(buffer.as_ptr().cast(), len) };
    ids.iter().copied().filter(|&id| id != 0).collect()
}

fn scope_of(direction: Direction) -> u32 {
    match direction {
        Direction::Output => SCOPE_OUT,
        Direction::Input => SCOPE_IN,
    }
}

fn default_device(direction: Direction) -> Option<AudioObjectId> {
    let selector = match direction {
        Direction::Output => DEFAULT_OUTPUT,
        Direction::Input => DEFAULT_INPUT,
    };
    value::<AudioObjectId>(SYSTEM_OBJECT, selector, SCOPE_ANY).filter(|&id| id != 0)
}

fn sample_rate(device: AudioObjectId) -> u32 {
    value::<f64>(device, NOMINAL_SAMPLE_RATE, SCOPE_ANY).map_or(48_000, |rate| rate as u32)
}

pub(crate) fn devices() -> Vec<Device> {
    hal_thread();
    let defaults = [
        default_device(Direction::Output),
        default_device(Direction::Input),
    ];
    let mut out = Vec::new();
    for id in device_ids() {
        let Some(uid) = text(id, UID) else {
            continue;
        };
        let name = text(id, NAME).unwrap_or_else(|| uid.clone());
        for (direction, default) in [Direction::Output, Direction::Input]
            .into_iter()
            .zip(defaults)
        {
            let channels = channels(id, scope_of(direction));
            if channels > 0 {
                out.push(Device {
                    id: DeviceId(uid.clone()),
                    name: name.clone(),
                    direction,
                    is_default: default == Some(id),
                    channels,
                    sample_rate: sample_rate(id),
                });
            }
        }
    }
    out
}

/// The device named `uid` that has channels in `direction`.
fn device_named(uid: &str, direction: Direction) -> Option<AudioObjectId> {
    device_ids()
        .into_iter()
        .find(|&id| text(id, UID).as_deref() == Some(uid) && channels(id, scope_of(direction)) > 0)
}

/// Has the HAL deliver its notices on its own thread rather than the main
/// run loop, once.
fn hal_thread() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        let none: *const c_void = ptr::null();
        // SAFETY: the property holds a run loop reference; null asks for
        // the HAL's own thread.
        unsafe {
            AudioObjectSetPropertyData(
                SYSTEM_OBJECT,
                &address(RUN_LOOP, SCOPE_ANY),
                0,
                ptr::null(),
                size_of::<*const c_void>() as u32,
                ptr::from_ref(&none).cast(),
            );
        }
    });
}

type Notice = Arc<Mutex<Box<dyn FnMut() + Send>>>;

/// The watches the listeners call, by key.
static WATCHES: Mutex<Option<HashMap<usize, Notice>>> = Mutex::new(None);
static NEXT_KEY: AtomicUsize = AtomicUsize::new(1);

unsafe extern "C" fn heard(
    _object: AudioObjectId,
    _count: u32,
    _addresses: *const PropertyAddress,
    client: *mut c_void,
) -> OSStatus {
    let key = client as usize;
    let notice = WATCHES
        .lock()
        .ok()
        .and_then(|watches| watches.as_ref()?.get(&key).cloned());
    if let Some(notice) = notice
        && let Ok(mut notice) = notice.lock()
    {
        notice();
    }
    0
}

/// Calls `notice` on the HAL's thread whenever one of `properties` of
/// `object` changes, until the subscription is dropped.
fn listen(
    object: AudioObjectId,
    properties: &[(u32, u32)],
    notice: Box<dyn FnMut() + Send>,
) -> Result<Subscription> {
    hal_thread();
    let key = NEXT_KEY.fetch_add(1, Ordering::Relaxed);
    WATCHES
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get_or_insert_with(HashMap::new)
        .insert(key, Arc::new(Mutex::new(notice)));
    let addresses: Vec<PropertyAddress> = properties
        .iter()
        .map(|&(selector, scope)| address(selector, scope))
        .collect();
    for at in &addresses {
        // SAFETY: the client data is a key, never dereferenced.
        let status =
            unsafe { AudioObjectAddPropertyListener(object, at, heard, key as *mut c_void) };
        if status != 0 {
            unlisten(object, &addresses, key);
            return Err(Error::Platform(format!(
                "listening to the HAL failed ({status})"
            )));
        }
    }
    Ok(Subscription::new(move || unlisten(object, &addresses, key)))
}

fn unlisten(object: AudioObjectId, addresses: &[PropertyAddress], key: usize) {
    for at in addresses {
        // SAFETY: removes what `listen` added, by the same key; one never
        // added is refused.
        unsafe { AudioObjectRemovePropertyListener(object, at, heard, key as *mut c_void) };
    }
    if let Some(watches) = WATCHES.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
        watches.remove(&key);
    }
}

/// Nothing takes the sound away on macOS.
pub(crate) fn held() -> bool {
    false
}

/// Nothing to set up: the HAL mixes every app's sound.
pub(crate) fn apply_session(_session: crate::Session) -> Result<()> {
    Ok(())
}

pub(crate) fn resume_session() -> Result<()> {
    Ok(())
}

pub(crate) fn watch_devices(on_change: Box<dyn FnMut() + Send>) -> Result<Subscription> {
    listen(
        SYSTEM_OBJECT,
        &[
            (DEVICES, SCOPE_ANY),
            (DEFAULT_INPUT, SCOPE_ANY),
            (DEFAULT_OUTPUT, SCOPE_ANY),
        ],
        on_change,
    )
}

/// Nothing to prepare: the HAL needs no session.
pub(crate) fn prepare(_direction: Direction, _config: &Config) -> Result<()> {
    Ok(())
}

/// The device `config` chooses, at the rate and channels it runs in. An
/// input runs at its device's rate, which the HAL's unit cannot convert.
pub(crate) fn target(direction: Direction, config: &Config) -> Result<Target> {
    let device = match &config.device {
        Some(id) => device_named(&id.0, direction),
        None => default_device(direction),
    }
    .ok_or(Error::NoDevice)?;
    let rate = sample_rate(device);
    Ok(Target {
        device,
        sample_rate: match direction {
            Direction::Output => config.sample_rate.unwrap_or(rate),
            Direction::Input => rate,
        },
        channels: crate::channels_for(config, channels(device, scope_of(direction))),
    })
}

/// Points the unit at the target's device; the voice-processing unit picks
/// its own, following the default.
///
/// # Safety
///
/// `unit` is a live, uninitialized I/O unit.
pub(crate) unsafe fn bind(
    unit: AudioUnit,
    direction: Direction,
    config: &Config,
    target: &Target,
) -> Result<()> {
    if direction == Direction::Input && config.echo_cancellation {
        return Ok(());
    }
    // SAFETY: the caller's contract; the property holds a device id.
    let status = unsafe {
        set(
            unit,
            PROPERTY_CURRENT_DEVICE,
            SCOPE_GLOBAL,
            0,
            &target.device,
        )
    };
    super::check(status, "choosing the audio device")
}

/// Keeps the stream on its device: one on the default moves with it, one
/// on a chosen device fails once that device goes.
pub(crate) fn follow(
    direction: Direction,
    config: &Config,
    shared: Weak<Shared>,
) -> Result<Option<Subscription>> {
    if config.device.is_some() {
        let device = shared
            .upgrade()
            .map(|s| s.control.lock().unwrap_or_else(|e| e.into_inner()).device)
            .ok_or(Error::NoDevice)?;
        let notice = move || {
            let alive = value::<u32>(device, IS_ALIVE, SCOPE_ANY).unwrap_or(0) != 0;
            if !alive && let Some(shared) = shared.upgrade() {
                let mut control = shared.control.lock().unwrap_or_else(|e| e.into_inner());
                shared.stop(&mut control);
                shared.fail(Error::DeviceLost);
            }
        };
        return listen(device, &[(IS_ALIVE, SCOPE_ANY)], Box::new(notice)).map(Some);
    }
    if direction == Direction::Input && config.echo_cancellation {
        return Ok(None);
    }
    let selector = match direction {
        Direction::Output => DEFAULT_OUTPUT,
        Direction::Input => DEFAULT_INPUT,
    };
    let config = config.clone();
    let notice = move || {
        let Some(shared) = shared.upgrade() else {
            return;
        };
        match target(direction, &config) {
            Ok(target) => shared.retarget(&target),
            Err(error) => {
                let mut control = shared.control.lock().unwrap_or_else(|e| e.into_inner());
                shared.stop(&mut control);
                shared.fail(error);
            }
        }
    };
    listen(SYSTEM_OBJECT, &[(selector, SCOPE_ANY)], Box::new(notice)).map(Some)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_hal_lists_devices_with_their_channels_and_one_default_a_direction() {
        let devices = devices();
        for direction in [Direction::Output, Direction::Input] {
            let defaults = devices
                .iter()
                .filter(|d| d.direction == direction && d.is_default)
                .count();
            assert!(defaults <= 1, "{direction:?}: {defaults} defaults");
        }
        for device in &devices {
            assert!(device.channels > 0 && device.sample_rate > 0, "{device:?}");
            assert!(device_named(device.id.as_str(), device.direction).is_some());
        }
    }
}
