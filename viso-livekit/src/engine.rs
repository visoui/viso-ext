//! The room's driver: the signal connection and the two peers, the
//! publisher this side offers and the subscriber the server offers, run
//! on a thread of the room's own, or on the page in the browser; the app's
//! handles talk to it through a queue of commands, and read what it keeps.

use std::future::{Future, poll_fn};
use std::pin::{Pin, pin};
use std::sync::{Arc, Mutex};
use std::task::Poll;
use std::time::Duration;

use livekit_protocol as proto;
use prost::Message as _;
use proto::signal_request::Message as Request;
use proto::signal_response::Message as Response;
use serde_json::{Value, json};
use viso_net::Client;
use viso_rtc::{
    AudioSource, Config, DataChannel, Delivery, Event, IceServer, LocalAudio, LocalVideo, Peer,
    State, VideoCodec, VideoInput,
};
use web_time::{Instant, SystemTime, UNIX_EPOCH};

use crate::participant::{ConnectionQuality, Participant, Speaker, TrackPublication, TrackSource};
use crate::queue::{Answerer, Queue, answer};
use crate::room::{
    ConnectionState, DataMessage, DataOptions, DisconnectReason, PublishOptions, RemoteTrack,
    RoomEvent, RoomInfo, RoomOptions, Shared, Snapshot,
};
use crate::signal::{self, Opening, Resume, Signal};
use crate::{Error, Result};

/// What the app's handles ask of the driver.
pub(crate) enum Command {
    Publish(Publish),
    Mute {
        sid: String,
        muted: bool,
    },
    Subscribe {
        sid: String,
        subscribed: bool,
    },
    Metadata {
        name: Option<String>,
        metadata: Option<String>,
    },
    /// How a track subscribed to is sent: paused or not, and the size it
    /// is shown at.
    TrackSettings {
        sid: String,
        enabled: Option<bool>,
        size: Option<(u32, u32)>,
    },
    /// The app took a track of its own out of the room.
    Unpublish {
        sid: String,
    },
    /// Data is to go: the publisher is to be connected.
    NeedPublisher,
    /// Leave the room, answering once it was left.
    Leave(Option<Answerer<()>>),
}

/// A track to publish, and where to answer with it.
pub(crate) enum Publish {
    Audio {
        source: AudioSource,
        options: PublishOptions,
        answer: Answerer<Result<(String, LocalAudio)>>,
    },
    Video {
        input: VideoInput,
        options: PublishOptions,
        answer: Answerer<Result<(String, LocalVideo)>>,
    },
}

/// A track added to the publisher, the server's id for it awaited.
enum Reply {
    Audio(LocalAudio, Answerer<Result<(String, LocalAudio)>>),
    Video(LocalVideo, Answerer<Result<(String, LocalVideo)>>, Codecs),
    /// The copy of the track `sid`'s pictures, coded in its backup codec.
    Copy {
        sid: String,
        copy: LocalVideo,
    },
}

/// The codec a track of pictures goes in, and the one it is coded again
/// in, once the server asks, for those that cannot decode the first.
#[derive(Clone, Copy, Default)]
struct Codecs {
    primary: Option<VideoCodec>,
    backup: Option<VideoCodec>,
}

impl Reply {
    fn give(self, sid: Result<String>) -> Option<Local> {
        match self {
            Reply::Audio(audio, answer) => match sid {
                Ok(sid) => {
                    answer.give(Ok((sid, audio.clone())));
                    Some(Local::Audio(audio))
                }
                Err(error) => {
                    audio.stop();
                    answer.give(Err(error));
                    None
                }
            },
            Reply::Copy { copy, .. } => {
                copy.stop();
                None
            }
            Reply::Video(video, answer, _) => match sid {
                Ok(sid) => {
                    answer.give(Ok((sid, video.clone())));
                    Some(Local::Video(video))
                }
                Err(error) => {
                    video.stop();
                    answer.give(Err(error));
                    None
                }
            },
        }
    }
}

/// A track this side publishes.
enum Local {
    Audio(LocalAudio),
    Video(LocalVideo),
}

impl Local {
    fn set_muted(&self, muted: bool) {
        match self {
            Local::Audio(audio) => audio.set_muted(muted),
            Local::Video(video) => video.set_muted(muted),
        }
    }

    fn stop(&self) {
        match self {
            Local::Audio(audio) => audio.stop(),
            Local::Video(video) => video.stop(),
        }
    }
}

/// What woke the driver.
enum Woke {
    Signal(Result<Option<Box<Response>>>),
    /// The signal connection opened again, with the server's first
    /// message on it, or not.
    Reopened(Box<Result<(Signal, Response)>>),
    Publisher(Option<Event>),
    Subscriber(Option<Event>),
    Command(Option<Command>),
    Data(usize, Option<viso_rtc::Message>),
    Tick,
}

/// A track this side publishes: the server's id for it and its own, and
/// what the server has of it, for a session resumed to keep it.
struct Published {
    sid: String,
    cid: String,
    info: proto::TrackInfo,
    local: Local,
    codecs: Codecs,
    /// Its pictures coded in the backup codec, once the server asked.
    copy: Option<LocalVideo>,
}

impl Published {
    fn stop(&self) {
        self.local.stop();
        if let Some(copy) = &self.copy {
            copy.stop();
        }
    }
}

/// The codec a server or a client names (`h264`, `video/H264`), where it
/// is one pictures go in here.
fn codec_named(name: &str) -> Option<VideoCodec> {
    let name = name.to_ascii_lowercase();
    VideoCodec::ALL
        .into_iter()
        .find(|c| c.media_type().trim_start_matches("video/") == name.trim_start_matches("video/"))
}

/// The name the server knows `codec` by.
fn codec_name(codec: VideoCodec) -> String {
    codec.media_type().trim_start_matches("video/").to_owned()
}

/// A session being resumed: the attempts made, and when the media must be
/// back by once the signal is.
struct Reconnecting {
    attempts: u32,
    deadline: Option<Instant>,
}

/// A future of the driver's own, run with it.
type Pending<T> = Pin<Box<dyn Future<Output = T> + Send>>;

/// How many times a lost session is tried to be resumed.
const ATTEMPTS: u32 = 10;

/// How long to wait before the attempt `n` to resume: none for the first,
/// then longer each time, up to 7 s.
fn backoff(n: u32) -> Duration {
    Duration::from_millis(u64::from(n * n) * 300).min(Duration::from_secs(7))
}

/// How a track subscribed to is sent, as the app asked.
struct Settings {
    sid: String,
    enabled: bool,
    width: u32,
    height: u32,
}

/// A remote track subscribed to, by its participant's and its own sid.
struct Subscribed {
    participant: String,
    track: String,
}

/// A remote track come before its participant or publication was heard
/// of.
struct Held {
    participant: String,
    track: String,
    remote: RemoteTrack,
}

struct Engine {
    shared: Arc<Shared>,
    client: Client,
    url: String,
    /// The token to open the signal with, as the server last refreshed it.
    token: String,
    auto_subscribe: bool,
    timeout: Duration,
    /// The signal connection, but while it is opened again.
    signal: Option<Signal>,
    reopening: Option<Pending<Result<(Signal, Response)>>>,
    reconnecting: Option<Reconnecting>,
    /// The server's last offer to the subscriber and its answer, for a
    /// session resumed to go on from.
    last_offer: Option<proto::SessionDescription>,
    last_answer: Option<proto::SessionDescription>,
    /// Tracks the app let go of, where tracks are subscribed to as they
    /// come.
    let_go: Vec<String>,
    settings: Vec<Settings>,
    publisher: Peer,
    subscriber: Peer,
    subscriber_primary: bool,
    /// The data channels the server opened, and whether each is the
    /// reliable one.
    incoming: Vec<(DataChannel, bool)>,
    /// What goes to the server once the driver is through with what woke
    /// it.
    outbox: Vec<Request>,
    /// The publisher's offer in flight, by its id, and whether another is
    /// wanted after.
    offering: Option<u32>,
    /// Whether the offer `offering` names is still to be made.
    offer_wanted: bool,
    again: bool,
    offers: u32,
    /// Tracks added, awaiting the server's id, by their own; and those
    /// published.
    pending: Vec<(String, Reply)>,
    published: Vec<Published>,
    /// The codecs a track of pictures may be published in, the better
    /// first: the app's that the server takes.
    video_codecs: Vec<VideoCodec>,
    subscribed: Vec<Subscribed>,
    held: Vec<Held>,
    speakers: Vec<Speaker>,
    /// Participants' versions, for updates to be taken in order.
    versions: Vec<(String, u32)>,
    ping_interval: Duration,
    ping_timeout: Duration,
    next_ping: Instant,
    /// When the server was last heard from: any message counts.
    last_heard: Instant,
    rtt: i64,
    states: [State; 2],
    ready: Option<Answerer<Result<()>>>,
}

/// Joins the room, starting its driver; answers once the media is
/// connected.
pub(crate) async fn start(url: &str, token: &str, options: RoomOptions) -> Result<Arc<Shared>> {
    let client = Client::new();
    let opening = Opening {
        url,
        token,
        auto_subscribe: options.auto_subscribe,
        resume: None,
    };
    let joining = async {
        let mut signal = Signal::open(&client, &opening).await?;
        loop {
            match signal.receive().await? {
                Some(Response::Join(join)) => return Ok((signal, join)),
                Some(Response::Leave(leave)) => {
                    return Err(Error::Refused {
                        status: 0,
                        reason: format!("{:?}", reason_of(leave.reason)),
                    });
                }
                Some(_) => {}
                None => return Err(Error::Signal("closed before the join".into())),
            }
        }
    };
    let (signal, join) = within(options.timeout, joining).await??;
    let wanted = if options.video_codecs.is_empty() {
        VideoCodec::ALL.to_vec()
    } else {
        options.video_codecs.clone()
    };
    let taken: Vec<VideoCodec> = join
        .enabled_publish_codecs
        .iter()
        .filter_map(|c| codec_named(&c.mime))
        .collect();
    let mut video_codecs: Vec<VideoCodec> = wanted
        .iter()
        .copied()
        .filter(|c| taken.is_empty() || taken.contains(c))
        .collect();
    if video_codecs.is_empty() {
        video_codecs.push(VideoCodec::H264);
    }
    let mut config = Config::new().video_codecs(wanted);
    let servers = match options.ice_servers {
        Some(servers) => servers,
        None => join.ice_servers.iter().filter_map(ice_server).collect(),
    };
    for server in servers {
        config = config.ice_server(server);
    }
    let publisher = Peer::new(config.clone())?;
    let subscriber = Peer::new(config)?;
    let reliable = publisher.open_channel("_reliable", Delivery::Ordered)?;
    let lossy = publisher.open_channel("_lossy", Delivery::Unreliable)?;
    let room = join.room.as_ref();
    let shared = Arc::new(Shared {
        commands: Queue::default(),
        events: Queue::default(),
        snapshot: Mutex::new(Snapshot {
            room: RoomInfo {
                sid: room.map(|r| r.sid.clone()).unwrap_or_default(),
                name: room.map(|r| r.name.clone()).unwrap_or_default(),
                metadata: room.map(|r| r.metadata.clone()).unwrap_or_default(),
            },
            local: join
                .participant
                .as_ref()
                .map(Participant::from_proto)
                .ok_or_else(|| Error::Protocol("a join without its participant".into()))?,
            remotes: Vec::new(),
            speakers: Vec::new(),
            state: ConnectionState::Connected,
        }),
        channels: [reliable, lossy],
    });
    let (ready, connected) = answer();
    let now = Instant::now();
    let ping_interval = Duration::from_secs(u64::from(join.ping_interval.max(1).unsigned_abs()));
    let mut engine = Engine {
        shared: shared.clone(),
        client,
        url: url.to_owned(),
        token: token.to_owned(),
        auto_subscribe: options.auto_subscribe,
        timeout: options.timeout,
        signal: Some(signal),
        reopening: None,
        reconnecting: None,
        last_offer: None,
        last_answer: None,
        let_go: Vec::new(),
        settings: Vec::new(),
        publisher,
        subscriber,
        subscriber_primary: join.subscriber_primary,
        incoming: Vec::new(),
        outbox: Vec::new(),
        offering: None,
        offer_wanted: false,
        again: false,
        offers: 0,
        pending: Vec::new(),
        published: Vec::new(),
        video_codecs,
        subscribed: Vec::new(),
        held: Vec::new(),
        speakers: Vec::new(),
        versions: Vec::new(),
        ping_interval,
        ping_timeout: Duration::from_secs(u64::from(join.ping_timeout.max(1).unsigned_abs())),
        next_ping: now + ping_interval,
        last_heard: now,
        rtt: 0,
        states: [State::New; 2],
        ready: Some(ready),
    };
    // Those already in the room, as if they came now.
    engine.update(&join.other_participants);
    if !join.subscriber_primary || join.fast_publish {
        engine.negotiate();
    }
    spawn(engine)?;
    match within(options.timeout, connected.get()).await {
        Ok(Some(Ok(()))) => Ok(shared),
        Ok(Some(Err(error))) => Err(error),
        Ok(None) => Err(Error::Disconnected),
        Err(error) => {
            let _ = shared.commands.push(Command::Leave(None));
            Err(error)
        }
    }
}

/// Runs the driver on a thread of its own; on the web, on the page.
#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
fn spawn(engine: Engine) -> Result<()> {
    std::thread::Builder::new()
        .name("viso-livekit".into())
        .spawn(move || viso_net::block_on(engine.run()))
        .map(drop)
        .map_err(|e| Error::Signal(e.to_string()))
}

#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
fn spawn(engine: Engine) -> Result<()> {
    wasm_bindgen_futures::spawn_local(engine.run());
    Ok(())
}

/// `future`'s output, or [`Error::Timeout`] past `limit`.
async fn within<F: Future>(limit: Duration, future: F) -> Result<F::Output> {
    let mut future = pin!(future);
    let mut timer = pin!(viso_net::sleep(limit));
    poll_fn(|cx| {
        if let Poll::Ready(out) = future.as_mut().poll(cx) {
            return Poll::Ready(Ok(out));
        }
        if timer.as_mut().poll(cx).is_ready() {
            return Poll::Ready(Err(Error::Timeout));
        }
        Poll::Pending
    })
    .await
}

/// A server of the join's, as the peers take it.
fn ice_server(server: &proto::IceServer) -> Option<IceServer> {
    let (first, rest) = server.urls.split_first()?;
    let mut ice = IceServer::new(first.clone());
    for url in rest {
        ice = ice.url(url.clone());
    }
    if !server.username.is_empty() {
        ice = ice.credentials(server.username.clone(), server.credential.clone());
    }
    Some(ice)
}

fn reason_of(reason: i32) -> proto::DisconnectReason {
    proto::DisconnectReason::try_from(reason).unwrap_or(proto::DisconnectReason::UnknownReason)
}

fn millis_now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as i64)
}

/// A user packet of `local`'s carrying `payload`, as it goes on a data
/// channel.
pub(crate) fn user_packet(local: &Participant, payload: Vec<u8>, options: &DataOptions) -> Vec<u8> {
    // The channel it goes on says how it is delivered.
    proto::DataPacket {
        participant_identity: local.identity.clone(),
        participant_sid: local.sid.clone(),
        destination_identities: options.to.clone(),
        value: Some(proto::data_packet::Value::User(proto::UserPacket {
            payload,
            topic: options.topic.clone(),
            ..Default::default()
        })),
        ..Default::default()
    }
    .encode_to_vec()
}

/// The participant's and the track's sid a subscriber's track carries in
/// its stream id (`PA_…|TR_…`) and track id.
fn sids_of(stream: &str, track: &str) -> (String, String) {
    match stream.split_once('|') {
        Some((participant, rest)) if rest.starts_with("TR") => {
            (participant.to_owned(), rest.to_owned())
        }
        Some((participant, _)) => (participant.to_owned(), track.to_owned()),
        None => (stream.to_owned(), track.to_owned()),
    }
}

impl Engine {
    async fn run(mut self) {
        let reason = loop {
            self.offer().await;
            self.flush().await;
            let woke = self.wait().await;
            let left = match woke {
                Woke::Signal(Ok(Some(message))) => {
                    self.last_heard = Instant::now();
                    self.signal(*message).await
                }
                Woke::Signal(Ok(None)) => self.lose(
                    proto::ReconnectReason::RrSignalDisconnected,
                    "the server closed the signal".into(),
                ),
                Woke::Signal(Err(error)) => self.lose(
                    proto::ReconnectReason::RrSignalDisconnected,
                    error.to_string(),
                ),
                Woke::Reopened(opened) => {
                    self.reopening = None;
                    self.reopened(*opened).await
                }
                Woke::Publisher(Some(event)) => self.peer_event(0, event),
                Woke::Subscriber(Some(event)) => self.peer_event(1, event),
                Woke::Publisher(None) | Woke::Subscriber(None) => {
                    Some(DisconnectReason::Lost("a connection closed".into()))
                }
                Woke::Command(Some(Command::Leave(answer))) => {
                    self.leave(answer).await;
                    return;
                }
                Woke::Command(Some(command)) => {
                    self.command(command);
                    None
                }
                Woke::Command(None) => Some(DisconnectReason::Left),
                Woke::Data(at, Some(message)) => {
                    let reliable = self.incoming[at].1;
                    self.data(message.as_bytes(), reliable);
                    None
                }
                Woke::Data(at, None) => {
                    self.incoming.remove(at);
                    None
                }
                Woke::Tick => self.tick(),
            };
            if let Some(reason) = left {
                break reason;
            }
        };
        self.flush().await;
        self.end(reason);
    }

    /// Sends what the handlers queued; kept while the signal is opened
    /// again.
    async fn flush(&mut self) {
        let Some(signal) = &self.signal else {
            return;
        };
        for request in std::mem::take(&mut self.outbox) {
            if let Err(error) = signal.send(request).await {
                log::debug!("viso-livekit: a request did not go: {error}");
            }
        }
    }

    async fn wait(&mut self) -> Woke {
        let Engine {
            shared,
            signal,
            reopening,
            reconnecting,
            publisher,
            subscriber,
            incoming,
            next_ping,
            ..
        } = self;
        let mut command = pin!(shared.commands.next());
        let mut signal = pin!(async {
            match signal {
                Some(signal) => signal.receive().await,
                None => std::future::pending().await,
            }
        });
        let mut published = pin!(publisher.next_event());
        let mut subscribed = pin!(subscriber.next_event());
        let wake = match reconnecting.as_ref().and_then(|r| r.deadline) {
            Some(deadline) => deadline.min(*next_ping),
            None => *next_ping,
        };
        let mut tick = pin!(viso_net::sleep(
            wake.saturating_duration_since(Instant::now())
        ));
        let mut data: Vec<Pin<Box<dyn Future<Output = Option<viso_rtc::Message>> + '_>>> = incoming
            .iter()
            .map(|(channel, _)| Box::pin(channel.receive()) as Pin<Box<_>>)
            .collect();
        poll_fn(|cx| {
            if let Poll::Ready(command) = command.as_mut().poll(cx) {
                return Poll::Ready(Woke::Command(command));
            }
            if let Poll::Ready(message) = signal.as_mut().poll(cx) {
                return Poll::Ready(Woke::Signal(message.map(|m| m.map(Box::new))));
            }
            if let Some(opening) = reopening.as_mut()
                && let Poll::Ready(opened) = opening.as_mut().poll(cx)
            {
                return Poll::Ready(Woke::Reopened(Box::new(opened)));
            }
            if let Poll::Ready(event) = published.as_mut().poll(cx) {
                return Poll::Ready(Woke::Publisher(event));
            }
            if let Poll::Ready(event) = subscribed.as_mut().poll(cx) {
                return Poll::Ready(Woke::Subscriber(event));
            }
            for (at, receiving) in data.iter_mut().enumerate() {
                if let Poll::Ready(message) = receiving.as_mut().poll(cx) {
                    return Poll::Ready(Woke::Data(at, message));
                }
            }
            if tick.as_mut().poll(cx).is_ready() {
                return Poll::Ready(Woke::Tick);
            }
            Poll::Pending
        })
        .await
    }

    fn tell(&self, event: RoomEvent) {
        let _ = self.shared.events.push(event);
    }

    /// Has the publisher's offer made, where no track waits for the
    /// server's id and none is in flight; else once they are through.
    fn negotiate(&mut self) {
        if !self.pending.is_empty() || self.offering.is_some() {
            self.again = true;
            return;
        }
        self.again = false;
        self.offers += 1;
        self.offering = Some(self.offers);
        self.offer_wanted = true;
    }

    /// Makes the offer [`negotiate`](Self::negotiate) asked for.
    async fn offer(&mut self) {
        if !std::mem::take(&mut self.offer_wanted) {
            return;
        }
        match self.publisher.create_offer().await {
            Ok(sdp) => self.outbox.push(Request::Offer(proto::SessionDescription {
                r#type: "offer".into(),
                sdp,
                id: self.offers,
                ..Default::default()
            })),
            Err(error) => {
                self.offering = None;
                if error != viso_rtc::Error::NothingToOffer {
                    log::warn!("viso-livekit: the publisher's offer failed: {error}");
                }
            }
        }
    }

    /// A message from the server; the reason the room is left, where it
    /// is.
    async fn signal(&mut self, message: Response) -> Option<DisconnectReason> {
        match message {
            Response::Answer(answer) => {
                if self
                    .offering
                    .is_some_and(|id| answer.id == 0 || answer.id == id)
                {
                    self.offering = None;
                    if let Err(error) = self.publisher.accept_answer(&answer.sdp).await {
                        log::warn!("viso-livekit: the publisher's answer failed: {error}");
                    }
                    if self.again {
                        self.negotiate();
                    }
                }
            }
            Response::Offer(offer) => match self.subscriber.accept_offer(&offer.sdp).await {
                Ok(sdp) => {
                    let answer = proto::SessionDescription {
                        r#type: "answer".into(),
                        sdp,
                        id: offer.id,
                        ..Default::default()
                    };
                    self.last_answer = Some(answer.clone());
                    self.last_offer = Some(offer);
                    self.outbox.push(Request::Answer(answer));
                }
                Err(error) => log::warn!("viso-livekit: the subscriber's offer failed: {error}"),
            },
            Response::RefreshToken(token) => self.token = token,
            Response::Trickle(trickle) => self.trickle(&trickle),
            Response::Update(update) => self.update(&update.participants),
            Response::TrackPublished(published) => self.published(published),
            Response::TrackUnpublished(unpublished) => {
                self.unpublished_by_server(&unpublished.track_sid)
            }
            Response::Mute(mute) => self.muted_by_server(&mute.sid, mute.muted),
            Response::SubscribedQualityUpdate(update) => self.wanted(&update),
            Response::SpeakersChanged(changed) => self.speakers(&changed.speakers),
            Response::ConnectionQuality(update) => {
                for info in &update.updates {
                    if let Some(participant) = self.participant(&info.participant_sid) {
                        self.tell(RoomEvent::ConnectionQuality {
                            participant,
                            quality: ConnectionQuality::from_proto(info.quality),
                        });
                    }
                }
            }
            Response::RoomUpdate(update) => {
                if let Some(room) = update.room {
                    self.shared.snapshot().room.metadata = room.metadata.clone();
                    self.tell(RoomEvent::RoomMetadata(room.metadata));
                }
            }
            Response::PongResp(pong) => {
                self.rtt = (millis_now() - pong.last_ping_timestamp).max(0);
            }
            Response::Leave(leave) => return self.sent_away(&leave),
            _ => {}
        }
        None
    }

    /// A candidate of the server's, for the peer it names.
    fn trickle(&mut self, trickle: &proto::TrickleRequest) {
        let init: Option<Value> = serde_json::from_str(&trickle.candidate_init).ok();
        let Some(candidate) = init
            .as_ref()
            .and_then(|init| init.get("candidate"))
            .and_then(Value::as_str)
        else {
            return;
        };
        let peer = if trickle.target == proto::SignalTarget::Publisher as i32 {
            &self.publisher
        } else {
            &self.subscriber
        };
        if let Err(error) = peer.add_candidate(candidate) {
            log::debug!("viso-livekit: a candidate of the server's failed: {error}");
        }
    }

    /// An event of the publisher's (`0`) or the subscriber's (`1`).
    fn peer_event(&mut self, which: usize, event: Event) -> Option<DisconnectReason> {
        match event {
            Event::Candidate(candidate) => {
                let target = if which == 0 {
                    proto::SignalTarget::Publisher
                } else {
                    proto::SignalTarget::Subscriber
                };
                let init = json!({ "candidate": candidate, "sdpMLineIndex": 0 });
                self.outbox.push(Request::Trickle(proto::TrickleRequest {
                    candidate_init: init.to_string(),
                    target: target as i32,
                    r#final: false,
                }));
            }
            Event::NegotiationNeeded if which == 0 => self.negotiate(),
            Event::Channel(channel) => {
                let reliable = channel.label() != "_lossy";
                self.incoming.push((channel, reliable));
            }
            Event::Audio(audio) => {
                let (participant, track) = sids_of(audio.stream_id(), audio.track_id());
                self.arrived(participant, track, RemoteTrack::Audio(audio));
            }
            Event::Video(video) => {
                let (participant, track) = sids_of(video.stream_id(), video.track_id());
                self.arrived(participant, track, RemoteTrack::Video(video));
            }
            Event::State(state) => {
                self.states[which] = state;
                let primary = usize::from(self.subscriber_primary);
                match state {
                    State::Connected => {
                        if which == primary
                            && let Some(ready) = self.ready.take()
                        {
                            ready.give(Ok(()));
                        }
                        self.check_up();
                    }
                    // A path lost for good is looked for anew, the session
                    // resumed: the primary's, or the publisher's in use.
                    State::Failed if which == primary || which == 0 => {
                        let reason = if which == 0 {
                            proto::ReconnectReason::RrPublisherFailed
                        } else {
                            proto::ReconnectReason::RrSubscriberFailed
                        };
                        return self.lose(reason, "the media connection failed".into());
                    }
                    State::Closed => {
                        return Some(DisconnectReason::Lost("a media connection closed".into()));
                    }
                    _ => {}
                }
            }
            _ => {}
        }
        None
    }

    fn command(&mut self, command: Command) {
        match command {
            Command::Publish(publish) => self.publish(publish),
            Command::Mute { sid, muted } => {
                if let Some(published) = self.published.iter().find(|p| p.sid == sid) {
                    published.local.set_muted(muted);
                }
                if let Some(track) = self
                    .shared
                    .snapshot()
                    .local
                    .tracks
                    .iter_mut()
                    .find(|t| t.sid == sid)
                {
                    track.muted = muted;
                }
                self.outbox
                    .push(Request::Mute(proto::MuteTrackRequest { sid, muted }));
            }
            Command::Subscribe { sid, subscribed } => {
                let found = self
                    .shared
                    .snapshot()
                    .remotes
                    .iter()
                    .find_map(|p| Some((p.clone(), p.track(&sid)?.clone())));
                let participant = found
                    .as_ref()
                    .map(|(p, _)| p.sid.clone())
                    .unwrap_or_default();
                // Let go of, it is the app's no more at once.
                if !subscribed && let Some((participant, publication)) = &found {
                    self.unsubscribed(participant, publication);
                }
                self.let_go.retain(|s| *s != sid);
                if !subscribed && self.auto_subscribe {
                    self.let_go.push(sid.clone());
                }
                self.outbox
                    .push(Request::Subscription(proto::UpdateSubscription {
                        track_sids: vec![sid.clone()],
                        subscribe: subscribed,
                        participant_tracks: vec![proto::ParticipantTracks {
                            participant_sid: participant,
                            track_sids: vec![sid],
                        }],
                    }));
            }
            Command::Metadata { name, metadata } => {
                let local = self.shared.snapshot().local.clone();
                self.outbox
                    .push(Request::UpdateMetadata(proto::UpdateParticipantMetadata {
                        metadata: metadata.unwrap_or(local.metadata),
                        name: name.unwrap_or(local.name),
                        ..Default::default()
                    }));
            }
            Command::TrackSettings { sid, enabled, size } => {
                let at = match self.settings.iter().position(|s| s.sid == sid) {
                    Some(at) => at,
                    None => {
                        self.settings.push(Settings {
                            sid: sid.clone(),
                            enabled: true,
                            width: 0,
                            height: 0,
                        });
                        self.settings.len() - 1
                    }
                };
                let settings = &mut self.settings[at];
                if let Some(enabled) = enabled {
                    settings.enabled = enabled;
                }
                if let Some((width, height)) = size {
                    (settings.width, settings.height) = (width, height);
                }
                self.outbox
                    .push(Request::TrackSetting(proto::UpdateTrackSettings {
                        track_sids: vec![sid],
                        disabled: !settings.enabled,
                        // The size, where given, picks the layer.
                        quality: proto::VideoQuality::High as i32,
                        width: settings.width,
                        height: settings.height,
                        ..Default::default()
                    }));
            }
            Command::Unpublish { sid } => {
                if let Some(at) = self.published.iter().position(|p| p.sid == sid) {
                    self.published.remove(at).stop();
                }
                self.shared.snapshot().local.tracks.retain(|t| t.sid != sid);
            }
            Command::NeedPublisher => {
                if self.states[0] == State::New && self.offering.is_none() {
                    self.negotiate();
                }
            }
            Command::Leave(_) => {}
        }
    }

    /// Adds a track to the publisher and asks the server to take it.
    fn publish(&mut self, publish: Publish) {
        let (cid, request, reply) = match publish {
            Publish::Audio {
                source,
                options,
                answer,
            } => match self.publisher.add_audio(source) {
                Ok(audio) => {
                    let cid = audio.track_id();
                    let source = match options.source {
                        TrackSource::Unknown => TrackSource::Microphone,
                        source => source,
                    };
                    let request = proto::AddTrackRequest {
                        cid: cid.clone(),
                        name: options.name,
                        r#type: proto::TrackType::Audio as i32,
                        source: source.to_proto() as i32,
                        disable_red: true,
                        ..Default::default()
                    };
                    (cid, request, Reply::Audio(audio, answer))
                }
                Err(error) => return answer.give(Err(error.into())),
            },
            Publish::Video {
                input,
                options,
                answer,
            } => {
                // The best this side sends, H.264 its backup.
                let primary = self
                    .video_codecs
                    .iter()
                    .copied()
                    .find(|c| c.is_sent())
                    .unwrap_or(VideoCodec::H264);
                let backup = (primary != VideoCodec::H264
                    && self.video_codecs.contains(&VideoCodec::H264))
                .then_some(VideoCodec::H264);
                let codecs = Codecs {
                    primary: Some(primary),
                    backup,
                };
                match self.publisher.add_video_in(input, &[primary]) {
                    Ok(video) => {
                        let cid = video.track_id();
                        let screen = input == VideoInput::Screen;
                        let source = match options.source {
                            TrackSource::Unknown if screen => TrackSource::ScreenShare,
                            TrackSource::Unknown => TrackSource::Camera,
                            source => source,
                        };
                        let (width, height) = if screen { (1920, 1080) } else { (1280, 720) };
                        let layers = vec![proto::VideoLayer {
                            quality: proto::VideoQuality::High as i32,
                            width,
                            height,
                            ..Default::default()
                        }];
                        // The backup is named without a track until it is coded.
                        let simulcast_codecs = std::iter::once((primary, cid.clone()))
                            .chain(backup.map(|b| (b, String::new())))
                            .map(|(codec, cid)| proto::SimulcastCodec {
                                codec: codec_name(codec),
                                cid,
                                layers: layers.clone(),
                                ..Default::default()
                            })
                            .collect();
                        let request = proto::AddTrackRequest {
                            cid: cid.clone(),
                            name: options.name,
                            r#type: proto::TrackType::Video as i32,
                            source: source.to_proto() as i32,
                            width,
                            height,
                            layers,
                            simulcast_codecs,
                            ..Default::default()
                        };
                        (cid, request, Reply::Video(video, answer, codecs))
                    }
                    Err(error) => return answer.give(Err(error.into())),
                }
            }
        };
        self.outbox.push(Request::AddTrack(request));
        self.pending.push((cid, reply));
    }

    /// The server took a track of this side's: it is answered, and goes
    /// in the next offer.
    fn published(&mut self, published: proto::TrackPublishedResponse) {
        let Some(at) = self
            .pending
            .iter()
            .position(|(cid, _)| *cid == published.cid)
        else {
            return;
        };
        let (_, reply) = self.pending.remove(at);
        if let Reply::Copy { sid, copy } = reply {
            match self.published.iter_mut().find(|p| p.sid == sid) {
                Some(track) => {
                    if let Some(info) = published.track {
                        track.info = info;
                    }
                    track.copy = Some(copy);
                }
                None => copy.stop(),
            }
            self.negotiate();
            return;
        }
        let codecs = match &reply {
            Reply::Video(_, _, codecs) => *codecs,
            _ => Codecs::default(),
        };
        let Some(info) = published.track else {
            reply.give(Err(Error::Protocol(
                "a track published without its info".into(),
            )));
            return;
        };
        if let Some(local) = reply.give(Ok(info.sid.clone())) {
            self.published.push(Published {
                sid: info.sid.clone(),
                cid: published.cid.clone(),
                info: info.clone(),
                local,
                codecs,
                copy: None,
            });
        }
        if let Some(publication) = TrackPublication::from_proto(&info) {
            self.shared.snapshot().local.tracks.push(publication);
        }
        self.negotiate();
    }

    /// What the server's subscribers take of a track of this side's: each
    /// codec it goes in sent while one takes it, held back else, the
    /// backup coded once one asks for that.
    fn wanted(&mut self, update: &proto::SubscribedQualityUpdate) {
        let Some(track) = self.published.iter().find(|p| p.sid == update.track_sid) else {
            return;
        };
        let Local::Video(video) = &track.local else {
            return;
        };
        let any = |qualities: &[proto::SubscribedQuality]| qualities.iter().any(|q| q.enabled);
        let taken = |codec: Option<VideoCodec>| -> Option<bool> {
            let codec = codec?;
            update
                .subscribed_codecs
                .iter()
                .find(|c| codec_named(&c.codec) == Some(codec))
                .map(|c| any(&c.qualities))
        };
        if let Some(taken) = taken(track.codecs.primary) {
            video.set_paused(!taken);
        }
        let Some(backup) = track.codecs.backup else {
            return;
        };
        let backup_taken = taken(Some(backup));
        if let Some(copy) = &track.copy {
            if let Some(taken) = backup_taken {
                copy.set_paused(!taken);
            }
            return;
        }
        let asked = self
            .pending
            .iter()
            .any(|(_, r)| matches!(r, Reply::Copy { sid, .. } if *sid == track.sid));
        if backup_taken != Some(true) || asked {
            return;
        }
        let copy = match self.publisher.add_video_copy(video, &[backup]) {
            Ok(copy) => copy,
            Err(error) => {
                log::warn!("viso-livekit: the backup codec could not be added: {error}");
                return;
            }
        };
        let cid = copy.track_id();
        let info = &track.info;
        let layers = vec![proto::VideoLayer {
            quality: proto::VideoQuality::High as i32,
            width: info.width,
            height: info.height,
            ..Default::default()
        }];
        let request = proto::AddTrackRequest {
            cid: cid.clone(),
            sid: track.sid.clone(),
            name: info.name.clone(),
            r#type: proto::TrackType::Video as i32,
            source: info.source,
            width: info.width,
            height: info.height,
            muted: info.muted,
            layers: layers.clone(),
            simulcast_codecs: vec![proto::SimulcastCodec {
                codec: codec_name(backup),
                cid: cid.clone(),
                layers,
                ..Default::default()
            }],
            ..Default::default()
        };
        let sid = track.sid.clone();
        self.outbox.push(Request::AddTrack(request));
        self.pending.push((cid, Reply::Copy { sid, copy }));
    }

    fn unpublished_by_server(&mut self, sid: &str) {
        if let Some(at) = self.published.iter().position(|p| p.sid == sid) {
            self.published.remove(at).stop();
        }
        self.shared.snapshot().local.tracks.retain(|t| t.sid != sid);
    }

    fn muted_by_server(&mut self, sid: &str, muted: bool) {
        if let Some(published) = self.published.iter().find(|p| p.sid == sid) {
            published.local.set_muted(muted);
        }
        let (participant, publication) = {
            let mut snapshot = self.shared.snapshot();
            let Some(track) = snapshot.local.tracks.iter_mut().find(|t| t.sid == sid) else {
                return;
            };
            track.muted = muted;
            let publication = track.clone();
            (snapshot.local.clone(), publication)
        };
        self.tell(RoomEvent::TrackMuted {
            participant,
            publication,
            muted,
        });
    }

    /// The participant of `sid`, this one or another.
    fn participant(&self, sid: &str) -> Option<Participant> {
        let snapshot = self.shared.snapshot();
        if snapshot.local.sid == sid {
            return Some(snapshot.local.clone());
        }
        snapshot.remotes.iter().find(|p| p.sid == sid).cloned()
    }

    /// Participants as the server tells of them now.
    fn update(&mut self, infos: &[proto::ParticipantInfo]) {
        let mut events = Vec::new();
        for info in infos {
            match self.versions.iter_mut().find(|(sid, _)| *sid == info.sid) {
                Some((_, version)) if info.version != 0 && info.version < *version => continue,
                Some((_, version)) => *version = info.version,
                None => self.versions.push((info.sid.clone(), info.version)),
            }
            let mut snapshot = self.shared.snapshot();
            if info.sid == snapshot.local.sid {
                let mut local = Participant::from_proto(info);
                // Its tracks are this side's to tell.
                local.tracks = std::mem::take(&mut snapshot.local.tracks);
                snapshot.local = local;
                continue;
            }
            let gone = info.state == proto::participant_info::State::Disconnected as i32;
            let now = Participant::from_proto(info);
            let at = snapshot.remotes.iter().position(|p| p.sid == info.sid);
            match (at, gone) {
                (None, true) => {}
                (None, false) => {
                    snapshot.remotes.push(now.clone());
                    events.push(RoomEvent::ParticipantJoined(now.clone()));
                    for publication in &now.tracks {
                        events.push(RoomEvent::TrackPublished {
                            participant: now.clone(),
                            publication: publication.clone(),
                        });
                    }
                }
                (Some(at), true) => {
                    let was = snapshot.remotes.remove(at);
                    for publication in &was.tracks {
                        events.push(RoomEvent::TrackUnpublished {
                            participant: was.clone(),
                            publication: publication.clone(),
                        });
                    }
                    events.push(RoomEvent::ParticipantLeft(was));
                }
                (Some(at), false) => {
                    let was = std::mem::replace(&mut snapshot.remotes[at], now.clone());
                    if (&was.name, &was.metadata, &was.attributes)
                        != (&now.name, &now.metadata, &now.attributes)
                    {
                        events.push(RoomEvent::ParticipantUpdated(now.clone()));
                    }
                    for publication in &now.tracks {
                        match was.track(&publication.sid) {
                            None => events.push(RoomEvent::TrackPublished {
                                participant: now.clone(),
                                publication: publication.clone(),
                            }),
                            Some(before) if before.muted != publication.muted => {
                                events.push(RoomEvent::TrackMuted {
                                    participant: now.clone(),
                                    publication: publication.clone(),
                                    muted: publication.muted,
                                });
                            }
                            Some(_) => {}
                        }
                    }
                    for publication in &was.tracks {
                        if now.track(&publication.sid).is_none() {
                            events.push(RoomEvent::TrackUnpublished {
                                participant: now.clone(),
                                publication: publication.clone(),
                            });
                        }
                    }
                }
            }
        }
        for event in events {
            if let RoomEvent::TrackUnpublished {
                participant,
                publication,
            } = &event
            {
                self.unsubscribed(participant, publication);
            }
            self.tell(event);
        }
        // Tracks come before their participant was heard of.
        for held in std::mem::take(&mut self.held) {
            self.arrived(held.participant, held.track, held.remote);
        }
    }

    /// A track the subscriber was sent: subscribed, where its participant
    /// and publication are known, else held until they are.
    fn arrived(&mut self, participant: String, track: String, remote: RemoteTrack) {
        let found = {
            let snapshot = self.shared.snapshot();
            snapshot
                .remotes
                .iter()
                .find(|p| p.sid == participant)
                .and_then(|p| Some((p.clone(), p.track(&track)?.clone())))
        };
        match found {
            Some((participant, publication)) => {
                self.subscribed.push(Subscribed {
                    participant: participant.sid.clone(),
                    track: publication.sid.clone(),
                });
                self.tell(RoomEvent::TrackSubscribed {
                    participant,
                    publication,
                    track: remote,
                });
            }
            None => self.held.push(Held {
                participant,
                track,
                remote,
            }),
        }
    }

    /// A track unpublished: told as unsubscribed where it was subscribed.
    fn unsubscribed(&mut self, participant: &Participant, publication: &TrackPublication) {
        let before = self.subscribed.len();
        self.subscribed
            .retain(|s| !(s.participant == participant.sid && s.track == publication.sid));
        if self.subscribed.len() != before {
            self.tell(RoomEvent::TrackUnsubscribed {
                participant: participant.clone(),
                publication: publication.clone(),
            });
        }
        self.held
            .retain(|h| !(h.participant == participant.sid && h.track == publication.sid));
    }

    /// Who speaks changed, as `changed` says: those still speaking, loudest
    /// first.
    fn speakers(&mut self, changed: &[proto::SpeakerInfo]) {
        for info in changed {
            self.speakers.retain(|s| s.sid != info.sid);
            if info.active
                && let Some(participant) = self.participant(&info.sid)
            {
                self.speakers.push(Speaker {
                    sid: info.sid.clone(),
                    identity: participant.identity,
                    level: info.level,
                });
            }
        }
        self.speakers.sort_by(|a, b| b.level.total_cmp(&a.level));
        self.shared.snapshot().speakers = self.speakers.clone();
        self.tell(RoomEvent::ActiveSpeakers(self.speakers.clone()));
    }

    /// Data that came on a channel of the server's.
    fn data(&mut self, bytes: &[u8], reliable: bool) {
        let Ok(packet) = proto::DataPacket::decode(bytes) else {
            log::debug!("viso-livekit: a data packet did not parse");
            return;
        };
        let Some(proto::data_packet::Value::User(user)) = packet.value else {
            return;
        };
        // The server sets who sent it.
        let from = Some(packet.participant_identity).filter(|identity| !identity.is_empty());
        self.tell(RoomEvent::Data(DataMessage {
            from,
            payload: user.payload,
            topic: user.topic,
            reliable,
        }));
    }

    /// Pings the server, as often as it asks; a server silent past its
    /// timeout is lost.
    fn tick(&mut self) -> Option<DisconnectReason> {
        let now = Instant::now();
        if let Some(Reconnecting {
            deadline: Some(deadline),
            ..
        }) = self.reconnecting
            && now >= deadline
        {
            let primary = usize::from(self.subscriber_primary);
            let reason = if self.states[primary] == State::Connected {
                proto::ReconnectReason::RrPublisherFailed
            } else {
                proto::ReconnectReason::RrSubscriberFailed
            };
            return self.lose(reason, "the media did not come back".into());
        }
        // Nothing to ping while the signal is opened again.
        self.signal.as_ref()?;
        if now - self.last_heard > self.ping_timeout {
            return self.lose(
                proto::ReconnectReason::RrSignalDisconnected,
                "the server stopped answering".into(),
            );
        }
        if now >= self.next_ping {
            let timestamp = millis_now();
            self.outbox.push(Request::Ping(timestamp));
            self.outbox.push(Request::PingReq(proto::Ping {
                timestamp,
                rtt: self.rtt,
            }));
            self.next_ping = now + self.ping_interval;
        }
        None
    }

    /// The server sent this participant away, or asked it to come again.
    fn sent_away(&mut self, leave: &proto::LeaveRequest) -> Option<DisconnectReason> {
        let why = format!("{:?}", reason_of(leave.reason));
        if leave.action == proto::leave_request::Action::Resume as i32 {
            return self.lose(proto::ReconnectReason::RrUnknown, why);
        }
        Some(DisconnectReason::Server(why))
    }

    /// The session's connection was lost, as `why` says: the signal is
    /// opened again to resume it, the media kept, unless it was tried as
    /// often as it may be. Answers the reason the room is left, where it
    /// is.
    fn lose(&mut self, reason: proto::ReconnectReason, why: String) -> Option<DisconnectReason> {
        // Lost while joining, it was not joined.
        if self.ready.is_some() {
            return Some(DisconnectReason::Lost(why));
        }
        if self.reopening.is_some() {
            return None;
        }
        let attempt = match &mut self.reconnecting {
            Some(reconnecting) => {
                reconnecting.attempts += 1;
                reconnecting.deadline = None;
                reconnecting.attempts
            }
            None => {
                self.reconnecting = Some(Reconnecting {
                    attempts: 0,
                    deadline: None,
                });
                self.shared.snapshot().state = ConnectionState::Reconnecting;
                self.tell(RoomEvent::ConnectionState(ConnectionState::Reconnecting));
                0
            }
        };
        if attempt >= ATTEMPTS {
            return Some(DisconnectReason::Lost(why));
        }
        log::info!("viso-livekit: resuming the session ({why})");
        self.signal = None;
        let sid = self.shared.snapshot().local.sid.clone();
        let url = signal::url(&Opening {
            url: &self.url,
            token: &self.token,
            auto_subscribe: self.auto_subscribe,
            resume: Some(Resume { sid: &sid, reason }),
        });
        let client = self.client.clone();
        let (delay, limit) = (backoff(attempt), self.timeout);
        self.reopening = Some(Box::pin(async move {
            viso_net::sleep(delay).await;
            within(limit, async {
                let mut signal = Signal::connect(&client, &url).await?;
                match signal.receive().await? {
                    Some(first) => Ok((signal, first)),
                    None => Err(Error::Signal("closed as it opened".into())),
                }
            })
            .await?
        }));
        None
    }

    /// The signal connection opened again, or not: the session goes on,
    /// as it was, once the media is back.
    async fn reopened(&mut self, opened: Result<(Signal, Response)>) -> Option<DisconnectReason> {
        let (signal, first) = match opened {
            Ok(opened) => opened,
            // The session is gone, or the token no good.
            Err(Error::Refused { status, reason }) => {
                return Some(DisconnectReason::Lost(format!(
                    "the server would not resume the session: {status} {reason}"
                )));
            }
            Err(error) => {
                return self.lose(
                    proto::ReconnectReason::RrSignalDisconnected,
                    error.to_string(),
                );
            }
        };
        let now = Instant::now();
        self.signal = Some(signal);
        self.last_heard = now;
        self.next_ping = now + self.ping_interval;
        // What was meant for the paths before is of no use.
        self.outbox.retain(|request| {
            !matches!(
                request,
                Request::Trickle(_) | Request::Offer(_) | Request::Answer(_)
            )
        });
        match first {
            Response::Reconnect(_) => {}
            other => {
                if let Some(reason) = self.signal(other).await {
                    return Some(reason);
                }
            }
        }
        self.outbox.insert(0, Request::SyncState(self.sync_state()));
        if let Some(reconnecting) = &mut self.reconnecting {
            reconnecting.deadline = Some(now + self.timeout);
        }
        // The publisher looks for a path anew, the server restarting the
        // subscriber's; an offer the signal lost is made again.
        if self.offering.take().is_some() {
            self.publisher.withdraw_offer();
        }
        if self.states[0] != State::New
            && let Err(error) = self.publisher.restart_ice()
        {
            log::debug!("viso-livekit: the publisher could not restart: {error}");
        }
        self.check_up();
        None
    }

    /// What this side has of the session, for the server to go on with it
    /// resumed: the subscriber's last exchange, the subscriptions, the
    /// tracks published.
    fn sync_state(&self) -> proto::SyncState {
        // The tracks that differ from what is subscribed to as they come.
        let track_sids = if self.auto_subscribe {
            self.let_go.clone()
        } else {
            self.subscribed.iter().map(|s| s.track.clone()).collect()
        };
        proto::SyncState {
            answer: self.last_answer.clone(),
            offer: self.last_offer.clone(),
            subscription: Some(proto::UpdateSubscription {
                track_sids,
                subscribe: !self.auto_subscribe,
                participant_tracks: Vec::new(),
            }),
            publish_tracks: self
                .published
                .iter()
                .map(|p| proto::TrackPublishedResponse {
                    cid: p.cid.clone(),
                    track: Some(p.info.clone()),
                })
                .collect(),
            ..Default::default()
        }
    }

    /// A session resumed is up again once its signal is, and the media
    /// connections in use.
    fn check_up(&mut self) {
        if self.reconnecting.is_none() || self.signal.is_none() {
            return;
        }
        let primary = usize::from(self.subscriber_primary);
        let publisher = matches!(self.states[0], State::New | State::Connected);
        if self.states[primary] != State::Connected || !publisher {
            return;
        }
        self.reconnecting = None;
        self.shared.snapshot().state = ConnectionState::Connected;
        self.tell(RoomEvent::ConnectionState(ConnectionState::Connected));
    }

    /// Leaves the room, telling the server.
    async fn leave(mut self, answer: Option<Answerer<()>>) {
        self.outbox.push(Request::Leave(proto::LeaveRequest {
            can_reconnect: false,
            reason: proto::DisconnectReason::ClientInitiated as i32,
            action: proto::leave_request::Action::Disconnect as i32,
            ..Default::default()
        }));
        self.flush().await;
        self.end(DisconnectReason::Left);
        let Engine { signal, .. } = self;
        if let Some(signal) = signal {
            signal.close().await;
        }
        if let Some(answer) = answer {
            answer.give(());
        }
    }

    /// The room is left: its connections close, the app is told, and its
    /// handles ask no more.
    fn end(&mut self, reason: DisconnectReason) {
        self.shared.commands.close();
        self.publisher.close();
        self.subscriber.close();
        for (_, reply) in self.pending.drain(..) {
            reply.give(Err(Error::Disconnected));
        }
        if let Some(ready) = self.ready.take() {
            ready.give(Err(match &reason {
                DisconnectReason::Lost(why) | DisconnectReason::Server(why) => {
                    Error::Signal(why.clone())
                }
                DisconnectReason::Left => Error::Disconnected,
            }));
        }
        self.shared.snapshot().state = ConnectionState::Disconnected;
        self.tell(RoomEvent::ConnectionState(ConnectionState::Disconnected));
        self.tell(RoomEvent::Disconnected(reason));
        self.shared.events.close();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_subscribed_tracks_ids_name_its_participant_and_publication() {
        assert_eq!(
            sids_of("PA_a|TR_b", "TR_b"),
            ("PA_a".to_owned(), "TR_b".to_owned())
        );
        assert_eq!(
            sids_of("PA_a|camera", "TR_c"),
            ("PA_a".to_owned(), "TR_c".to_owned())
        );
        assert_eq!(
            sids_of("PA_a", "TR_d"),
            ("PA_a".to_owned(), "TR_d".to_owned())
        );
    }

    #[test]
    fn a_user_packet_carries_its_sender_topic_and_audience() {
        let local = Participant {
            sid: "PA_me".into(),
            identity: "me".into(),
            name: String::new(),
            metadata: String::new(),
            attributes: Default::default(),
            tracks: Vec::new(),
        };
        let options = DataOptions {
            reliable: false,
            topic: Some("chat".into()),
            to: vec!["you".into()],
        };
        let bytes = user_packet(&local, b"hi".to_vec(), &options);
        let packet = proto::DataPacket::decode(bytes.as_slice()).unwrap();
        assert_eq!(packet.destination_identities, ["you"]);
        assert_eq!(packet.participant_identity, "me");
        let Some(proto::data_packet::Value::User(user)) = packet.value else {
            panic!("a user packet");
        };
        assert_eq!(user.payload, b"hi");
        assert_eq!(user.topic.as_deref(), Some("chat"));
    }
}
