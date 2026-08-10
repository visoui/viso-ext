//! The system's scheduler, one module per platform. Each exposes a `System`
//! with the scheduler's operations, and `registered`, told of each id
//! registered for the first time.

#[cfg(target_os = "android")]
mod android;
#[cfg(all(target_vendor = "apple", not(target_os = "macos")))]
mod ios;
#[cfg(target_os = "macos")]
mod macos;
#[cfg(not(any(
    target_os = "android",
    target_vendor = "apple",
    all(target_arch = "wasm32", target_os = "unknown")
)))]
mod unsupported;
#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
mod web;

#[cfg(target_os = "android")]
pub(crate) use android::{System, registered};
#[cfg(all(target_vendor = "apple", not(target_os = "macos")))]
pub(crate) use ios::{System, registered};
#[cfg(target_os = "macos")]
pub(crate) use macos::{System, registered};
#[cfg(not(any(
    target_os = "android",
    target_vendor = "apple",
    all(target_arch = "wasm32", target_os = "unknown")
)))]
pub(crate) use unsupported::{System, registered};
#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
pub(crate) use web::{System, registered};
