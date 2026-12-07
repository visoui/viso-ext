//! A room: the app's handle to it, what it tells, and what the app does
//! in it.

use std::sync::{Arc, Mutex, MutexGuard, Weak};
use std::time::Duration;

use viso_rtc::{
    AudioSource, DataChannel, IceServer, LocalAudio, LocalVideo, VideoCodec, VideoInput,
};

use crate::engine::{self, Command, Publish};
use crate::participant::{ConnectionQuality, Participant, Speaker, TrackPublication, TrackSource};
use crate::queue::{Queue, answer};
use crate::{Error, Result};

/// How to join a room.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct RoomOptions {
    /// Whether every track published is subscribed to as it comes, else
    /// only those [`Room::set_subscribed`] asks for.
    pub auto_subscribe: bool,
    /// The STUN and TURN servers to reach the server's media through; the
    /// ones the server names where `None`.
    pub ice_servers: Option<Vec<IceServer>>,
    /// How long joining may take, to the media connected.
    pub timeout: Duration,
    /// The codecs pictures may go in, each way, the better first: every
    /// one unless set. A track published goes in the first of them the
    /// server takes and this side sends (AV1 and H.265 on a hardware
    /// encoder only), H.264 coded too for those that cannot decode it once
    /// the server asks; tracks subscribed to come in one this side decodes.
    pub video_codecs: Vec<VideoCodec>,
}

impl Default for RoomOptions {
    fn default() -> RoomOptions {
        RoomOptions {
            auto_subscribe: true,
            ice_servers: None,
            timeout: Duration::from_secs(15),
            video_codecs: VideoCodec::ALL.to_vec(),
        }
    }
}

impl RoomOptions {
    pub fn auto_subscribe(mut self, on: bool) -> RoomOptions {
        self.auto_subscribe = on;
        self
    }

    pub fn ice_servers(mut self, servers: Vec<IceServer>) -> RoomOptions {
        self.ice_servers = Some(servers);
        self
    }

    pub fn timeout(mut self, timeout: Duration) -> RoomOptions {
        self.timeout = timeout;
        self
    }

    pub fn video_codecs(mut self, codecs: impl IntoIterator<Item = VideoCodec>) -> RoomOptions {
        self.video_codecs = codecs.into_iter().collect();
        self
    }
}

/// Where the room's connection stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum ConnectionState {
    Connected,
    /// The connection was lost and is being resumed.
    Reconnecting,
    Disconnected,
}

/// Why the room was left.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum DisconnectReason {
    /// The app left it.
    Left,
    /// The server sent this participant away: removed, the room closed or
    /// deleted, the same identity joined elsewhere, the server shut down.
    Server(String),
    /// The connection was lost and could not be resumed.
    Lost(String),
}

/// A track of another participant's, subscribed to.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub enum RemoteTrack {
    /// Sound, playing on the device as it comes.
    Audio(viso_rtc::RemoteAudio),
    /// Pictures, decoded as they come, for a view
    /// ([`RemoteVideo::show_as`](viso_rtc::RemoteVideo)) or the app.
    Video(viso_rtc::RemoteVideo),
}

/// Data a participant sent.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct DataMessage {
    /// Who sent it; `None` for the server.
    pub from: Option<String>,
    pub payload: Vec<u8>,
    pub topic: Option<String>,
    /// Whether it came on the reliable channel, else the lossy one.
    pub reliable: bool,
}

/// What the room tells, from [`Room::next_event`].
#[derive(Debug, Clone)]
#[non_exhaustive]
pub enum RoomEvent {
    ParticipantJoined(Participant),
    ParticipantLeft(Participant),
    /// A participant's name, metadata or attributes changed.
    ParticipantUpdated(Participant),
    TrackPublished {
        participant: Participant,
        publication: TrackPublication,
    },
    TrackUnpublished {
        participant: Participant,
        publication: TrackPublication,
    },
    /// A track is subscribed to: its media comes.
    TrackSubscribed {
        participant: Participant,
        publication: TrackPublication,
        track: RemoteTrack,
    },
    TrackUnsubscribed {
        participant: Participant,
        publication: TrackPublication,
    },
    /// A participant's track was muted or unmuted; this participant's own
    /// where the server muted it.
    TrackMuted {
        participant: Participant,
        publication: TrackPublication,
        muted: bool,
    },
    /// Who speaks now, loudest first; empty when no one does.
    ActiveSpeakers(Vec<Speaker>),
    ConnectionQuality {
        participant: Participant,
        quality: ConnectionQuality,
    },
    Data(DataMessage),
    RoomMetadata(String),
    ConnectionState(ConnectionState),
    /// The room was left; nothing comes after.
    Disconnected(DisconnectReason),
}

/// How a track is published.
#[derive(Debug, Clone, Default)]
#[non_exhaustive]
pub struct PublishOptions {
    /// The name the others see it by.
    pub name: String,
    /// Where its media comes from, as the others are told; the
    /// microphone for sound and the camera for pictures where unknown.
    pub source: TrackSource,
}

impl PublishOptions {
    pub fn name(mut self, name: impl Into<String>) -> PublishOptions {
        self.name = name.into();
        self
    }

    pub fn source(mut self, source: TrackSource) -> PublishOptions {
        self.source = source;
        self
    }
}

/// How data is sent.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct DataOptions {
    /// Delivered, in order (the default), else at most once, never sent
    /// again, for state the next message replaces.
    pub reliable: bool,
    pub topic: Option<String>,
    /// The identities of those it goes to; everyone where empty.
    pub to: Vec<String>,
}

impl Default for DataOptions {
    fn default() -> DataOptions {
        DataOptions {
            reliable: true,
            topic: None,
            to: Vec::new(),
        }
    }
}

impl DataOptions {
    /// At most once, never sent again.
    pub fn lossy(mut self) -> DataOptions {
        self.reliable = false;
        self
    }

    pub fn topic(mut self, topic: impl Into<String>) -> DataOptions {
        self.topic = Some(topic.into());
        self
    }

    /// To the participant of `identity`, beside any named before.
    pub fn to(mut self, identity: impl Into<String>) -> DataOptions {
        self.to.push(identity.into());
        self
    }
}

/// What the room is, as last heard.
#[derive(Debug, Clone, Default)]
pub(crate) struct RoomInfo {
    pub(crate) sid: String,
    pub(crate) name: String,
    pub(crate) metadata: String,
}

/// What the room's handles read, the driver keeping it.
pub(crate) struct Snapshot {
    pub(crate) room: RoomInfo,
    pub(crate) local: Participant,
    pub(crate) remotes: Vec<Participant>,
    pub(crate) speakers: Vec<Speaker>,
    pub(crate) state: ConnectionState,
}

/// What the app's handles and the driver share.
pub(crate) struct Shared {
    pub(crate) commands: Queue<Command>,
    pub(crate) events: Queue<RoomEvent>,
    pub(crate) snapshot: Mutex<Snapshot>,
    /// The publisher's data channels: reliable, lossy.
    pub(crate) channels: [DataChannel; 2],
}

impl Shared {
    pub(crate) fn snapshot(&self) -> MutexGuard<'_, Snapshot> {
        self.snapshot.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn command(&self, command: Command) -> Result<()> {
        self.commands.push(command).map_err(|_| Error::Disconnected)
    }
}

/// The app's hold on the room: the last dropped leaves it.
struct Hold {
    shared: Arc<Shared>,
}

impl Drop for Hold {
    fn drop(&mut self) {
        let _ = self.shared.command(Command::Leave(None));
    }
}

/// A room joined. Clones share it; dropping the last leaves it, as
/// [`disconnect`](Self::disconnect) does.
#[derive(Clone)]
pub struct Room {
    hold: Arc<Hold>,
}

impl std::fmt::Debug for Room {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Room")
            .field("name", &self.name())
            .field("state", &self.connection_state())
            .finish_non_exhaustive()
    }
}

impl Room {
    /// Joins the room `token` is for on the server at `url` (`wss://…`),
    /// answering once the media is connected.
    pub async fn connect(url: &str, token: &str, options: RoomOptions) -> Result<Room> {
        let shared = engine::start(url, token, options).await?;
        Ok(Room {
            hold: Arc::new(Hold { shared }),
        })
    }

    fn shared(&self) -> &Arc<Shared> {
        &self.hold.shared
    }

    /// The next event; `None` once the room was left and every event
    /// before was taken. One task takes them.
    pub async fn next_event(&self) -> Option<RoomEvent> {
        self.shared().events.next().await
    }

    pub fn name(&self) -> String {
        self.shared().snapshot().room.name.clone()
    }

    /// The server's id for the room (`RM_…`).
    pub fn sid(&self) -> String {
        self.shared().snapshot().room.sid.clone()
    }

    pub fn metadata(&self) -> String {
        self.shared().snapshot().room.metadata.clone()
    }

    pub fn connection_state(&self) -> ConnectionState {
        self.shared().snapshot().state
    }

    /// This participant, as the server has it.
    pub fn local_participant(&self) -> Participant {
        self.shared().snapshot().local.clone()
    }

    /// The others in the room, in the order they came.
    pub fn participants(&self) -> Vec<Participant> {
        self.shared().snapshot().remotes.clone()
    }

    /// The participant of `identity`, where in the room.
    pub fn participant(&self, identity: &str) -> Option<Participant> {
        let snapshot = self.shared().snapshot();
        snapshot
            .remotes
            .iter()
            .find(|p| p.identity == identity)
            .cloned()
    }

    /// Who speaks now, loudest first.
    pub fn active_speakers(&self) -> Vec<Speaker> {
        self.shared().snapshot().speakers.clone()
    }

    /// Publishes a track of sound from `source`, answering once the server
    /// took it.
    pub async fn publish_audio(
        &self,
        source: AudioSource,
        options: PublishOptions,
    ) -> Result<LocalAudioTrack> {
        let (answerer, answer) = answer();
        self.shared().command(Command::Publish(Publish::Audio {
            source,
            options,
            answer: answerer,
        }))?;
        let (sid, audio) = answer.get().await.ok_or(Error::Disconnected)??;
        Ok(LocalAudioTrack {
            publication: Publication::new(self.shared(), sid),
            audio,
        })
    }

    /// Publishes a track of pictures the app hands in as `input` says,
    /// answering once the server took it.
    pub async fn publish_video(
        &self,
        input: VideoInput,
        options: PublishOptions,
    ) -> Result<LocalVideoTrack> {
        let (answerer, answer) = answer();
        self.shared().command(Command::Publish(Publish::Video {
            input,
            options,
            answer: answerer,
        }))?;
        let (sid, video) = answer.get().await.ok_or(Error::Disconnected)??;
        Ok(LocalVideoTrack {
            publication: Publication::new(self.shared(), sid),
            video,
        })
    }

    /// Sends `payload` to the room's participants, as `options` say,
    /// answering once it went.
    pub async fn send_data(&self, payload: impl Into<Vec<u8>>, options: DataOptions) -> Result<()> {
        let shared = self.shared();
        let packet = {
            let snapshot = shared.snapshot();
            engine::user_packet(&snapshot.local, payload.into(), &options)
        };
        // A publisher not yet connected is, for the data to go.
        shared.command(Command::NeedPublisher)?;
        let channel = &shared.channels[usize::from(!options.reliable)];
        channel.send(packet).await.map_err(Error::Rtc)
    }

    /// Subscribes to the track `sid`, its [`RoomEvent::TrackSubscribed`]
    /// coming once its media does, or lets it go, its
    /// [`RoomEvent::TrackUnsubscribed`] coming at once.
    pub fn set_subscribed(&self, sid: &str, subscribed: bool) -> Result<()> {
        self.shared().command(Command::Subscribe {
            sid: sid.to_owned(),
            subscribed,
        })
    }

    /// Pauses or resumes the track `sid` subscribed to: the server sends
    /// none of it while it is paused, sparing the path.
    pub fn set_track_enabled(&self, sid: &str, enabled: bool) -> Result<()> {
        self.shared().command(Command::TrackSettings {
            sid: sid.to_owned(),
            enabled: Some(enabled),
            size: None,
        })
    }

    /// The size the video `sid` subscribed to is shown at, for the server
    /// to send the layer that fits it where the track comes in layers;
    /// `0, 0` for the best there is.
    pub fn set_video_size(&self, sid: &str, width: u32, height: u32) -> Result<()> {
        self.shared().command(Command::TrackSettings {
            sid: sid.to_owned(),
            enabled: None,
            size: Some((width, height)),
        })
    }

    /// Changes this participant's name, metadata or attributes, where the
    /// token lets it: the others are told.
    pub fn set_metadata(&self, metadata: impl Into<String>) -> Result<()> {
        self.shared().command(Command::Metadata {
            name: None,
            metadata: Some(metadata.into()),
        })
    }

    pub fn set_name(&self, name: impl Into<String>) -> Result<()> {
        self.shared().command(Command::Metadata {
            name: Some(name.into()),
            metadata: None,
        })
    }

    /// Leaves the room, telling the server, and answers once it did.
    pub async fn disconnect(&self) {
        let (answerer, answer) = answer();
        if self
            .shared()
            .command(Command::Leave(Some(answerer)))
            .is_ok()
        {
            answer.get().await;
        }
    }
}

/// A track this participant publishes.
#[derive(Clone)]
struct Publication {
    sid: String,
    shared: Weak<Shared>,
}

impl Publication {
    fn new(shared: &Arc<Shared>, sid: String) -> Publication {
        Publication {
            sid,
            shared: Arc::downgrade(shared),
        }
    }

    fn command(&self, command: Command) {
        if let Some(shared) = self.shared.upgrade() {
            let _ = shared.command(command);
        }
    }
}

/// A track of sound this participant publishes. Clones share it.
#[derive(Clone)]
pub struct LocalAudioTrack {
    publication: Publication,
    audio: LocalAudio,
}

impl std::fmt::Debug for LocalAudioTrack {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LocalAudioTrack")
            .field("sid", &self.publication.sid)
            .finish_non_exhaustive()
    }
}

impl LocalAudioTrack {
    /// The server's id for it (`TR_…`).
    pub fn sid(&self) -> &str {
        &self.publication.sid
    }

    /// The track as the call carries it: its level, its samples pushed.
    pub fn audio(&self) -> &LocalAudio {
        &self.audio
    }

    /// Mutes or unmutes it; the others are told.
    pub fn set_muted(&self, muted: bool) {
        self.audio.set_muted(muted);
        self.publication.command(Command::Mute {
            sid: self.publication.sid.clone(),
            muted,
        });
    }

    /// Takes it out of the room for good.
    pub fn unpublish(&self) {
        self.audio.stop();
        self.publication.command(Command::Unpublish {
            sid: self.publication.sid.clone(),
        });
    }
}

/// A track of pictures this participant publishes. Clones share it.
#[derive(Clone)]
pub struct LocalVideoTrack {
    publication: Publication,
    video: LocalVideo,
}

impl std::fmt::Debug for LocalVideoTrack {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LocalVideoTrack")
            .field("sid", &self.publication.sid)
            .finish_non_exhaustive()
    }
}

impl LocalVideoTrack {
    /// The server's id for it (`TR_…`).
    pub fn sid(&self) -> &str {
        &self.publication.sid
    }

    /// The track as the call carries it: pictures pushed into it, the
    /// camera or a screen sent through it.
    pub fn video(&self) -> &LocalVideo {
        &self.video
    }

    /// Mutes or unmutes it; the others are told.
    pub fn set_muted(&self, muted: bool) {
        self.video.set_muted(muted);
        self.publication.command(Command::Mute {
            sid: self.publication.sid.clone(),
            muted,
        });
    }

    /// Takes it out of the room for good.
    pub fn unpublish(&self) {
        self.video.stop();
        self.publication.command(Command::Unpublish {
            sid: self.publication.sid.clone(),
        });
    }
}
