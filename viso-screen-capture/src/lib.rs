//! `viso-screen-capture` — a display or a window as a stream of frames.
//!
//! [`sources`] lists what can be captured; [`start`] captures one, handing
//! each new frame to a callback on a capture thread as 8-bit BGRA rows, until
//! the [`Capture`] is dropped. Over each platform's API: ScreenCaptureKit on
//! macOS, Windows Graphics Capture on Windows, Xlib on Linux under X11, and
//! `getDisplayMedia` on the web (where the browser asks the user what to
//! share, so [`sources`] answers one source standing for that choice).
//!
//! ```ignore
//! let screens = viso_screen_capture::sources().try_take();
//! if let Some(Ok(list)) = screens {
//!     let capture = viso_screen_capture::start(
//!         &list[0],
//!         CaptureOptions::default(),
//!         Box::new(|frame| encode(frame.width, frame.height, frame.pixels)),
//!     );
//! }
//! ```
//!
//! [`mock`] stands in for the platform in tests: a source painting a moving
//! pattern at the rate asked.

#![forbid(unsafe_op_in_unsafe_fn)]

pub mod mock;
mod os;

pub use viso_common::{PermissionState, Reply, ServiceError, ServiceResult};

/// What a source is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SourceKind {
    /// A whole display.
    Display,
    /// One window.
    Window,
}

/// Something that can be captured.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CaptureSource {
    /// What the platform knows it by, to [`start`] it.
    pub id: String,
    /// What to show the user: the display's or the window's name.
    pub name: String,
    /// Whether it is a display or a window.
    pub kind: SourceKind,
    /// Its size in pixels, as last known.
    pub width: u32,
    /// Its height in pixels.
    pub height: u32,
}

/// How to capture.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CaptureOptions {
    /// The most frames a second (defaults to 30).
    pub frame_rate: u32,
    /// Whether the pointer is drawn in (defaults to true).
    pub cursor: bool,
    /// Scale down to fit within this size, keeping the aspect; `None` keeps
    /// the source's own size.
    pub max_size: Option<(u32, u32)>,
}

impl Default for CaptureOptions {
    fn default() -> Self {
        CaptureOptions {
            frame_rate: 30,
            cursor: true,
            max_size: None,
        }
    }
}

impl CaptureOptions {
    /// The size `width`×`height` comes out at, fitted in `max_size`.
    pub fn fit(&self, width: u32, height: u32) -> (u32, u32) {
        match self.max_size {
            Some((mw, mh)) if width > mw || height > mh => {
                let k = (mw as f64 / width as f64).min(mh as f64 / height as f64);
                (
                    ((width as f64 * k).round() as u32).max(1),
                    ((height as f64 * k).round() as u32).max(1),
                )
            }
            _ => (width.max(1), height.max(1)),
        }
    }
}

/// One captured frame: rows of 8-bit BGRA, premultiplied and opaque.
#[derive(Debug)]
pub struct Frame<'a> {
    /// Its width in pixels.
    pub width: u32,
    /// Its height in pixels.
    pub height: u32,
    /// The bytes from one row to the next, at least `width * 4`.
    pub stride: usize,
    /// The rows, `stride * height` bytes.
    pub pixels: &'a [u8],
    /// When it was captured, in nanoseconds on a monotonic clock.
    pub time_ns: u64,
}

impl Frame<'_> {
    /// Row `y`'s `width * 4` bytes.
    pub fn row(&self, y: u32) -> &[u8] {
        let at = y as usize * self.stride;
        &self.pixels[at..at + self.width as usize * 4]
    }
}

/// What each new frame is handed to, on a capture thread.
pub type OnFrame = Box<dyn FnMut(&Frame<'_>) + Send>;

/// A capture running; dropping it stops the capture, and no frame comes
/// after the drop returns.
pub struct Capture {
    _imp: Box<dyn Running>,
}

/// What a backend's running capture is.
pub(crate) trait Running {
    /// Why the capture stopped on its own, once it has.
    fn error(&self) -> Option<ServiceError> {
        None
    }
}

impl std::fmt::Debug for Capture {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Capture")
    }
}

impl Capture {
    /// Why the capture stopped on its own, once it has: the source went
    /// away, the user refused or stopped sharing, the platform failed.
    /// A capture that starts asynchronously reports a failure to start here.
    pub fn error(&self) -> Option<ServiceError> {
        self._imp.error()
    }

    pub(crate) fn new(imp: impl Running + 'static) -> Self {
        Capture {
            _imp: Box::new(imp),
        }
    }
}

/// The displays and windows that can be captured now.
pub fn sources() -> Reply<Vec<CaptureSource>> {
    os::sources()
}

/// Capture `source` as `options` say, handing each frame to `on_frame`.
pub fn start(
    source: &CaptureSource,
    options: CaptureOptions,
    on_frame: OnFrame,
) -> ServiceResult<Capture> {
    if source.id.starts_with(mock::PREFIX) {
        return mock::start(source, options, on_frame);
    }
    os::start(source, options, on_frame)
}

/// Where the user's leave to capture the screen stands, asking no one.
pub fn permission() -> PermissionState {
    os::permission()
}

/// Asks the user to let the app capture the screen, where the platform
/// asks ahead; answers where it stands after.
pub fn request_permission() -> Reply<PermissionState> {
    os::request_permission()
}

/// `frame` scaled down to `width`×`height` by nearest pixel, into `out`,
/// for platforms that capture only at the source's own size.
#[allow(dead_code)]
pub(crate) fn shrink(frame: &Frame<'_>, width: u32, height: u32, out: &mut Vec<u8>) {
    let stride = width as usize * 4;
    out.resize(stride * height as usize, 0);
    for y in 0..height {
        let sy = (u64::from(y) * u64::from(frame.height) / u64::from(height)) as u32;
        let row = frame.row(sy);
        let dst = &mut out[y as usize * stride..(y as usize + 1) * stride];
        for x in 0..width as usize {
            let sx = x * frame.width as usize / width as usize * 4;
            dst[x * 4..x * 4 + 4].copy_from_slice(&row[sx..sx + 4]);
        }
    }
}

/// Hands `frame` to `on_frame` fitted to `options`, shrinking it into
/// `scratch` when it is larger.
#[allow(dead_code)]
pub(crate) fn hand(
    frame: &Frame<'_>,
    options: &CaptureOptions,
    scratch: &mut Vec<u8>,
    on_frame: &mut OnFrame,
) {
    let (w, h) = options.fit(frame.width, frame.height);
    if (w, h) == (frame.width, frame.height) {
        on_frame(frame);
        return;
    }
    shrink(frame, w, h, scratch);
    on_frame(&Frame {
        width: w,
        height: h,
        stride: w as usize * 4,
        pixels: scratch,
        time_ns: frame.time_ns,
    });
}

/// Nanoseconds on the monotonic clock captures stamp their frames by.
pub(crate) fn now_ns() -> u64 {
    use std::sync::OnceLock;
    use std::time::Instant;
    static START: OnceLock<Instant> = OnceLock::new();
    START.get_or_init(Instant::now).elapsed().as_nanos() as u64
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_large_source_is_fitted_keeping_its_aspect() {
        let o = CaptureOptions {
            max_size: Some((1280, 720)),
            ..CaptureOptions::default()
        };
        assert_eq!(o.fit(2560, 1440), (1280, 720));
        assert_eq!(o.fit(3000, 1000), (1280, 427));
        assert_eq!(o.fit(800, 600), (800, 600));
        assert_eq!(CaptureOptions::default().fit(0, 5), (1, 5));
    }

    #[test]
    fn a_shrunk_frame_takes_the_nearest_pixels() {
        let mut pixels = Vec::new();
        for y in 0..4u8 {
            for x in 0..4u8 {
                pixels.extend_from_slice(&[x, y, 0, 255]);
            }
        }
        let frame = Frame {
            width: 4,
            height: 4,
            stride: 16,
            pixels: &pixels,
            time_ns: 0,
        };
        let mut out = Vec::new();
        shrink(&frame, 2, 2, &mut out);
        assert_eq!(
            out,
            [0, 0, 0, 255, 2, 0, 0, 255, 0, 2, 0, 255, 2, 2, 0, 255]
        );
    }
}
