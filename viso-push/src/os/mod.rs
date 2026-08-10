//! The platform's push service, one module per platform. Each exposes a
//! `System` that registers, unregisters, and starts handing the messages
//! to the system feed when the app first asks for them.

#[cfg(target_os = "android")]
mod android;
#[cfg(target_vendor = "apple")]
mod apple;
#[cfg(not(any(
    target_os = "android",
    target_vendor = "apple",
    all(target_arch = "wasm32", target_os = "unknown")
)))]
mod unsupported;
#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
mod web;

#[cfg(target_os = "android")]
pub(crate) use android::System;
#[cfg(target_vendor = "apple")]
pub(crate) use apple::System;
#[cfg(not(any(
    target_os = "android",
    target_vendor = "apple",
    all(target_arch = "wasm32", target_os = "unknown")
)))]
pub(crate) use unsupported::System;
#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
pub(crate) use web::System;
