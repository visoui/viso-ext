//! The platform's MIDI service.

#[cfg(any(target_os = "macos", target_os = "ios"))]
mod coremidi;
#[cfg(any(target_os = "macos", target_os = "ios"))]
pub(crate) use coremidi::*;

#[cfg(target_os = "linux")]
mod alsa_raw;
#[cfg(target_os = "linux")]
pub(crate) use alsa_raw::*;

#[cfg(windows)]
mod winmm;
#[cfg(windows)]
pub(crate) use winmm::*;

#[cfg(not(any(target_os = "macos", target_os = "ios", target_os = "linux", windows)))]
mod unsupported;
#[cfg(not(any(target_os = "macos", target_os = "ios", target_os = "linux", windows)))]
pub(crate) use unsupported::*;
