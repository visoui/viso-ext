//! What each system tells of a crash beyond a panic and a signal.

#[cfg(target_os = "android")]
pub(crate) mod android;
#[cfg(target_vendor = "apple")]
pub(crate) mod apple;
