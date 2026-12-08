//! The system's hotkeys on each platform: `register` answers through the
//! completer, presses go to [`SYSTEM`](crate::feed::SYSTEM).

#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "macos")]
pub(crate) use macos::{register, supported, unregister};

#[cfg(windows)]
mod windows;
#[cfg(windows)]
pub(crate) use windows::{register, supported, unregister};

#[cfg(all(unix, not(target_vendor = "apple"), not(target_os = "android")))]
mod linux;
#[cfg(all(unix, not(target_vendor = "apple"), not(target_os = "android")))]
pub(crate) use linux::{register, supported, unregister};

#[cfg(not(any(
    target_os = "macos",
    windows,
    all(unix, not(target_vendor = "apple"), not(target_os = "android"))
)))]
mod unsupported;
#[cfg(not(any(
    target_os = "macos",
    windows,
    all(unix, not(target_vendor = "apple"), not(target_os = "android"))
)))]
pub(crate) use unsupported::{register, supported, unregister};
