//! A video that stands in for a file in tests, and the pattern its pictures
//! carry.
//!
//! Each picture of the pattern is a gradient that moves with the frame,
//! under two rows of blocks across its top-left: the frame's index in
//! sixteen bits, then the same bits inverted. The blocks are large and
//! black or white, so they read back through lossy coding ([`counter`]),
//! and the inverted row tells a picture that carries no index from one
//! that does.

use std::time::Duration;

use crate::{Codec, Nv12, Transfer, VideoDecoder, VideoError, VideoInfo, YuvMatrix};

/// Bits of the index the blocks hold.
const BITS: u32 = 16;
/// Frames between sync frames: a seek decodes from the one before.
const SYNC_EVERY: u64 = 12;

/// Studio-range black and white luma, at 8 bits.
const BLACK: u8 = 16;
const WHITE: u8 = 235;

/// The side of one counter block in a picture `width` wide: twenty fit
/// across, and it stays even so chroma covers it whole.
fn block(width: u32) -> u32 {
    ((width / 20) & !1).max(2)
}

/// The 8-bit luma and chroma of the pattern at `x`, `y` in frame `n` of a
/// `width` × `height` picture; chroma is taken at even `x` and `y`.
fn sample(x: u32, y: u32, n: u32, width: u32, height: u32) -> (u8, u8, u8) {
    let s = block(width);
    if y < 2 * s && x < BITS * s {
        let bit = (n >> (x / s)) & 1;
        let on = if y < s { bit == 1 } else { bit == 0 };
        return (if on { WHITE } else { BLACK }, 128, 128);
    }
    let w = width.max(1);
    let moved = (x + 4 * n) % w;
    let luma = BLACK as u32 + moved * 219 / w;
    let cb = 128 + (y * 64 / height.max(1)) as i32 - 32;
    let cr = 128 + (moved * 64 / w) as i32 - 32;
    (luma as u8, cb as u8, cr as u8)
}

/// Writes frame `n` of the pattern, `width` × `height`, as tight 4:2:0
/// planes: luma into `y` and interleaved chroma into `uv`, one byte a
/// sample, or two little-endian with the value in the high bits (P010)
/// where `wide`. Odd sizes round the chroma plane up.
pub fn planes(n: u32, width: u32, height: u32, wide: bool, y: &mut Vec<u8>, uv: &mut Vec<u8>) {
    let bytes = if wide { 2 } else { 1 };
    let (w, h) = (width as usize, height as usize);
    let (cw, ch) = (w.div_ceil(2), h.div_ceil(2));
    y.clear();
    y.resize(w * h * bytes, 0);
    uv.clear();
    uv.resize(cw * 2 * ch * bytes, 0);
    let put = |plane: &mut [u8], at: usize, v: u8| {
        if wide {
            plane[at * 2..at * 2 + 2].copy_from_slice(&(u16::from(v) << 8).to_le_bytes());
        } else {
            plane[at] = v;
        }
    };
    for row in 0..height {
        for col in 0..width {
            let (l, cb, cr) = sample(col, row, n, width, height);
            put(y, row as usize * w + col as usize, l);
            if row % 2 == 0 && col % 2 == 0 {
                let at = (row as usize / 2) * cw * 2 + col as usize;
                put(uv, at, cb);
                put(uv, at + 1, cr);
            }
        }
    }
}

/// The pattern's frame `n` as [`Nv12`] planes over `y` and `uv`, as
/// [`planes`] writes them, in studio-range BT.709 (BT.2020 when HDR).
pub fn picture<'a>(
    width: u32,
    height: u32,
    wide: bool,
    transfer: Transfer,
    y: &'a [u8],
    uv: &'a [u8],
) -> Nv12<'a> {
    let bytes = if wide { 2 } else { 1 };
    Nv12 {
        width,
        height,
        y,
        y_stride: width as usize * bytes,
        uv,
        uv_stride: width.div_ceil(2) as usize * 2 * bytes,
        matrix: if transfer.is_hdr() {
            YuvMatrix::Bt2020
        } else {
            YuvMatrix::Bt709
        },
        full_range: false,
        left_chroma: true,
        wide,
        transfer,
    }
}

/// Writes frame `n` of the pattern into `out` as opaque RGBA rows, the
/// colors its planes stand for in BT.709.
pub fn rgba(n: u32, width: u32, height: u32, out: &mut Vec<u8>) {
    let (mut y, mut uv) = (Vec::new(), Vec::new());
    planes(n, width, height, false, &mut y, &mut uv);
    let nv12 = picture(width, height, false, Transfer::Sdr, &y, &uv);
    viso_media::Frame::nv12(nv12, Duration::ZERO).convert_rgba(out);
}

/// The frame index `picture`'s counter blocks hold, or `None` where they
/// hold none: a block neither dark nor light, or a bit and its inverse
/// alike.
pub fn counter(picture: &Nv12<'_>) -> Option<u32> {
    let s = block(picture.width);
    if picture.width < BITS * s || picture.height < 2 * s {
        return None;
    }
    let luma = |x: u32, y: u32| -> u32 {
        let at = y as usize * picture.y_stride;
        if picture.wide {
            let at = at + x as usize * 2;
            u32::from(picture.y[at + 1])
        } else {
            u32::from(picture.y[at + x as usize])
        }
    };
    // The mean of each block's middle half, away from coding's ringing at
    // its edges.
    let mean = |bx: u32, by: u32| -> u32 {
        let (x0, y0) = (bx * s + s / 4, by * s + s / 4);
        let side = (s / 2).max(1);
        let mut sum = 0;
        for y in y0..y0 + side {
            for x in x0..x0 + side {
                sum += luma(x, y);
            }
        }
        sum / (side * side)
    };
    let mid = (u32::from(BLACK) + u32::from(WHITE)) / 2;
    let mut n = 0;
    for bit in 0..BITS {
        let (on, off) = (mean(bit, 0), mean(bit, 1));
        let (on, off) = (on > mid, off > mid);
        if on == off {
            return None;
        }
        n |= u32::from(on) << bit;
    }
    Some(n)
}

/// What a mock video is.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MockVideo {
    pub width: u32,
    pub height: u32,
    /// How many frames it holds.
    pub frames: u64,
    pub frame_rate: f64,
    /// 10-bit samples, handed out as P010.
    pub wide: bool,
    pub transfer: Transfer,
}

impl Default for MockVideo {
    fn default() -> Self {
        MockVideo {
            width: 320,
            height: 240,
            frames: 60,
            frame_rate: 30.0,
            wide: false,
            transfer: Transfer::Sdr,
        }
    }
}

/// A decoder of `video`'s frames, each frame [`planes`] paints, a sync
/// frame every twelve.
pub fn decoder(video: MockVideo) -> VideoDecoder {
    let duration = Duration::from_secs_f64(video.frames as f64 / video.frame_rate.max(1e-9));
    let info = VideoInfo {
        width: video.width,
        height: video.height,
        frame_rate: video.frame_rate,
        duration,
        frames: Some(video.frames),
        codec: Codec::Other,
        transfer: video.transfer,
        bit_depth: if video.wide { 10 } else { 8 },
    };
    VideoDecoder::mock(
        Decoder {
            video,
            next: 0,
            held: None,
            y: Vec::new(),
            uv: Vec::new(),
        },
        info,
    )
}

/// The mock's backend: frames painted as they are asked for.
pub(crate) struct Decoder {
    video: MockVideo,
    /// The index of the next frame to paint.
    next: u64,
    held: Option<u64>,
    y: Vec<u8>,
    uv: Vec<u8>,
}

impl Decoder {
    fn time(&self, n: u64) -> Duration {
        Duration::from_secs_f64(n as f64 / self.video.frame_rate)
    }

    pub(crate) fn rewind(&mut self, to: Duration) -> Result<(), VideoError> {
        let n = (to.as_secs_f64() * self.video.frame_rate).floor() as u64;
        self.next = n.min(self.video.frames) / SYNC_EVERY * SYNC_EVERY;
        self.held = None;
        Ok(())
    }

    pub(crate) fn advance(&mut self) -> Result<Option<Duration>, VideoError> {
        if self.next >= self.video.frames {
            self.held = None;
            return Ok(None);
        }
        let n = self.next;
        self.next += 1;
        let v = self.video;
        planes(
            n as u32,
            v.width,
            v.height,
            v.wide,
            &mut self.y,
            &mut self.uv,
        );
        self.held = Some(n);
        Ok(Some(self.time(n)))
    }

    pub(crate) fn picture(&self) -> Option<Nv12<'_>> {
        self.held?;
        let v = &self.video;
        Some(picture(
            v.width, v.height, v.wide, v.transfer, &self.y, &self.uv,
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Seek;

    #[test]
    fn the_counter_reads_back_each_index_at_either_depth() {
        let (mut y, mut uv) = (Vec::new(), Vec::new());
        for wide in [false, true] {
            for n in [0, 1, 37, 0x5a5a, 65535] {
                planes(n, 320, 240, wide, &mut y, &mut uv);
                let p = picture(320, 240, wide, Transfer::Sdr, &y, &uv);
                assert_eq!(counter(&p), Some(n), "wide {wide}");
            }
        }
        // A picture without blocks holds no index.
        let flat = vec![128u8; 320 * 240];
        let p = picture(320, 240, false, Transfer::Sdr, &flat, &uv);
        assert_eq!(counter(&p), None);
    }

    #[test]
    fn a_mock_decodes_in_order_and_seeks_to_the_exact_frame() {
        let mut video = decoder(MockVideo::default());
        assert_eq!(video.info().frames, Some(60));
        let mut n = 0;
        while let Some(frame) = video.next_frame().unwrap() {
            assert_eq!(counter(&frame.picture), Some(n));
            assert_eq!(frame.pts, Duration::from_secs_f64(f64::from(n) / 30.0));
            n += 1;
        }
        assert_eq!(n, 60);
        video.seek(Seek::Frame(37)).unwrap();
        let frame = video.next_frame().unwrap().unwrap();
        assert_eq!(counter(&frame.picture), Some(37));
        video.seek(Duration::from_millis(1250)).unwrap();
        let frame = video.next_frame().unwrap().unwrap();
        assert_eq!(counter(&frame.picture), Some(37));
        video.seek(Seek::Frame(60)).unwrap();
        assert!(video.next_frame().unwrap().is_none());
    }

    #[test]
    fn rgba_of_the_pattern_keeps_its_counter() {
        let mut out = Vec::new();
        rgba(41, 320, 240, &mut out);
        assert_eq!(out.len(), 320 * 240 * 4);
        let s = block(320) as usize;
        let at = |x: usize, y: usize| out[(y * 320 + x) * 4];
        // Bit 0 of 41 is set: white above, black below.
        assert!(at(s / 2, s / 2) > 200 && at(s / 2, s + s / 2) < 50);
        // Bit 1 is clear.
        assert!(at(s + s / 2, s / 2) < 50);
    }
}
