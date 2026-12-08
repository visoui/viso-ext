//! Taps: the pictures the cameras capture, lent to the app on the CPU as
//! they come, beside the views that show them.

// A target without cameras hands no picture.
#![cfg_attr(
    not(any(
        all(target_arch = "wasm32", target_os = "unknown"),
        target_vendor = "apple",
        target_os = "android",
        target_os = "windows",
        target_os = "linux",
        target_os = "freebsd",
        target_os = "openbsd",
        target_os = "netbsd",
        target_os = "dragonfly"
    )),
    allow(dead_code)
)]

use std::fmt;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::time::{Duration, Instant};

use viso_media::{CameraFacing, YuvMatrix};

/// A picture a camera captured, lent to the taps for the call.
#[derive(Debug, Clone, Copy)]
pub struct TapFrame<'a> {
    /// Its size, in texels, upright.
    pub width: u32,
    pub height: u32,
    pub pixels: TapPixels<'a>,
    /// When it was captured, on a clock that only goes forward: only the
    /// time between pictures counts.
    pub time: Duration,
    /// Which way the camera faces, where the platform says.
    pub facing: Option<CameraFacing>,
}

/// The texels of a picture, row after row from the top, as the camera sees
/// it: not mirrored.
#[derive(Clone, Copy)]
pub enum TapPixels<'a> {
    /// 4:2:0 planes, 8-bit: luma rows `y_stride` bytes apart, and half as
    /// many rows of Cb and Cr pairs `uv_stride` apart; encoded through
    /// `matrix`, in full range (0–255) or studio range (16–235, 16–240).
    Nv12 {
        y: &'a [u8],
        y_stride: usize,
        uv: &'a [u8],
        uv_stride: usize,
        matrix: YuvMatrix,
        full_range: bool,
    },
    /// BGRA rows, `stride` bytes apart; alpha opaque.
    Bgra { data: &'a [u8], stride: usize },
}

impl fmt::Debug for TapPixels<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            TapPixels::Nv12 {
                y,
                y_stride,
                uv,
                uv_stride,
                matrix,
                full_range,
            } => f
                .debug_struct("Nv12")
                .field("y", &y.len())
                .field("y_stride", y_stride)
                .field("uv", &uv.len())
                .field("uv_stride", uv_stride)
                .field("matrix", matrix)
                .field("full_range", full_range)
                .finish(),
            TapPixels::Bgra { data, stride } => f
                .debug_struct("Bgra")
                .field("data", &data.len())
                .field("stride", stride)
                .finish(),
        }
    }
}

/// A tap of the cameras' pictures, from [`tap`]; dropped, it hears no more.
#[derive(Debug)]
#[must_use = "a tap hears nothing once dropped"]
pub struct Tap {
    id: u64,
}

impl Drop for Tap {
    fn drop(&mut self) {
        let mut taps = taps();
        let kept: Vec<Entry> = taps
            .iter()
            .flat_map(|list| list.iter())
            .filter(|(id, _)| *id != self.id)
            .cloned()
            .collect();
        COUNT.store(kept.len(), Ordering::Relaxed);
        *taps = (!kept.is_empty()).then(|| kept.into());
    }
}

type Each = dyn Fn(&TapFrame<'_>) + Send + Sync;
type Entry = (u64, Arc<Each>);

/// The taps, as a list replaced whole at each change: handing a picture
/// over holds the lock only to take the list.
static TAPS: Mutex<Option<Arc<[Entry]>>> = Mutex::new(None);
/// How many taps there are, read without the lock.
static COUNT: AtomicUsize = AtomicUsize::new(0);
static NEXT: AtomicU64 = AtomicU64::new(0);

fn taps() -> std::sync::MutexGuard<'static, Option<Arc<[Entry]>>> {
    TAPS.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Hands `each` the pictures of every camera open and playing, as they are
/// captured, until the [`Tap`] returned is dropped. They come from the
/// capture the views show, which goes on as it did; a camera paused, or
/// open only to show its first picture, hands none.
///
/// `each` is called on the thread the platform captures on, for each
/// picture in turn, so it should be quick: copy what it keeps, or hand it
/// on, such as to a call's `LocalVideo::push`. The texels are lent for the
/// call alone. A picture on its way as the tap drops may still reach it.
/// Where `each` panics, that picture is passed over and the capture goes
/// on.
///
/// - macOS and iOS: BGRA rows, on the capture's queue, read where the
///   camera wrote them; iOS turns them upright for a phone held upright.
/// - Windows: BGRA rows, on the camera's thread, read back from the GPU
///   texture the reader converted them into.
/// - Linux and the BSDs: NV12 planes or BGRA rows, as the player takes
///   them, on GStreamer's streaming thread.
/// - Android 10 and later: NV12 planes, turned upright as the view shows
///   them, on the loop's thread as it takes each picture.
/// - The web: BGRA rows, on the page's thread, read back from each picture
///   the page presents, which costs the page a canvas draw and a read of
///   the picture's texels each time.
///
/// While no tap is registered, the captures map nothing.
///
/// Into a call:
///
/// ```ignore
/// use viso_camera::{TapPixels, YuvMatrix};
/// use viso_rtc::{Matrix, Pixels, VideoFrame};
///
/// let tap = viso_camera::tap(move |frame| {
///     let pixels = match frame.pixels {
///         TapPixels::Bgra { data, stride } => Pixels::Bgra { data, stride },
///         TapPixels::Nv12 { y, y_stride, uv, uv_stride, matrix, full_range } => Pixels::Nv12 {
///             y,
///             y_stride,
///             uv,
///             uv_stride,
///             matrix: match matrix {
///                 YuvMatrix::Bt601 => Matrix::Bt601,
///                 YuvMatrix::Bt709 => Matrix::Bt709,
///                 YuvMatrix::Bt2020 => Matrix::Bt2020,
///             },
///             full_range,
///         },
///     };
///     video.push(VideoFrame {
///         width: frame.width,
///         height: frame.height,
///         pixels,
///         time: frame.time,
///     });
/// });
/// ```
pub fn tap(each: impl Fn(&TapFrame<'_>) + Send + Sync + 'static) -> Tap {
    let id = NEXT.fetch_add(1, Ordering::Relaxed);
    let mut taps = taps();
    let mut list: Vec<Entry> = taps.iter().flat_map(|list| list.iter()).cloned().collect();
    list.push((id, Arc::new(each)));
    COUNT.store(list.len(), Ordering::Relaxed);
    *taps = Some(list.into());
    Tap { id }
}

/// Whether any tap would take a picture: checked before one is mapped.
pub(crate) fn tapping() -> bool {
    COUNT.load(Ordering::Relaxed) != 0
}

/// Hands `frame` to every tap, outside the lock, so a tap may add or drop
/// taps.
pub(crate) fn hand(frame: &TapFrame<'_>) {
    let Some(list) = taps().clone() else {
        return;
    };
    for (_, each) in list.iter() {
        // A tap that panics misses this picture; the capture goes on.
        let _ = catch_unwind(AssertUnwindSafe(|| each(frame)));
    }
}

/// The time since the process first asked: a picture's capture time where
/// the platform gives none on a clock of its own.
#[cfg_attr(all(target_arch = "wasm32", target_os = "unknown"), allow(dead_code))]
pub(crate) fn now() -> Duration {
    static START: OnceLock<Instant> = OnceLock::new();
    START.get_or_init(Instant::now).elapsed()
}

/// The `rows` rows of `row` bytes each, `stride` apart from `offset` in
/// `bytes`, with what padding the last has there; `None` where they do not
/// fit.
#[cfg_attr(all(target_arch = "wasm32", target_os = "unknown"), allow(dead_code))]
pub(crate) fn rows(
    bytes: &[u8],
    offset: usize,
    stride: usize,
    rows: usize,
    row: usize,
) -> Option<&[u8]> {
    let needed = stride.checked_mul(rows.checked_sub(1)?)?.checked_add(row)?;
    let from = bytes.get(offset..)?;
    (stride >= row && from.len() >= needed)
        .then(|| &from[..from.len().min(stride.saturating_mul(rows))])
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicU32;

    /// The taps are the process's: one test at a time registers them.
    static ONE_AT_A_TIME: Mutex<()> = Mutex::new(());

    fn alone() -> std::sync::MutexGuard<'static, ()> {
        ONE_AT_A_TIME.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn frame(data: &[u8]) -> TapFrame<'_> {
        TapFrame {
            width: 2,
            height: 1,
            pixels: TapPixels::Bgra { data, stride: 8 },
            time: Duration::ZERO,
            facing: None,
        }
    }

    /// Taps count while held and hear every picture handed over, a panicking
    /// one missing only its own; dropped, they hear no more and count no
    /// more.
    #[test]
    fn a_tap_hears_until_dropped() {
        let _alone = alone();
        let heard = Arc::new(AtomicU32::new(0));
        let ear = |heard: &Arc<AtomicU32>| {
            let heard = Arc::clone(heard);
            move |frame: &TapFrame<'_>| {
                assert_eq!((frame.width, frame.height), (2, 1));
                heard.fetch_add(1, Ordering::Relaxed);
            }
        };
        assert!(!tapping());
        hand(&frame(&[0; 8]));
        let first = tap(ear(&heard));
        assert!(tapping());
        let second = tap(ear(&heard));
        let panics = tap(|_| panic!("a tap that fails"));
        assert_eq!(COUNT.load(Ordering::Relaxed), 3);
        hand(&frame(&[0; 8]));
        assert_eq!(heard.load(Ordering::Relaxed), 2);
        drop(panics);
        drop(first);
        assert_eq!(COUNT.load(Ordering::Relaxed), 1);
        hand(&frame(&[0; 8]));
        assert_eq!(heard.load(Ordering::Relaxed), 3);
        drop(second);
        assert!(!tapping());
        assert!(taps().is_none());
        hand(&frame(&[0; 8]));
        assert_eq!(heard.load(Ordering::Relaxed), 3);
    }

    /// A tap may drop a tap as it hears.
    #[test]
    fn a_tap_may_drop_a_tap() {
        let _alone = alone();
        let held = Arc::new(Mutex::new(None::<Tap>));
        let inner = Arc::clone(&held);
        let dropper = tap(move |_| drop(inner.lock().unwrap().take()));
        *held.lock().unwrap() = Some(tap(|_| {}));
        hand(&frame(&[0; 8]));
        assert!(held.lock().unwrap().is_none());
        drop(dropper);
    }

    #[test]
    fn rows_fit_their_bytes() {
        let bytes = [0u8; 30];
        assert_eq!(rows(&bytes, 0, 10, 3, 8).map(<[u8]>::len), Some(30));
        assert_eq!(rows(&bytes, 2, 10, 3, 8).map(<[u8]>::len), Some(28));
        assert_eq!(rows(&bytes, 4, 10, 3, 8), None, "the last row runs out");
        assert_eq!(rows(&bytes, 0, 4, 3, 8), None, "rows overlap");
        assert_eq!(rows(&bytes, 0, 10, 0, 8), None);
        assert_eq!(rows(&bytes, 31, 1, 1, 1), None);
    }
}
