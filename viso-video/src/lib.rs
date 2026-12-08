//! `viso-video` — video files decoded frame by frame, exactly.
//!
//! A [`VideoDecoder`] opens a file and hands out its pictures one at a time,
//! in presentation order, as 4:2:0 Y′CbCr planes ([`Nv12`]: 8-bit NV12, or
//! P010 when the stream is 10-bit), with their presentation time. A
//! [`seek`](VideoDecoder::seek) lands on the very frame asked for, by time or
//! by index: the decoder starts at the sync frame before it and drops the
//! pictures up to it. Decoding is the platform's own, in hardware where it
//! has one: AVAssetReader over VideoToolbox on macOS and iOS, GStreamer
//! (opened at run time) on Linux, Media Foundation's source reader on
//! Windows, the NDK's `AMediaExtractor` and `AMediaCodec` on Android.
//!
//! ```ignore
//! let mut video = viso_video::VideoDecoder::open("clip.mp4")?;
//! video.seek(Seek::Frame(37))?;
//! while let Some(frame) = video.next_frame()? {
//!     upload(frame.pts, &frame.picture);
//! }
//! ```
//!
//! A [`VideoEncoder`] writes pictures into an MP4 file as H.264 or HEVC
//! (10-bit HEVC for HDR), and a [`StreamEncoder`] hands them out as
//! [`Packet`]s for a stream sent as it is made, both through the platform's
//! encoder: VideoToolbox on macOS and iOS, GStreamer on Linux,
//! `AMediaCodec` on Android, a Media Foundation transform on Windows.
//! Pictures are never reordered, so each packet leaves as its picture is
//! coded. A [`StreamDecoder`] is the receiving end: the packets decoded as
//! they come, each picture handed out as soon as it is. Streams are H.264,
//! HEVC, or AV1 where the platform codes it; VP8 streams (as browsers send
//! them) are decoded in software everywhere, never encoded; [`support`]
//! tells which this device encodes and decodes, and whether in hardware.
//!
//! A live stream's bitrate and frame rate change as it runs
//! ([`StreamEncoder::set_bitrate`], [`StreamEncoder::set_frame_rate`]), as
//! a call's congestion control asks. A receiver putting the stream back
//! together off the network makes a packet of each Annex B access unit
//! ([`Packet::from_annex_b`]; an AV1 temporal unit, [`Packet::from_obus`];
//! a VP8 frame, [`Packet::from_vp8`]), and learns the stream from the
//! parameter sets its keyframes bring ([`ParameterSets::from_annex_b`],
//! [`ParameterSets::from_obus`], [`ParameterSets::from_vp8`],
//! [`StreamFormat::from_parameter_sets`]).
//!
//! ```ignore
//! let config = EncoderConfig::new(1920, 1080, 60.0).realtime(true);
//! let mut stream = viso_video::StreamEncoder::new(config)?;
//! stream.push(Picture::Nv12(picture), pts)?;
//! while let Some(packet) = stream.wait_packet(Duration::from_millis(30))? {
//!     send(packet.annex_b(&stream.parameter_sets().unwrap()));
//! }
//! ```
//!
//! [`mock`] stands in for a file in headless tests: a decoder of synthetic
//! pictures, and the pattern they carry, which stamps each picture's index
//! into blocks that survive lossy coding ([`mock::counter`]).

#![forbid(unsafe_op_in_unsafe_fn)]

#[cfg(target_os = "android")]
mod binder;
mod decode;
mod encode;
pub mod mock;
mod support;

use std::time::Duration;

pub use decode::{DecodedFrame, Seek, StreamDecoder, StreamFormat, VideoDecoder};
pub use encode::{
    EncoderConfig, H264Profile, Packet, ParameterSets, Picture, StreamEncoder, VideoEncoder,
};
pub use support::{Engine, Support, support};
pub use viso_media::{Nv12, Transfer, YuvMatrix, hdr};

/// What a stream is coded as.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Codec {
    H264,
    Hevc,
    Vp8,
    Vp9,
    Av1,
    /// One this crate does not name; the platform may still decode it.
    Other,
}

/// What a video file holds, as its container says.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct VideoInfo {
    /// The picture's size in pixels.
    pub width: u32,
    pub height: u32,
    /// Frames a second, as the stream states it.
    pub frame_rate: f64,
    /// How long the video track lasts.
    pub duration: Duration,
    /// How many frames it holds: its duration over its frame rate, where
    /// both are known and agree on a whole count.
    pub frames: Option<u64>,
    pub codec: Codec,
    /// How the code values become light: SDR, PQ or HLG.
    pub transfer: Transfer,
    /// Bits a sample: 8, or 10 for a stream decoded to P010.
    pub bit_depth: u8,
}

impl VideoInfo {
    /// How long one frame shows, by the stated frame rate.
    pub fn frame_duration(&self) -> Duration {
        if self.frame_rate > 0.0 {
            Duration::from_secs_f64(1.0 / self.frame_rate)
        } else {
            Duration::ZERO
        }
    }

    /// The frame count `duration` and `frame_rate` imply, when it is whole
    /// to within a tenth of a frame.
    #[cfg_attr(
        not(any(
            target_vendor = "apple",
            target_os = "linux",
            target_os = "android",
            windows
        )),
        allow(dead_code)
    )]
    pub(crate) fn whole_frames(duration: Duration, frame_rate: f64) -> Option<u64> {
        if frame_rate <= 0.0 || duration.is_zero() {
            return None;
        }
        let frames = duration.as_secs_f64() * frame_rate;
        ((frames - frames.round()).abs() < 0.1).then(|| frames.round() as u64)
    }
}

/// Why a video could not be read or written.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VideoError {
    /// The file could not be opened, or holds no video track.
    Open(String),
    /// The platform cannot do this: no decoder for the codec, or no backend
    /// on this target.
    Unsupported,
    /// The decoder failed part-way.
    Decode(String),
    /// The encoder or the file writer failed.
    Encode(String),
}

impl std::fmt::Display for VideoError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            VideoError::Open(why) => write!(f, "cannot open the video: {why}"),
            VideoError::Unsupported => f.write_str("not supported on this platform"),
            VideoError::Decode(why) => write!(f, "decoding failed: {why}"),
            VideoError::Encode(why) => write!(f, "encoding failed: {why}"),
        }
    }
}

impl std::error::Error for VideoError {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_whole_frame_count_is_known_and_a_ragged_one_is_not() {
        let d = |s: f64| Duration::from_secs_f64(s);
        assert_eq!(VideoInfo::whole_frames(d(2.0), 30.0), Some(60));
        assert_eq!(
            VideoInfo::whole_frames(d(60.0 * 1001.0 / 30000.0), 30000.0 / 1001.0),
            Some(60)
        );
        assert_eq!(VideoInfo::whole_frames(d(2.05), 30.0), None);
        assert_eq!(VideoInfo::whole_frames(d(2.0), 0.0), None);
    }
}
