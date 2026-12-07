//! `viso-camera` — cameras for Viso apps.
//!
//! The framework shows a camera as a live video — the `CameraView` widget
//! and DSL node, `VideoSource::Camera`, `viso::cameras()` — and asks the
//! provider installed for its pictures. This crate is that provider, over
//! each platform's capture API: `AVCaptureSession` on macOS and iOS, Camera2
//! on Android, a Media Foundation source reader on Windows, GStreamer's
//! device providers on Linux and the BSDs, `getUserMedia` on the web. Its pictures reach the GPU in the memory they were captured
//! into.
//!
//! Call [`install`] once, before the app runs:
//!
//! ```ignore
//! fn main() {
//!     viso_camera::install();
//!     viso::run::<App>();
//! }
//! ```
//!
//! The app's package names why it captures (`[package.permissions] camera`
//! in `Viso.toml`), which the OS shows when it asks the user.
//!
//! A [`tap`] lends the app the pictures on the CPU too, as they are
//! captured, from the same capture the views show: to send them into a
//! call, say, while the camera is still shown.

#![forbid(unsafe_op_in_unsafe_fn)]

mod mode;
#[cfg(any(target_os = "android", test))]
mod planes;
mod tap;

#[cfg(target_os = "android")]
mod android;
#[cfg(target_os = "android")]
use android as imp;
#[cfg(target_vendor = "apple")]
mod apple;
#[cfg(target_vendor = "apple")]
use apple as imp;
#[cfg(target_os = "windows")]
mod windows;
#[cfg(target_os = "windows")]
use windows as imp;
#[cfg(any(
    target_os = "linux",
    target_os = "freebsd",
    target_os = "openbsd",
    target_os = "netbsd",
    target_os = "dragonfly"
))]
mod linux;
#[cfg(any(
    target_os = "linux",
    target_os = "freebsd",
    target_os = "openbsd",
    target_os = "netbsd",
    target_os = "dragonfly"
))]
use linux as imp;
#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
mod web;
#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
use web as imp;

#[cfg(not(any(
    all(target_arch = "wasm32", target_os = "unknown"),
    target_vendor = "apple",
    target_os = "android",
    target_os = "windows",
    target_os = "linux",
    target_os = "freebsd",
    target_os = "openbsd",
    target_os = "netbsd",
    target_os = "dragonfly"
)))]
mod imp {
    use viso_media::{CameraInfo, CameraRequest, LiveSource, VideoError};

    pub(crate) fn cameras() -> Vec<CameraInfo> {
        Vec::new()
    }

    pub(crate) fn open(_: &CameraRequest) -> Result<Box<dyn LiveSource>, VideoError> {
        Err(VideoError::Unsupported)
    }

    pub(crate) fn permission() -> viso_common::Reply<viso_common::PermissionState> {
        viso_common::Reply::err(viso_common::ServiceError::Unsupported)
    }

    pub(crate) fn request_permission() -> viso_common::Reply<viso_common::PermissionState> {
        permission()
    }
}

use viso_media::{CameraInfo, CameraProvider, CameraRequest, LiveSource, VideoError};

pub use tap::{Tap, TapFrame, TapPixels, tap};
pub use viso_common::{PermissionState, Reply, ServiceError, ServiceResult};
pub use viso_media::{CameraFacing, YuvMatrix};

/// The platform's cameras, as the framework asks for them.
struct Cameras;

impl CameraProvider for Cameras {
    fn cameras(&self) -> Vec<CameraInfo> {
        imp::cameras()
    }

    fn open(&self, request: &CameraRequest) -> Result<Box<dyn LiveSource>, VideoError> {
        imp::open(request)
    }
}

/// Installs the cameras: from now on `CameraView`, `VideoSource::Camera` and
/// `viso::cameras()` capture through this crate. Calls after the first do
/// nothing.
pub fn install() {
    viso_media::provide_cameras(&Cameras);
}

/// Where the user's leave to use the cameras stands, asking no one. A
/// platform that never asks answers [`PermissionState::Granted`]; one
/// without cameras, [`ServiceError::Unsupported`].
pub fn permission() -> Reply<PermissionState> {
    imp::permission()
}

/// Asks the user to let the app use the cameras, if they have not decided,
/// and answers where the permission stands after; a decided permission
/// answers at once, asking no one. Opening a camera asks too, so a call is
/// needed only to ask ahead of showing one.
pub fn request_permission() -> Reply<PermissionState> {
    imp::request_permission()
}
