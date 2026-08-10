//! Windows: a monitor's own brightness control over DDC/CI, else a
//! built-in panel's through WMI (`WmiMonitorBrightness` in `ROOT\WMI`), and
//! a display power request that keeps the screen on.
//!
//! Both buses take tens of milliseconds a call, so each runs on a thread of
//! its own. The display has one level, so the app's is set on it, over the
//! level found, which reset sets back.

use std::mem::ManuallyDrop;
use std::sync::Mutex;

use viso_common::{Reply, ServiceError, ServiceResult};
use windows::Win32::Devices::Display::{
    DestroyPhysicalMonitors, GetMonitorBrightness, GetNumberOfPhysicalMonitorsFromHMONITOR,
    GetPhysicalMonitorsFromHMONITOR, PHYSICAL_MONITOR, SetMonitorBrightness,
};
use windows::Win32::Foundation::{CloseHandle, HANDLE, POINT};
use windows::Win32::Graphics::Gdi::{MONITOR_DEFAULTTOPRIMARY, MonitorFromPoint};
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx,
    CoSetProxyBlanket, CoUninitialize, EOAC_NONE, RPC_C_AUTHN_LEVEL_CALL,
    RPC_C_IMP_LEVEL_IMPERSONATE,
};
use windows::Win32::System::Power::{
    PowerClearRequest, PowerCreateRequest, PowerRequestDisplayRequired, PowerSetRequest,
};
use windows::Win32::System::Threading::{
    POWER_REQUEST_CONTEXT_SIMPLE_STRING, REASON_CONTEXT, REASON_CONTEXT_0,
};
use windows::Win32::System::Variant::{
    VARENUM, VARIANT, VARIANT_0, VARIANT_0_0, VARIANT_0_0_0, VT_UI1, VT_UI4, VariantClear,
    VariantToString, VariantToUInt32,
};
use windows::Win32::System::Wmi::{
    IEnumWbemClassObject, IWbemClassObject, IWbemLocator, IWbemServices, WBEM_FLAG_FORWARD_ONLY,
    WBEM_FLAG_RETURN_IMMEDIATELY, WBEM_GENERIC_FLAG_TYPE, WBEM_INFINITE, WbemLocator,
};
use windows::core::{BSTR, PCWSTR, PWSTR, w};

use super::desktop::{self, off_thread};
use crate::watch::{self, Watch};

/// `RPC_C_AUTHN_WINNT`.
const AUTHN_WINNT: u32 = 10;
/// `RPC_C_AUTHZ_NONE`.
const AUTHZ_NONE: u32 = 0;

fn failed(error: windows::core::Error) -> ServiceError {
    ServiceError::Failed(error.message())
}

/// The display's level: the monitor's own, else the panel's.
fn read() -> ServiceResult<f32> {
    if let Some(level) = ddc(|monitor| {
        let (min, current, max) = range(monitor)?;
        Some((current - min) as f32 / (max - min) as f32)
    }) {
        return Ok(level);
    }
    com(wmi_read)
}

fn write(level: f32) -> ServiceResult<()> {
    let done = ddc(|monitor| {
        let (min, _, max) = range(monitor)?;
        let value = min + ((max - min) as f32 * level).round() as u32;
        // SAFETY: a physical monitor handle, live for the call.
        (unsafe { SetMonitorBrightness(monitor, value) } != 0).then_some(())
    });
    match done {
        Some(()) => Ok(()),
        None => com(|| wmi_write(level)),
    }
}

/// The monitor's minimum, current and maximum, where it answers with a
/// range.
fn range(monitor: HANDLE) -> Option<(u32, u32, u32)> {
    let (mut min, mut current, mut max) = (0, 0, 0);
    // SAFETY: a physical monitor handle, live for the call; three plain
    // out-values.
    let answered = unsafe { GetMonitorBrightness(monitor, &mut min, &mut current, &mut max) } != 0;
    (answered && max > min).then_some((min, current.clamp(min, max), max))
}

/// `f` on the primary display's first physical monitor, which is freed
/// after.
fn ddc<T>(f: impl FnOnce(HANDLE) -> Option<T>) -> Option<T> {
    // SAFETY: the array is sized to the count the system gives and freed
    // once, after `f`.
    unsafe {
        let display = MonitorFromPoint(POINT { x: 0, y: 0 }, MONITOR_DEFAULTTOPRIMARY);
        let mut count = 0;
        GetNumberOfPhysicalMonitorsFromHMONITOR(display, &mut count).ok()?;
        if count == 0 {
            return None;
        }
        let mut monitors = vec![PHYSICAL_MONITOR::default(); count as usize];
        GetPhysicalMonitorsFromHMONITOR(display, &mut monitors).ok()?;
        let result = f(monitors[0].hPhysicalMonitor);
        let _ = DestroyPhysicalMonitors(&monitors);
        result
    }
}

/// `f` with COM started on the calling thread, and stopped after.
fn com<T>(f: impl FnOnce() -> ServiceResult<T>) -> ServiceResult<T> {
    // SAFETY: started and stopped on this thread, in pairs; every object `f`
    // makes is dropped before the stop.
    unsafe {
        let started = CoInitializeEx(None, COINIT_MULTITHREADED).is_ok();
        let result = f();
        if started {
            CoUninitialize();
        }
        result
    }
}

/// `ROOT\WMI`, which `WmiMonitorBrightness` lives under.
fn services() -> ServiceResult<IWbemServices> {
    // SAFETY: plain COM calls on a thread that started COM.
    unsafe {
        let locator: IWbemLocator =
            CoCreateInstance(&WbemLocator, None, CLSCTX_INPROC_SERVER).map_err(failed)?;
        let services = locator
            .ConnectServer(
                &BSTR::from("ROOT\\WMI"),
                &BSTR::new(),
                &BSTR::new(),
                &BSTR::new(),
                0,
                &BSTR::new(),
                None,
            )
            .map_err(|_| ServiceError::Unsupported)?;
        CoSetProxyBlanket(
            &services,
            AUTHN_WINNT,
            AUTHZ_NONE,
            PCWSTR::null(),
            RPC_C_AUTHN_LEVEL_CALL,
            RPC_C_IMP_LEVEL_IMPERSONATE,
            None,
            EOAC_NONE,
        )
        .map_err(failed)?;
        Ok(services)
    }
}

/// The first active instance of `class`; a machine without one is
/// `Unsupported`, which a panel without a WMI brightness control is.
fn first(services: &IWbemServices, class: &str) -> ServiceResult<IWbemClassObject> {
    // SAFETY: plain COM calls; the array is the one slot `Next` fills.
    unsafe {
        let query = format!("SELECT * FROM {class} WHERE Active=TRUE");
        let found: IEnumWbemClassObject = services
            .ExecQuery(
                &BSTR::from("WQL"),
                &BSTR::from(query),
                WBEM_FLAG_FORWARD_ONLY | WBEM_FLAG_RETURN_IMMEDIATELY,
                None,
            )
            .map_err(|_| ServiceError::Unsupported)?;
        let mut objects = [None];
        let mut returned = 0;
        let _ = found.Next(WBEM_INFINITE, &mut objects, &mut returned);
        match objects {
            [Some(object)] if returned == 1 => Ok(object),
            _ => Err(ServiceError::Unsupported),
        }
    }
}

fn wmi_read() -> ServiceResult<f32> {
    let services = services()?;
    let object = first(&services, "WmiMonitorBrightness")?;
    // SAFETY: the variant is filled by `Get`, read, and cleared once.
    unsafe {
        let mut value = VARIANT::default();
        object
            .Get(w!("CurrentBrightness"), 0, &mut value, None, None)
            .map_err(failed)?;
        let level = VariantToUInt32(&value);
        let _ = VariantClear(&mut value);
        Ok((level.map_err(failed)? as f32 / 100.0).clamp(0.0, 1.0))
    }
}

fn wmi_write(level: f32) -> ServiceResult<()> {
    let services = services()?;
    let methods = first(&services, "WmiMonitorBrightnessMethods")?;
    // SAFETY: plain COM calls; each variant is set by its own tag and
    // cleared once, and the path's buffer is the size given.
    unsafe {
        let mut path = VARIANT::default();
        methods
            .Get(w!("__PATH"), 0, &mut path, None, None)
            .map_err(failed)?;
        let mut text = [0u16; 512];
        let read = VariantToString(&path, &mut text);
        let _ = VariantClear(&mut path);
        read.map_err(failed)?;
        let path =
            BSTR::from_wide(&text[..text.iter().position(|&c| c == 0).unwrap_or(text.len())]);

        let mut class = None;
        services
            .GetObject(
                &BSTR::from("WmiMonitorBrightnessMethods"),
                WBEM_GENERIC_FLAG_TYPE(0),
                None,
                Some(&mut class),
                None,
            )
            .map_err(failed)?;
        let class: IWbemClassObject = class.ok_or(ServiceError::Unsupported)?;
        let mut inputs = None;
        class
            .GetMethod(w!("WmiSetBrightness"), 0, &mut inputs, &mut None)
            .map_err(failed)?;
        let inputs = inputs
            .ok_or(ServiceError::Unsupported)?
            .SpawnInstance(0)
            .map_err(failed)?;

        let timeout = variant(VT_UI4, VARIANT_0_0_0 { ulVal: 0 });
        inputs.Put(w!("Timeout"), 0, &timeout, 0).map_err(failed)?;
        let percent = (level * 100.0).round() as u8;
        let brightness = variant(VT_UI1, VARIANT_0_0_0 { bVal: percent });
        inputs
            .Put(w!("Brightness"), 0, &brightness, 0)
            .map_err(failed)?;

        services
            .ExecMethod(
                &path,
                &BSTR::from("WmiSetBrightness"),
                WBEM_GENERIC_FLAG_TYPE(0),
                None,
                &inputs,
                None,
                None,
            )
            .map_err(failed)
    }
}

/// A plain variant of `kind`, holding `value`, which owns nothing to clear.
fn variant(kind: VARENUM, value: VARIANT_0_0_0) -> VARIANT {
    VARIANT {
        Anonymous: VARIANT_0 {
            Anonymous: ManuallyDrop::new(VARIANT_0_0 {
                vt: kind,
                wReserved1: 0,
                wReserved2: 0,
                wReserved3: 0,
                Anonymous: value,
            }),
        },
    }
}

pub(crate) fn system() -> Reply<f32> {
    off_thread(|| desktop::system(read))
}

pub(crate) fn set_system(level: f32) -> Reply<()> {
    off_thread(move || desktop::set_system(level, write))
}

pub(crate) fn application() -> Reply<f32> {
    off_thread(read)
}

pub(crate) fn set_application(level: f32) -> Reply<()> {
    off_thread(move || desktop::set(level, read, write))
}

pub(crate) fn reset_application() -> Reply<()> {
    off_thread(|| desktop::reset(write))
}

pub(crate) fn watch_system() -> Watch {
    watch::polled(|| com(|| desktop::system(read)))
}

/// The power request that keeps the display on, while it is held.
struct Request(HANDLE);

// SAFETY: a kernel handle, usable from any thread.
unsafe impl Send for Request {}

static REQUEST: Mutex<Option<Request>> = Mutex::new(None);

pub(crate) fn keep_awake(on: bool) -> Reply<()> {
    let mut held = REQUEST.lock().unwrap_or_else(|e| e.into_inner());
    Reply::ready(match (on, held.as_ref()) {
        (true, None) => request().map(|request| *held = Some(request)),
        (false, Some(Request(handle))) => {
            // SAFETY: the request this crate made, cleared and closed once.
            unsafe {
                let _ = PowerClearRequest(*handle, PowerRequestDisplayRequired);
                let _ = CloseHandle(*handle);
            }
            *held = None;
            Ok(())
        }
        _ => Ok(()),
    })
}

fn request() -> ServiceResult<Request> {
    let mut reason: Vec<u16> = "The app keeps the screen on\0".encode_utf16().collect();
    let context = REASON_CONTEXT {
        Version: 0,
        Flags: POWER_REQUEST_CONTEXT_SIMPLE_STRING,
        Reason: REASON_CONTEXT_0 {
            SimpleReasonString: PWSTR(reason.as_mut_ptr()),
        },
    };
    // SAFETY: the context and its string outlive the call, which copies
    // them; the handle is closed if the request cannot be set.
    unsafe {
        let handle = PowerCreateRequest(&context).map_err(failed)?;
        if let Err(error) = PowerSetRequest(handle, PowerRequestDisplayRequired) {
            let _ = CloseHandle(handle);
            return Err(failed(error));
        }
        Ok(Request(handle))
    }
}
