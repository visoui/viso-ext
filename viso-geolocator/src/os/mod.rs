//! The system's location service, one module per platform. Each exposes
//! the geolocator's operations as functions.

#[cfg(target_os = "android")]
mod android;
#[cfg(target_vendor = "apple")]
mod apple;
#[cfg(target_os = "linux")]
mod linux;
#[cfg(not(any(
    target_os = "android",
    target_vendor = "apple",
    target_os = "linux",
    target_os = "windows",
    all(target_arch = "wasm32", target_os = "unknown")
)))]
mod unsupported;
#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
mod web;
#[cfg(target_os = "windows")]
mod windows;

#[cfg(target_os = "android")]
pub(crate) use android::*;
#[cfg(target_vendor = "apple")]
pub(crate) use apple::*;
#[cfg(target_os = "linux")]
pub(crate) use linux::*;
#[cfg(not(any(
    target_os = "android",
    target_vendor = "apple",
    target_os = "linux",
    target_os = "windows",
    all(target_arch = "wasm32", target_os = "unknown")
)))]
pub(crate) use unsupported::*;
#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
pub(crate) use web::*;
#[cfg(target_os = "windows")]
pub(crate) use windows::*;

/// Which of the system's settings to open.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Settings {
    /// The app's own, where its location permission is.
    App,
    /// The location services'.
    Location,
}
