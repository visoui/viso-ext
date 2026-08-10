//! Linux: the backlight under `/sys/class/backlight`, set through logind's
//! `Session.SetBrightness` (which a desktop session may call without root),
//! else written to sysfs; the screen kept awake by inhibiting the
//! desktop's screensaver (`org.freedesktop.ScreenSaver`), else logind's idle
//! handling.
//!
//! A machine without a backlight device (most external monitors, which
//! speak DDC/CI that the kernel does not expose here) is `Unsupported`. The
//! display has one level, so the app's is set on it, over the level found,
//! which reset sets back.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use viso_common::{Reply, ServiceError, ServiceResult};
use zbus::blocking::Connection;
use zbus::zvariant::OwnedFd;

use super::desktop::{self, off_thread};
use crate::watch::{self, Watch};

const BACKLIGHT: &str = "/sys/class/backlight";

fn failed(error: impl std::fmt::Display) -> ServiceError {
    ServiceError::Failed(error.to_string())
}

/// The backlight to use: the firmware's first, then the platform's, then a
/// raw driver's, as the kernel ranks them.
fn backlight() -> ServiceResult<PathBuf> {
    let rank = |device: &Path| match fs::read_to_string(device.join("type"))
        .as_deref()
        .map(str::trim)
    {
        Ok("firmware") => 0,
        Ok("platform") => 1,
        _ => 2,
    };
    let mut devices: Vec<PathBuf> = fs::read_dir(BACKLIGHT)
        .map_err(|_| ServiceError::Unsupported)?
        .filter_map(|entry| Some(entry.ok()?.path()))
        .collect();
    devices.sort_by_key(|device| (rank(device), device.clone()));
    devices.into_iter().next().ok_or(ServiceError::Unsupported)
}

fn number(path: &Path) -> ServiceResult<u32> {
    fs::read_to_string(path)
        .map_err(failed)?
        .trim()
        .parse()
        .map_err(failed)
}

fn read() -> ServiceResult<f32> {
    let device = backlight()?;
    let max = number(&device.join("max_brightness"))?;
    if max == 0 {
        return Err(ServiceError::Unsupported);
    }
    let current = number(&device.join("brightness"))?;
    Ok((current as f32 / max as f32).clamp(0.0, 1.0))
}

fn write(level: f32) -> ServiceResult<()> {
    let device = backlight()?;
    let max = number(&device.join("max_brightness"))?;
    let value = (max as f32 * level).round() as u32;
    let name = device
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or(ServiceError::Unsupported)?;
    let through_logind = Connection::system().and_then(|bus| {
        bus.call_method(
            Some("org.freedesktop.login1"),
            "/org/freedesktop/login1/session/auto",
            Some("org.freedesktop.login1.Session"),
            "SetBrightness",
            &("backlight", name, value),
        )
    });
    if through_logind.is_ok() {
        return Ok(());
    }
    fs::write(device.join("brightness"), value.to_string()).map_err(|error| {
        if error.kind() == std::io::ErrorKind::PermissionDenied {
            ServiceError::Denied
        } else {
            failed(error)
        }
    })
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
    watch::polled(|| desktop::system(read))
}

/// What keeps the screen awake while it is held: the screensaver's
/// inhibition lasts as long as the connection that asked, logind's as long
/// as its descriptor is open.
enum Inhibitor {
    ScreenSaver(Connection, u32),
    Logind(#[allow(dead_code)] OwnedFd),
}

static INHIBITOR: Mutex<Option<Inhibitor>> = Mutex::new(None);

const WHO: &str = "viso";
const WHY: &str = "The app keeps the screen awake";

pub(crate) fn keep_awake(on: bool) -> Reply<()> {
    off_thread(move || {
        let mut held = INHIBITOR.lock().unwrap_or_else(|e| e.into_inner());
        match (on, held.take()) {
            (true, None) => {
                *held = Some(inhibit()?);
                Ok(())
            }
            (true, kept) => {
                *held = kept;
                Ok(())
            }
            (false, Some(Inhibitor::ScreenSaver(bus, cookie))) => {
                let _ = bus.call_method(
                    Some("org.freedesktop.ScreenSaver"),
                    "/org/freedesktop/ScreenSaver",
                    Some("org.freedesktop.ScreenSaver"),
                    "UnInhibit",
                    &(cookie,),
                );
                Ok(())
            }
            // Dropping logind's descriptor ends its inhibition.
            (false, _) => Ok(()),
        }
    })
}

fn inhibit() -> ServiceResult<Inhibitor> {
    let screensaver = Connection::session().and_then(|bus| {
        let reply = bus.call_method(
            Some("org.freedesktop.ScreenSaver"),
            "/org/freedesktop/ScreenSaver",
            Some("org.freedesktop.ScreenSaver"),
            "Inhibit",
            &(WHO, WHY),
        )?;
        let cookie: u32 = reply.body().deserialize()?;
        Ok(Inhibitor::ScreenSaver(bus, cookie))
    });
    if let Ok(inhibitor) = screensaver {
        return Ok(inhibitor);
    }
    let bus = Connection::system().map_err(|_| ServiceError::Unsupported)?;
    let reply = bus
        .call_method(
            Some("org.freedesktop.login1"),
            "/org/freedesktop/login1",
            Some("org.freedesktop.login1.Manager"),
            "Inhibit",
            &("idle", WHO, WHY, "block"),
        )
        .map_err(|_| ServiceError::Unsupported)?;
    let fd: OwnedFd = reply.body().deserialize().map_err(failed)?;
    Ok(Inhibitor::Logind(fd))
}
