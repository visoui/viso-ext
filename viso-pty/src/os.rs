//! The platform's pseudo-terminal.

#[cfg(unix)]
mod unix;
#[cfg(unix)]
pub(crate) use unix::{Output, Pty, spawn};

#[cfg(windows)]
mod windows;
#[cfg(windows)]
pub(crate) use windows::{Output, Pty, spawn};

#[cfg(not(any(unix, windows)))]
mod unsupported;
#[cfg(not(any(unix, windows)))]
pub(crate) use unsupported::{Output, Pty, spawn};
