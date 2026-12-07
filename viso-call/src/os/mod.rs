//! The system's call integration, one module per platform. Each exposes a
//! `System` that rings calls coming in, tells the system of calls placed,
//! carries out what the app asks of a call, and delivers what the system
//! and the user do to the system's ledger.
//!
//! Where the system has no call integration, `local` does what the app
//! asks at once: the app shows the call itself.

pub(crate) mod local;

#[cfg(target_os = "ios")]
mod ios;
#[cfg(target_os = "ios")]
pub(crate) use ios::System;

#[cfg(target_os = "android")]
mod android;
#[cfg(target_os = "android")]
pub(crate) use android::System;

#[cfg(not(any(target_os = "ios", target_os = "android")))]
mod desktop;
#[cfg(not(any(target_os = "ios", target_os = "android")))]
pub(crate) use desktop::System;

use viso_common::ServiceResult;

use crate::EndReason;

/// What the app asks of a call, for the system to carry out and tell
/// back as an event.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    Answer,
    HangUp,
    Mute(bool),
    Hold(bool),
}

/// What the app tells of a call, for the system to show.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Update {
    /// A call placed is reaching the other side.
    Connecting,
    /// The call's media is up.
    Connected,
    /// It ended without this side's user ending it.
    Ended(EndReason),
}

/// Where a backend answers the app's request.
pub(crate) type Done<T> = Box<dyn FnOnce(ServiceResult<T>) + Send>;
