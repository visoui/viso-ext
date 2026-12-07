//! Android: the NDK's `AMediaExtractor` feeding an `AMediaCodec` decoder in
//! buffer mode, asked for semi-planar 4:2:0 — NV12, or P010 for a 10-bit
//! stream. `createDecoderByType` takes the codec the platform ranks first,
//! its hardware one where it has one. An output buffer is held until the
//! next picture is asked for; a decoder writing planar 4:2:0 has it
//! interleaved into a buffer of this side's.
//!
//! A seek moves the extractor to the sync sample at or before the time
//! asked and flushes the codec; the caller drops what decodes before the
//! frame it wants.

use std::collections::VecDeque;
use std::ffi::{CStr, CString, c_char, c_int, c_void};
use std::os::unix::ffi::OsStrExt;
use std::path::Path;
use std::ptr;
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use crate::encode::{nal, obu};
use crate::{Codec, Engine, Nv12, Transfer, VideoError, VideoInfo, YuvMatrix};

#[repr(C)]
struct AMediaExtractor {
    _opaque: [u8; 0],
}
#[repr(C)]
struct AMediaCodec {
    _opaque: [u8; 0],
}
#[repr(C)]
struct AMediaFormat {
    _opaque: [u8; 0],
}

#[repr(C)]
#[derive(Default)]
struct AMediaCodecBufferInfo {
    offset: i32,
    size: i32,
    presentation_time_us: i64,
    flags: u32,
}

type MediaStatus = c_int;

const AMEDIA_OK: MediaStatus = 0;
const SEEK_PREVIOUS_SYNC: c_int = 0;
const BUFFER_FLAG_END_OF_STREAM: u32 = 4;
const INFO_TRY_AGAIN_LATER: isize = -1;
const INFO_OUTPUT_FORMAT_CHANGED: isize = -2;
const INFO_OUTPUT_BUFFERS_CHANGED: isize = -3;

/// `MediaCodecInfo.CodecCapabilities` color formats.
const COLOR_YUV420_PLANAR: i32 = 19;
const COLOR_YUV420_SEMI_PLANAR: i32 = 21;
const COLOR_YUV_P010: i32 = 54;
const COLOR_YUV420_FLEXIBLE: i32 = 0x7F42_0888;

/// `MediaFormat` color transfers and standards.
const TRANSFER_ST2084: i32 = 6;
const TRANSFER_HLG: i32 = 7;
const STANDARD_BT709: i32 = 1;
const STANDARD_BT601_PAL: i32 = 2;
const STANDARD_BT601_NTSC: i32 = 4;
const STANDARD_BT2020: i32 = 6;
const RANGE_FULL: i32 = 1;

/// The 10-bit profiles: HEVC Main 10 (plain, HDR10, HDR10+), VP9 profile 2
/// (plain, HDR, HDR10+), AV1 Main 10 (plain, HDR10, HDR10+).
const HEVC_10: [i32; 3] = [0x2, 0x1000, 0x2000];
const VP9_10: [i32; 3] = [0x4, 0x1000, 0x4000];
const AV1_10: [i32; 3] = [0x2, 0x1000, 0x2000];

/// How long one wait on the codec lasts, in microseconds, and how many
/// empty waits in a row mean it has stalled.
const WAIT_US: i64 = 10_000;
const STALLED_AFTER: u32 = 2_000;

#[link(name = "mediandk")]
unsafe extern "C" {
    fn AMediaExtractor_new() -> *mut AMediaExtractor;
    fn AMediaExtractor_delete(extractor: *mut AMediaExtractor) -> MediaStatus;
    fn AMediaExtractor_setDataSourceFd(
        extractor: *mut AMediaExtractor,
        fd: c_int,
        offset: i64,
        length: i64,
    ) -> MediaStatus;
    fn AMediaExtractor_getTrackCount(extractor: *mut AMediaExtractor) -> usize;
    fn AMediaExtractor_getTrackFormat(
        extractor: *mut AMediaExtractor,
        index: usize,
    ) -> *mut AMediaFormat;
    fn AMediaExtractor_selectTrack(extractor: *mut AMediaExtractor, index: usize) -> MediaStatus;
    fn AMediaExtractor_readSampleData(
        extractor: *mut AMediaExtractor,
        buffer: *mut u8,
        capacity: usize,
    ) -> isize;
    fn AMediaExtractor_getSampleTime(extractor: *mut AMediaExtractor) -> i64;
    fn AMediaExtractor_advance(extractor: *mut AMediaExtractor) -> bool;
    fn AMediaExtractor_seekTo(
        extractor: *mut AMediaExtractor,
        position_us: i64,
        mode: c_int,
    ) -> MediaStatus;

    fn AMediaFormat_delete(format: *mut AMediaFormat) -> MediaStatus;
    fn AMediaFormat_getString(
        format: *mut AMediaFormat,
        name: *const c_char,
        out: *mut *const c_char,
    ) -> bool;
    fn AMediaFormat_getInt32(format: *mut AMediaFormat, name: *const c_char, out: *mut i32)
    -> bool;
    fn AMediaFormat_getInt64(format: *mut AMediaFormat, name: *const c_char, out: *mut i64)
    -> bool;
    fn AMediaFormat_getFloat(format: *mut AMediaFormat, name: *const c_char, out: *mut f32)
    -> bool;
    fn AMediaFormat_setInt32(format: *mut AMediaFormat, name: *const c_char, value: i32);
    fn AMediaFormat_new() -> *mut AMediaFormat;
    fn AMediaFormat_setString(format: *mut AMediaFormat, name: *const c_char, value: *const c_char);
    fn AMediaFormat_setBuffer(
        format: *mut AMediaFormat,
        name: *const c_char,
        data: *const std::ffi::c_void,
        size: usize,
    );

    fn AMediaCodec_createDecoderByType(mime: *const c_char) -> *mut AMediaCodec;
    fn AMediaCodec_configure(
        codec: *mut AMediaCodec,
        format: *const AMediaFormat,
        surface: *mut std::ffi::c_void,
        crypto: *mut std::ffi::c_void,
        flags: u32,
    ) -> MediaStatus;
    fn AMediaCodec_start(codec: *mut AMediaCodec) -> MediaStatus;
    fn AMediaCodec_stop(codec: *mut AMediaCodec) -> MediaStatus;
    fn AMediaCodec_delete(codec: *mut AMediaCodec) -> MediaStatus;
    fn AMediaCodec_flush(codec: *mut AMediaCodec) -> MediaStatus;
    fn AMediaCodec_dequeueInputBuffer(codec: *mut AMediaCodec, timeout_us: i64) -> isize;
    fn AMediaCodec_getInputBuffer(
        codec: *mut AMediaCodec,
        index: usize,
        size: *mut usize,
    ) -> *mut u8;
    fn AMediaCodec_queueInputBuffer(
        codec: *mut AMediaCodec,
        index: usize,
        offset: i64,
        size: usize,
        time_us: u64,
        flags: u32,
    ) -> MediaStatus;
    fn AMediaCodec_dequeueOutputBuffer(
        codec: *mut AMediaCodec,
        info: *mut AMediaCodecBufferInfo,
        timeout_us: i64,
    ) -> isize;
    fn AMediaCodec_getOutputBuffer(
        codec: *mut AMediaCodec,
        index: usize,
        size: *mut usize,
    ) -> *mut u8;
    fn AMediaCodec_getOutputFormat(codec: *mut AMediaCodec) -> *mut AMediaFormat;
    fn AMediaCodec_releaseOutputBuffer(
        codec: *mut AMediaCodec,
        index: usize,
        render: bool,
    ) -> MediaStatus;
}

/// A format the decoder owns, deleted with it.
struct Format(*mut AMediaFormat);

impl Format {
    fn int(&self, key: &CStr) -> Option<i32> {
        let mut v = 0;
        // SAFETY: a read of a live format into a local.
        unsafe { AMediaFormat_getInt32(self.0, key.as_ptr(), &mut v) }.then_some(v)
    }

    fn long(&self, key: &CStr) -> Option<i64> {
        let mut v = 0;
        // SAFETY: a read of a live format into a local.
        unsafe { AMediaFormat_getInt64(self.0, key.as_ptr(), &mut v) }.then_some(v)
    }

    fn float(&self, key: &CStr) -> Option<f32> {
        let mut v = 0.0;
        // SAFETY: a read of a live format into a local.
        unsafe { AMediaFormat_getFloat(self.0, key.as_ptr(), &mut v) }.then_some(v)
    }

    fn text(&self, key: &CStr) -> Option<String> {
        let mut v = ptr::null();
        // SAFETY: the string is the format's, copied out before it changes.
        unsafe {
            (AMediaFormat_getString(self.0, key.as_ptr(), &mut v) && !v.is_null())
                .then(|| CStr::from_ptr(v).to_string_lossy().into_owned())
        }
    }
}

impl Drop for Format {
    fn drop(&mut self) {
        // SAFETY: the format was handed over owned, and is deleted once.
        unsafe { AMediaFormat_delete(self.0) };
    }
}

/// Where the decoder's output pictures lie.
#[derive(Debug, Clone, Copy)]
struct Layout {
    color: i32,
    stride: usize,
    rows: usize,
    left: usize,
    top: usize,
}

/// The picture handed out: an output buffer of the codec's, or this side's
/// interleaving of one.
enum Held {
    Output {
        index: usize,
        data: *const u8,
        len: usize,
    },
    Copied,
}

pub(crate) struct Decoder {
    /// The file's extractor; null for a stream, whose packets wait in
    /// `pending` for an input buffer.
    extractor: *mut AMediaExtractor,
    pending: VecDeque<(Vec<u8>, u64)>,
    codec: *mut AMediaCodec,
    fd: c_int,
    width: u32,
    height: u32,
    wide: bool,
    matrix: YuvMatrix,
    full_range: bool,
    transfer: Transfer,
    layout: Layout,
    /// A frame's length, which a seek starts that much early by.
    frame: Duration,
    input_done: bool,
    output_done: bool,
    held: Option<Held>,
    /// The interleaved planes of a planar picture.
    y: Vec<u8>,
    uv: Vec<u8>,
}

// SAFETY: the extractor and codec are used by one thread at a time, through
// `&mut self`; the NDK's media objects are not tied to the thread that made
// them.
unsafe impl Send for Decoder {}

fn failed(what: &str) -> VideoError {
    VideoError::Decode(format!("{what} failed"))
}

impl Decoder {
    pub(crate) fn open(path: &Path) -> Result<(Decoder, VideoInfo), VideoError> {
        crate::binder::start_pool();
        let name = CString::new(path.as_os_str().as_bytes())
            .map_err(|_| VideoError::Open("the path holds a NUL".into()))?;
        // SAFETY: a read-only open of a NUL-terminated path; the descriptor
        // is closed when the decoder drops, or here on failure.
        let fd = unsafe { libc::open(name.as_ptr(), libc::O_RDONLY | libc::O_CLOEXEC) };
        if fd < 0 {
            return Err(VideoError::Open(
                std::io::Error::last_os_error().to_string(),
            ));
        }
        // SAFETY: the extractor reads the whole open file.
        let extractor = unsafe { AMediaExtractor_new() };
        let mut decoder = Decoder {
            extractor,
            pending: VecDeque::new(),
            codec: ptr::null_mut(),
            fd,
            width: 0,
            height: 0,
            wide: false,
            matrix: YuvMatrix::Bt709,
            full_range: false,
            transfer: Transfer::Sdr,
            layout: Layout {
                color: COLOR_YUV420_SEMI_PLANAR,
                stride: 0,
                rows: 0,
                left: 0,
                top: 0,
            },
            frame: Duration::ZERO,
            input_done: false,
            output_done: false,
            held: None,
            y: Vec::new(),
            uv: Vec::new(),
        };
        if extractor.is_null() {
            return Err(VideoError::Unsupported);
        }
        let size = std::fs::metadata(path)
            .map_err(|e| VideoError::Open(e.to_string()))?
            .len() as i64;
        // SAFETY: the descriptor is open for reading, `size` bytes long.
        if unsafe { AMediaExtractor_setDataSourceFd(extractor, fd, 0, size) } != AMEDIA_OK {
            return Err(VideoError::Open(
                "the extractor could not read the file".into(),
            ));
        }
        // The first video track, and its format.
        // SAFETY: track formats are handed over owned.
        let (track, format, mime) = unsafe {
            (0..AMediaExtractor_getTrackCount(extractor))
                .find_map(|i| {
                    let format = Format(AMediaExtractor_getTrackFormat(extractor, i));
                    let mime = format.text(c"mime")?;
                    mime.starts_with("video/").then_some((i, format, mime))
                })
                .ok_or_else(|| {
                    VideoError::Open(format!("`{}` holds no video track", path.display()))
                })?
        };
        let codec = codec_of(&mime);
        decoder.width = format.int(c"width").unwrap_or(0).max(0) as u32;
        decoder.height = format.int(c"height").unwrap_or(0).max(0) as u32;
        let frame_rate = format
            .int(c"frame-rate")
            .map(f64::from)
            .or_else(|| format.float(c"frame-rate").map(f64::from))
            .unwrap_or(0.0);
        let duration = Duration::from_micros(format.long(c"durationUs").unwrap_or(0).max(0) as u64);
        decoder.transfer = match format.int(c"color-transfer") {
            Some(TRANSFER_ST2084) => Transfer::Pq,
            Some(TRANSFER_HLG) => Transfer::Hlg,
            _ => Transfer::Sdr,
        };
        decoder.matrix = match format.int(c"color-standard") {
            Some(STANDARD_BT709) => YuvMatrix::Bt709,
            Some(STANDARD_BT601_PAL | STANDARD_BT601_NTSC) => YuvMatrix::Bt601,
            Some(STANDARD_BT2020) => YuvMatrix::Bt2020,
            _ if decoder.height >= 720 => YuvMatrix::Bt709,
            _ => YuvMatrix::Bt601,
        };
        decoder.full_range = format.int(c"color-range") == Some(RANGE_FULL);
        let profile = format.int(c"profile");
        let ten = |profiles: [i32; 3]| profile.is_some_and(|p| profiles.contains(&p));
        decoder.wide = decoder.transfer.is_hdr()
            || match codec {
                Codec::Hevc => ten(HEVC_10),
                Codec::Vp9 => ten(VP9_10),
                Codec::Av1 => ten(AV1_10),
                _ => false,
            };
        let wanted = if decoder.wide {
            COLOR_YUV_P010
        } else {
            COLOR_YUV420_SEMI_PLANAR
        };
        let mime_c = CString::new(mime).map_err(|_| VideoError::Unsupported)?;
        // SAFETY: the track is selected; the decoder is made for its type,
        // configured with its format in buffer mode and started.
        unsafe {
            AMediaExtractor_selectTrack(extractor, track);
            AMediaFormat_setInt32(format.0, c"color-format".as_ptr(), wanted);
            let codec = AMediaCodec_createDecoderByType(mime_c.as_ptr());
            if codec.is_null() {
                return Err(VideoError::Unsupported);
            }
            decoder.codec = codec;
            if AMediaCodec_configure(codec, format.0, ptr::null_mut(), ptr::null_mut(), 0)
                != AMEDIA_OK
                || AMediaCodec_start(codec) != AMEDIA_OK
            {
                return Err(VideoError::Unsupported);
            }
        }
        let bytes = if decoder.wide { 2 } else { 1 };
        decoder.layout.stride = decoder.width as usize * bytes;
        decoder.layout.rows = decoder.height as usize;
        decoder.frame = if frame_rate > 0.0 {
            Duration::from_secs_f64(1.0 / frame_rate)
        } else {
            Duration::ZERO
        };
        let info = VideoInfo {
            width: decoder.width,
            height: decoder.height,
            frame_rate,
            duration,
            frames: VideoInfo::whole_frames(duration, frame_rate),
            codec,
            transfer: decoder.transfer,
            bit_depth: if decoder.wide { 10 } else { 8 },
        };
        Ok((decoder, info))
    }

    pub(crate) fn rewind(&mut self, to: Duration) -> Result<(), VideoError> {
        self.release();
        let at = to.saturating_sub(self.frame);
        // SAFETY: the extractor moves to the sync sample before `at`; the
        // codec drops what it holds, its output buffers all returned.
        unsafe {
            if AMediaExtractor_seekTo(self.extractor, at.as_micros() as i64, SEEK_PREVIOUS_SYNC)
                != AMEDIA_OK
            {
                return Err(failed("the extractor's seek"));
            }
            if AMediaCodec_flush(self.codec) != AMEDIA_OK {
                return Err(failed("the codec's flush"));
            }
        }
        self.input_done = false;
        self.output_done = false;
        Ok(())
    }

    pub(crate) fn advance(&mut self) -> Result<Option<Duration>, VideoError> {
        self.release();
        let mut idle = 0;
        while !self.output_done {
            match self.take(WAIT_US)? {
                Some(pts) => return Ok(Some(pts)),
                None => {
                    idle += 1;
                    if idle > STALLED_AFTER {
                        return Err(VideoError::Decode("the codec stalled".into()));
                    }
                }
            }
        }
        Ok(None)
    }

    /// Feeds the codec, then waits up to `wait_us` for a picture and holds
    /// it; `None` where none came (or the stream's end did).
    fn take(&mut self, wait_us: i64) -> Result<Option<Duration>, VideoError> {
        if !self.input_done {
            self.feed()?;
        }
        let mut info = AMediaCodecBufferInfo::default();
        // SAFETY: a wait for the codec's next output, into a local.
        let index = unsafe { AMediaCodec_dequeueOutputBuffer(self.codec, &mut info, wait_us) };
        if index == INFO_OUTPUT_FORMAT_CHANGED {
            self.read_layout();
            return Ok(None);
        }
        if index == INFO_TRY_AGAIN_LATER || index == INFO_OUTPUT_BUFFERS_CHANGED {
            return Ok(None);
        }
        if index < 0 {
            return Err(VideoError::Decode(format!(
                "the decoder failed: media status {index}"
            )));
        }
        {
            let index = index as usize;
            if info.flags & BUFFER_FLAG_END_OF_STREAM != 0 {
                self.output_done = true;
                if info.size <= 0 {
                    // SAFETY: the codec's buffer, returned once.
                    unsafe { AMediaCodec_releaseOutputBuffer(self.codec, index, false) };
                    return Ok(None);
                }
            }
            let mut len = 0;
            // SAFETY: the output buffer at `index` is the codec's until
            // released; the picture lies `info.offset` bytes in.
            let base = unsafe { AMediaCodec_getOutputBuffer(self.codec, index, &mut len) };
            if base.is_null() {
                // SAFETY: as above.
                unsafe { AMediaCodec_releaseOutputBuffer(self.codec, index, false) };
                return Err(failed("mapping an output buffer"));
            }
            let offset = (info.offset.max(0) as usize).min(len);
            let size = (info.size.max(0) as usize).min(len - offset);
            // SAFETY: `base + offset` is within the buffer, `size` bytes on.
            let data = unsafe { base.add(offset) };
            self.held = Some(Held::Output {
                index,
                data,
                len: size,
            });
            if self.layout.color == COLOR_YUV420_PLANAR {
                self.interleave();
            }
            Ok(Some(Duration::from_micros(
                info.presentation_time_us.max(0) as u64,
            )))
        }
    }

    /// Hands the codec the next sample, or the end of the stream, where it
    /// has an input buffer free.
    fn feed(&mut self) -> Result<(), VideoError> {
        if self.extractor.is_null() {
            return self.feed_pending();
        }
        // SAFETY: an input buffer the codec lends is filled with the
        // extractor's sample, at most its capacity, and queued back.
        unsafe {
            let index = AMediaCodec_dequeueInputBuffer(self.codec, 0);
            if index < 0 {
                return Ok(());
            }
            let index = index as usize;
            let mut capacity = 0;
            let buffer = AMediaCodec_getInputBuffer(self.codec, index, &mut capacity);
            if buffer.is_null() {
                return Err(failed("mapping an input buffer"));
            }
            let read = AMediaExtractor_readSampleData(self.extractor, buffer, capacity);
            if read < 0 {
                AMediaCodec_queueInputBuffer(self.codec, index, 0, 0, 0, BUFFER_FLAG_END_OF_STREAM);
                self.input_done = true;
                return Ok(());
            }
            let time = AMediaExtractor_getSampleTime(self.extractor).max(0) as u64;
            if AMediaCodec_queueInputBuffer(self.codec, index, 0, read as usize, time, 0)
                != AMEDIA_OK
            {
                return Err(failed("queueing a sample"));
            }
            AMediaExtractor_advance(self.extractor);
        }
        Ok(())
    }

    /// Hands the codec a stream's waiting packets, as many as it has input
    /// buffers free for.
    fn feed_pending(&mut self) -> Result<(), VideoError> {
        while let Some((bytes, time)) = self.pending.front() {
            // SAFETY: an input buffer the codec lends is filled with the
            // packet, which fits its capacity, and queued back.
            unsafe {
                let index = AMediaCodec_dequeueInputBuffer(self.codec, 0);
                if index == INFO_TRY_AGAIN_LATER {
                    return Ok(());
                }
                if index < 0 {
                    return Err(VideoError::Decode(format!(
                        "the decoder failed: media status {index}"
                    )));
                }
                let index = index as usize;
                let mut capacity = 0;
                let buffer = AMediaCodec_getInputBuffer(self.codec, index, &mut capacity);
                if buffer.is_null() || capacity < bytes.len() {
                    return Err(failed("filling an input buffer"));
                }
                ptr::copy_nonoverlapping(bytes.as_ptr(), buffer, bytes.len());
                if AMediaCodec_queueInputBuffer(self.codec, index, 0, bytes.len(), *time, 0)
                    != AMEDIA_OK
                {
                    return Err(failed("queueing a packet"));
                }
            }
            self.pending.pop_front();
        }
        Ok(())
    }

    /// Reads where the codec's pictures lie from its output format.
    fn read_layout(&mut self) {
        // SAFETY: the output format is handed over owned.
        let format = Format(unsafe { AMediaCodec_getOutputFormat(self.codec) });
        let bytes = if self.wide { 2 } else { 1 };
        if let Some(w) = format.int(c"width").filter(|&w| w > 0) {
            self.width = w as u32;
        }
        if let Some(h) = format.int(c"height").filter(|&h| h > 0) {
            self.height = h as u32;
        }
        let (left, top) = (
            format.int(c"crop-left").unwrap_or(0).max(0) as usize,
            format.int(c"crop-top").unwrap_or(0).max(0) as usize,
        );
        if let (Some(right), Some(bottom)) = (format.int(c"crop-right"), format.int(c"crop-bottom"))
        {
            self.width = (right as usize + 1).saturating_sub(left) as u32;
            self.height = (bottom as usize + 1).saturating_sub(top) as u32;
        }
        let color = format
            .int(c"color-format")
            .unwrap_or(COLOR_YUV420_SEMI_PLANAR);
        let stride = format
            .int(c"stride")
            .filter(|&s| s > 0)
            .map_or(self.width as usize * bytes, |s| s as usize);
        let rows = format
            .int(c"slice-height")
            .filter(|&r| r > 0)
            .map_or(top + self.height as usize, |r| r as usize);
        self.layout = Layout {
            color,
            stride,
            rows,
            left,
            top,
        };
    }

    /// Interleaves the held planar picture's chroma into this side's
    /// planes, and lets the codec's buffer go.
    fn interleave(&mut self) {
        let Some(Held::Output { index, data, len }) = self.held.take() else {
            return;
        };
        let l = self.layout;
        let (w, h) = (self.width as usize, self.height as usize);
        let (cw, ch) = (w.div_ceil(2), h.div_ceil(2));
        // SAFETY: the codec's buffer is alive until released below.
        let bytes = unsafe { std::slice::from_raw_parts(data, len) };
        let chroma_stride = l.stride.div_ceil(2);
        let u0 = l.stride * l.rows;
        let v0 = u0 + chroma_stride * l.rows.div_ceil(2);
        self.y.clear();
        self.uv.clear();
        for row in 0..h {
            let at = (l.top + row) * l.stride + l.left;
            self.y
                .extend_from_slice(bytes.get(at..at + w).unwrap_or(&[]));
        }
        for row in 0..ch {
            let at = (l.top / 2 + row) * chroma_stride + l.left / 2;
            for col in 0..cw {
                self.uv
                    .push(bytes.get(u0 + at + col).copied().unwrap_or(128));
                self.uv
                    .push(bytes.get(v0 + at + col).copied().unwrap_or(128));
            }
        }
        // SAFETY: the codec's buffer, returned once now it is copied.
        unsafe { AMediaCodec_releaseOutputBuffer(self.codec, index, false) };
        self.held = Some(Held::Copied);
    }

    pub(crate) fn picture(&self) -> Option<Nv12<'_>> {
        let (w, h) = (self.width, self.height);
        let picture = |y, y_stride, uv, uv_stride| Nv12 {
            width: w,
            height: h,
            y,
            y_stride,
            uv,
            uv_stride,
            matrix: self.matrix,
            full_range: self.full_range,
            left_chroma: true,
            wide: self.wide,
            transfer: self.transfer,
        };
        match self.held.as_ref()? {
            Held::Copied => Some(picture(
                &self.y[..],
                w as usize,
                &self.uv[..],
                w.div_ceil(2) as usize * 2,
            )),
            &Held::Output { data, len, .. } => {
                let l = self.layout;
                if !matches!(
                    l.color,
                    COLOR_YUV420_SEMI_PLANAR | COLOR_YUV420_FLEXIBLE | COLOR_YUV_P010
                ) {
                    return None;
                }
                let bytes_per = if self.wide { 2 } else { 1 };
                // SAFETY: the codec's buffer is held until released.
                let bytes = unsafe { std::slice::from_raw_parts(data, len) };
                let y0 = l.top * l.stride + l.left * bytes_per;
                let uv0 = l.rows * l.stride + (l.top / 2) * l.stride + l.left * bytes_per;
                let y = bytes.get(y0..)?;
                let uv = bytes.get(uv0..)?;
                let need =
                    |stride: usize, rows: usize| (rows - 1) * stride + w as usize * bytes_per;
                if h == 0
                    || y.len() < need(l.stride, h as usize)
                    || uv.len() < need(l.stride, h.div_ceil(2) as usize)
                {
                    return None;
                }
                Some(picture(y, l.stride, uv, l.stride))
            }
        }
    }

    /// Lets go of the picture held, returning the codec's buffer.
    fn release(&mut self) {
        if let Some(Held::Output { index, .. }) = self.held.take() {
            // SAFETY: the codec's buffer, returned once.
            unsafe { AMediaCodec_releaseOutputBuffer(self.codec, index, false) };
        }
    }
}

impl Drop for Decoder {
    fn drop(&mut self) {
        self.release();
        // SAFETY: the codec is stopped and deleted, the extractor deleted
        // and the file closed, each once.
        unsafe {
            if !self.codec.is_null() {
                AMediaCodec_stop(self.codec);
                AMediaCodec_delete(self.codec);
            }
            if !self.extractor.is_null() {
                AMediaExtractor_delete(self.extractor);
            }
            if self.fd >= 0 {
                libc::close(self.fd);
            }
        }
    }
}

fn codec_of(mime: &str) -> Codec {
    match mime {
        "video/avc" => Codec::H264,
        "video/hevc" => Codec::Hevc,
        "video/x-vnd.on2.vp8" => Codec::Vp8,
        "video/x-vnd.on2.vp9" => Codec::Vp9,
        "video/av01" => Codec::Av1,
        _ => Codec::Other,
    }
}

/// The MIME type of `codec`'s streams, of those a [`Stream`] decodes.
fn stream_mime(codec: Codec) -> Option<&'static CStr> {
    match codec {
        Codec::H264 => Some(c"video/avc"),
        Codec::Hevc => Some(c"video/hevc"),
        Codec::Av1 => Some(c"video/av01"),
        _ => None,
    }
}

/// A stream's packets fed to a decoder made for its codec and size, its
/// parameter sets handed over as the codec's configuration (AV1's sequence
/// header as its `av1C` record), pictures taken as they come, each at the
/// time its packet was pushed with.
pub(crate) struct Stream {
    decoder: Decoder,
    codec: Codec,
    /// The times of the packets pushed and not yet out, as given: the codec
    /// keeps whole microseconds.
    times: VecDeque<Duration>,
}

/// The most packet times kept for pictures not yet out: those of packets
/// the decoder never shows go after this many.
const TIMES_KEPT: usize = 64;

impl Stream {
    pub(crate) fn new(f: &super::stream::StreamFormat) -> Result<Stream, VideoError> {
        crate::binder::start_pool();
        let mime = stream_mime(f.codec).ok_or(VideoError::Unsupported)?;
        let wide = f.wide();
        let start = [0u8, 0, 0, 1];
        let annex = |units: &[&[u8]]| -> Vec<u8> {
            units
                .iter()
                .flat_map(|u| start.iter().chain(u.iter()))
                .copied()
                .collect()
        };
        // H.264's sets go in two buffers, HEVC's all in one; AV1's sequence
        // header in its record, or nowhere (the keyframe brings it) where
        // it does not parse.
        let csd: Vec<Vec<u8>> = match (&f.sets.vps, f.codec) {
            (_, Codec::Av1) => obu::av1_config(&f.sets.sps).into_iter().collect(),
            (Some(vps), Codec::Hevc) => vec![annex(&[vps, &f.sets.sps, &f.sets.pps])],
            _ => vec![annex(&[&f.sets.sps]), annex(&[&f.sets.pps])],
        };
        let mut decoder = Decoder {
            extractor: ptr::null_mut(),
            pending: VecDeque::new(),
            codec: ptr::null_mut(),
            fd: -1,
            width: f.width,
            height: f.height,
            wide,
            matrix: if wide {
                YuvMatrix::Bt2020
            } else {
                YuvMatrix::Bt709
            },
            full_range: false,
            transfer: f.transfer,
            layout: Layout {
                color: COLOR_YUV420_SEMI_PLANAR,
                stride: f.width as usize * if wide { 2 } else { 1 },
                rows: f.height as usize,
                left: 0,
                top: 0,
            },
            frame: Duration::ZERO,
            input_done: false,
            output_done: false,
            held: None,
            y: Vec::new(),
            uv: Vec::new(),
        };
        // SAFETY: a new format is filled in (its buffers copied into it),
        // and the decoder made for the type is configured with it in buffer
        // mode and started; the format is deleted after.
        unsafe {
            let format = Format(AMediaFormat_new());
            AMediaFormat_setString(format.0, c"mime".as_ptr(), mime.as_ptr());
            AMediaFormat_setInt32(format.0, c"width".as_ptr(), f.width as i32);
            AMediaFormat_setInt32(format.0, c"height".as_ptr(), f.height as i32);
            AMediaFormat_setInt32(
                format.0,
                c"color-format".as_ptr(),
                if wide {
                    COLOR_YUV_P010
                } else {
                    COLOR_YUV420_SEMI_PLANAR
                },
            );
            // As soon as each picture is decoded, not a few later.
            AMediaFormat_setInt32(format.0, c"low-latency".as_ptr(), 1);
            AMediaFormat_setInt32(format.0, c"priority".as_ptr(), 0);
            for (name, bytes) in [c"csd-0", c"csd-1"].iter().zip(&csd) {
                AMediaFormat_setBuffer(format.0, name.as_ptr(), bytes.as_ptr().cast(), bytes.len());
            }
            let codec = AMediaCodec_createDecoderByType(mime.as_ptr());
            if codec.is_null() {
                return Err(VideoError::Unsupported);
            }
            decoder.codec = codec;
            if AMediaCodec_configure(codec, format.0, ptr::null_mut(), ptr::null_mut(), 0)
                != AMEDIA_OK
                || AMediaCodec_start(codec) != AMEDIA_OK
            {
                return Err(VideoError::Unsupported);
            }
        }
        Ok(Stream {
            decoder,
            codec: f.codec,
            times: VecDeque::new(),
        })
    }

    /// Queues `packet` for the codec: an AV1 temporal unit as it is, H.264
    /// and HEVC units behind start codes.
    pub(crate) fn push(&mut self, packet: &crate::Packet) -> Result<(), VideoError> {
        let bytes = if self.codec == Codec::Av1 {
            packet.data.clone()
        } else {
            nal::annex_b(&packet.data, None)
        };
        self.decoder
            .pending
            .push_back((bytes, packet.pts.as_micros() as u64));
        if self.times.len() == TIMES_KEPT {
            self.times.pop_front();
        }
        self.times.push_back(packet.pts);
        self.decoder.feed_pending()
    }

    pub(crate) fn advance(&mut self, deadline: Instant) -> Result<Option<Duration>, VideoError> {
        self.decoder.release();
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            let wait = (left.as_micros() as i64).min(WAIT_US);
            if let Some(pts) = self.decoder.take(wait)? {
                return Ok(Some(self.time(pts)));
            }
            if Instant::now() >= deadline {
                return Ok(None);
            }
        }
    }

    /// The time of the packet whose picture came out at `coded` (in the
    /// codec's whole microseconds), as it was pushed; `coded` where none
    /// matches.
    fn time(&mut self, coded: Duration) -> Duration {
        let at = self
            .times
            .iter()
            .position(|t| t.as_micros() == coded.as_micros());
        at.and_then(|i| self.times.remove(i)).unwrap_or(coded)
    }

    pub(crate) fn picture(&self) -> Option<Nv12<'_>> {
        self.decoder.picture()
    }
}

/// Where this device decodes `codec`'s streams: on the decoder
/// `createDecoderByType` picks, as [`Stream::new`] does.
pub(crate) fn probe(codec: Codec) -> Option<Engine> {
    let mime = stream_mime(codec)?;
    crate::binder::start_pool();
    // SAFETY: the decoder is made for a NUL-terminated MIME type, asked its
    // name, and deleted once, never configured.
    unsafe {
        let made = AMediaCodec_createDecoderByType(mime.as_ptr());
        if made.is_null() {
            return None;
        }
        let engine = engine(made);
        AMediaCodec_delete(made);
        Some(engine)
    }
}

/// A symbol of the NDK's media library newer than the lowest API level
/// this side runs on, found at run time; null where the platform lacks it.
fn symbol(name: &CStr) -> *mut c_void {
    static LIBRARY: OnceLock<usize> = OnceLock::new();
    let library = *LIBRARY.get_or_init(|| {
        // SAFETY: the library this side links, opened again by a
        // NUL-terminated name and never closed.
        unsafe { libc::dlopen(c"libmediandk.so".as_ptr(), libc::RTLD_NOW) as usize }
    });
    if library == 0 {
        return ptr::null_mut();
    }
    // SAFETY: a lookup by a NUL-terminated name in the library held open.
    unsafe { libc::dlsym(library as *mut c_void, name.as_ptr()) }
}

/// The name of the component `codec` is (Android 9 on).
fn name(codec: *mut AMediaCodec) -> Option<CString> {
    type GetName = unsafe extern "C" fn(*mut AMediaCodec, *mut *mut c_char) -> MediaStatus;
    type ReleaseName = unsafe extern "C" fn(*mut AMediaCodec, *mut c_char);
    let (get, release) = (
        symbol(c"AMediaCodec_getName"),
        symbol(c"AMediaCodec_releaseName"),
    );
    if get.is_null() || release.is_null() {
        return None;
    }
    // SAFETY: the symbols have the C signatures of the platform's header;
    // the name the codec gives is copied, then handed back to it once.
    unsafe {
        let get = std::mem::transmute::<*mut c_void, GetName>(get);
        let release = std::mem::transmute::<*mut c_void, ReleaseName>(release);
        let mut name = ptr::null_mut();
        if get(codec, &mut name) != AMEDIA_OK || name.is_null() {
            return None;
        }
        let owned = CStr::from_ptr(name).to_owned();
        release(codec, name);
        Some(owned)
    }
}

/// Whether the codec named `name` is a software one by its name: the
/// platform's own, a vendor's marked so, or one named outside the vendors'
/// `OMX.` and `c2.` (ChromeOS's `arc.` codecs aside).
fn software_name(name: &str) -> bool {
    let name = name.to_ascii_lowercase();
    if name.starts_with("arc.") {
        return false;
    }
    ["omx.google.", "omx.ffmpeg.", "c2.android.", "c2.google."]
        .iter()
        .any(|p| name.starts_with(p))
        || (name.starts_with("omx.sec.") && name.contains(".sw."))
        || name == "omx.qcom.video.decoder.hevcswvdec"
        || !(name.starts_with("omx.") || name.starts_with("c2."))
}

/// Where `codec` works, as its name says; software where it cannot be
/// named (before Android 9).
fn engine(codec: *mut AMediaCodec) -> Engine {
    match name(codec) {
        Some(name) if !software_name(&name.to_string_lossy()) => Engine::Hardware,
        _ => Engine::Software,
    }
}
