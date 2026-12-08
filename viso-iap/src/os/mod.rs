//! The platform's store, one module per platform. Each exposes a `System`
//! that asks the store and starts handing its transactions to the system
//! feed when the app first asks for them.

#[cfg(target_os = "android")]
mod android;
#[cfg(any(target_os = "macos", target_os = "ios", target_os = "tvos"))]
mod apple;
#[cfg(any(
    target_os = "android",
    target_os = "macos",
    target_os = "ios",
    target_os = "tvos"
))]
mod requests;
#[cfg(not(any(
    target_os = "android",
    target_os = "macos",
    target_os = "ios",
    target_os = "tvos"
)))]
mod unsupported;

#[cfg(target_os = "android")]
pub(crate) use android::System;
#[cfg(any(target_os = "macos", target_os = "ios", target_os = "tvos"))]
pub(crate) use apple::System;
#[cfg(not(any(
    target_os = "android",
    target_os = "macos",
    target_os = "ios",
    target_os = "tvos"
)))]
pub(crate) use unsupported::System;
