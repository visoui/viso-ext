//! Shared iOS/macOS connectivity backend over `Network.framework`.
//!
//! `objc2` has no `Network.framework` bindings in our dependency set, so we
//! hand-declare the handful of C entry points we need. These are all part of
//! the public `Network` framework (available iOS 12+ / macOS 10.14+).
//!
//! `nw_path_monitor` reports the *default* system path. Its update handler
//! fires once shortly after `start`, then again on every change. [`check`]
//! spins up a throwaway monitor, waits for the first update, and tears it down.
//! [`watch`] keeps the monitor alive inside the returned [`Subscription`].
//!
//! VPN and satellite links are not distinguishable through the simple
//! `nw_path_uses_interface_type` API, so a VPN surfaces as
//! [`ConnectivityType::Other`] — matching Flutter's `connectivity_plus` on
//! Apple platforms.

#![allow(non_camel_case_types)]

use std::ffi::c_void;
use std::sync::mpsc;
use std::time::Duration;

use block2::RcBlock;
use dispatch2::{DispatchQueue, DispatchQueueAttr, DispatchRetained};

use crate::{ConnectivityType, Error, Result, Subscription, WatchCallback};

type nw_path_monitor_t = *mut c_void;
type nw_path_t = *mut c_void;

// `nw_interface_type_t` values (from `<network/interface.h>`).
const NW_INTERFACE_TYPE_OTHER: i32 = 0;
const NW_INTERFACE_TYPE_WIFI: i32 = 1;
const NW_INTERFACE_TYPE_CELLULAR: i32 = 2;
const NW_INTERFACE_TYPE_WIRED: i32 = 3;

// `nw_path_status_t`.
const NW_PATH_STATUS_SATISFIED: i32 = 1;

#[link(name = "Network", kind = "framework")]
unsafe extern "C" {
    fn nw_path_monitor_create() -> nw_path_monitor_t;
    fn nw_path_monitor_set_queue(monitor: nw_path_monitor_t, queue: *mut c_void);
    fn nw_path_monitor_set_update_handler(monitor: nw_path_monitor_t, handler: *mut c_void);
    fn nw_path_monitor_start(monitor: nw_path_monitor_t);
    fn nw_path_monitor_cancel(monitor: nw_path_monitor_t);
    fn nw_path_get_status(path: nw_path_t) -> i32;
    fn nw_path_uses_interface_type(path: nw_path_t, iface: i32) -> bool;
}

/// Maps a satisfied `nw_path_t` to the active connection types.
///
/// # Safety
/// `path` must be a valid `nw_path_t` handed to us by a monitor's update
/// handler (it may be null / unsatisfied, which we treat as offline).
unsafe fn path_to_types(path: nw_path_t) -> Vec<ConnectivityType> {
    if path.is_null() || unsafe { nw_path_get_status(path) } != NW_PATH_STATUS_SATISFIED {
        return vec![ConnectivityType::None];
    }
    let mut out = Vec::new();
    unsafe {
        if nw_path_uses_interface_type(path, NW_INTERFACE_TYPE_WIFI) {
            out.push(ConnectivityType::Wifi);
        }
        if nw_path_uses_interface_type(path, NW_INTERFACE_TYPE_CELLULAR) {
            out.push(ConnectivityType::Mobile);
        }
        if nw_path_uses_interface_type(path, NW_INTERFACE_TYPE_WIRED) {
            out.push(ConnectivityType::Ethernet);
        }
        if nw_path_uses_interface_type(path, NW_INTERFACE_TYPE_OTHER) {
            out.push(ConnectivityType::Other);
        }
    }
    if out.is_empty() {
        out.push(ConnectivityType::None);
    }
    out
}

/// A live monitor plus the resources that must outlive it.
///
/// `nw_path_monitor` is a `dispatch`-based object; the queue and the update
/// handler block must stay alive for as long as the monitor is running. We
/// bundle them so the [`Subscription`]'s cancel closure can drop them together
/// after cancelling the monitor.
struct Monitor {
    monitor: nw_path_monitor_t,
    // Held only to keep them alive; never read directly.
    _queue: DispatchRetained<DispatchQueue>,
    _handler: RcBlock<dyn Fn(nw_path_t)>,
}

// SAFETY: `nw_path_monitor` and its dispatch queue are internally thread-safe;
// we only ever call `nw_path_monitor_cancel` on the wrapped pointer, exactly
// once, from the `Subscription`'s cancel closure. The raw pointers are not
// otherwise shared.
unsafe impl Send for Monitor {}

/// Creates a started monitor whose update handler runs `on_update`.
///
/// The returned [`Monitor`] owns the monitor, queue, and handler block; drop it
/// (after calling `nw_path_monitor_cancel`) to release them.
fn start_monitor(
    label: &str,
    on_update: impl Fn(nw_path_t) + 'static,
) -> Result<Monitor> {
    unsafe {
        let monitor = nw_path_monitor_create();
        if monitor.is_null() {
            return Err(Error::Platform(
                "nw_path_monitor_create returned null".into(),
            ));
        }

        let queue = DispatchQueue::new(label, DispatchQueueAttr::SERIAL);
        let queue_ptr = DispatchRetained::as_ptr(&queue).as_ptr() as *mut c_void;
        nw_path_monitor_set_queue(monitor, queue_ptr);

        let handler: RcBlock<dyn Fn(nw_path_t)> = RcBlock::new(on_update);
        nw_path_monitor_set_update_handler(monitor, RcBlock::as_ptr(&handler) as *mut c_void);

        nw_path_monitor_start(monitor);

        Ok(Monitor {
            monitor,
            _queue: queue,
            _handler: handler,
        })
    }
}

pub(crate) fn check() -> Result<Vec<ConnectivityType>> {
    let (tx, rx) = mpsc::channel::<Vec<ConnectivityType>>();
    let monitor = start_monitor("im.viso.connectivity.check", move |path| {
        // SAFETY: `path` comes from the monitor's update handler.
        let types = unsafe { path_to_types(path) };
        // The receiver may already be gone if we timed out; ignore send errors.
        let _ = tx.send(types);
    })?;

    let result = rx
        .recv_timeout(Duration::from_secs(2))
        .unwrap_or_else(|_| vec![ConnectivityType::None]);

    // SAFETY: `monitor.monitor` is a valid started monitor; cancel it once.
    unsafe { nw_path_monitor_cancel(monitor.monitor) };
    drop(monitor);

    Ok(result)
}

pub(crate) fn watch(on_change: WatchCallback) -> Result<Subscription> {
    // The callback is invoked from the monitor's serial dispatch queue, so a
    // plain `Mutex` is enough to satisfy `Fn` (the block closure is `Fn`, but
    // `WatchCallback` is `FnMut`); the mutex is uncontended in practice.
    let callback = std::sync::Mutex::new(on_change);
    let monitor = start_monitor("im.viso.connectivity.watch", move |path| {
        // SAFETY: `path` comes from the monitor's update handler.
        let types = unsafe { path_to_types(path) };
        if let Ok(mut cb) = callback.lock() {
            cb(types);
        }
    })?;

    Ok(Subscription::new(move || {
        // SAFETY: cancel the monitor exactly once, then drop it (releasing the
        // queue + handler block).
        unsafe { nw_path_monitor_cancel(monitor.monitor) };
        drop(monitor);
    }))
}
