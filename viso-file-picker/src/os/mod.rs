//! The platform dialogs, one module per target. Each module answers
//! `open`, `pick_media` and `save`.

#[cfg(target_os = "android")]
mod android;
#[cfg(target_vendor = "apple")]
mod apple;
#[cfg(target_os = "ios")]
mod ios;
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
#[cfg(target_os = "macos")]
mod macos;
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

// The Linux parsers are plain Rust: their tests run on any Unix host.
#[cfg(all(test, unix, not(target_os = "linux")))]
#[allow(dead_code)]
#[path = "linux/file_uri.rs"]
mod linux_file_uri;
#[cfg(all(test, unix, not(target_os = "linux")))]
#[allow(dead_code)]
#[path = "linux/user_dirs.rs"]
mod linux_user_dirs;

#[cfg(target_os = "android")]
pub(crate) use android::{open, pick_media, save};
#[cfg(target_os = "ios")]
pub(crate) use ios::{open, pick_media, save};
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
pub(crate) use linux::{open, pick_media, save};
#[cfg(target_os = "macos")]
pub(crate) use macos::{open, pick_media, save};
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
pub(crate) use unsupported::{open, pick_media, save};
#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
pub(crate) use web::{open, pick_media, save};
#[cfg(target_os = "windows")]
pub(crate) use windows::{open, pick_media, save};

/// Read picked files in full, each named after its path.
#[cfg(any(
    target_vendor = "apple",
    target_os = "windows",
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
))]
fn read_paths(
    paths: Vec<std::path::PathBuf>,
    keep_location: bool,
) -> crate::ServiceResult<Vec<crate::PickedFile>> {
    paths
        .into_iter()
        .map(|path| {
            let contents =
                std::fs::read(&path).map_err(|e| crate::ServiceError::Failed(e.to_string()))?;
            let name = path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            Ok(crate::PickedFile {
                name,
                location: keep_location.then_some(viso_common::FileLocation::Path(path)),
                contents,
            })
        })
        .collect()
}

/// Run `work` on a thread of its own, off the UI thread. If no thread can
/// start, `work` is dropped, and with it the answer it held, which then
/// reads as cancelled.
#[cfg(target_vendor = "apple")]
fn in_background(work: impl FnOnce() + Send + 'static) {
    let _ = std::thread::Builder::new()
        .name("viso-file-picker".into())
        .spawn(work);
}
