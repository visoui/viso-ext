//! The system's calendars, one module per platform. Each exposes a
//! `System`, shared by every `Store`, that answers off the calling thread.

#[cfg(target_os = "android")]
mod android;
#[cfg(any(target_os = "macos", target_os = "ios"))]
mod apple;
#[cfg(target_os = "android")]
mod requests;
#[cfg(not(any(target_os = "android", target_os = "macos", target_os = "ios")))]
mod unsupported;

#[cfg(target_os = "android")]
pub(crate) use android::System;
#[cfg(any(target_os = "macos", target_os = "ios"))]
pub(crate) use apple::System;
#[cfg(not(any(target_os = "android", target_os = "macos", target_os = "ios")))]
pub(crate) use unsupported::System;
