//! The platform captures, each answering `sources`, `start`, `permission`
//! and `request_permission`.

#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "macos")]
pub(crate) use macos::*;

#[cfg(windows)]
mod windows;
#[cfg(windows)]
pub(crate) use windows::*;

#[cfg(target_os = "linux")]
mod x11;
#[cfg(target_os = "linux")]
pub(crate) use x11::*;

#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
mod web;
#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
pub(crate) use web::*;

#[cfg(not(any(
    target_os = "macos",
    windows,
    target_os = "linux",
    all(target_arch = "wasm32", target_os = "unknown")
)))]
mod unsupported;
#[cfg(not(any(
    target_os = "macos",
    windows,
    target_os = "linux",
    all(target_arch = "wasm32", target_os = "unknown")
)))]
pub(crate) use unsupported::*;
