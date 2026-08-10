//! The system's screen, one module per platform. Each exposes the
//! brightness's operations as functions.

#[cfg(target_os = "android")]
mod android;
#[cfg(target_os = "ios")]
mod ios;
#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "macos")]
mod macos;
#[cfg(not(any(
    target_os = "android",
    target_os = "ios",
    target_os = "macos",
    target_os = "linux",
    target_os = "windows",
    all(target_arch = "wasm32", target_os = "unknown")
)))]
mod unsupported;
#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
mod web;
#[cfg(target_os = "windows")]
mod windows;

#[cfg(target_os = "android")]
pub(crate) use android::*;
#[cfg(target_os = "ios")]
pub(crate) use ios::*;
#[cfg(target_os = "linux")]
pub(crate) use linux::*;
#[cfg(target_os = "macos")]
pub(crate) use macos::*;
#[cfg(not(any(
    target_os = "android",
    target_os = "ios",
    target_os = "macos",
    target_os = "linux",
    target_os = "windows",
    all(target_arch = "wasm32", target_os = "unknown")
)))]
pub(crate) use unsupported::*;
#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
pub(crate) use web::*;
#[cfg(target_os = "windows")]
pub(crate) use windows::*;

/// The level the app found the display at before it set its own, which
/// resetting sets back: for displays with one level, the system's.
#[cfg(any(target_os = "macos", target_os = "windows", target_os = "linux"))]
pub(crate) mod desktop {
    use std::sync::Mutex;

    use viso_common::ServiceResult;

    /// The level found, while the app's shows.
    static FOUND: Mutex<Option<f32>> = Mutex::new(None);

    /// Sets the app's `level` through `read` and `write`, keeping the level
    /// found the first time.
    pub(crate) fn set(
        level: f32,
        read: impl Fn() -> ServiceResult<f32>,
        write: impl Fn(f32) -> ServiceResult<()>,
    ) -> ServiceResult<()> {
        let mut found = FOUND.lock().unwrap_or_else(|e| e.into_inner());
        if found.is_none() {
            *found = Some(read()?);
        }
        write(level)
    }

    /// Sets back the level found, if the app set its own.
    pub(crate) fn reset(write: impl Fn(f32) -> ServiceResult<()>) -> ServiceResult<()> {
        let mut found = FOUND.lock().unwrap_or_else(|e| e.into_inner());
        match *found {
            Some(level) => {
                write(level)?;
                *found = None;
                Ok(())
            }
            None => Ok(()),
        }
    }

    /// The system's level: the one found while the app's shows, else the
    /// display's.
    pub(crate) fn system(read: impl Fn() -> ServiceResult<f32>) -> ServiceResult<f32> {
        let found = *FOUND.lock().unwrap_or_else(|e| e.into_inner());
        found.map_or_else(read, Ok)
    }

    /// Sets the system's level: the display's, or the one reset sets back
    /// while the app's shows.
    pub(crate) fn set_system(
        level: f32,
        write: impl Fn(f32) -> ServiceResult<()>,
    ) -> ServiceResult<()> {
        let mut found = FOUND.lock().unwrap_or_else(|e| e.into_inner());
        match found.as_mut() {
            Some(found) => {
                *found = level;
                Ok(())
            }
            None => write(level),
        }
    }

    /// Runs `work` on a thread of its own, answering through a reply: the
    /// display's buses are slow.
    #[cfg(any(target_os = "windows", target_os = "linux"))]
    pub(crate) fn off_thread<T: Send + 'static>(
        work: impl FnOnce() -> ServiceResult<T> + Send + 'static,
    ) -> viso_common::Reply<T> {
        let (completer, reply) = viso_common::reply();
        let spawned = std::thread::Builder::new()
            .name("viso-brightness".into())
            .spawn(move || completer.complete(work()));
        match spawned {
            Ok(_) => reply,
            Err(error) => {
                viso_common::Reply::err(viso_common::ServiceError::Failed(error.to_string()))
            }
        }
    }
}
