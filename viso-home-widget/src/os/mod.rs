//! The system's widgets and Live Activities, one module per platform. Each
//! exposes a `System` whose `call` hands an operation and its JSON to the
//! system's half and answers off the calling thread.

#[cfg(target_os = "android")]
mod android;
#[cfg(target_os = "ios")]
mod apple;
#[cfg(any(target_os = "android", target_os = "ios"))]
mod requests;
#[cfg(not(any(target_os = "android", target_os = "ios")))]
mod unsupported;

#[cfg(target_os = "android")]
pub(crate) use android::System;
#[cfg(target_os = "ios")]
pub(crate) use apple::System;
#[cfg(not(any(target_os = "android", target_os = "ios")))]
pub(crate) use unsupported::System;
