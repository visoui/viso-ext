//! A target without a decoder: nothing opens.

use std::path::Path;
use std::time::Duration;

use crate::{Nv12, VideoError, VideoInfo};

pub(crate) enum Decoder {}

impl Decoder {
    pub(crate) fn open(_: &Path) -> Result<(Decoder, VideoInfo), VideoError> {
        Err(VideoError::Unsupported)
    }

    pub(crate) fn rewind(&mut self, _: Duration) -> Result<(), VideoError> {
        match *self {}
    }

    pub(crate) fn advance(&mut self) -> Result<Option<Duration>, VideoError> {
        match *self {}
    }

    pub(crate) fn picture(&self) -> Option<Nv12<'_>> {
        match *self {}
    }
}

/// No stream decoder either.
pub(crate) enum Stream {}

impl Stream {
    pub(crate) fn new(_: &super::stream::StreamFormat) -> Result<Stream, VideoError> {
        Err(VideoError::Unsupported)
    }

    pub(crate) fn push(&mut self, _: &crate::Packet) -> Result<(), VideoError> {
        match *self {}
    }

    pub(crate) fn advance(
        &mut self,
        _: std::time::Instant,
    ) -> Result<Option<Duration>, VideoError> {
        match *self {}
    }

    pub(crate) fn picture(&self) -> Option<Nv12<'_>> {
        match *self {}
    }
}

/// Where this device decodes `codec`'s streams.
pub(crate) fn probe(codec: crate::Codec) -> Option<crate::Engine> {
    let _ = codec;
    None
}
