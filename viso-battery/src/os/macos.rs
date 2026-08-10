//! macOS battery backend.
//!
//! Battery level and charging state come from IOKit's power-sources API
//! (`IOPSCopyPowerSourcesInfo` + `IOPSCopyPowerSourcesList`). Power-save mode
//! comes from `ProcessInfo.isLowPowerModeEnabled`. Change notifications use an
//! IOKit run-loop source on a dedicated background thread.

use std::{
    ffi::c_void,
    ptr::NonNull,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    },
};

use objc2_core_foundation::{
    CFArray, CFBoolean, CFDictionary, CFNumber, CFNumberType, CFRetained, CFRunLoop,
    CFRunLoopSource, CFString, CFType,
};
use objc2_foundation::NSProcessInfo;

use crate::{BatteryState, Error, Result, Subscription, WatchCallback};

// IOKit power-source keys (see `IOPSKeys.h`).
const KEY_CURRENT_CAPACITY: &str = "Current Capacity";
const KEY_MAX_CAPACITY: &str = "Max Capacity";
const KEY_POWER_SOURCE_STATE: &str = "Power Source State";
const KEY_IS_CHARGING: &str = "Is Charging";
const KEY_TYPE: &str = "Type";

// Values for the "Power Source State" and "Type" keys.
const VALUE_AC_POWER: &str = "AC Power";
const VALUE_INTERNAL_BATTERY: &str = "InternalBattery";

// The standard IOKit C entry points, linked from the IOKit framework.
//
// `IOPSCopyPowerSourcesInfo` and `IOPSCopyPowerSourcesList` follow the CF
// "Copy" rule (they hand back a +1 reference we own and must release), so we
// wrap their results in `CFRetained`. `IOPSGetPowerSourceDescription` follows
// the "Get" rule (borrowed, do not release).
#[link(name = "IOKit", kind = "framework")]
unsafe extern "C-unwind" {
    fn IOPSCopyPowerSourcesInfo() -> *mut CFType;
    fn IOPSCopyPowerSourcesList(blob: *const CFType) -> *mut CFArray;
    fn IOPSGetPowerSourceDescription(blob: *const CFType, ps: *const c_void)
        -> *const CFDictionary;
    fn IOPSNotificationCreateRunLoopSource(
        callback: extern "C-unwind" fn(*mut c_void),
        context: *mut c_void,
    ) -> *mut CFRunLoopSource;
}

/// Runs `f` against the description dictionary of the first internal battery.
fn with_battery_dict<T>(mut f: impl FnMut(&CFDictionary) -> Option<T>) -> Result<T> {
    unsafe {
        let blob = IOPSCopyPowerSourcesInfo();
        let blob = NonNull::new(blob)
            .map(|p| CFRetained::from_raw(p))
            .ok_or_else(|| Error::Platform("IOPSCopyPowerSourcesInfo returned null".into()))?;

        let list = IOPSCopyPowerSourcesList(&*blob);
        let list = NonNull::new(list)
            .map(|p| CFRetained::from_raw(p))
            .ok_or_else(|| Error::Platform("IOPSCopyPowerSourcesList returned null".into()))?;

        let count = list.count();
        for i in 0..count {
            // SAFETY: `i` is in `0..count`.
            let ps = list.value_at_index(i);
            if ps.is_null() {
                continue;
            }
            let dict = IOPSGetPowerSourceDescription(&*blob, ps);
            let Some(dict) = dict.as_ref() else {
                continue;
            };
            // Only consider internal batteries; skip UPS/other power sources.
            if let Some(kind) = dict_string(dict, KEY_TYPE)
                && kind != VALUE_INTERNAL_BATTERY {
                    continue;
                }
            if let Some(value) = f(dict) {
                return Ok(value);
            }
        }
        Err(Error::NoBattery)
    }
}

/// Looks up a raw value pointer for `key` in an IOPS description dictionary.
fn dict_get(dict: &CFDictionary, key: &str) -> *const c_void {
    let key = CFString::from_str(key);
    // SAFETY: `dict` is a valid CF dictionary; the key outlives the call.
    unsafe { dict.value(&*key as *const CFString as *const c_void) }
}

/// Reads a string value from an IOPS description dictionary.
fn dict_string(dict: &CFDictionary, key: &str) -> Option<String> {
    let value = dict_get(dict, key);
    if value.is_null() {
        return None;
    }
    // SAFETY: IOKit stores this key's value as a `CFString`.
    let value = unsafe { &*(value as *const CFString) };
    Some(value.to_string())
}

/// Reads an integer value (stored as a `CFNumber`) from the dictionary.
fn dict_i64(dict: &CFDictionary, key: &str) -> Option<i64> {
    let value = dict_get(dict, key);
    if value.is_null() {
        return None;
    }
    // SAFETY: IOKit stores this key's value as a `CFNumber`.
    let number = unsafe { &*(value as *const CFNumber) };
    let mut out: i64 = 0;
    // SAFETY: `out` is a valid `i64` and we ask for the matching type.
    let ok = unsafe {
        number.value(
            CFNumberType::SInt64Type,
            &mut out as *mut i64 as *mut c_void,
        )
    };
    ok.then_some(out)
}

/// Reads a boolean value (stored as a `CFBoolean`) from the dictionary.
fn dict_bool(dict: &CFDictionary, key: &str) -> Option<bool> {
    let value = dict_get(dict, key);
    if value.is_null() {
        return None;
    }
    // SAFETY: IOKit stores this key's value as a `CFBoolean`.
    let boolean = unsafe { &*(value as *const CFBoolean) };
    Some(boolean.value())
}

pub(crate) fn level() -> Result<u8> {
    with_battery_dict(|dict| {
        let current = dict_i64(dict, KEY_CURRENT_CAPACITY)?;
        let max = dict_i64(dict, KEY_MAX_CAPACITY)?;
        if max <= 0 {
            return None;
        }
        let percent = (current as f64 / max as f64 * 100.0).round();
        Some(percent.clamp(0.0, 100.0) as u8)
    })
}

pub(crate) fn state() -> Result<BatteryState> {
    with_battery_dict(|dict| {
        let charging = dict_bool(dict, KEY_IS_CHARGING).unwrap_or(false);
        let on_ac = dict_string(dict, KEY_POWER_SOURCE_STATE).as_deref() == Some(VALUE_AC_POWER);

        let current = dict_i64(dict, KEY_CURRENT_CAPACITY);
        let max = dict_i64(dict, KEY_MAX_CAPACITY);
        let is_full = matches!((current, max), (Some(c), Some(m)) if m > 0 && c >= m);

        Some(if charging {
            BatteryState::Charging
        } else if on_ac && is_full {
            BatteryState::Full
        } else if on_ac {
            // Plugged in but neither charging nor full.
            BatteryState::ConnectedNotCharging
        } else {
            BatteryState::Discharging
        })
    })
}

pub(crate) fn is_in_power_save_mode() -> Result<bool> {
    // `isLowPowerModeEnabled` is available on macOS 12+.
    Ok(NSProcessInfo::processInfo().isLowPowerModeEnabled())
}

/// Shared state between the watcher thread, its run-loop callback, and cancel.
struct WatchState {
    /// Cleared by `cancel` so a late callback doesn't fire after teardown.
    running: AtomicBool,
    /// The watcher thread's run loop, so `cancel` can stop it from any thread.
    ///
    /// Stored as a retained pointer wrapped for `Send`: `objc2` marks CF types
    /// `!Send`/`!Sync`, but `CFRunLoopStop` is documented as callable from any
    /// thread, which is the only thing `cancel` does with it.
    run_loop: Mutex<Option<SendRunLoop>>,
    /// The user's callback.
    callback: Mutex<WatchCallback>,
}

/// A `CFRunLoop` pointer we promise to only use in thread-safe ways.
struct SendRunLoop(CFRetained<CFRunLoop>);

// SAFETY: the only cross-thread use is `CFRunLoopStop`, which Apple documents
// as safe to call from a thread other than the one running the loop.
unsafe impl Send for SendRunLoop {}

impl SendRunLoop {
    fn stop(&self) {
        self.0.stop();
    }
}

/// The leaked `Arc<WatchState>` pointer handed to the C callback, wrapped so it
/// can cross the `thread::spawn` boundary.
struct SendContext(*mut c_void);

// SAFETY: the pointer is an owned `Arc<WatchState>` and `WatchState` is `Sync`
// (all fields are `Sync`); moving the raw pointer to the watcher thread is fine.
unsafe impl Send for SendContext {}

/// IOKit run-loop source callback: reads the fresh state and forwards it.
extern "C-unwind" fn on_power_source_change(context: *mut c_void) {
    if context.is_null() {
        return;
    }
    // SAFETY: `context` points at the `Arc<WatchState>` leaked in `watch_state`
    // and stays alive until the run loop stops and the thread reclaims it.
    let shared = unsafe { &*(context as *const WatchState) };
    if !shared.running.load(Ordering::SeqCst) {
        return;
    }
    if let Ok(new_state) = state()
        && let Ok(mut cb) = shared.callback.lock() {
            (cb)(new_state);
        }
}

pub(crate) fn watch_state(on_change: WatchCallback) -> Result<Subscription> {
    let shared = Arc::new(WatchState {
        running: AtomicBool::new(true),
        run_loop: Mutex::new(None),
        callback: Mutex::new(on_change),
    });

    let thread_state = Arc::clone(&shared);
    // Leak an owned pointer for the C callback; the thread reclaims it on exit.
    let context = SendContext(Arc::into_raw(Arc::clone(&shared)) as *mut c_void);

    std::thread::spawn(move || {
        // Bind the whole wrapper first so the closure captures `SendContext`
        // (which is `Send`) rather than disjointly capturing its raw pointer.
        let context = context;
        let context = context.0;
        // SAFETY: standard IOKit run-loop-source setup; `context` outlives the
        // run loop because the thread only reclaims it after the loop stops.
        unsafe {
            let source = IOPSNotificationCreateRunLoopSource(on_power_source_change, context);
            let Some(source) = NonNull::new(source).map(|p| CFRetained::from_raw(p)) else {
                // Reclaim the leaked Arc so we don't leak on failure.
                drop(Arc::from_raw(context as *const WatchState));
                return;
            };

            let Some(run_loop) = CFRunLoop::current() else {
                drop(Arc::from_raw(context as *const WatchState));
                return;
            };
            // SAFETY: `kCFRunLoopDefaultMode` is a constant global set by CF.
            let mode = objc2_core_foundation::kCFRunLoopDefaultMode;
            run_loop.add_source(Some(&source), mode);

            if let Ok(mut slot) = thread_state.run_loop.lock() {
                *slot = Some(SendRunLoop(run_loop.clone()));
            }

            // Blocks here until `cancel` calls `CFRunLoopStop`.
            CFRunLoop::run();

            drop(Arc::from_raw(context as *const WatchState));
        }
    });

    let cancel_state = Arc::clone(&shared);
    Ok(Subscription::new(move || {
        cancel_state.running.store(false, Ordering::SeqCst);
        if let Ok(slot) = cancel_state.run_loop.lock()
            && let Some(run_loop) = slot.as_ref() {
                run_loop.stop();
            }
    }))
}
