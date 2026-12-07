//! Where no encoder is reached: every stream is unsupported.

use std::time::Duration;

use super::{EncoderConfig, Packet, ParameterSets, Picture};
use crate::VideoError;

pub enum Encoder {}

impl Encoder {
    pub fn new(_: &EncoderConfig) -> Result<Encoder, VideoError> {
        Err(VideoError::Unsupported)
    }

    pub fn set_bitrate(&mut self, _: u32) -> Result<(), VideoError> {
        match *self {}
    }

    pub fn set_frame_rate(&mut self, _: f64) -> Result<(), VideoError> {
        match *self {}
    }

    pub fn push(&mut self, _: Picture<'_>, _: Duration, _: bool) -> Result<(), VideoError> {
        match *self {}
    }

    pub fn next_packet(&mut self) -> Result<Option<Packet>, VideoError> {
        match *self {}
    }

    pub fn wait_packet(&mut self, _: Duration) -> Result<Option<Packet>, VideoError> {
        match *self {}
    }

    pub fn parameter_sets(&self) -> Option<ParameterSets> {
        match *self {}
    }

    pub fn flush(&mut self) -> Result<(), VideoError> {
        match *self {}
    }
}

/// Where this device codes `codec`'s streams: nowhere.
pub(crate) fn probe(_: crate::Codec) -> Option<crate::Engine> {
    None
}
