//! Pictures coded to H.264, HEVC or AV1 by the platform's encoder, in
//! hardware where it has one: VideoToolbox on macOS and iOS, GStreamer
//! (opened at run time) on Linux, `AMediaCodec` on Android, a Media
//! Foundation encoder transform on Windows. Which it codes on this device
//! [`support`](crate::support) tells.
//!
//! A [`StreamEncoder`] hands out the coded pictures as [`Packet`]s, for a
//! stream sent as it is made (a remote display, a call); a [`VideoEncoder`]
//! writes them into an MP4 file. Pictures are coded in the order they come,
//! never reordered, so each packet leaves as soon as its picture is coded.

mod mp4;
pub(crate) mod nal;
pub(crate) mod obu;

#[cfg(target_vendor = "apple")]
mod apple;
#[cfg(target_vendor = "apple")]
use apple as backend;

pub(crate) use backend::probe;

#[cfg(target_os = "linux")]
mod gstreamer;
#[cfg(target_os = "linux")]
use gstreamer as backend;

#[cfg(target_os = "android")]
mod android;
#[cfg(target_os = "android")]
use android as backend;

#[cfg(windows)]
mod windows;
#[cfg(windows)]
use self::windows as backend;

#[cfg(not(any(
    target_vendor = "apple",
    target_os = "linux",
    target_os = "android",
    windows
)))]
mod unsupported;
#[cfg(not(any(
    target_vendor = "apple",
    target_os = "linux",
    target_os = "android",
    windows
)))]
use unsupported as backend;

use std::path::Path;
use std::time::Duration;

use viso_media::{Nv12, Transfer};

pub use nal::ParameterSets;

use crate::{Codec, VideoError};

/// The H.264 profile a stream is coded in: the tools a decoder must have.
///
/// A MediaCodec or Media Foundation encoder without the profile asked for
/// may code a lower one (Android's software encoder codes no High); the
/// coded one is the second byte of the SPS in
/// [`StreamEncoder::parameter_sets`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum H264Profile {
    /// Constrained Baseline (`profile_idc` 66, `constraint_set1_flag`): what
    /// every decoder takes, a WebRTC peer's `42e0xx`. An encoder that names
    /// no such profile (VideoToolbox before macOS 12 and iOS 15, MediaCodec
    /// before Android 8.1, some Media Foundation transforms) is asked for
    /// Baseline, whose tools beyond it none of them uses.
    ConstrainedBaseline,
    Main,
    #[default]
    High,
}

/// How pictures are coded.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct EncoderConfig {
    pub width: u32,
    pub height: u32,
    /// Pictures a second, as the stream is meant to be shown.
    pub frame_rate: f64,
    /// [`Codec::H264`], [`Codec::Hevc`] or [`Codec::Av1`].
    pub codec: Codec,
    /// The profile of an H.264 stream; HEVC's follows from its depth.
    pub profile: H264Profile,
    /// The mean bits a second the coder aims at.
    pub bitrate: u32,
    /// The most pictures between two a decoder can begin at.
    pub keyframe_interval: u32,
    /// The pictures' transfer: HDR is coded in 10 bits, as HEVC Main 10.
    pub transfer: Transfer,
    /// Coded as they come, for a live stream, rather than as well as the
    /// time allows.
    pub realtime: bool,
}

impl EncoderConfig {
    /// H.264 at `width × height`, `frame_rate` a second: a bitrate fit for
    /// the size, a keyframe each two seconds.
    pub fn new(width: u32, height: u32, frame_rate: f64) -> EncoderConfig {
        let pixels = f64::from(width) * f64::from(height) * frame_rate.max(1.0);
        EncoderConfig {
            width,
            height,
            frame_rate,
            codec: Codec::H264,
            profile: H264Profile::High,
            bitrate: (pixels * 0.1).clamp(100_000.0, 200_000_000.0) as u32,
            keyframe_interval: (frame_rate * 2.0).round().max(1.0) as u32,
            transfer: Transfer::Sdr,
            realtime: false,
        }
    }

    pub fn codec(mut self, codec: Codec) -> EncoderConfig {
        self.codec = codec;
        self
    }

    /// The H.264 profile; ignored for HEVC.
    pub fn profile(mut self, profile: H264Profile) -> EncoderConfig {
        self.profile = profile;
        self
    }

    pub fn bitrate(mut self, bits_per_second: u32) -> EncoderConfig {
        self.bitrate = bits_per_second;
        self
    }

    pub fn keyframe_interval(mut self, pictures: u32) -> EncoderConfig {
        self.keyframe_interval = pictures.max(1);
        self
    }

    pub fn transfer(mut self, transfer: Transfer) -> EncoderConfig {
        self.transfer = transfer;
        self
    }

    pub fn realtime(mut self, realtime: bool) -> EncoderConfig {
        self.realtime = realtime;
        self
    }

    /// Bits a sample: 10 for HDR.
    pub fn depth(&self) -> u8 {
        if self.transfer.is_hdr() { 10 } else { 8 }
    }

    fn check(&self) -> Result<(), VideoError> {
        if !matches!(self.codec, Codec::H264 | Codec::Hevc | Codec::Av1) {
            return Err(VideoError::Unsupported);
        }
        if self.transfer.is_hdr() && self.codec != Codec::Hevc {
            return Err(VideoError::Encode("HDR is coded as HEVC".into()));
        }
        if self.width == 0 || self.height == 0 || self.width % 2 == 1 || self.height % 2 == 1 {
            return Err(VideoError::Encode(format!(
                "a {}×{} picture: 4:2:0 wants an even, non-zero size",
                self.width, self.height
            )));
        }
        check_frame_rate(self.frame_rate)
    }
}

fn check_frame_rate(frame_rate: f64) -> Result<(), VideoError> {
    if frame_rate.is_finite() && frame_rate > 0.0 {
        Ok(())
    } else {
        Err(VideoError::Encode(format!(
            "a frame rate of {frame_rate} a second"
        )))
    }
}

fn check_bitrate(bits_per_second: u32) -> Result<(), VideoError> {
    if bits_per_second > 0 {
        Ok(())
    } else {
        Err(VideoError::Encode("a bitrate of nothing".into()))
    }
}

/// A picture to code, the encoder's size.
#[derive(Debug, Clone, Copy)]
pub enum Picture<'a> {
    /// 4:2:0 planes: 8-bit NV12, or P010 ([`Nv12::wide`]) for 10 bits.
    Nv12(Nv12<'a>),
    /// BGRA rows, `stride` bytes apart, alpha ignored; converted to Y′CbCr
    /// by the encoder (on the GPU where the platform does so).
    Bgra { data: &'a [u8], stride: usize },
}

impl Picture<'_> {
    fn size(&self, config: &EncoderConfig) -> Result<(), VideoError> {
        let (w, h) = (config.width as usize, config.height as usize);
        let fits = match self {
            Picture::Nv12(p) => {
                let bytes = if p.wide { 2 } else { 1 };
                p.width == config.width
                    && p.height == config.height
                    && p.y_stride >= w * bytes
                    && p.uv_stride >= w * bytes
                    && p.y.len() >= p.y_stride * (h - 1) + w * bytes
                    && p.uv.len() >= p.uv_stride * (h / 2 - 1) + w * bytes
                    && p.wide == (config.depth() == 10)
            }
            Picture::Bgra { data, stride } => {
                config.depth() == 8 && *stride >= w * 4 && data.len() >= stride * (h - 1) + w * 4
            }
        };
        if fits {
            Ok(())
        } else {
            Err(VideoError::Encode(
                "a picture not of the encoder's size or depth".into(),
            ))
        }
    }
}

/// One coded picture: an access unit of NAL units, each after its length in
/// four bytes (as MP4 holds them); for AV1 a temporal unit of OBUs, each
/// with its size, a keyframe's led by its sequence header; for VP8 one
/// frame, from its frame tag.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Packet {
    pub data: Vec<u8>,
    pub pts: Duration,
    /// A decoder can begin at it.
    pub keyframe: bool,
}

impl Packet {
    /// The access unit `data` (an Annex B byte stream: a start code before
    /// each NAL unit, as a network receiver puts one together) as a packet
    /// for [`StreamDecoder::push`](crate::StreamDecoder::push), shown at
    /// `pts`: a keyframe where it holds an IDR picture (an IRAP one in
    /// HEVC). Every unit stays, parameter sets too, so a keyframe that
    /// brings its own needs nothing else to begin decoding at.
    pub fn from_annex_b(codec: Codec, data: &[u8], pts: Duration) -> Packet {
        let units = nal::split_annex_b(data);
        Packet {
            keyframe: units.iter().any(|u| nal::is_key(codec, u)),
            data: nal::length_prefixed(units),
            pts,
        }
    }

    /// The AV1 temporal unit `data` (OBUs, as an RTP receiver puts them
    /// together) as a packet shown at `pts`: each OBU with its size, the
    /// temporal delimiter left out, a keyframe where it begins a coded
    /// video sequence. Its sequence header stays.
    pub fn from_obus(data: &[u8], pts: Duration) -> Packet {
        Packet {
            keyframe: obu::is_key(data),
            data: obu::temporal_unit(data),
            pts,
        }
    }

    /// The VP8 frame `data` (as an RTP receiver puts one together, from
    /// its frame tag) as a packet shown at `pts`, a keyframe where its tag
    /// says so.
    pub fn from_vp8(data: &[u8], pts: Duration) -> Packet {
        Packet {
            keyframe: crate::decode::vp8::is_key(data),
            data: data.to_vec(),
            pts,
        }
    }

    /// The packet as an Annex B byte stream, each unit after a start code,
    /// a keyframe led by `sets` so a decoder joining there can begin. For
    /// H.264 and HEVC; an AV1 packet is sent as it is.
    pub fn annex_b(&self, sets: &ParameterSets) -> Vec<u8> {
        nal::annex_b(&self.data, self.keyframe.then_some(sets))
    }

    /// The NAL units it holds, of an H.264 or HEVC packet.
    pub fn units(&self) -> impl Iterator<Item = &[u8]> {
        nal::units(&self.data)
    }
}

/// BGRA rows as tight NV12 planes, studio-range BT.709, for an encoder
/// that takes only Y′CbCr: each chroma sample from the mean of its four
/// pixels.
#[cfg_attr(not(any(target_os = "android", windows)), allow(dead_code))]
fn bgra_to_nv12(data: &[u8], stride: usize, w: usize, h: usize, y: &mut Vec<u8>, uv: &mut Vec<u8>) {
    y.clear();
    y.resize(w * h, 0);
    uv.clear();
    uv.resize(w * h / 2, 0);
    // BT.709 in 8-bit studio range, in 1/65536ths.
    let luma = |r: i32, g: i32, b: i32| ((11_966 * r + 40_254 * g + 4_064 * b + 32_768) >> 16) + 16;
    for row in 0..h {
        let src = &data[row * stride..row * stride + w * 4];
        for (col, px) in src.as_chunks::<4>().0.iter().enumerate() {
            let (b, g, r) = (i32::from(px[0]), i32::from(px[1]), i32::from(px[2]));
            y[row * w + col] = luma(r, g, b).clamp(16, 235) as u8;
        }
    }
    for row in 0..h / 2 {
        for col in 0..w / 2 {
            let (mut r, mut g, mut b) = (0, 0, 0);
            for (dy, dx) in [(0, 0), (0, 1), (1, 0), (1, 1)] {
                let at = (row * 2 + dy) * stride + (col * 2 + dx) * 4;
                b += i32::from(data[at]);
                g += i32::from(data[at + 1]);
                r += i32::from(data[at + 2]);
            }
            let (r, g, b) = (r / 4, g / 4, b / 4);
            let cb = ((-6_596 * r - 22_189 * g + 28_784 * b + 32_768) >> 16) + 128;
            let cr = ((28_784 * r - 26_145 * g - 2_639 * b + 32_768) >> 16) + 128;
            uv[row * w + col * 2] = cb.clamp(16, 240) as u8;
            uv[row * w + col * 2 + 1] = cr.clamp(16, 240) as u8;
        }
    }
}

/// Pictures coded into packets, for a stream.
pub struct StreamEncoder {
    config: EncoderConfig,
    inner: backend::Encoder,
    last: Option<Duration>,
}

impl StreamEncoder {
    /// An encoder for `config`; [`VideoError::Unsupported`] where the
    /// platform codes no such stream.
    pub fn new(config: EncoderConfig) -> Result<StreamEncoder, VideoError> {
        config.check()?;
        Ok(StreamEncoder {
            config,
            inner: backend::Encoder::new(&config)?,
            last: None,
        })
    }

    /// How it codes: as made, with the bitrate and frame rate last set.
    pub fn config(&self) -> &EncoderConfig {
        &self.config
    }

    /// Aims the coder at `bits_per_second` from the next picture on, in the
    /// same stream: no keyframe, nothing restarted. How fast the packets
    /// settle at it is the coder's rate control's; one short of bits may
    /// drop pictures (no packet comes for them).
    ///
    /// Three of GStreamer's software encoders, on Linux, take it otherwise.
    /// x265 (HEVC) takes it only in a new stream: the one coding is ended,
    /// as [`flush`](Self::flush) ends it (waiting for its pictures to be
    /// coded), and the next picture begins one, at a keyframe. SVT-AV1 and
    /// rav1e keep the bitrate they began at until a stream begun after a
    /// flush.
    pub fn set_bitrate(&mut self, bits_per_second: u32) -> Result<(), VideoError> {
        check_bitrate(bits_per_second)?;
        self.inner.set_bitrate(bits_per_second)?;
        self.config.bitrate = bits_per_second;
        Ok(())
    }

    /// The pictures a second the coder budgets its bits for, where the
    /// stream is sent at a rate other than the one it was made for (a call
    /// sending fewer pictures under congestion). Pictures may come at any
    /// times regardless: each is coded at its own.
    ///
    /// VideoToolbox takes it as it codes. MediaCodec and GStreamer keep the
    /// rate they started at until a stream begun after
    /// [`flush`](Self::flush) starts at the new one; Media Foundation keeps
    /// its own, the new rate setting only the pictures' durations. Each
    /// picture is still coded at its own time (MediaCodec's encoders pace
    /// their bits by those times, as the platform asks of them), but one
    /// that budgets each picture by its starting rate comes out under its
    /// bitrate while pictures come slower: an encoder is best made at the
    /// highest rate it will run at.
    pub fn set_frame_rate(&mut self, frame_rate: f64) -> Result<(), VideoError> {
        check_frame_rate(frame_rate)?;
        self.inner.set_frame_rate(frame_rate)?;
        self.config.frame_rate = frame_rate;
        Ok(())
    }

    /// Codes `picture`, shown at `pts`, after every picture before it.
    pub fn push(&mut self, picture: Picture<'_>, pts: Duration) -> Result<(), VideoError> {
        self.push_as(picture, pts, false)
    }

    /// Codes `picture` as a keyframe, for a viewer joining or a loss
    /// repaired.
    pub fn push_keyframe(&mut self, picture: Picture<'_>, pts: Duration) -> Result<(), VideoError> {
        self.push_as(picture, pts, true)
    }

    fn push_as(
        &mut self,
        picture: Picture<'_>,
        pts: Duration,
        key: bool,
    ) -> Result<(), VideoError> {
        picture.size(&self.config)?;
        if self.last.is_some_and(|t| pts <= t) {
            return Err(VideoError::Encode("pictures out of order".into()));
        }
        self.last = Some(pts);
        self.inner.push(picture, pts, key)
    }

    /// The next packet coded, if one is ready; packets come in the order
    /// their pictures were pushed.
    pub fn next_packet(&mut self) -> Result<Option<Packet>, VideoError> {
        self.inner.next_packet()
    }

    /// The next packet, waiting up to `timeout` for one to be coded: a live
    /// stream's sender takes each as soon as it is out.
    pub fn wait_packet(&mut self, timeout: Duration) -> Result<Option<Packet>, VideoError> {
        self.inner.wait_packet(timeout)
    }

    /// The stream's parameter sets, once its first picture is coded.
    pub fn parameter_sets(&self) -> Option<ParameterSets> {
        self.inner.parameter_sets()
    }

    /// Waits for every picture pushed to be coded; their packets are then
    /// ready. Pictures may still be pushed after (where the encoder had to
    /// end its stream to give up the last pictures, the next begins a new
    /// one, at a keyframe).
    pub fn flush(&mut self) -> Result<(), VideoError> {
        self.inner.flush()
    }
}

/// Pictures coded into an MP4 file.
pub struct VideoEncoder {
    stream: StreamEncoder,
    file: mp4::Mp4Writer,
}

impl VideoEncoder {
    /// Starts the file at `path`, coded as `config` says.
    pub fn create(
        path: impl AsRef<Path>,
        config: EncoderConfig,
    ) -> Result<VideoEncoder, VideoError> {
        let stream = StreamEncoder::new(config)?;
        let file = mp4::Mp4Writer::create(
            path.as_ref(),
            mp4::Track {
                codec: config.codec,
                width: config.width,
                height: config.height,
                depth: config.depth(),
                transfer: config.transfer,
                frame_rate: config.frame_rate,
            },
        )?;
        Ok(VideoEncoder { stream, file })
    }

    /// Codes `picture`, shown at `pts`.
    pub fn push(&mut self, picture: Picture<'_>, pts: Duration) -> Result<(), VideoError> {
        self.stream.push(picture, pts)?;
        self.drain()
    }

    /// The pictures written to the file so far.
    pub fn written(&self) -> usize {
        self.file.samples()
    }

    fn drain(&mut self) -> Result<(), VideoError> {
        while let Some(p) = self.stream.next_packet()? {
            if let Some(sets) = self.stream.parameter_sets() {
                self.file.set_parameter_sets(sets);
            }
            self.file.write(&p.data, p.pts, p.keyframe)?;
        }
        Ok(())
    }

    /// Codes what is left and completes the file.
    pub fn finish(mut self) -> Result<(), VideoError> {
        self.stream.flush()?;
        self.drain()?;
        self.file.finish()
    }
}
