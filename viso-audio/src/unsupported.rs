//! Targets without an audio backend yet: no devices, and every stream
//! [`Error::Unsupported`].

use crate::{
    Config, Device, Error, Format, OnAudio, PermissionState, Render, Result, Subscription,
};

pub(crate) fn devices() -> Vec<Device> {
    Vec::new()
}

pub(crate) fn watch_devices(_on_change: Box<dyn FnMut() + Send>) -> Result<Subscription> {
    Err(Error::Unsupported)
}

pub(crate) fn microphone_access() -> PermissionState {
    PermissionState::Denied
}

pub(crate) fn permission() -> viso_common::Reply<PermissionState> {
    viso_common::Reply::err(viso_common::ServiceError::Unsupported)
}

pub(crate) fn request_permission() -> viso_common::Reply<PermissionState> {
    permission()
}

pub(crate) fn apply_session(_session: crate::Session) -> Result<()> {
    Ok(())
}

pub(crate) fn resume_session() -> Result<()> {
    Ok(())
}

pub(crate) fn request_microphone(done: Box<dyn FnOnce(bool) + Send>) {
    done(false);
}

pub(crate) enum Stream {}

impl Stream {
    pub(crate) fn output(_config: &Config, _render: Render) -> Result<Stream> {
        Err(Error::Unsupported)
    }

    pub(crate) fn input(_config: &Config, _on_audio: OnAudio) -> Result<Stream> {
        Err(Error::Unsupported)
    }

    pub(crate) fn format(&self) -> Format {
        match *self {}
    }

    pub(crate) fn pause(&self) {
        match *self {}
    }

    pub(crate) fn resume(&self) {
        match *self {}
    }

    pub(crate) fn error(&self) -> Option<Error> {
        match *self {}
    }
}

/// The platform's decoders: none yet here.
pub(crate) fn decoder(
    _bytes: std::sync::Arc<[u8]>,
) -> crate::Result<Box<dyn crate::decode::Decode>> {
    Err(crate::Error::Format("only WAV is read here".into()))
}

pub(crate) fn encoder(
    _path: &std::path::Path,
    _format: crate::Format,
    _bitrate: u32,
) -> crate::Result<Box<dyn crate::encode::Encode>> {
    Err(crate::Error::Unsupported)
}

/// The rates its AAC encoder takes, where not all of AAC's.
pub(crate) const AAC_RATES: Option<&[u32]> = None;
