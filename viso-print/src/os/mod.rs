//! The platform print systems, one module per target. Each module answers
//! `is_supported` and `print`.

#[cfg(target_os = "android")]
mod android;
#[cfg(target_vendor = "apple")]
mod apple;
#[cfg(target_os = "ios")]
mod ios;
#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "macos")]
mod macos;
#[cfg(not(any(
    target_os = "android",
    target_os = "ios",
    target_os = "macos",
    target_os = "linux",
    target_os = "windows",
    all(target_arch = "wasm32", target_os = "unknown"),
)))]
mod unsupported;
#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
mod web;
#[cfg(target_os = "windows")]
mod windows;

// The portal's message encoding is plain Rust: its tests run on any Unix.
#[cfg(all(test, unix, not(target_os = "linux")))]
#[allow(dead_code)]
#[path = "linux/dbus.rs"]
mod linux_dbus;

#[cfg(target_os = "android")]
pub(crate) use android::{is_supported, print};
#[cfg(target_os = "ios")]
pub(crate) use ios::{is_supported, print};
#[cfg(target_os = "linux")]
pub(crate) use linux::{is_supported, print};
#[cfg(target_os = "macos")]
pub(crate) use macos::{is_supported, print};
#[cfg(not(any(
    target_os = "android",
    target_os = "ios",
    target_os = "macos",
    target_os = "linux",
    target_os = "windows",
    all(target_arch = "wasm32", target_os = "unknown"),
)))]
pub(crate) use unsupported::{is_supported, print};
#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
pub(crate) use web::{is_supported, print};
#[cfg(target_os = "windows")]
pub(crate) use windows::{is_supported, print};
