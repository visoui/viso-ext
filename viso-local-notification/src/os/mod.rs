//! The system's notifications, one module per platform. Each exposes a
//! `System` with the notifier's operations.

#[cfg(target_os = "android")]
mod android;
#[cfg(target_vendor = "apple")]
mod apple;
#[cfg(all(
    any(
        target_os = "linux",
        target_os = "freebsd",
        target_os = "openbsd",
        target_os = "netbsd",
        target_os = "dragonfly"
    ),
    feature = "desktop"
))]
mod linux;
#[cfg(not(any(
    target_os = "android",
    target_vendor = "apple",
    target_os = "windows",
    all(target_arch = "wasm32", target_os = "unknown"),
    all(
        any(
            target_os = "linux",
            target_os = "freebsd",
            target_os = "openbsd",
            target_os = "netbsd",
            target_os = "dragonfly"
        ),
        feature = "desktop"
    )
)))]
mod unsupported;
#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
mod web;
#[cfg(any(target_os = "windows", test))]
#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
mod wide;
#[cfg(target_os = "windows")]
mod windows;

#[cfg(target_os = "android")]
pub(crate) use android::System;
#[cfg(target_vendor = "apple")]
pub(crate) use apple::System;
#[cfg(all(
    any(
        target_os = "linux",
        target_os = "freebsd",
        target_os = "openbsd",
        target_os = "netbsd",
        target_os = "dragonfly"
    ),
    feature = "desktop"
))]
pub(crate) use linux::System;
#[cfg(not(any(
    target_os = "android",
    target_vendor = "apple",
    target_os = "windows",
    all(target_arch = "wasm32", target_os = "unknown"),
    all(
        any(
            target_os = "linux",
            target_os = "freebsd",
            target_os = "openbsd",
            target_os = "netbsd",
            target_os = "dragonfly"
        ),
        feature = "desktop"
    )
)))]
pub(crate) use unsupported::System;
#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
pub(crate) use web::System;
#[cfg(target_os = "windows")]
pub(crate) use windows::System;

/// The permission of a system that never asks for it.
#[cfg(any(
    target_os = "windows",
    target_os = "linux",
    target_os = "freebsd",
    target_os = "openbsd",
    target_os = "netbsd",
    target_os = "dragonfly"
))]
fn ungated() -> viso_common::Reply<crate::PermissionState> {
    viso_common::Reply::ready(Ok(crate::PermissionState::Granted))
}
