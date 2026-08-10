//! iOS battery backend.
//!
//! Level and charging state come from `UIDevice` (`batteryLevel` /
//! `batteryState`), which requires battery monitoring to be enabled first and
//! must be touched on the main thread — so every read hops onto the main thread
//! via [`run_on_main`]. Power-save mode comes from
//! `ProcessInfo.isLowPowerModeEnabled`.
//!
//! Change events are delivered through `NSNotificationCenter`: we observe
//! `UIDeviceBatteryStateDidChangeNotification` and
//! `UIDeviceBatteryLevelDidChangeNotification` with block-based observers and
//! forward a freshly-read [`BatteryState`] on each. Dropping the
//! [`Subscription`] removes the observers.

use std::{
    ptr::NonNull,
    sync::{Arc, Mutex},
};

use block2::RcBlock;
use dispatch2::run_on_main;
use objc2::{
    rc::Retained,
    runtime::{AnyObject, ProtocolObject},
    MainThreadMarker,
};
use objc2_foundation::{
    NSNotification, NSNotificationCenter, NSObjectProtocol, NSProcessInfo,
};
use objc2_ui_kit::{
    UIDevice, UIDeviceBatteryLevelDidChangeNotification, UIDeviceBatteryState,
    UIDeviceBatteryStateDidChangeNotification,
};

use crate::{BatteryState, Error, Result, Subscription, WatchCallback};

/// Enables battery monitoring (idempotent) and returns the shared `UIDevice`.
///
/// Must be called on the main thread.
fn current_device(mtm: MainThreadMarker) -> Retained<UIDevice> {
    let device = UIDevice::currentDevice(mtm);
    if !device.isBatteryMonitoringEnabled() {
        device.setBatteryMonitoringEnabled(true);
    }
    device
}

/// Maps a `UIDeviceBatteryState` to our platform-independent [`BatteryState`].
fn map_state(raw: UIDeviceBatteryState) -> BatteryState {
    match raw {
        UIDeviceBatteryState::Charging => BatteryState::Charging,
        UIDeviceBatteryState::Full => BatteryState::Full,
        UIDeviceBatteryState::Unplugged => BatteryState::Discharging,
        _ => BatteryState::Unknown,
    }
}

/// Reads the current state on the main thread (enabling monitoring if needed).
fn read_state(mtm: MainThreadMarker) -> BatteryState {
    map_state(current_device(mtm).batteryState())
}

pub(crate) fn level() -> Result<u8> {
    run_on_main(|mtm| {
        let device = current_device(mtm);
        let raw = device.batteryLevel();
        // UIKit returns a `0.0..=1.0` fraction, or `-1.0` when unknown.
        if raw < 0.0 {
            return Err(Error::Unknown);
        }
        Ok((raw * 100.0).round().clamp(0.0, 100.0) as u8)
    })
}

pub(crate) fn state() -> Result<BatteryState> {
    run_on_main(|mtm| Ok(read_state(mtm)))
}

pub(crate) fn is_in_power_save_mode() -> Result<bool> {
    Ok(NSProcessInfo::processInfo().isLowPowerModeEnabled())
}

/// The pair of notification observers, wrapped so they can be moved into the
/// cancel closure and torn down together.
///
/// `objc2` marks these Foundation objects `!Send`; we only ever create them on
/// the main thread and hand them to `removeObserver:` (also from the main
/// thread), so the wrapper's job is just to satisfy the `Send` bound on the
/// cancel closure — the teardown itself re-enters the main thread.
struct Observers {
    center: Retained<NSNotificationCenter>,
    tokens: Vec<Retained<ProtocolObject<dyn NSObjectProtocol>>>,
}

/// A `Send` wrapper around the main-thread-only [`Observers`].
struct SendObservers(Observers);

// SAFETY: the contents are only ever touched on the main thread — created there
// in `watch_state` and removed there via `run_on_main` in the cancel closure.
unsafe impl Send for SendObservers {}

pub(crate) fn watch_state(on_change: WatchCallback) -> Result<Subscription> {
    // Set up observers on the main thread, where UIKit requires it.
    let observers = run_on_main(move |mtm| {
        let device = current_device(mtm);
        // Keep the device alive for as long as we're monitoring so battery
        // monitoring stays enabled.
        let _ = &device;

        let center = NSNotificationCenter::defaultCenter();
        let callback = Arc::new(Mutex::new(on_change));

        // A single block, shared by both notifications, that re-reads the state
        // and forwards it. UIKit posts these on the main thread, so grabbing a
        // fresh `MainThreadMarker` here is sound.
        let make_block = || {
            let callback = Arc::clone(&callback);
            RcBlock::new(move |_note: NonNull<NSNotification>| {
                // SAFETY: UIKit delivers these notifications on the main thread.
                let mtm = unsafe { MainThreadMarker::new_unchecked() };
                let new_state = read_state(mtm);
                if let Ok(mut cb) = callback.lock() {
                    (cb)(new_state);
                }
            })
        };

        let mut tokens = Vec::with_capacity(2);
        // SAFETY: the notification names are valid statics; `queue: None`
        // delivers synchronously on the posting (main) thread.
        unsafe {
            tokens.push(center.addObserverForName_object_queue_usingBlock(
                Some(UIDeviceBatteryStateDidChangeNotification),
                None,
                None,
                &make_block(),
            ));
            tokens.push(center.addObserverForName_object_queue_usingBlock(
                Some(UIDeviceBatteryLevelDidChangeNotification),
                None,
                None,
                &make_block(),
            ));
        }

        SendObservers(Observers { center, tokens })
    });

    Ok(Subscription::new(move || {
        // Tear the observers down on the main thread.
        run_on_main(move |_mtm| {
            // Bind the whole `SendObservers` first so the closure captures the
            // `Send` wrapper — unwrapping to the `!Send` `Observers` inline here
            // would make disjoint capture grab the inner field directly.
            let observers = observers;
            let observers = observers.0;
            for token in &observers.tokens {
                // `removeObserver:` wants an `&AnyObject`; a `ProtocolObject`
                // derefs to it, so reborrow through the `Retained`.
                let token: &AnyObject = token.as_ref();
                // SAFETY: each token came from `addObserverForName:` above.
                unsafe { observers.center.removeObserver(token) };
            }
        });
    }))
}
