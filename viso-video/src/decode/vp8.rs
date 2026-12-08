//! VP8, decoded in software the same on every platform: the codec browsers
//! send in when nothing else is asked for, which no platform decodes in
//! hardware everywhere. A frame is decoded when its picture is asked for,
//! its planes turned from I420 into NV12.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use viso_media::Transfer;
use vp8_decoder::{Decoder, Picture};

use crate::encode::nal::Sequence;
use crate::{Nv12, Packet, VideoError, YuvMatrix};

/// Where a keyframe's start code and size lie, past its frame tag.
const HEADER: std::ops::Range<usize> = 3..10;

/// Whether the frame `data` is a keyframe: its tag's lowest bit clear.
pub(crate) fn is_key(data: &[u8]) -> bool {
    data.first().is_some_and(|tag| tag & 1 == 0)
}

/// The start code and size the keyframe `data` begins with, where it is
/// one whose header parses.
pub(crate) fn keyframe_header(data: &[u8]) -> Option<Vec<u8>> {
    let info = vp8_decoder::frame_info(data).ok()?;
    info.keyframe.then(|| data[HEADER].to_vec())
}

/// The picture size a keyframe header (its start code, width and height)
/// states; `None` where it is not one.
pub(crate) fn sequence(header: &[u8]) -> Option<Sequence> {
    let [0x9d, 0x01, 0x2a, w0, w1, h0, h1] = *header else {
        return None;
    };
    // The top two bits of each are an upscaling the sender asks for on
    // display, not part of the size.
    let width = u32::from(u16::from_le_bytes([w0, w1]) & 0x3fff);
    let height = u32::from(u16::from_le_bytes([h0, h1]) & 0x3fff);
    (width > 0 && height > 0).then_some(Sequence {
        width,
        height,
        transfer: Transfer::Sdr,
    })
}

/// A VP8 stream's decoder.
pub(crate) struct Stream {
    /// Boxed: it holds its reference frames' state inline.
    decoder: Box<Decoder>,
    /// Frames pushed and not yet decoded, each with its time.
    queued: VecDeque<(Vec<u8>, Duration)>,
    /// Buffers of frames decoded, to queue the next in.
    spare: Vec<Vec<u8>>,
    /// The picture decoded last, as NV12 planes: luma rows `width` bytes
    /// apart, chroma rows twice the chroma width apart.
    width: u32,
    height: u32,
    y: Vec<u8>,
    uv: Vec<u8>,
    held: bool,
}

impl Stream {
    pub(crate) fn new() -> Stream {
        Stream {
            decoder: Box::default(),
            queued: VecDeque::new(),
            spare: Vec::new(),
            width: 0,
            height: 0,
            y: Vec::new(),
            uv: Vec::new(),
            held: false,
        }
    }

    /// Queues `packet`'s frame, refused where its header does not parse.
    pub(crate) fn push(&mut self, packet: &Packet) -> Result<(), VideoError> {
        vp8_decoder::frame_info(&packet.data).map_err(failed)?;
        let mut frame = self.spare.pop().unwrap_or_default();
        frame.clear();
        frame.extend_from_slice(&packet.data);
        self.queued.push_back((frame, packet.pts));
        Ok(())
    }

    /// Decodes queued frames until one shows a picture, which is held;
    /// frames that only update references show none. A frame that fails
    /// drops those queued after it, which depend on it.
    pub(crate) fn advance(&mut self, _deadline: Instant) -> Result<Option<Duration>, VideoError> {
        self.held = false;
        while let Some((frame, pts)) = self.queued.pop_front() {
            let decoded = self.decoder.decode(&frame);
            let shown = match decoded {
                Ok(Some(picture)) => {
                    (self.width, self.height) = (picture.width, picture.height);
                    nv12(&picture, &mut self.y, &mut self.uv);
                    true
                }
                Ok(None) => false,
                Err(error) => {
                    self.queued.clear();
                    return Err(failed(error));
                }
            };
            self.spare.push(frame);
            if shown {
                self.held = true;
                return Ok(Some(pts));
            }
        }
        Ok(None)
    }

    pub(crate) fn picture(&self) -> Option<Nv12<'_>> {
        self.held.then(|| Nv12 {
            width: self.width,
            height: self.height,
            y: &self.y,
            y_stride: self.width as usize,
            uv: &self.uv,
            uv_stride: self.width.div_ceil(2) as usize * 2,
            // RFC 6386's only colour space: BT.601, studio range, each
            // chroma sample midway between its luma pair.
            matrix: YuvMatrix::Bt601,
            full_range: false,
            left_chroma: false,
            wide: false,
            transfer: Transfer::Sdr,
        })
    }
}

fn failed(error: vp8_decoder::DecodeError) -> VideoError {
    VideoError::Decode(format!("VP8: {error}"))
}

/// `picture`'s planes as tight NV12: its luma rows, then its Cb and Cr
/// rows interleaved.
fn nv12(picture: &Picture<'_>, y: &mut Vec<u8>, uv: &mut Vec<u8>) {
    let (w, h) = (picture.width as usize, picture.height as usize);
    let cw = picture.chroma_width() as usize;
    let ch = picture.chroma_height() as usize;
    y.clear();
    y.reserve(w * h);
    for row in 0..h {
        y.extend_from_slice(&picture.y[row * picture.y_stride..][..w]);
    }
    uv.resize(cw * 2 * ch, 0);
    for (row, line) in uv.chunks_exact_mut(cw * 2).enumerate() {
        let at = row * picture.uv_stride;
        let (cb, cr) = (&picture.u[at..][..cw], &picture.v[at..][..cw]);
        for ((pair, &b), &r) in line.as_chunks_mut::<2>().0.iter_mut().zip(cb).zip(cr) {
            *pair = [b, r];
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_keyframe_header_states_the_size_without_its_scaling_bits() {
        let size = |w: u16, h: u16| {
            let mut header = vec![0x9d, 0x01, 0x2a];
            header.extend_from_slice(&w.to_le_bytes());
            header.extend_from_slice(&h.to_le_bytes());
            sequence(&header).map(|s| (s.width, s.height))
        };
        assert_eq!(size(640, 360), Some((640, 360)));
        assert_eq!(size(640 | 1 << 14, 360 | 3 << 14), Some((640, 360)));
        assert_eq!(size(0, 360), None);
        assert_eq!(sequence(&[0x9d, 0x01, 0x2b, 0, 1, 0, 1]), None);
        assert_eq!(sequence(&[0x9d, 0x01, 0x2a]), None);
    }

    #[test]
    fn odd_sizes_keep_every_chroma_sample() {
        // A 3×3 picture: 2×2 chroma, rows padded in the decoder's planes.
        let (ys, us, vs) = ([1u8; 4 * 3], [10, 11, 0, 12, 13, 0], [20, 21, 0, 22, 23, 0]);
        let picture = Picture {
            width: 3,
            height: 3,
            y: &ys,
            u: &us,
            v: &vs,
            y_stride: 4,
            uv_stride: 3,
        };
        let (mut y, mut uv) = (Vec::new(), Vec::new());
        nv12(&picture, &mut y, &mut uv);
        assert_eq!(y, [1; 9]);
        assert_eq!(uv, [10, 20, 11, 21, 12, 22, 13, 23]);
    }
}
