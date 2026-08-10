//! A stream's packets decoded as they come: the receiving end of a
//! [`StreamEncoder`](crate::StreamEncoder), for a live picture (a remote
//! display, a call, a headset's frames).

use std::time::{Duration, Instant};

use viso_media::Transfer;

use super::DecodedFrame;
use super::stream_os as os;
use crate::{Codec, Packet, ParameterSets, VideoError};

/// What a stream is: its codec, size, transfer and parameter sets, as its
/// sender's encoder made them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StreamFormat {
    /// [`Codec::H264`] or [`Codec::Hevc`].
    pub codec: Codec,
    pub width: u32,
    pub height: u32,
    /// The pictures' transfer: an HDR stream decodes to P010.
    pub transfer: Transfer,
    pub sets: ParameterSets,
}

impl StreamFormat {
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
pub struct StreamDecoder {
    inner: os::Stream,
    format: StreamFormat,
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
        if !matches!(format.codec, Codec::H264 | Codec::Hevc) {
            return Err(VideoError::Unsupported);
        }
        if format.width == 0 || format.height == 0 {
            return Err(VideoError::Decode("a stream of no size".into()));
        }
        Ok(StreamDecoder {
            inner: os::Stream::new(&format)?,
            format,
        })
    }

    pub fn format(&self) -> &StreamFormat {
        &self.format
    }

    /// Decodes `packet`, as a [`StreamEncoder`](crate::StreamEncoder) made
    /// it (length-prefixed units); its picture comes out of
    /// [`next_frame`](Self::next_frame).
    pub fn push(&mut self, packet: &Packet) -> Result<(), VideoError> {
        self.inner.push(packet)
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
        let Some(pts) = self.inner.advance(deadline)? else {
            return Ok(None);
        };
        let picture = self
            .inner
            .picture()
            .ok_or_else(|| VideoError::Decode("the decoder held no picture it could map".into()))?;
        Ok(Some(DecodedFrame { pts, picture }))
    }
}
