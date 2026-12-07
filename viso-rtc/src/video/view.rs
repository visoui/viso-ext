//! A remote track as the framework's `video` view plays it: a live source
//! that hands each picture as it is due, the decoded planes lent, not
//! copied.

use std::sync::Arc;
use std::time::Duration;

use viso_media::{Frame, LiveSource, Nv12, Transfer, VideoEvent, VideoInfo, YuvMatrix};

use super::Matrix;
use super::receive::{Picture, ReceiveShared};

/// One view's watch on a remote track.
struct Watch {
    shared: Arc<ReceiveShared>,
    /// The pictures shown so far, as the track counts them.
    seen: u64,
    /// The picture to show next, and the one shown, held while the view
    /// uses it.
    next: Option<Picture>,
    held: Option<Picture>,
    /// The size last told.
    size: Option<(u32, u32)>,
    playing: bool,
}

/// A source of the track `shared`'s pictures, for a view.
pub(crate) fn watch(shared: Arc<ReceiveShared>) -> Box<dyn LiveSource> {
    Box::new(Watch {
        shared,
        seen: 0,
        next: None,
        held: None,
        size: None,
        playing: false,
    })
}

impl LiveSource for Watch {
    fn poll(&mut self) -> Option<VideoEvent> {
        if self.next.is_none() {
            self.next = self.shared.latest(&mut self.seen);
        }
        // Ready on the first picture, and again as the size changes.
        let planes = &self.next.as_ref()?.planes;
        let size = (planes.width, planes.height);
        if self.size == Some(size) {
            return None;
        }
        self.size = Some(size);
        Some(VideoEvent::Ready(VideoInfo {
            width: size.0,
            height: size.1,
            duration: None,
            frame_rate: None,
            audio: false,
            seekable: false,
            facing: None,
        }))
    }

    fn frame(&mut self) -> Option<Frame<'_>> {
        if !self.playing || self.size.is_none() {
            return None;
        }
        let next = self
            .next
            .take()
            .or_else(|| self.shared.latest(&mut self.seen))?;
        let picture = self.held.insert(next);
        let planes = &picture.planes;
        let nv12 = Nv12 {
            width: planes.width,
            height: planes.height,
            y: &planes.y,
            y_stride: planes.width as usize,
            uv: &planes.uv,
            uv_stride: planes.width as usize,
            matrix: match picture.matrix {
                Matrix::Bt601 => YuvMatrix::Bt601,
                Matrix::Bt709 => YuvMatrix::Bt709,
                Matrix::Bt2020 => YuvMatrix::Bt2020,
            },
            full_range: picture.full_range,
            // H.264 sites chroma with the left sample of its pair.
            left_chroma: true,
            wide: false,
            transfer: Transfer::Sdr,
        };
        Some(Frame::nv12(nv12, Duration::ZERO))
    }

    fn play(&mut self) {
        self.playing = true;
    }

    fn pause(&mut self) {
        self.playing = false;
    }

    fn is_playing(&self) -> bool {
        self.playing
    }
}
