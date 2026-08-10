//! macOS: the built-in display's level through DisplayServices, a private
//! framework loaded at run time, and an IOKit assertion that keeps the
//! display awake.
//!
//! DisplayServices reads and sets the panels Apple builds in (and its own
//! displays); a Mac with none of those is `Unsupported`. The display has
//! one level, so the app's is set on it, over the level found, which reset
//! sets back.

use std::ffi::{CStr, c_char, c_int, c_void};
use std::sync::{Mutex, OnceLock};

use viso_common::{Reply, ServiceError, ServiceResult};

use super::desktop;
use crate::watch::{self, Watch};

type DisplayId = u32;

#[link(name = "CoreGraphics", kind = "framework")]
unsafe extern "C" {
    fn CGMainDisplayID() -> DisplayId;
    fn CGGetOnlineDisplayList(max: u32, displays: *mut DisplayId, count: *mut u32) -> i32;
    fn CGDisplayIsBuiltin(display: DisplayId) -> u32;
}

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    fn CFStringCreateWithCString(
        allocator: *const c_void,
        text: *const c_char,
        encoding: u32,
    ) -> *const c_void;
    fn CFRelease(object: *const c_void);
}

#[link(name = "IOKit", kind = "framework")]
unsafe extern "C" {
    fn IOPMAssertionCreateWithName(
        kind: *const c_void,
        level: u32,
        name: *const c_void,
        id: *mut u32,
    ) -> c_int;
    fn IOPMAssertionRelease(id: u32) -> c_int;
}

unsafe extern "C" {
    fn dlopen(path: *const c_char, mode: c_int) -> *mut c_void;
    fn dlsym(handle: *mut c_void, name: *const c_char) -> *mut c_void;
}

const RTLD_LAZY: c_int = 0x1;
const RTLD_LOCAL: c_int = 0x4;
const UTF8: u32 = 0x0800_0100;
/// `kIOPMAssertionLevelOn`.
const ASSERTION_ON: u32 = 255;

type GetBrightness = unsafe extern "C" fn(DisplayId, *mut f32) -> c_int;
type SetBrightness = unsafe extern "C" fn(DisplayId, f32) -> c_int;

struct Services {
    get: GetBrightness,
    set: SetBrightness,
}

/// DisplayServices' two functions, loaded once; `None` where the framework
/// is not there.
fn services() -> Option<&'static Services> {
    static SERVICES: OnceLock<Option<Services>> = OnceLock::new();
    SERVICES
        .get_or_init(|| {
            const PATH: &CStr =
                c"/System/Library/PrivateFrameworks/DisplayServices.framework/DisplayServices";
            // SAFETY: a system framework, loaded and never unloaded; each
            // symbol is cast to the signature the framework gives it.
            unsafe {
                let handle = dlopen(PATH.as_ptr(), RTLD_LAZY | RTLD_LOCAL);
                if handle.is_null() {
                    return None;
                }
                let get = dlsym(handle, c"DisplayServicesGetBrightness".as_ptr());
                let set = dlsym(handle, c"DisplayServicesSetBrightness".as_ptr());
                if get.is_null() || set.is_null() {
                    return None;
                }
                Some(Services {
                    get: std::mem::transmute::<*mut c_void, GetBrightness>(get),
                    set: std::mem::transmute::<*mut c_void, SetBrightness>(set),
                })
            }
        })
        .as_ref()
}

/// The built-in display, else the main one.
fn display() -> DisplayId {
    let mut displays = [0; 16];
    let mut count = 0;
    // SAFETY: the list is written up to its length, the count to its slot.
    unsafe {
        if CGGetOnlineDisplayList(displays.len() as u32, displays.as_mut_ptr(), &mut count) == 0 {
            let online = &displays[..(count as usize).min(displays.len())];
            if let Some(&builtin) = online.iter().find(|&&d| CGDisplayIsBuiltin(d) != 0) {
                return builtin;
            }
        }
        CGMainDisplayID()
    }
}

fn read() -> ServiceResult<f32> {
    let services = services().ok_or(ServiceError::Unsupported)?;
    let mut level = 0.0;
    // SAFETY: the framework's getter, writing one float.
    match unsafe { (services.get)(display(), &mut level) } {
        0 => Ok(level.clamp(0.0, 1.0)),
        _ => Err(ServiceError::Unsupported),
    }
}

fn write(level: f32) -> ServiceResult<()> {
    let services = services().ok_or(ServiceError::Unsupported)?;
    // SAFETY: the framework's setter.
    match unsafe { (services.set)(display(), level) } {
        0 => Ok(()),
        _ => Err(ServiceError::Unsupported),
    }
}

pub(crate) fn system() -> Reply<f32> {
    Reply::ready(desktop::system(read))
}

pub(crate) fn set_system(level: f32) -> Reply<()> {
    Reply::ready(desktop::set_system(level, write))
}

pub(crate) fn application() -> Reply<f32> {
    Reply::ready(read())
}

pub(crate) fn set_application(level: f32) -> Reply<()> {
    Reply::ready(desktop::set(level, read, write))
}

pub(crate) fn reset_application() -> Reply<()> {
    Reply::ready(desktop::reset(write))
}

pub(crate) fn watch_system() -> Watch {
    watch::polled(|| desktop::system(read))
}

/// The assertion that keeps the display awake, while it is held.
static ASSERTION: Mutex<Option<u32>> = Mutex::new(None);

pub(crate) fn keep_awake(on: bool) -> Reply<()> {
    let mut held = ASSERTION.lock().unwrap_or_else(|e| e.into_inner());
    Reply::ready(match (on, *held) {
        (true, None) => assert_awake().map(|id| *held = Some(id)),
        (false, Some(id)) => {
            // SAFETY: an assertion this crate made, released once.
            unsafe { IOPMAssertionRelease(id) };
            *held = None;
            Ok(())
        }
        _ => Ok(()),
    })
}

fn assert_awake() -> ServiceResult<u32> {
    // SAFETY: both strings are made here and released after the call, which
    // copies what it keeps.
    unsafe {
        let kind = CFStringCreateWithCString(
            std::ptr::null(),
            c"PreventUserIdleDisplaySleep".as_ptr(),
            UTF8,
        );
        let name = CFStringCreateWithCString(
            std::ptr::null(),
            c"The app keeps the screen awake".as_ptr(),
            UTF8,
        );
        if kind.is_null() || name.is_null() {
            for string in [kind, name] {
                if !string.is_null() {
                    CFRelease(string);
                }
            }
            return Err(ServiceError::Failed("out of memory".into()));
        }
        let mut id = 0;
        let status = IOPMAssertionCreateWithName(kind, ASSERTION_ON, name, &mut id);
        CFRelease(kind);
        CFRelease(name);
        match status {
            0 => Ok(id),
            status => Err(ServiceError::Failed(format!(
                "the display could not be kept awake ({status:#x})"
            ))),
        }
    }
}
