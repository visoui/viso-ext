//! The decoder: the platform's backend, or the mock, behind one frame-exact
//! reader.
//!
//! Each backend answers four calls: `open`, `rewind` (the next picture
//! comes from the sync frame at or before a time, or earlier), `advance`
//! (decode the next picture in presentation order and hold it) and
//! `picture` (the held one's planes). Landing on the exact frame — dropping
//! what decodes before it — is done here, once for all of them.

use std::path::Path;
use std::time::Duration;

use crate::{Nv12, VideoError, VideoInfo, mock};

mod stream;
pub(crate) mod vp8;
pub use stream::{StreamDecoder, StreamFormat};

// The stream decoder: VideoToolbox's session on Apple's platforms, the
// file decoder's backend elsewhere.
#[cfg(target_vendor = "apple")]
mod videotoolbox;
#[cfg(not(target_vendor = "apple"))]
use os as stream_os;
#[cfg(target_vendor = "apple")]
use videotoolbox as stream_os;

pub(crate) use stream_os::probe;

#[cfg(target_vendor = "apple")]
mod apple;
#[cfg(target_vendor = "apple")]
use apple as os;

#[cfg(target_os = "linux")]
mod gstreamer;
#[cfg(target_os = "linux")]
use gstreamer as os;

#[cfg(windows)]
pub(crate) mod windows;
#[cfg(windows)]
use self::windows as os;

#[cfg(target_os = "android")]
mod android;
#[cfg(target_os = "android")]
use android as os;

#[cfg(not(any(
    target_vendor = "apple",
    target_os = "linux",
    windows,
    target_os = "android"
)))]
mod unsupported;
#[cfg(not(any(
    target_vendor = "apple",
    target_os = "linux",
    windows,
    target_os = "android"
)))]
use unsupported as os;

/// Where to land: a time, or a frame by its index from the first.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Seek {
    /// The frame on screen at this time: the last that starts at or before
    /// it.
    Time(Duration),
    /// The frame at this index, `0` the first, its time the index over the
    /// stream's frame rate.
    Frame(u64),
}

impl From<Duration> for Seek {
    fn from(time: Duration) -> Self {
        Seek::Time(time)
    }
}

impl From<u64> for Seek {
    fn from(index: u64) -> Self {
        Seek::Frame(index)
    }
}

/// One decoded picture, valid until the decoder is next asked for one.
#[derive(Debug, Clone, Copy)]
pub struct DecodedFrame<'a> {
    /// When it is presented, from the start of the stream.
    pub pts: Duration,
    /// Its planes where the decoder wrote them: NV12, or P010 (`wide`) for
    /// a 10-bit stream.
    pub picture: Nv12<'a>,
}

impl DecodedFrame<'_> {
    /// Writes the picture into `out` as opaque RGBA rows, `width * 4` bytes
    /// each, HDR tone-mapped to SDR; `false` if its planes are too short.
    pub fn to_rgba(&self, out: &mut Vec<u8>) -> bool {
        viso_media::Frame::nv12(self.picture, self.pts).convert_rgba(out)
    }
}

/// The backend a decoder reads through.
enum Backend {
    Mock(mock::Decoder),
    Os(os::Decoder),
}

macro_rules! each {
    ($backend:expr, $d:ident => $body:expr) => {
        match $backend {
            Backend::Mock($d) => $body,
            Backend::Os($d) => $body,
        }
    };
}

/// What is dropped after a seek, until the frame asked for comes.
#[derive(Debug, Clone, Copy)]
enum Wanted {
    /// The frame whose time is nearest this: frames starting more than half
    /// a frame before it are dropped.
    Nearest(Duration),
    /// The frame on screen at this time: frames ending at or before it are
    /// dropped.
    Showing(Duration),
}

/// A video file's decoder, handing out its frames in presentation order.
pub struct VideoDecoder {
    backend: Backend,
    info: VideoInfo,
    wanted: Option<Wanted>,
}

impl std::fmt::Debug for VideoDecoder {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("VideoDecoder")
            .field("info", &self.info)
            .finish_non_exhaustive()
    }
}

impl VideoDecoder {
    /// Opens the video file at `path`, positioned at its first frame.
    pub fn open(path: impl AsRef<Path>) -> Result<VideoDecoder, VideoError> {
        let path = path.as_ref();
        if !path.exists() {
            return Err(VideoError::Open(format!(
                "`{}` does not exist",
                path.display()
            )));
        }
        let (decoder, info) = os::Decoder::open(path)?;
        Ok(VideoDecoder::new(Backend::Os(decoder), info))
    }

    pub(crate) fn mock(decoder: mock::Decoder, info: VideoInfo) -> VideoDecoder {
        VideoDecoder::new(Backend::Mock(decoder), info)
    }

    fn new(backend: Backend, info: VideoInfo) -> VideoDecoder {
        VideoDecoder {
            backend,
            info,
            wanted: None,
        }
    }

    /// What the file holds.
    pub fn info(&self) -> &VideoInfo {
        &self.info
    }

    /// Positions the decoder so the next frame is the one `to` names: the
    /// frame on screen at a time, or the frame at an index. Past the end,
    /// the next frame is none.
    pub fn seek(&mut self, to: impl Into<Seek>) -> Result<(), VideoError> {
        let dur = self.info.frame_duration();
        let wanted = match to.into() {
            Seek::Time(t) => Wanted::Showing(t),
            Seek::Frame(n) => {
                if dur.is_zero() {
                    return Err(VideoError::Decode(
                        "the stream states no frame rate to count frames by".into(),
                    ));
                }
                Wanted::Nearest(Duration::from_secs_f64(n as f64 / self.info.frame_rate))
            }
        };
        let at = match wanted {
            Wanted::Nearest(t) | Wanted::Showing(t) => t,
        };
        each!(&mut self.backend, d => d.rewind(at))?;
        self.wanted = Some(wanted);
        Ok(())
    }

    /// The next frame in presentation order, or `None` at the end.
    pub fn next_frame(&mut self) -> Result<Option<DecodedFrame<'_>>, VideoError> {
        let dur = self.info.frame_duration();
        loop {
            let Some(pts) = each!(&mut self.backend, d => d.advance())? else {
                self.wanted = None;
                return Ok(None);
            };
            if let Some(wanted) = self.wanted {
                if !keeps(wanted, pts, dur) {
                    continue;
                }
                self.wanted = None;
            }
            let picture = each!(&self.backend, d => d.picture()).ok_or_else(|| {
                VideoError::Decode("the decoder held no picture it could map".into())
            })?;
            return Ok(Some(DecodedFrame { pts, picture }));
        }
    }
}

/// Whether a frame at `pts`, each `dur` long, is the one `wanted` or after
/// it.
fn keeps(wanted: Wanted, pts: Duration, dur: Duration) -> bool {
    match wanted {
        Wanted::Nearest(t) => pts + dur / 2 > t,
        Wanted::Showing(t) => {
            // Timestamps rounded to the container's timescale end a hair
            // either side of the next frame's start.
            let slack = (dur / 8).min(Duration::from_millis(1));
            pts + dur > t + slack || (dur.is_zero() && pts >= t)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_seek_keeps_the_frame_it_names_and_drops_those_before() {
        let dur = Duration::from_secs_f64(1.0 / 30.0);
        let at = |n: u32| Duration::from_secs_f64(f64::from(n) / 30.0);
        let first = |w: Wanted| (0..60).find(|&n| keeps(w, at(n), dur)).unwrap();
        assert_eq!(first(Wanted::Nearest(at(37))), 37);
        // A time between frames shows the earlier.
        assert_eq!(first(Wanted::Showing(Duration::from_secs_f64(1.25))), 37);
        assert_eq!(first(Wanted::Showing(at(37))), 37);
        assert_eq!(
            first(Wanted::Showing(at(37) - Duration::from_millis(2))),
            36
        );
        assert_eq!(first(Wanted::Nearest(Duration::ZERO)), 0);
    }
}
