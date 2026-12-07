//! Who is in a room and what they publish, as the room last heard.

use std::collections::HashMap;

use livekit_protocol as proto;

/// A participant of the room, as the room last heard of them.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct Participant {
    /// The server's id for them in this session (`PA_…`).
    pub sid: String,
    /// Who they are, unique in the room: their token's identity.
    pub identity: String,
    pub name: String,
    pub metadata: String,
    pub attributes: HashMap<String, String>,
    /// What they publish.
    pub tracks: Vec<TrackPublication>,
}

/// A track a participant publishes.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct TrackPublication {
    /// The server's id for it (`TR_…`).
    pub sid: String,
    pub name: String,
    pub kind: TrackKind,
    pub source: TrackSource,
    pub muted: bool,
    /// A video's size as published; zero for sound.
    pub width: u32,
    pub height: u32,
    /// Its codec, as a media type: `audio/opus`, `video/H264`.
    pub mime_type: String,
}

/// What a track carries.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum TrackKind {
    Audio,
    Video,
}

/// Where a track's media comes from, as its publisher says.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
#[non_exhaustive]
pub enum TrackSource {
    #[default]
    Unknown,
    Camera,
    Microphone,
    ScreenShare,
    ScreenShareAudio,
}

/// How well a participant's connection to the server fares.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum ConnectionQuality {
    Excellent,
    Good,
    Poor,
    /// Nothing heard from them for a while.
    Lost,
}

/// A participant speaking, and how loud.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub struct Speaker {
    pub sid: String,
    pub identity: String,
    /// `0.0` to `1.0`.
    pub level: f32,
}

impl TrackSource {
    pub(crate) fn from_proto(source: i32) -> TrackSource {
        match proto::TrackSource::try_from(source) {
            Ok(proto::TrackSource::Camera) => TrackSource::Camera,
            Ok(proto::TrackSource::Microphone) => TrackSource::Microphone,
            Ok(proto::TrackSource::ScreenShare) => TrackSource::ScreenShare,
            Ok(proto::TrackSource::ScreenShareAudio) => TrackSource::ScreenShareAudio,
            _ => TrackSource::Unknown,
        }
    }

    pub(crate) fn to_proto(self) -> proto::TrackSource {
        match self {
            TrackSource::Unknown => proto::TrackSource::Unknown,
            TrackSource::Camera => proto::TrackSource::Camera,
            TrackSource::Microphone => proto::TrackSource::Microphone,
            TrackSource::ScreenShare => proto::TrackSource::ScreenShare,
            TrackSource::ScreenShareAudio => proto::TrackSource::ScreenShareAudio,
        }
    }
}

impl ConnectionQuality {
    pub(crate) fn from_proto(quality: i32) -> ConnectionQuality {
        match proto::ConnectionQuality::try_from(quality) {
            Ok(proto::ConnectionQuality::Excellent) => ConnectionQuality::Excellent,
            Ok(proto::ConnectionQuality::Good) => ConnectionQuality::Good,
            Ok(proto::ConnectionQuality::Lost) => ConnectionQuality::Lost,
            _ => ConnectionQuality::Poor,
        }
    }
}

impl TrackPublication {
    /// The track `info` tells of; `None` for a data track's.
    pub(crate) fn from_proto(info: &proto::TrackInfo) -> Option<TrackPublication> {
        let kind = match proto::TrackType::try_from(info.r#type) {
            Ok(proto::TrackType::Audio) => TrackKind::Audio,
            Ok(proto::TrackType::Video) => TrackKind::Video,
            _ => return None,
        };
        Some(TrackPublication {
            sid: info.sid.clone(),
            name: info.name.clone(),
            kind,
            source: TrackSource::from_proto(info.source),
            muted: info.muted,
            width: info.width,
            height: info.height,
            mime_type: info.mime_type.clone(),
        })
    }
}

impl Participant {
    pub(crate) fn from_proto(info: &proto::ParticipantInfo) -> Participant {
        Participant {
            sid: info.sid.clone(),
            identity: info.identity.clone(),
            name: info.name.clone(),
            metadata: info.metadata.clone(),
            attributes: info.attributes.clone(),
            tracks: info
                .tracks
                .iter()
                .filter_map(TrackPublication::from_proto)
                .collect(),
        }
    }

    /// Its track `sid`.
    pub fn track(&self, sid: &str) -> Option<&TrackPublication> {
        self.tracks.iter().find(|t| t.sid == sid)
    }
}
