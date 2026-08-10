//! Windows battery backend.
//!
//! Everything comes from a single [`GetSystemPowerStatus`] call, which fills a
//! [`SYSTEM_POWER_STATUS`] struct:
//!
//! * **Level** — `BatteryLifePercent` (`0..=100`, or `255` if unknown).
//! * **State** — derived from `ACLineStatus` (on/off AC) and `BatteryFlag`
//!   (charging bit / "no battery" bit).
//! * **Power-save mode** — `SystemStatusFlag`'s low bit is the Windows 10+
//!   "battery saver" flag.
//!
//! Windows has no native battery-change event we can subscribe to, so
//! [`watch_state`] polls `GetSystemPowerStatus` on a background thread and
//! reports the state whenever it changes.

use std::{
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    time::Duration,
};

use windows::Win32::System::Power::{GetSystemPowerStatus, SYSTEM_POWER_STATUS};

use crate::{BatteryState, Error, Result, Subscription, WatchCallback};

/// `ACLineStatus`: running on battery (mains power disconnected).
const AC_OFFLINE: u8 = 0;
/// `ACLineStatus`: connected to mains power.
const AC_ONLINE: u8 = 1;
/// `BatteryFlag` bit set while the battery is charging.
const BATTERY_FLAG_CHARGING: u8 = 8;
/// `BatteryFlag` value meaning "no system battery".
const BATTERY_FLAG_NO_BATTERY: u8 = 128;
/// `BatteryLifePercent`/`ACLineStatus` sentinel for "status unknown".
const UNKNOWN: u8 = 255;
/// `SystemStatusFlag` low bit: Windows 10+ "battery saver" is active.
const BATTERY_SAVER_ON: u8 = 1;

/// How often [`watch_state`] samples the power status.
const POLL_INTERVAL: Duration = Duration::from_secs(2);

/// Reads a fresh [`SYSTEM_POWER_STATUS`].
fn power_status() -> Result<SYSTEM_POWER_STATUS> {
    let mut status = SYSTEM_POWER_STATUS::default();
    // SAFETY: `status` is a valid, writable `SYSTEM_POWER_STATUS`.
    unsafe { GetSystemPowerStatus(&mut status) }
        .map_err(|e| Error::Platform(format!("GetSystemPowerStatus failed: {e}")))?;
    Ok(status)
}

/// Maps a [`SYSTEM_POWER_STATUS`] to a [`BatteryState`].
fn state_from(status: &SYSTEM_POWER_STATUS) -> BatteryState {
    // Bit 0x08 of `BatteryFlag` means the battery is charging.
    if status.BatteryFlag & BATTERY_FLAG_CHARGING != 0 {
        return BatteryState::Charging;
    }
    match status.ACLineStatus {
        AC_ONLINE => {
            // Plugged in and not charging: either full or holding.
            if status.BatteryLifePercent != UNKNOWN && status.BatteryLifePercent >= 100 {
                BatteryState::Full
            } else {
                BatteryState::ConnectedNotCharging
            }
        }
        AC_OFFLINE => BatteryState::Discharging,
        _ => BatteryState::Unknown,
    }
}

pub(crate) fn level() -> Result<u8> {
    let status = power_status()?;
    if status.BatteryFlag & BATTERY_FLAG_NO_BATTERY != 0 {
        return Err(Error::NoBattery);
    }
    if status.BatteryLifePercent == UNKNOWN {
        return Err(Error::Unknown);
    }
    Ok(status.BatteryLifePercent.min(100))
}

pub(crate) fn state() -> Result<BatteryState> {
    let status = power_status()?;
    if status.BatteryFlag & BATTERY_FLAG_NO_BATTERY != 0 {
        return Err(Error::NoBattery);
    }
    Ok(state_from(&status))
}

pub(crate) fn is_in_power_save_mode() -> Result<bool> {
    let status = power_status()?;
    // `SystemStatusFlag` is the Windows 10+ battery-saver indicator.
    Ok(status.SystemStatusFlag & BATTERY_SAVER_ON != 0)
}

pub(crate) fn watch_state(mut on_change: WatchCallback) -> Result<Subscription> {
    // Read an initial state on the caller's thread so `GetSystemPowerStatus`
    // failures surface here rather than being swallowed by the poll thread.
    let mut last = state_from(&power_status()?);

    let running = Arc::new(AtomicBool::new(true));
    let thread_running = Arc::clone(&running);

    std::thread::spawn(move || {
        while thread_running.load(Ordering::SeqCst) {
            std::thread::sleep(POLL_INTERVAL);
            if !thread_running.load(Ordering::SeqCst) {
                break;
            }
            if let Ok(status) = power_status() {
                let current = state_from(&status);
                if current != last {
                    last = current;
                    on_change(current);
                }
            }
        }
    });

    Ok(Subscription::new(move || {
        running.store(false, Ordering::SeqCst);
    }))
}
