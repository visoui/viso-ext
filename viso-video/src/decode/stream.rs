//! A stream's packets decoded as they come: the receiving end of a
//! [`StreamEncoder`](crate::StreamEncoder), for a live picture (a remote
//! display, a call, a headset's frames).

use std::time::{Duration, Instant};

use viso_media::Transfer;

use super::DecodedFrame;
use super::stream_os as os;
use crate::encode::nal;
use crate::{Codec, Packet, ParameterSets, VideoError};

/// What a stream is: its codec, size, transfer and parameter sets, as its
/// sender's encoder made them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StreamFormat {
    /// [`Codec::H264`], [`Codec::Hevc`] or [`Codec::Av1`].
    pub codec: Codec,
    pub width: u32,
    pub height: u32,
    /// The pictures' transfer: an HDR stream decodes to P010.
    pub transfer: Transfer,
    pub sets: ParameterSets,
}

impl StreamFormat {
    /// The stream `sets` head, as a receiver learns it from the parameter
    /// sets a keyframe brings ([`ParameterSets::from_annex_b`]): its size
    /// from the sequence parameter set, cropped to the picture shown, and
    /// its transfer PQ or HLG where the set's colour description says so,
    /// else SDR.
    pub fn from_parameter_sets(
        codec: Codec,
        sets: ParameterSets,
    ) -> Result<StreamFormat, VideoError> {
        if !matches!(codec, Codec::H264 | Codec::Hevc | Codec::Av1) {
            return Err(VideoError::Unsupported);
        }
        let missing = match codec {
            Codec::Av1 => sets.sps.is_empty(),
            Codec::Hevc => sets.pps.is_empty() || sets.vps.is_none(),
            _ => sets.pps.is_empty(),
        };
        if missing {
            return Err(VideoError::Decode("parameter sets missing one".into()));
        }
        let sequence = nal::sequence(codec, &sets.sps).ok_or_else(|| {
            VideoError::Decode("a sequence parameter set that does not parse".into())
        })?;
        Ok(StreamFormat {
            codec,
            width: sequence.width,
            height: sequence.height,
            transfer: sequence.transfer,
            sets,
        })
    }

    #[cfg_attr(
        not(any(
            target_vendor = "apple",
            target_os = "linux",
            target_os = "android",
            windows
        )),
        allow(dead_code)
    )]
    pub(crate) fn wide(&self) -> bool {
        self.transfer.is_hdr()
    }
}

/// Packets decoded into pictures in the order they come, each handed out
/// as soon as it is decoded, in hardware where the platform has a decoder.
///
/// A decoder that fails — a packet it cannot take, a picture it cannot
/// decode, as after a packet lost on the way — refuses what comes after
/// until a keyframe, where it starts over.
pub struct StreamDecoder {
    /// The platform's decoder; none after a start over that failed.
    inner: Option<os::Stream>,
    format: StreamFormat,
    /// It failed: packets are refused until a keyframe starts it over.
    failed: bool,
}

impl std::fmt::Debug for StreamDecoder {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StreamDecoder")
            .field("format", &self.format)
            .finish_non_exhaustive()
    }
}

impl StreamDecoder {
    /// A decoder for the stream `format` describes; [`VideoError::Unsupported`]
    /// where the platform decodes no such stream.
    pub fn new(format: StreamFormat) -> Result<StreamDecoder, VideoError> {
        if !matches!(format.codec, Codec::H264 | Codec::Hevc | Codec::Av1) {
            return Err(VideoError::Unsupported);
        }
        if format.width == 0 || format.height == 0 {
            return Err(VideoError::Decode("a stream of no size".into()));
        }
        Ok(StreamDecoder {
            inner: Some(os::Stream::new(&format)?),
            format,
            failed: false,
        })
    }

    /// The stream decoded: as made, or as the last parameter sets that
    /// differed from it say.
    pub fn format(&self) -> &StreamFormat {
        &self.format
    }

    /// Decodes `packet` — length-prefixed units, or an AV1 temporal unit,
    /// as a [`StreamEncoder`](crate::StreamEncoder),
    /// [`Packet::from_annex_b`] or [`Packet::from_obus`] makes it; its
    /// picture comes out of [`next_frame`](Self::next_frame).
    ///
    /// Parameter sets in the packet (a keyframe sent as WebRTC senders send
    /// it) are taken: where they differ from the stream's, the decoder
    /// starts over on them, pictures not yet taken dropped, and
    /// [`format`](Self::format) then describes the new stream (a new size,
    /// say). After a failure, a packet that is not a keyframe is refused
    /// with [`VideoError::Decode`]; a keyframe starts the decoder over.
    pub fn push(&mut self, packet: &Packet) -> Result<(), VideoError> {
        let codec = self.format.codec;
        let sets = match codec {
            Codec::Av1 => ParameterSets::from_obus(&packet.data),
            _ => nal::parameter_sets(codec, packet.units()),
        };
        if let Some(sets) = sets.filter(|s| *s != self.format.sets) {
            self.failed = true;
            let format = StreamFormat::from_parameter_sets(codec, sets)?;
            self.restart(format)?;
        } else if self.failed {
            if !packet.keyframe {
                return Err(VideoError::Decode(
                    "the decoder failed: waiting for a keyframe".into(),
                ));
            }
            self.restart(self.format.clone())?;
        }
        let inner = self
            .inner
            .as_mut()
            .ok_or_else(|| VideoError::Decode("no decoder".into()))?;
        let pushed = inner.push(packet);
        self.failed = pushed.is_err();
        pushed
    }

    /// Starts the decoder over for `format`, the old one let go first (a
    /// hardware decoder may hold only so many sessions).
    fn restart(&mut self, format: StreamFormat) -> Result<(), VideoError> {
        self.inner = None;
        self.inner = Some(os::Stream::new(&format)?);
        self.format = format;
        self.failed = false;
        Ok(())
    }

    /// The next picture decoded, if one is ready.
    pub fn next_frame(&mut self) -> Result<Option<DecodedFrame<'_>>, VideoError> {
        self.wait_frame(Duration::ZERO)
    }

    /// The next picture, waiting up to `timeout` for one to be decoded.
    pub fn wait_frame(
        &mut self,
        timeout: Duration,
    ) -> Result<Option<DecodedFrame<'_>>, VideoError> {
        let deadline = Instant::now() + timeout;
        let Some(inner) = self.inner.as_mut() else {
            return Ok(None);
        };
        let pts = match inner.advance(deadline) {
            Ok(Some(pts)) => pts,
            Ok(None) => return Ok(None),
            Err(e) => {
                self.failed = true;
                return Err(e);
            }
        };
        match inner.picture() {
            Some(picture) => Ok(Some(DecodedFrame { pts, picture })),
            None => {
                self.failed = true;
                Err(VideoError::Decode(
                    "the decoder held no picture it could map".into(),
                ))
            }
        }
    }
}
