//! Scanning live: the codes in the pictures the cameras capture, read as
//! they come.
//!
//! The cameras' pictures are tapped ([`viso_camera::tap`]) from the capture
//! the views show. A picture is kept, as its luma, only while no other
//! waits to be read; the reader takes it on a thread of its own (on the
//! web, on the page's thread, a few times a second), so the capture never
//! waits on it and the scans keep up with the camera however slow the
//! reading: a picture that comes while one is read is passed over.

use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::task::{Context, Poll, Waker};
use std::time::Duration;

use viso_camera::{CameraFacing, Tap, TapFrame, TapPixels};

use crate::code::{Code, Format};
use crate::picture::{Luma, Picture, Pixels};
use crate::read;

/// What a [`Scanner`] reads.
#[derive(Debug, Clone)]
pub struct Options {
    formats: Vec<Format>,
    cameras: bool,
}

impl Default for Options {
    fn default() -> Self {
        Self::new()
    }
}

impl Options {
    /// Every format, in the cameras' pictures.
    pub fn new() -> Self {
        Self {
            formats: Vec::new(),
            cameras: true,
        }
    }

    /// Read `formats` alone, which reads faster than every one; none reads
    /// every one.
    #[must_use]
    pub fn formats(mut self, formats: &[Format]) -> Self {
        self.formats = formats.to_vec();
        self
    }

    /// Whether to read the cameras' pictures (by default it does); without,
    /// it reads only the pictures [offered](Scanner::offer) to it.
    #[must_use]
    pub fn cameras(mut self, cameras: bool) -> Self {
        self.cameras = cameras;
        self
    }
}

/// The codes read in one picture.
#[derive(Debug, Clone, PartialEq)]
pub struct Scan {
    /// Its place among the scanner's scans, from 1.
    pub number: u64,
    /// The codes in the picture, none when it shows none.
    pub codes: Vec<Code>,
    /// The picture's size, in the texels its codes are placed in: upright,
    /// as the camera hands it, not mirrored.
    pub width: u32,
    pub height: u32,
    /// Which way the camera faces, where the platform says.
    pub facing: Option<CameraFacing>,
    /// When the picture was captured, on a clock that only goes forward.
    pub time: Duration,
}

/// Reads the codes in the cameras' pictures as they are captured, until
/// dropped. Each picture read is a [`Scan`], the newest of which
/// [`next`](Self::next) answers: a slow listener misses the scans between,
/// never lags behind.
///
/// It reads the pictures of the cameras open and playing, as a
/// `CameraView` shows one: it opens none itself. The cameras come from
/// `viso-camera`, [installed](viso_camera::install) as the app starts.
///
/// ```no_run
/// use viso_scanner::{Format, Options, Scanner};
///
/// # async fn scan() {
/// let mut scanner = Scanner::start(Options::new().formats(&[Format::Qr]));
/// loop {
///     let scan = scanner.next().await;
///     if let Some(code) = scan.codes.first() {
///         println!("{}", code.text);
///         break;
///     }
/// }
/// # }
/// ```
pub struct Scanner {
    shared: Arc<Shared>,
    _tap: Option<Tap>,
    /// The number of the last scan answered.
    seen: u64,
}

impl std::fmt::Debug for Scanner {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Scanner")
            .field("formats", &self.shared.formats)
            .field("seen", &self.seen)
            .finish_non_exhaustive()
    }
}

/// What the scanner, its tap and its reader share.
struct Shared {
    formats: Vec<Format>,
    state: Mutex<State>,
    /// Wakes the reader for a picture, or to stop.
    wake: Condvar,
}

#[derive(Default)]
struct State {
    /// The picture kept to be read.
    kept: Option<Kept>,
    /// A picture is kept or read: another is passed over.
    busy: bool,
    /// The buffer the last picture read was kept in, to keep the next.
    spare: Option<Luma>,
    /// The scanner was dropped.
    closed: bool,
    /// The newest scan, and its number.
    latest: Option<Scan>,
    count: u64,
    /// Those waiting for a scan newer than they saw.
    waiting: Vec<Waker>,
    /// When the last picture kept was captured.
    #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
    last: Option<Duration>,
}

/// A picture kept to be read.
struct Kept {
    luma: Luma,
    width: u32,
    height: u32,
    facing: Option<CameraFacing>,
    time: Duration,
}

impl Shared {
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Keeps `picture` to be read, unless another is kept or read.
    fn offer(
        self: &Arc<Self>,
        picture: &Picture<'_>,
        facing: Option<CameraFacing>,
        time: Duration,
    ) {
        let mut luma = {
            let mut state = self.state();
            if state.closed || state.busy {
                return;
            }
            // The page's thread reads a picture every so often.
            #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
            if state
                .last
                .is_some_and(|last| time.saturating_sub(last) < WEB_EVERY)
            {
                return;
            }
            state.busy = true;
            state.spare.take().unwrap_or_default()
        };
        // Copied outside the lock: the reader may publish meanwhile.
        let filled = luma.fill(picture, read::LIVE);
        let mut state = self.state();
        if !filled || state.closed {
            state.busy = false;
            state.spare = Some(luma);
            return;
        }
        #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
        {
            state.last = Some(time);
        }
        state.kept = Some(Kept {
            luma,
            width: picture.width,
            height: picture.height,
            facing,
            time,
        });
        drop(state);
        self.wake.notify_one();
        #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
        web::later(Arc::clone(self));
    }

    /// Reads the kept picture, if there is one, and publishes its scan.
    fn read_kept(&self) -> bool {
        let Some(kept) = self.state().kept.take() else {
            return false;
        };
        let codes = read::live(&kept.luma, &self.formats);
        let mut state = self.state();
        state.count += 1;
        state.latest = Some(Scan {
            number: state.count,
            codes,
            width: kept.width,
            height: kept.height,
            facing: kept.facing,
            time: kept.time,
        });
        state.spare = Some(kept.luma);
        state.busy = false;
        let waiting = std::mem::take(&mut state.waiting);
        drop(state);
        for waker in waiting {
            waker.wake();
        }
        true
    }
}

/// How often the page's thread reads a picture.
#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
const WEB_EVERY: Duration = Duration::from_millis(200);

impl Scanner {
    /// Starts reading as `options` says.
    pub fn start(options: Options) -> Scanner {
        let shared = Arc::new(Shared {
            formats: options.formats,
            state: Mutex::default(),
            wake: Condvar::new(),
        });
        #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
        {
            let reader = Arc::clone(&shared);
            let _ = std::thread::Builder::new()
                .name("viso-scanner".into())
                .spawn(move || read_until_closed(&reader));
        }
        let tap = options.cameras.then(|| {
            let shared = Arc::clone(&shared);
            viso_camera::tap(move |frame| offer_frame(&shared, frame))
        });
        Scanner {
            shared,
            _tap: tap,
            seen: 0,
        }
    }

    /// Reads `picture` as a camera's, captured at `time` on a clock that
    /// only goes forward: a video's pictures, a screen's, a test's. Like a
    /// camera's, it is passed over while another picture is read.
    pub fn offer(&self, picture: &Picture<'_>, time: Duration) {
        self.shared.offer(picture, None, time);
    }

    /// What offers it pictures from elsewhere, while it reads.
    #[cfg_attr(not(feature = "dsl"), allow(dead_code))]
    pub(crate) fn feed(&self) -> Feed {
        Feed(Arc::downgrade(&self.shared))
    }

    /// The next scan: the newest one it has not answered, once there is one.
    // A stream's `next`, awaited: no iterator's.
    #[allow(clippy::should_implement_trait)]
    pub fn next(&mut self) -> Next<'_> {
        Next { scanner: self }
    }

    /// The newest scan it has not answered, if there is one.
    pub fn try_next(&mut self) -> Option<Scan> {
        let state = self.shared.state();
        let scan = state
            .latest
            .as_ref()
            .filter(|s| s.number > self.seen)?
            .clone();
        drop(state);
        self.seen = scan.number;
        Some(scan)
    }
}

impl Drop for Scanner {
    fn drop(&mut self) {
        self.shared.state().closed = true;
        self.shared.wake.notify_all();
    }
}

/// Offers a scanner pictures while it reads, from where its owner cannot
/// reach it.
#[cfg_attr(not(feature = "dsl"), allow(dead_code))]
#[derive(Clone)]
pub(crate) struct Feed(std::sync::Weak<Shared>);

#[cfg_attr(not(feature = "dsl"), allow(dead_code))]
impl Feed {
    /// Offers `picture` as [`Scanner::offer`] does; whether the scanner
    /// still reads.
    pub(crate) fn offer(&self, picture: &Picture<'_>, time: Duration) -> bool {
        let Some(shared) = self.0.upgrade() else {
            return false;
        };
        shared.offer(picture, None, time);
        true
    }
}

/// The future [`Scanner::next`] returns.
#[must_use = "futures do nothing unless awaited"]
pub struct Next<'a> {
    scanner: &'a mut Scanner,
}

impl Future for Next<'_> {
    type Output = Scan;

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Scan> {
        if let Some(scan) = self.scanner.try_next() {
            return Poll::Ready(scan);
        }
        let mut state = self.scanner.shared.state();
        // A scan published since the look above.
        if state.count > self.scanner.seen {
            drop(state);
            cx.waker().wake_by_ref();
            return Poll::Pending;
        }
        if !state.waiting.iter().any(|w| w.will_wake(cx.waker())) {
            state.waiting.push(cx.waker().clone());
        }
        Poll::Pending
    }
}

/// Hands a camera's `frame` to the scanner.
fn offer_frame(shared: &Arc<Shared>, frame: &TapFrame<'_>) {
    let pixels = match frame.pixels {
        TapPixels::Nv12 { y, y_stride, .. } => Pixels::Luma {
            data: y,
            stride: y_stride,
        },
        TapPixels::Bgra { data, stride } => Pixels::Bgra { data, stride },
    };
    let picture = Picture {
        width: frame.width,
        height: frame.height,
        pixels,
    };
    shared.offer(&picture, frame.facing, frame.time);
}

/// The reader: each kept picture as it comes, until the scanner goes.
#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
fn read_until_closed(shared: &Shared) {
    loop {
        {
            let mut state = shared.state();
            while state.kept.is_none() && !state.closed {
                state = shared
                    .wake
                    .wait(state)
                    .unwrap_or_else(PoisonError::into_inner);
            }
            if state.closed {
                return;
            }
        }
        shared.read_kept();
    }
}

/// The page's reader: a kept picture read in a task of its own, after the
/// frame that captured it.
#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
mod web {
    use std::sync::Arc;

    use wasm_bindgen::prelude::*;

    use super::Shared;

    #[wasm_bindgen]
    extern "C" {
        #[wasm_bindgen(js_name = setTimeout)]
        fn set_timeout(callback: &js_sys::Function, ms: i32) -> i32;
    }

    /// Reads `shared`'s kept picture once the page's thread is free.
    pub(super) fn later(shared: Arc<Shared>) {
        let read = Closure::once_into_js(move || {
            shared.read_kept();
        });
        set_timeout(read.unchecked_ref(), 0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fixtures::drawn;
    use rxing::BarcodeFormat;
    use std::task::Wake;
    use std::time::Instant;

    struct Flag(std::sync::atomic::AtomicBool);

    impl Wake for Flag {
        fn wake(self: Arc<Self>) {
            self.0.store(true, std::sync::atomic::Ordering::SeqCst);
        }
    }

    /// The next scan of `scanner`, polled until it comes.
    fn next(scanner: &mut Scanner) -> Scan {
        let flag = Arc::new(Flag(Default::default()));
        let waker = Waker::from(Arc::clone(&flag));
        let mut cx = Context::from_waker(&waker);
        let started = Instant::now();
        loop {
            let mut next = std::pin::pin!(scanner.next());
            if let Poll::Ready(scan) = next.as_mut().poll(&mut cx) {
                return scan;
            }
            assert!(started.elapsed() < Duration::from_secs(20), "no scan came");
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    #[test]
    fn offered_pictures_are_read_in_turn() {
        let mut scanner = Scanner::start(Options::new().cameras(false));
        let (w, h) = (640usize, 480usize);
        let mut grey = vec![128u8; w * h];
        drawn(
            &mut grey,
            w,
            BarcodeFormat::QR_CODE,
            "live",
            (200, 200),
            (100, 100),
        );
        scanner.offer(&Picture::luma(w as u32, h as u32, &grey), Duration::ZERO);
        let scan = next(&mut scanner);
        assert_eq!(scan.number, 1);
        assert_eq!((scan.width, scan.height), (640, 480));
        assert_eq!(scan.codes.len(), 1, "{scan:?}");
        assert_eq!(scan.codes[0].text, "live");
        assert_eq!(scanner.try_next(), None, "answered once");
        // A blank picture scans empty.
        let blank = vec![128u8; w * h];
        scanner.offer(
            &Picture::luma(w as u32, h as u32, &blank),
            Duration::from_millis(40),
        );
        let scan = next(&mut scanner);
        assert_eq!(scan.number, 2);
        assert!(scan.codes.is_empty());
    }

    #[test]
    fn a_picture_offered_while_one_is_read_is_passed_over() {
        let scanner = Scanner::start(Options::new().cameras(false));
        // Held as the reader would hold it.
        scanner.shared.state().busy = true;
        let grey = vec![128u8; 64 * 64];
        scanner.offer(&Picture::luma(64, 64, &grey), Duration::ZERO);
        assert!(scanner.shared.state().kept.is_none());
    }
}
