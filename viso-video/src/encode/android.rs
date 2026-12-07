//! Android: an NDK `AMediaCodec` encoder in buffer mode, the one the
//! platform ranks first for the codec (its hardware one where it has one),
//! fed semi-planar 4:2:0 — NV12, or P010 for a 10-bit stream — and drained
//! of an Annex B stream whose configuration buffer holds the parameter
//! sets. BGRA pictures are converted to NV12 on this side first. The
//! bitrate changes on the running codec (`video-bitrate`); its frame rate
//! is fixed when it starts, its rate control following the pictures'
//! times.

use std::collections::VecDeque;
use std::ffi::{CStr, c_char, c_int, c_void};
use std::ptr;
use std::time::{Duration, Instant};

use viso_media::Transfer;

use super::nal::{self, ParameterSets};
use super::{EncoderConfig, H264Profile, Packet, Picture};
use crate::{Codec, VideoError};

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
const CONFIGURE_FLAG_ENCODE: u32 = 1;
const BUFFER_FLAG_KEY_FRAME: u32 = 1;
const BUFFER_FLAG_CODEC_CONFIG: u32 = 2;
const BUFFER_FLAG_END_OF_STREAM: u32 = 4;
const INFO_TRY_AGAIN_LATER: isize = -1;
/// The output's format or buffers changed: nothing to take.
const INFO_OUTPUT_FORMAT_CHANGED: isize = -2;
const INFO_OUTPUT_BUFFERS_CHANGED: isize = -3;

/// `MediaCodecInfo.CodecCapabilities` color formats.
const COLOR_YUV420_SEMI_PLANAR: i32 = 21;
const COLOR_YUV_P010: i32 = 54;

/// `MediaFormat` color transfers, standards and ranges.
const TRANSFER_SDR_VIDEO: i32 = 3;
const TRANSFER_ST2084: i32 = 6;
const TRANSFER_HLG: i32 = 7;
const STANDARD_BT709: i32 = 1;
const STANDARD_BT2020: i32 = 6;
const RANGE_LIMITED: i32 = 2;

/// `MediaCodecInfo.CodecProfileLevel`: H.264 Constrained Baseline,
/// Baseline, Main and High, HEVC Main, Main 10 and Main 10 HDR10.
const AVC_CONSTRAINED_BASELINE: i32 = 0x10000;
const AVC_BASELINE: i32 = 0x01;
const AVC_MAIN: i32 = 0x02;
const AVC_HIGH: i32 = 0x08;
const HEVC_MAIN: i32 = 0x1;
const HEVC_MAIN_10: i32 = 0x2;
const HEVC_MAIN_10_HDR10: i32 = 0x1000;

/// `MediaCodecInfo.EncoderCapabilities` bitrate modes.
const BITRATE_VBR: i32 = 1;
const BITRATE_CBR: i32 = 2;

/// How long one wait for an input buffer lasts, in microseconds, and the
/// longest a push or a flush waits in all.
const WAIT_US: i64 = 5_000;
const STALLED: Duration = Duration::from_secs(5);

#[link(name = "mediandk")]
unsafe extern "C" {
    fn AMediaFormat_new() -> *mut AMediaFormat;
    fn AMediaFormat_delete(format: *mut AMediaFormat) -> MediaStatus;
    fn AMediaFormat_setString(format: *mut AMediaFormat, name: *const c_char, value: *const c_char);
    fn AMediaFormat_setInt32(format: *mut AMediaFormat, name: *const c_char, value: i32);
    fn AMediaFormat_setFloat(format: *mut AMediaFormat, name: *const c_char, value: f32);
    fn AMediaCodec_createEncoderByType(mime: *const c_char) -> *mut AMediaCodec;
    fn AMediaCodec_configure(
        codec: *mut AMediaCodec,
        format: *const AMediaFormat,
        surface: *mut c_void,
        crypto: *mut c_void,
        flags: u32,
    ) -> MediaStatus;
    fn AMediaCodec_start(codec: *mut AMediaCodec) -> MediaStatus;
    fn AMediaCodec_stop(codec: *mut AMediaCodec) -> MediaStatus;
    fn AMediaCodec_delete(codec: *mut AMediaCodec) -> MediaStatus;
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
    fn AMediaCodec_releaseOutputBuffer(
        codec: *mut AMediaCodec,
        index: usize,
        render: bool,
    ) -> MediaStatus;
    fn AMediaCodec_setParameters(
        codec: *mut AMediaCodec,
        params: *const AMediaFormat,
    ) -> MediaStatus;
}

/// The lowest level (as `MediaCodecInfo.CodecProfileLevel` numbers it),
/// 3.1 at least so a bitrate raised later still fits, whose limits hold
/// `c`'s picture size, pictures a second and bitrate; the highest where
/// none does.
fn level(c: &EncoderConfig) -> i32 {
    let (w, h, fps) = (f64::from(c.width), f64::from(c.height), c.frame_rate);
    let kbps = f64::from(c.bitrate) / 1000.0;
    if c.codec == Codec::Hevc {
        // Main tier, 3.1 up: luma samples a picture and a second, kbit/s.
        const LEVELS: [(i32, f64, f64, f64); 9] = [
            (0x100, 983_040.0, 33_177_600.0, 10_000.0),
            (0x400, 2_228_224.0, 66_846_720.0, 12_000.0),
            (0x1000, 2_228_224.0, 133_693_440.0, 20_000.0),
            (0x4000, 8_912_896.0, 267_386_880.0, 25_000.0),
            (0x10000, 8_912_896.0, 534_773_760.0, 40_000.0),
            (0x40000, 8_912_896.0, 1_069_547_520.0, 60_000.0),
            (0x100000, 35_651_584.0, 1_069_547_520.0, 60_000.0),
            (0x400000, 35_651_584.0, 2_139_095_040.0, 120_000.0),
            (0x1000000, 35_651_584.0, 4_278_190_080.0, 240_000.0),
        ];
        let samples = w * h;
        return LEVELS
            .iter()
            .find(|l| samples <= l.1 && samples * fps <= l.2 && kbps <= l.3)
            .map_or(LEVELS[8].0, |l| l.0);
    }
    // 3.1 up: macroblocks a second and a picture, kbit/s (High allows a
    // quarter more).
    const LEVELS: [(i32, f64, f64, f64); 11] = [
        (0x200, 108_000.0, 3_600.0, 14_000.0),
        (0x400, 216_000.0, 5_120.0, 20_000.0),
        (0x800, 245_760.0, 8_192.0, 20_000.0),
        (0x1000, 245_760.0, 8_192.0, 50_000.0),
        (0x2000, 522_240.0, 8_704.0, 50_000.0),
        (0x4000, 589_824.0, 22_080.0, 135_000.0),
        (0x8000, 983_040.0, 36_864.0, 240_000.0),
        (0x10000, 2_073_600.0, 36_864.0, 240_000.0),
        (0x20000, 4_177_920.0, 139_264.0, 240_000.0),
        (0x40000, 8_355_840.0, 139_264.0, 480_000.0),
        (0x80000, 16_711_680.0, 139_264.0, 800_000.0),
    ];
    let mbs = (w / 16.0).ceil() * (h / 16.0).ceil();
    let factor = if c.profile == H264Profile::High {
        1.25
    } else {
        1.0
    };
    LEVELS
        .iter()
        .find(|l| mbs * fps <= l.1 && mbs <= l.2 && kbps <= l.3 * factor)
        .map_or(LEVELS[10].0, |l| l.0)
}

/// A format this side made, deleted with it.
struct Format(*mut AMediaFormat);

impl Format {
    fn new() -> Format {
        // SAFETY: a new, empty format.
        Format(unsafe { AMediaFormat_new() })
    }

    fn int(&self, key: &CStr, v: i32) {
        // SAFETY: a write into a live format.
        unsafe { AMediaFormat_setInt32(self.0, key.as_ptr(), v) }
    }

    fn float(&self, key: &CStr, v: f32) {
        // SAFETY: a write into a live format.
        unsafe { AMediaFormat_setFloat(self.0, key.as_ptr(), v) }
    }

    fn string(&self, key: &CStr, v: &CStr) {
        // SAFETY: a write into a live format; the value is copied.
        unsafe { AMediaFormat_setString(self.0, key.as_ptr(), v.as_ptr()) }
    }
}

impl Drop for Format {
    fn drop(&mut self) {
        // SAFETY: the format this side made, deleted once.
        unsafe { AMediaFormat_delete(self.0) };
    }
}

pub struct Encoder {
    config: EncoderConfig,
    /// The codec, made at the first picture after the last stream ended.
    codec: *mut AMediaCodec,
    sets: Option<ParameterSets>,
    packets: VecDeque<Packet>,
    /// A BGRA picture's planes, converted here.
    scratch: (Vec<u8>, Vec<u8>),
}

// SAFETY: a codec may be driven from any thread, one call at a time, which
// `&mut self` ensures.
unsafe impl Send for Encoder {}

fn status(what: &str, s: MediaStatus) -> Result<(), VideoError> {
    if s == AMEDIA_OK {
        Ok(())
    } else {
        Err(VideoError::Encode(format!("{what}: media status {s}")))
    }
}

impl Encoder {
    pub fn new(config: &EncoderConfig) -> Result<Encoder, VideoError> {
        crate::binder::start_pool();
        let mut encoder = Encoder {
            config: *config,
            codec: ptr::null_mut(),
            sets: None,
            packets: VecDeque::new(),
            scratch: (Vec::new(), Vec::new()),
        };
        // Opened now, so a platform without the codec says so at once.
        encoder.open()?;
        Ok(encoder)
    }

    fn open(&mut self) -> Result<(), VideoError> {
        let c = self.config;
        let mime = match c.codec {
            Codec::Hevc => c"video/hevc",
            _ => c"video/avc",
        };
        // SAFETY: the codec is made from a NUL-terminated MIME type and
        // configured from a format that lives across the call.
        unsafe {
            let codec = AMediaCodec_createEncoderByType(mime.as_ptr());
            if codec.is_null() {
                return Err(VideoError::Unsupported);
            }
            let f = Format::new();
            f.string(c"mime", mime);
            f.int(c"width", c.width as i32);
            f.int(c"height", c.height as i32);
            let ten = c.depth() == 10;
            f.int(
                c"color-format",
                if ten {
                    COLOR_YUV_P010
                } else {
                    COLOR_YUV420_SEMI_PLANAR
                },
            );
            f.int(c"bitrate", c.bitrate.min(i32::MAX as u32) as i32);
            f.int(
                c"bitrate-mode",
                if c.realtime { BITRATE_CBR } else { BITRATE_VBR },
            );
            f.float(c"frame-rate", c.frame_rate as f32);
            f.float(
                c"i-frame-interval",
                (f64::from(c.keyframe_interval) / c.frame_rate) as f32,
            );
            f.int(c"max-bframes", 0);
            if c.realtime {
                f.int(c"priority", 0);
                f.int(c"latency", 1);
            }
            let profile = match (c.codec, ten, c.transfer) {
                (Codec::Hevc, true, Transfer::Pq) => HEVC_MAIN_10_HDR10,
                (Codec::Hevc, true, _) => HEVC_MAIN_10,
                (Codec::Hevc, false, _) => HEVC_MAIN,
                _ => match c.profile {
                    H264Profile::ConstrainedBaseline => AVC_CONSTRAINED_BASELINE,
                    H264Profile::Main => AVC_MAIN,
                    H264Profile::High => AVC_HIGH,
                },
            };
            // A profile goes with a level: the stream's.
            f.int(c"profile", profile);
            f.int(c"level", level(&c));
            let (standard, transfer) = match c.transfer {
                Transfer::Sdr => (STANDARD_BT709, TRANSFER_SDR_VIDEO),
                Transfer::Pq => (STANDARD_BT2020, TRANSFER_ST2084),
                Transfer::Hlg => (STANDARD_BT2020, TRANSFER_HLG),
            };
            f.int(c"color-standard", standard);
            f.int(c"color-transfer", transfer);
            f.int(c"color-range", RANGE_LIMITED);
            let mut s = AMediaCodec_configure(
                codec,
                f.0,
                ptr::null_mut(),
                ptr::null_mut(),
                CONFIGURE_FLAG_ENCODE,
            );
            if s != AMEDIA_OK {
                // Some encoders refuse a profile they do not name: once
                // more at the plainer one (Baseline for Constrained
                // Baseline, before Android 8.1 names it).
                f.int(
                    c"profile",
                    match (c.codec, c.profile) {
                        (Codec::Hevc, _) => HEVC_MAIN,
                        (_, H264Profile::ConstrainedBaseline) => AVC_BASELINE,
                        (_, H264Profile::Main) => AVC_MAIN,
                        (_, H264Profile::High) => AVC_HIGH,
                    },
                );
                s = AMediaCodec_configure(
                    codec,
                    f.0,
                    ptr::null_mut(),
                    ptr::null_mut(),
                    CONFIGURE_FLAG_ENCODE,
                );
            }
            // An encoder that takes no such stream (a size past its
            // largest, a depth it lacks) refuses to be configured for it.
            if s != AMEDIA_OK {
                AMediaCodec_delete(codec);
                return Err(VideoError::Unsupported);
            }
            s = AMediaCodec_start(codec);
            if s != AMEDIA_OK {
                AMediaCodec_delete(codec);
                return Err(if ten {
                    VideoError::Unsupported
                } else {
                    VideoError::Encode(format!("start: media status {s}"))
                });
            }
            self.codec = codec;
        }
        Ok(())
    }

    /// Sets the running codec's bitrate; a stream begun later opens at it.
    pub fn set_bitrate(&mut self, bits_per_second: u32) -> Result<(), VideoError> {
        if !self.codec.is_null() {
            let f = Format::new();
            f.int(
                c"video-bitrate",
                bits_per_second.min(i32::MAX as u32) as i32,
            );
            // SAFETY: a parameter change on the started codec; the format
            // lives across the call.
            status("bitrate", unsafe {
                AMediaCodec_setParameters(self.codec, f.0)
            })?;
        }
        self.config.bitrate = bits_per_second;
        Ok(())
    }

    /// Keeps the rate for a stream begun later: a running codec's is
    /// fixed, its rate control following the pictures' times.
    pub fn set_frame_rate(&mut self, frame_rate: f64) -> Result<(), VideoError> {
        self.config.frame_rate = frame_rate;
        Ok(())
    }

    pub fn push(
        &mut self,
        picture: Picture<'_>,
        pts: Duration,
        key: bool,
    ) -> Result<(), VideoError> {
        if self.codec.is_null() {
            self.open()?;
        }
        if key {
            let f = Format::new();
            f.int(c"request-sync", 0);
            // SAFETY: a parameter change on the started codec.
            unsafe { AMediaCodec_setParameters(self.codec, f.0) };
        }
        let index = self.input()?;
        let (w, h) = (self.config.width as usize, self.config.height as usize);
        let (y, y_stride, uv, uv_stride, bytes) = match picture {
            Picture::Bgra { data, stride } => {
                let (y, uv) = &mut self.scratch;
                super::bgra_to_nv12(data, stride, w, h, y, uv);
                (&y[..], w, &uv[..], w, 1)
            }
            Picture::Nv12(p) => {
                let bytes = if p.wide { 2 } else { 1 };
                (p.y, p.y_stride, p.uv, p.uv_stride, bytes)
            }
        };
        let row = w * bytes;
        let size = row * h + row * h / 2;
        // SAFETY: the input buffer just dequeued, `cap` bytes long; the rows
        // are written within it, tight (the stride the buffer mode asks
        // for), the chroma after the luma; then it is queued, which hands
        // it back.
        unsafe {
            let mut cap = 0usize;
            let dst = AMediaCodec_getInputBuffer(self.codec, index, &mut cap);
            if dst.is_null() || cap < size {
                return Err(VideoError::Encode(format!(
                    "an input buffer of {cap} bytes for a {size}-byte picture"
                )));
            }
            for r in 0..h {
                ptr::copy_nonoverlapping(y.as_ptr().add(r * y_stride), dst.add(r * row), row);
            }
            let at = row * h;
            for r in 0..h / 2 {
                ptr::copy_nonoverlapping(
                    uv.as_ptr().add(r * uv_stride),
                    dst.add(at + r * row),
                    row,
                );
            }
            status(
                "queue",
                AMediaCodec_queueInputBuffer(self.codec, index, 0, size, pts.as_micros() as u64, 0),
            )?;
        }
        self.drain(0)?;
        Ok(())
    }

    /// The error a failed codec answers with: one failing before it coded
    /// anything (a software encoder that takes the format but not 10-bit
    /// pictures, or not the bitrate) codes no such stream at all.
    fn failed(&self, code: isize) -> VideoError {
        if self.packets.is_empty() && self.sets.is_none() {
            VideoError::Unsupported
        } else {
            VideoError::Encode(format!("the encoder failed: media status {code}"))
        }
    }

    /// The index of an input buffer free to fill, taking what the codec has
    /// coded while it has none.
    fn input(&mut self) -> Result<usize, VideoError> {
        let deadline = Instant::now() + STALLED;
        loop {
            // SAFETY: the started codec.
            let i = unsafe { AMediaCodec_dequeueInputBuffer(self.codec, WAIT_US) };
            if i >= 0 {
                return Ok(i as usize);
            }
            if i != INFO_TRY_AGAIN_LATER {
                return Err(self.failed(i));
            }
            self.drain(0)?;
            if Instant::now() > deadline {
                return Err(VideoError::Encode("the encoder takes no input".into()));
            }
        }
    }

    /// Takes every packet the codec has ready, waiting up to `wait_us` for
    /// the first (configuration and format changes do not count); `true`
    /// once the stream's end came out.
    fn drain(&mut self, wait_us: i64) -> Result<bool, VideoError> {
        let deadline = Instant::now() + Duration::from_micros(wait_us.max(0) as u64);
        let had = self.packets.len();
        loop {
            let wait = if self.packets.len() > had {
                0
            } else {
                deadline
                    .saturating_duration_since(Instant::now())
                    .as_micros() as i64
            };
            let mut info = AMediaCodecBufferInfo::default();
            // SAFETY: the started codec, writing into a local.
            let i = unsafe { AMediaCodec_dequeueOutputBuffer(self.codec, &mut info, wait) };
            if i == INFO_TRY_AGAIN_LATER {
                return Ok(false);
            }
            if i == INFO_OUTPUT_FORMAT_CHANGED || i == INFO_OUTPUT_BUFFERS_CHANGED {
                continue;
            }
            if i < 0 {
                return Err(self.failed(i));
            }
            let index = i as usize;
            // SAFETY: the output buffer just dequeued; its bytes are copied
            // out before it is released.
            let bytes = unsafe {
                let mut cap = 0usize;
                let src = AMediaCodec_getOutputBuffer(self.codec, index, &mut cap);
                let (offset, size) = (info.offset.max(0) as usize, info.size.max(0) as usize);
                let bytes = if src.is_null() || offset + size > cap {
                    Vec::new()
                } else {
                    std::slice::from_raw_parts(src.add(offset), size).to_vec()
                };
                AMediaCodec_releaseOutputBuffer(self.codec, index, false);
                bytes
            };
            let codec = self.config.codec;
            let units = nal::split_annex_b(&bytes);
            if let Some(sets) = nal::parameter_sets(codec, units.iter().copied()) {
                self.sets.get_or_insert(sets);
            }
            if info.flags & BUFFER_FLAG_CODEC_CONFIG == 0 && !units.is_empty() {
                let data = nal::length_prefixed(
                    units
                        .iter()
                        .copied()
                        .filter(|u| !nal::is_parameter_set(codec, u)),
                );
                if !data.is_empty() {
                    self.packets.push_back(Packet {
                        data,
                        pts: Duration::from_micros(info.presentation_time_us.max(0) as u64),
                        keyframe: info.flags & BUFFER_FLAG_KEY_FRAME != 0
                            || units.iter().any(|u| nal::is_key(codec, u)),
                    });
                }
            }
            if info.flags & BUFFER_FLAG_END_OF_STREAM != 0 {
                return Ok(true);
            }
        }
    }

    pub fn next_packet(&mut self) -> Result<Option<Packet>, VideoError> {
        if self.packets.is_empty() && !self.codec.is_null() {
            self.drain(0)?;
        }
        Ok(self.packets.pop_front())
    }

    pub fn wait_packet(&mut self, timeout: Duration) -> Result<Option<Packet>, VideoError> {
        if self.packets.is_empty() && !self.codec.is_null() {
            self.drain(timeout.as_micros().min(i64::MAX as u128) as i64)?;
        }
        Ok(self.packets.pop_front())
    }

    pub fn parameter_sets(&self) -> Option<ParameterSets> {
        self.sets.clone()
    }

    /// Ends the stream so the codec gives up every picture; the next
    /// picture opens a new one.
    pub fn flush(&mut self) -> Result<(), VideoError> {
        if self.codec.is_null() {
            return Ok(());
        }
        let index = self.input()?;
        let deadline = Instant::now() + STALLED;
        // SAFETY: an empty input buffer marking the end of the stream.
        status("end", unsafe {
            AMediaCodec_queueInputBuffer(self.codec, index, 0, 0, 0, BUFFER_FLAG_END_OF_STREAM)
        })?;
        while !self.drain(10_000)? {
            if Instant::now() > deadline {
                return Err(VideoError::Encode("the encoder did not finish".into()));
            }
        }
        self.close();
        Ok(())
    }

    fn close(&mut self) {
        if self.codec.is_null() {
            return;
        }
        // SAFETY: the codec this side made, stopped and deleted once.
        unsafe {
            AMediaCodec_stop(self.codec);
            AMediaCodec_delete(self.codec);
        }
        self.codec = ptr::null_mut();
    }
}

impl Drop for Encoder {
    fn drop(&mut self) {
        self.close();
    }
}
