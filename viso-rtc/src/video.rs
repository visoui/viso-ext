//! A call's pictures: the tracks this side sends, and those the other
//! side does.

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
pub(crate) mod receive;
#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
mod scale;
#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
pub(crate) mod send;
#[cfg(all(
    feature = "view",
    not(all(target_arch = "wasm32", target_os = "unknown"))
))]
pub(crate) mod view;

use std::time::Duration;

use crate::backend;

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
pub(crate) use counters::Counters;

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
mod counters {
    use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
    use std::time::{Duration, Instant};

    use super::VideoStats;
    use crate::audio::track::AtomicF32;

    /// What a track's thread counts, for its stats.
    #[derive(Default)]
    pub(crate) struct Counters {
        pub(crate) frames: AtomicU64,
        pub(crate) dropped: AtomicU64,
        pub(crate) keyframes_asked: AtomicU64,
        /// Width and height, in the high and low halves.
        size: AtomicU64,
        frame_rate: AtomicF32,
        pub(crate) bitrate: AtomicU32,
    }

    /// The pictures of the last second, counted as they go.
    #[derive(Default)]
    pub(crate) struct Rate {
        since: Option<Instant>,
        count: u32,
    }

    impl Counters {
        pub(crate) fn set_size(&self, width: u32, height: u32) {
            let size = (u64::from(width) << 32) | u64::from(height);
            self.size.store(size, Ordering::Relaxed);
        }

        /// A picture went or came at `now`.
        pub(crate) fn count(&self, rate: &mut Rate, now: Instant) {
            self.frames.fetch_add(1, Ordering::Relaxed);
            rate.count += 1;
            let since = *rate.since.get_or_insert(now);
            let span = now - since;
            if span >= Duration::from_secs(1) {
                self.frame_rate
                    .set((f64::from(rate.count) / span.as_secs_f64()) as f32);
                *rate = Rate {
                    since: Some(now),
                    count: 0,
                };
            }
        }

        pub(crate) fn stats(&self) -> VideoStats {
            let size = self.size.load(Ordering::Relaxed);
            VideoStats {
                frames: self.frames.load(Ordering::Relaxed),
                dropped: self.dropped.load(Ordering::Relaxed),
                keyframes_asked: self.keyframes_asked.load(Ordering::Relaxed),
                width: (size >> 32) as u32,
                height: size as u32,
                frame_rate: self.frame_rate.get(),
                bitrate: self.bitrate.load(Ordering::Relaxed),
            }
        }
    }
}

/// Where a local video track's pictures come from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum VideoInput {
    /// What the app hands in with [`LocalVideo::push`], as a camera
    /// would: its resolution follows the path, its frame rate kept.
    Pictures,
    /// What the app hands in, as a shared screen would: its resolution
    /// kept, for text to stay sharp, its frame rate following the path.
    Screen,
}

/// How a picture's Y′CbCr samples make its colors.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Matrix {
    Bt601,
    #[default]
    Bt709,
    Bt2020,
}

/// The texels of a picture.
#[derive(Debug, Clone, Copy)]
pub enum Pixels<'a> {
    /// 4:2:0 planes, 8-bit: luma rows `y_stride` bytes apart, and rows of
    /// Cb and Cr pairs `uv_stride` apart, half as many; their values full
    /// range (0–255) or studio range (16–235, 16–240). Pictures are sent
    /// as BT.709 in studio range, others converted.
    Nv12 {
        y: &'a [u8],
        y_stride: usize,
        uv: &'a [u8],
        uv_stride: usize,
        matrix: Matrix,
        full_range: bool,
    },
    /// BGRA rows, `stride` bytes apart, alpha ignored.
    Bgra { data: &'a [u8], stride: usize },
}

/// A picture: what a track sends, or one it received.
#[derive(Debug, Clone, Copy)]
pub struct VideoFrame<'a> {
    /// Its size, in texels.
    pub width: u32,
    pub height: u32,
    pub pixels: Pixels<'a>,
    /// When it was captured, on a clock of the app's: only the time
    /// between pictures counts.
    pub time: Duration,
}

impl<'a> VideoFrame<'a> {
    /// The frame cut to an even size for 4:2:0, its last column or row
    /// left out where odd; `None` where its texels do not cover its size
    /// or it is smaller than 2 × 2.
    #[cfg_attr(all(target_arch = "wasm32", target_os = "unknown"), allow(dead_code))]
    pub(crate) fn even(&self) -> Option<VideoFrame<'a>> {
        let (w, h) = (self.width as usize & !1, self.height as usize & !1);
        if w == 0 || h == 0 {
            return None;
        }
        let covers = match self.pixels {
            Pixels::Nv12 {
                y,
                y_stride,
                uv,
                uv_stride,
                ..
            } => {
                y_stride >= w
                    && uv_stride >= w
                    && y.len() >= y_stride * (h - 1) + w
                    && uv.len() >= uv_stride * (h / 2 - 1) + w
            }
            Pixels::Bgra { data, stride } => {
                stride >= w * 4 && data.len() >= stride * (h - 1) + w * 4
            }
        };
        covers.then_some(VideoFrame {
            width: w as u32,
            height: h as u32,
            ..*self
        })
    }
}

/// A track of pictures this side sends. Clones share it; it is sent for
/// as long as the call lasts.
#[derive(Clone)]
pub struct LocalVideo {
    pub(crate) video: backend::LocalVideo,
}

impl std::fmt::Debug for LocalVideo {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LocalVideo")
            .field("muted", &self.is_muted())
            .finish_non_exhaustive()
    }
}

impl LocalVideo {
    /// Sends `frame`, as it comes: the call encodes the latest it was
    /// handed, at the size and rate its path carries, leaving out those
    /// that come faster. A picture of an odd size loses its last column or
    /// row; one whose texels fall short of its size is passed over.
    pub fn push(&self, frame: VideoFrame<'_>) {
        self.video.push(frame);
    }

    /// Mutes or unmutes it. Muted, it sends nothing; the other side shows
    /// what it had last, and the track stays in the call.
    pub fn set_muted(&self, muted: bool) {
        self.video.set_muted(muted);
    }

    pub fn is_muted(&self) -> bool {
        self.video.is_muted()
    }

    /// What it sent so far, and how.
    pub fn stats(&self) -> VideoStats {
        self.video.stats()
    }

    /// Its id in this side's descriptions (`a=msid`), which the other side
    /// knows it by.
    pub fn track_id(&self) -> String {
        self.video.track_id()
    }

    /// Stops it for good: its encoder ends, and the next offer
    /// ([`Event::NegotiationNeeded`](crate::Event::NegotiationNeeded) asks
    /// for one) tells the other side it sends no more.
    pub fn stop(&self) {
        self.video.stop();
    }

    /// Sends what the cameras capture, while the tap is held: the pictures
    /// of the camera a `CameraView`, or a `video` view of a camera, plays.
    // Until the web carries pictures, a track there is never had.
    #[cfg_attr(
        all(target_arch = "wasm32", target_os = "unknown"),
        allow(unreachable_code, unused_variables)
    )]
    #[cfg(feature = "camera")]
    pub fn send_camera(&self) -> viso_camera::Tap {
        let track = self.clone();
        viso_camera::tap(move |frame| {
            let pixels = match frame.pixels {
                viso_camera::TapPixels::Nv12 {
                    y,
                    y_stride,
                    uv,
                    uv_stride,
                    matrix,
                    full_range,
                } => Pixels::Nv12 {
                    y,
                    y_stride,
                    uv,
                    uv_stride,
                    matrix: match matrix {
                        viso_camera::YuvMatrix::Bt601 => Matrix::Bt601,
                        viso_camera::YuvMatrix::Bt709 => Matrix::Bt709,
                        viso_camera::YuvMatrix::Bt2020 => Matrix::Bt2020,
                    },
                    full_range,
                },
                viso_camera::TapPixels::Bgra { data, stride } => Pixels::Bgra { data, stride },
            };
            track.push(VideoFrame {
                width: frame.width,
                height: frame.height,
                pixels,
                time: frame.time,
            });
        })
    }

    /// Captures `source` and sends it, for as long as the capture is held:
    /// a track added as [`VideoInput::Screen`] keeps its size.
    // Until the web carries pictures, a track there is never had.
    #[cfg_attr(
        all(target_arch = "wasm32", target_os = "unknown"),
        allow(unreachable_code, unused_variables)
    )]
    #[cfg(feature = "screen")]
    pub fn send_screen(
        &self,
        source: &viso_screen_capture::CaptureSource,
        options: viso_screen_capture::CaptureOptions,
    ) -> viso_screen_capture::ServiceResult<viso_screen_capture::Capture> {
        let track = self.clone();
        let each = move |frame: &viso_screen_capture::Frame<'_>| {
            track.push(VideoFrame {
                width: frame.width,
                height: frame.height,
                pixels: Pixels::Bgra {
                    data: frame.pixels,
                    stride: frame.stride,
                },
                time: Duration::from_nanos(frame.time_ns),
            });
        };
        viso_screen_capture::start(source, options, Box::new(each))
    }
}

/// A track of pictures from the other side, from
/// [`Event::Video`](crate::Event::Video). Clones share it.
#[derive(Clone)]
pub struct RemoteVideo {
    pub(crate) video: backend::RemoteVideo,
}

impl std::fmt::Debug for RemoteVideo {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RemoteVideo")
            .field("size", &self.size())
            .finish_non_exhaustive()
    }
}

impl RemoteVideo {
    /// Whether it ended: the other side sends it no more, sends another
    /// track in its place, or the call is over.
    pub fn is_ended(&self) -> bool {
        self.video.is_ended()
    }

    /// Hands `show` the picture to show now, where it is not the one
    /// handed last; answers whether there was one. Pictures are decoded
    /// as they come and shown in step with the call's sound.
    pub fn frame(&self, show: impl FnOnce(VideoFrame<'_>)) -> bool {
        self.video.frame(show)
    }

    /// The size its pictures come at, once the first is decoded.
    pub fn size(&self) -> Option<(u32, u32)> {
        self.video.size()
    }

    /// What it received so far.
    pub fn stats(&self) -> VideoStats {
        self.video.stats()
    }

    /// The stream the other side puts it in, as its description names it
    /// (`a=msid`): tracks of one stream are of one source.
    pub fn stream_id(&self) -> &str {
        self.video.stream_id()
    }

    /// Its id in the other side's description.
    pub fn track_id(&self) -> &str {
        self.video.track_id()
    }

    /// Shows it in the framework's `video` views of `live:<name>`, for as
    /// long as the returned [`Showing`] is held. A view opened before waits
    /// for it; a track shown under the same name later, as the next call's
    /// is, takes its place.
    // Until the web carries pictures, a track there is never had.
    #[cfg_attr(
        all(target_arch = "wasm32", target_os = "unknown"),
        allow(unreachable_code, unused_variables)
    )]
    #[cfg(feature = "view")]
    pub fn show_as(&self, name: impl Into<String>) -> Showing {
        let video = self.video.clone();
        Showing {
            id: viso_media::provide_live(name, move || video.live()),
        }
    }
}

/// A remote track shown under a name, from [`RemoteVideo::show_as`];
/// dropped, its name shows it no longer, views already showing it keeping
/// its last picture.
#[cfg(feature = "view")]
#[must_use = "the track is shown under its name only while this is held"]
#[derive(Debug)]
pub struct Showing {
    id: viso_media::LiveId,
}

#[cfg(feature = "view")]
impl Drop for Showing {
    fn drop(&mut self) {
        viso_media::withdraw_live(self.id);
    }
}

/// What a video track did so far.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
#[non_exhaustive]
pub struct VideoStats {
    /// Pictures sent, or decoded.
    pub frames: u64,
    /// Pictures left out: for a local track, handed in faster than it
    /// sends; for a remote one, lost, or past a loss until a keyframe.
    pub dropped: u64,
    /// Keyframes asked for: by the other side of a local track, by this
    /// side of a remote one.
    pub keyframes_asked: u64,
    /// The size pictures go or come at now.
    pub width: u32,
    pub height: u32,
    /// Pictures a second, over the last second.
    pub frame_rate: f32,
    /// What a local track is encoded at now, in bits a second.
    pub bitrate: u32,
}
