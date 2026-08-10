//! The system's biometrics, one module per platform. Each exposes a
//! `System` with the authenticator's operations.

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
