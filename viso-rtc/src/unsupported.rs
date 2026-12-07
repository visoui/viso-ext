//! Where the crate has no calls yet: none opens, so nothing else is
//! reached.

use std::task::{Context, Poll};

use crate::{
    AudioSource, AudioStats, Config, Delivery, Error, Event, Message, Result, State, Stats,
    VideoFrame, VideoInput, VideoStats,
};

pub(crate) enum Peer {}

impl Peer {
    pub(crate) fn new(_config: Config) -> Result<Peer> {
        Err(Error::Unsupported)
    }

    pub(crate) fn create_offer(&self) -> Result<String> {
        match *self {}
    }

    pub(crate) fn accept_offer(&self, _offer: &str) -> Result<String> {
        match *self {}
    }

    pub(crate) fn accept_answer(&self, _answer: &str) -> Result<()> {
        match *self {}
    }

    pub(crate) fn withdraw_offer(&self) {
        match *self {}
    }

    pub(crate) fn add_candidate(&self, _candidate: &str) -> Result<()> {
        match *self {}
    }

    pub(crate) fn restart_ice(&self) -> Result<()> {
        match *self {}
    }

    pub(crate) fn open_channel(&self, _label: &str, _delivery: Delivery) -> Result<Channel> {
        match *self {}
    }

    pub(crate) fn add_audio(&self, _source: AudioSource) -> Result<LocalAudio> {
        match *self {}
    }

    pub(crate) fn add_video(&self, _input: VideoInput) -> Result<LocalVideo> {
        match *self {}
    }

    pub(crate) fn poll_event(&self, _cx: &mut Context<'_>) -> Poll<Option<Event>> {
        match *self {}
    }

    pub(crate) fn state(&self) -> State {
        match *self {}
    }

    pub(crate) fn stats(&self) -> Stats {
        match *self {}
    }

    pub(crate) fn close(&self) {
        match *self {}
    }
}

#[derive(Clone)]
pub(crate) enum Channel {}

impl Channel {
    pub(crate) fn label(&self) -> String {
        match *self {}
    }

    pub(crate) fn delivery(&self) -> Delivery {
        match *self {}
    }

    pub(crate) fn is_open(&self) -> bool {
        match *self {}
    }

    pub(crate) fn poll_send(&self, _message: &Message, _cx: &mut Context<'_>) -> Poll<Result<()>> {
        match *self {}
    }

    pub(crate) fn poll_receive(&self, _cx: &mut Context<'_>) -> Poll<Option<Message>> {
        match *self {}
    }

    pub(crate) fn buffered(&self) -> usize {
        match *self {}
    }

    pub(crate) fn close(&self) {
        match *self {}
    }
}

#[derive(Clone)]
pub(crate) enum LocalAudio {}

impl LocalAudio {
    pub(crate) fn set_muted(&self, _muted: bool) {
        match *self {}
    }

    pub(crate) fn is_muted(&self) -> bool {
        match *self {}
    }

    pub(crate) fn level(&self) -> f32 {
        match *self {}
    }

    pub(crate) fn push(&self, _samples: &[f32], _rate: u32) {
        match *self {}
    }

    pub(crate) fn track_id(&self) -> String {
        match *self {}
    }

    pub(crate) fn stop(&self) {
        match *self {}
    }
}

#[derive(Clone)]
pub(crate) enum RemoteAudio {}

impl RemoteAudio {
    pub(crate) fn is_ended(&self) -> bool {
        match *self {}
    }

    pub(crate) fn set_muted(&self, _muted: bool) {
        match *self {}
    }

    pub(crate) fn is_muted(&self) -> bool {
        match *self {}
    }

    pub(crate) fn set_volume(&self, _volume: f32) {
        match *self {}
    }

    pub(crate) fn level(&self) -> f32 {
        match *self {}
    }

    pub(crate) fn read(&self, _out: &mut [f32]) {
        match *self {}
    }

    pub(crate) fn stats(&self) -> AudioStats {
        match *self {}
    }

    pub(crate) fn stream_id(&self) -> &str {
        match *self {}
    }

    pub(crate) fn track_id(&self) -> &str {
        match *self {}
    }
}

#[derive(Clone)]
pub(crate) enum LocalVideo {}

impl LocalVideo {
    pub(crate) fn push(&self, _frame: VideoFrame<'_>) {
        match *self {}
    }

    pub(crate) fn set_muted(&self, _muted: bool) {
        match *self {}
    }

    pub(crate) fn is_muted(&self) -> bool {
        match *self {}
    }

    pub(crate) fn stats(&self) -> VideoStats {
        match *self {}
    }

    pub(crate) fn track_id(&self) -> String {
        match *self {}
    }

    pub(crate) fn stop(&self) {
        match *self {}
    }
}

#[derive(Clone)]
pub(crate) enum RemoteVideo {}

impl RemoteVideo {
    pub(crate) fn is_ended(&self) -> bool {
        match *self {}
    }

    pub(crate) fn frame(&self, _show: impl FnOnce(VideoFrame<'_>)) -> bool {
        match *self {}
    }

    pub(crate) fn size(&self) -> Option<(u32, u32)> {
        match *self {}
    }

    pub(crate) fn stats(&self) -> VideoStats {
        match *self {}
    }

    pub(crate) fn stream_id(&self) -> &str {
        match *self {}
    }

    pub(crate) fn track_id(&self) -> &str {
        match *self {}
    }

    #[cfg(feature = "view")]
    pub(crate) fn live(&self) -> Result<Box<dyn viso_media::LiveSource>, viso_media::VideoError> {
        match *self {}
    }
}
