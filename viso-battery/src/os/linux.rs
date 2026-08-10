//! Linux battery backend.
//!
//! Talks to [UPower] over the system D-Bus. The composite "display device"
//! (`GetDisplayDevice`) gives us a single battery view even on machines with
//! several power sources. Change events come from the device's
//! `PropertiesChanged` signal, watched on a background thread.
//!
//! Power-save mode is read from [power-profiles-daemon] when present: an
//! `ActiveProfile` of `power-saver` maps to "in power save mode". If the daemon
//! isn't running we report `false` rather than erroring.
//!
//! [UPower]: https://upower.freedesktop.org/docs/
//! [power-profiles-daemon]: https://gitlab.freedesktop.org/upower/power-profiles-daemon

use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc,
};

use zbus::blocking::{Connection, Proxy};

use crate::{BatteryState, Result, Subscription, WatchCallback};

const UPOWER_DEST: &str = "org.freedesktop.UPower";
const UPOWER_PATH: &str = "/org/freedesktop/UPower";
const UPOWER_IFACE: &str = "org.freedesktop.UPower";
const DEVICE_IFACE: &str = "org.freedesktop.UPower.Device";
const PROPERTIES_IFACE: &str = "org.freedesktop.DBus.Properties";

// power-profiles-daemon.
const PPD_DEST: &str = "net.hadess.PowerProfiles";
const PPD_PATH: &str = "/net/hadess/PowerProfiles";
const PPD_IFACE: &str = "net.hadess.PowerProfiles";

/// UPower `Device.State` values we care about.
fn map_state(raw: u32) -> BatteryState {
    match raw {
        1 => BatteryState::Charging,
        2 | 6 => BatteryState::Discharging, // 6 = PendingDischarge
        4 => BatteryState::Full,
        5 => BatteryState::ConnectedNotCharging, // 5 = PendingCharge
        _ => BatteryState::Unknown,             // 0 = Unknown, 3 = Empty
    }
}

/// Opens a proxy to UPower's composite display device.
fn display_device_proxy() -> Result<Proxy<'static>> {
    let connection = Connection::system()?;

    // Ask UPower for the display device object path.
    let upower = Proxy::new(&connection, UPOWER_DEST, UPOWER_PATH, UPOWER_IFACE)?;
    let device_path: zbus::zvariant::OwnedObjectPath =
        upower.call("GetDisplayDevice", &())?;

    Proxy::new(
        &connection,
        UPOWER_DEST,
        device_path,
        DEVICE_IFACE,
    )
    .map_err(Into::into)
}

pub(crate) fn level() -> Result<u8> {
    let device = display_device_proxy()?;
    let percentage: f64 = device.get_property("Percentage")?;
    Ok(percentage.round().clamp(0.0, 100.0) as u8)
}

pub(crate) fn state() -> Result<BatteryState> {
    let device = display_device_proxy()?;
    let raw: u32 = device.get_property("State")?;
    Ok(map_state(raw))
}

pub(crate) fn is_in_power_save_mode() -> Result<bool> {
    let connection = Connection::system()?;
    let ppd = match Proxy::new(&connection, PPD_DEST, PPD_PATH, PPD_IFACE) {
        Ok(proxy) => proxy,
        // No power-profiles-daemon: treat as "not in power save mode".
        Err(_) => return Ok(false),
    };
    match ppd.get_property::<String>("ActiveProfile") {
        Ok(profile) => Ok(profile == "power-saver"),
        Err(_) => Ok(false),
    }
}

pub(crate) fn watch_state(mut on_change: WatchCallback) -> Result<Subscription> {
    // Resolve the device path once on the calling thread so errors surface here.
    let connection = Connection::system()?;
    let upower = Proxy::new(&connection, UPOWER_DEST, UPOWER_PATH, UPOWER_IFACE)?;
    let device_path: zbus::zvariant::OwnedObjectPath = upower.call("GetDisplayDevice", &())?;

    let running = Arc::new(AtomicBool::new(true));
    let thread_running = Arc::clone(&running);

    std::thread::spawn(move || {
        // A fresh connection for the watcher thread.
        let Ok(connection) = Connection::system() else {
            return;
        };
        let Ok(device) = Proxy::new(
            &connection,
            UPOWER_DEST,
            device_path,
            PROPERTIES_IFACE,
        ) else {
            return;
        };

        // Subscribe to `PropertiesChanged`; each signal means "re-read state".
        let Ok(mut signals) = device.receive_signal("PropertiesChanged") else {
            return;
        };

        for _signal in signals.by_ref() {
            if !thread_running.load(Ordering::SeqCst) {
                break;
            }
            if let Ok(new_state) = state() {
                on_change(new_state);
            }
        }
    });

    Ok(Subscription::new(move || {
        running.store(false, Ordering::SeqCst);
        // The signal iterator wakes on the next event and then sees `running`
        // cleared; the connection is dropped when the thread exits.
    }))
}
