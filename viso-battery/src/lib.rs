//! Multi-platform abstractions for reading battery information:
//! charge level, charging state, and power-save (battery-saver) mode,
//! plus a subscription for reacting to charging-state changes.
//!
//! All types & functions in this crate are platform-independent, so your app
//! code doesn't need to know which backend is in use. Here's how each platform
//! is implemented, in case you're curious:
//!
//! * **Android**: reads `BatteryManager` over JNI and observes the
//!   `ACTION_BATTERY_CHANGED` broadcast via a bundled `BroadcastReceiver`.
//!   Power-save mode maps to `PowerManager.isPowerSaveMode()`.
//!   **Minimum API level: 26 (Android 8.0)** — the bundled Java helper is loaded
//!   via `InMemoryDexClassLoader`, which requires API 26.
//! * **iOS**: reads `UIDevice.batteryLevel`/`batteryState` (enabling battery
//!   monitoring on first use) and `ProcessInfo.isLowPowerModeEnabled`, and
//!   observes the matching `NotificationCenter` notifications.
//! * **macOS**: reads power sources through IOKit (`IOPSCopyPowerSourcesInfo`)
//!   and low-power state through `ProcessInfo`, observing changes with an IOKit
//!   run-loop source.
//! * **Linux**: talks to UPower over D-Bus (`org.freedesktop.UPower`) and
//!   observes its `PropertiesChanged` signal. Power-save mode is derived from
//!   `power-profiles-daemon` when available.
//! * **Windows**: reads `GetSystemPowerStatus`. Windows has no native
//!   battery-change event, so [`Battery::watch_state`] polls in the background.
//!
//! ## Callbacks and thread contexts
//!
//! The state-change callback passed to [`Battery::watch_state`] runs on a
//! background thread (a real OS thread, not an async task), so it can do
//! blocking work without freezing the UI. Dropping the returned
//! [`Subscription`] cancels the watch.

mod error;
mod os;

pub use error::{Error, Result};

/// The charging state of the device's battery.
///
/// Mirrors the states reported by the underlying platforms
/// (and Flutter's `battery_plus` `BatteryState`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BatteryState {
    /// The battery is fully charged.
    Full,
    /// The battery is currently charging.
    Charging,
    /// Connected to power but not actively charging (platform-specific).
    ConnectedNotCharging,
    /// The battery is discharging (running on battery power).
    Discharging,
    /// The battery state couldn't be determined.
    Unknown,
}

/// The callback invoked on every battery-state change, on a background thread.
pub(crate) type WatchCallback = Box<dyn FnMut(BatteryState) + Send + 'static>;

/// A platform-independent handle for reading battery information.
///
/// This is a zero-sized handle; construct one with [`Battery::new`] and call
/// its methods. Nothing is cached, so every call reads a fresh value.
#[derive(Clone, Copy, Debug, Default)]
pub struct Battery;

impl Battery {
    /// Creates a new battery handle.
    pub fn new() -> Self {
        Self
    }

    /// Returns the current battery level as a percentage in `0..=100`.
    pub fn level(&self) -> Result<u8> {
        os::level()
    }

    /// Returns the current [`BatteryState`] (charging, discharging, etc.).
    pub fn state(&self) -> Result<BatteryState> {
        os::state()
    }

    /// Returns whether the device is in power-save (battery-saver) mode.
    ///
    /// Mirrors `battery_plus`'s `isInBatterySaveMode`.
    pub fn is_in_power_save_mode(&self) -> Result<bool> {
        os::is_in_power_save_mode()
    }

    /// Subscribes to [`BatteryState`] changes.
    ///
    /// The callback runs on a background thread and may be invoked many times.
    /// It fires whenever the platform reports a charging-state change.
    ///
    /// The returned [`Subscription`] cancels the watch when dropped, so you must
    /// keep it alive for as long as you want to receive updates.
    pub fn watch_state<F>(&self, on_change: F) -> Result<Subscription>
    where
        F: FnMut(BatteryState) + Send + 'static,
    {
        os::watch_state(Box::new(on_change))
    }
}

/// An active battery-state subscription created by [`Battery::watch_state`].
///
/// Dropping this handle immediately cancels the subscription.
#[must_use = "dropping the Subscription immediately cancels the battery watch"]
pub struct Subscription {
    /// Platform-specific teardown, run exactly once on drop.
    cancel: Option<Box<dyn FnOnce() + Send + 'static>>,
}

impl Subscription {
    /// Wraps a platform-specific cancel closure into a `Subscription`.
    #[cfg_attr(
        not(any(
            target_os = "android",
            target_os = "ios",
            target_os = "macos",
            target_os = "linux",
            target_os = "windows"
        )),
        allow(dead_code)
    )]
    pub(crate) fn new(cancel: impl FnOnce() + Send + 'static) -> Self {
        Self {
            cancel: Some(Box::new(cancel)),
        }
    }

    /// A subscription that does nothing on drop.
    ///
    /// Used by platforms that can't push change events.
    #[allow(dead_code)]
    pub(crate) fn noop() -> Self {
        Self { cancel: None }
    }

    /// Cancels the subscription now, rather than waiting until drop.
    pub fn cancel(mut self) {
        if let Some(cancel) = self.cancel.take() {
            cancel();
        }
    }
}

impl std::fmt::Debug for Subscription {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Subscription")
            .field("active", &self.cancel.is_some())
            .finish()
    }
}

impl Drop for Subscription {
    fn drop(&mut self) {
        if let Some(cancel) = self.cancel.take() {
            cancel();
        }
    }
}
