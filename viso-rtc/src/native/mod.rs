//! The crate's own WebRTC: a sans-IO stack whose sockets and timers live
//! on a network thread of the crate's own. The app's calls take the same
//! lock, do what they do, and have the stack send what it then asks for,
//! so a description is there at once and a message goes out as it is sent.

mod candidates;
#[cfg(any(test, not(any(target_vendor = "apple", windows))))]
mod crypto;
mod gather;
mod media;
mod net;
mod relay;
mod report;
mod servers;
mod stun;
mod tls;
mod video;

use std::collections::{HashMap, VecDeque};
use std::net::{IpAddr, SocketAddr};
use std::sync::{Arc, Mutex, MutexGuard, Weak};
use std::task::{Context, Poll, Waker};
use std::time::{Duration, Instant};

use str0m::change::{SdpAnswer, SdpOffer, SdpPendingOffer};
use str0m::channel::{ChannelConfig, ChannelId, Reliability};
use str0m::format::CodecConfig;
use str0m::media::{MediaKind, Mid};
use str0m::rtp::Extension;
use str0m::{Candidate, Event as RtcEvent, IceConnectionState, Input, Output, Rtc};

use crate::{
    AudioSource, Config, DataChannel, Delivery, Error, Event, IcePolicy, Message, Quality, Result,
    State, Stats, VideoCodec, VideoInput,
};
use candidates::Binding;
use media::{Audio, Release};
pub(crate) use media::{LocalAudio, RemoteAudio};
use relay::Relay;
use report::Reports;
use servers::Server;
pub(crate) use tls::trust;
use video::{Lip, Video};
pub(crate) use video::{LocalVideo, RemoteVideo};

/// A track's ids in the description that carries it: its stream's and
/// its own.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
struct Ids {
    stream: String,
    track: String,
}

/// The stream and track ids each section of the description `sdp` gives
/// what it sends, by mid: its `a=msid`, else its first `a=ssrc` one's.
fn msids(sdp: &str) -> Vec<(String, Ids)> {
    let mut found = Vec::new();
    let mut section: (Option<&str>, Option<Ids>, Option<Ids>) = (None, None, None);
    let mut close = |(mid, msid, ssrc): (Option<&str>, Option<Ids>, Option<Ids>)| {
        if let (Some(mid), Some(ids)) = (mid, msid.or(ssrc)) {
            found.push((mid.to_owned(), ids));
        }
    };
    let parse = |value: &str| {
        let mut parts = value.split_whitespace();
        let stream = parts.next()?;
        let track = parts.next().unwrap_or_default();
        Some(Ids {
            stream: if stream == "-" {
                String::new()
            } else {
                stream.to_owned()
            },
            track: track.to_owned(),
        })
    };
    for line in sdp.lines().map(str::trim_end) {
        if line.starts_with("m=") {
            close(std::mem::take(&mut section));
        } else if let Some(mid) = line.strip_prefix("a=mid:") {
            section.0 = Some(mid);
        } else if let Some(value) = line.strip_prefix("a=msid:") {
            section.1 = section.1.take().or_else(|| parse(value));
        } else if let Some(rest) = line.strip_prefix("a=ssrc:")
            && let Some((_, value)) = rest.split_once(" msid:")
        {
            section.2 = section.2.take().or_else(|| parse(value));
        }
    }
    close(section);
    found
}

/// The id a local track of `kind` and `key` takes in this side's offer.
fn planned_track_id(kind: &str, key: u64) -> String {
    format!("{kind}-{key}")
}

/// The sections of `sdp` carrying sound or pictures, by mid, in order.
fn media_sections(sdp: &str) -> Vec<(String, MediaKind)> {
    let mut sections = Vec::new();
    let mut kind = None;
    for line in sdp.lines() {
        if let Some(media) = line.strip_prefix("m=") {
            kind = match media.split(' ').next() {
                Some("audio") => Some(MediaKind::Audio),
                Some("video") => Some(MediaKind::Video),
                _ => None,
            };
        } else if let (Some(mid), Some(of)) = (line.strip_prefix("a=mid:"), kind) {
            sections.push((mid.trim().to_owned(), of));
        }
    }
    sections
}

/// The ids this side gives its own track `key` of `kind`: a stream of its
/// own, and the track's planned id.
fn own_ids(kind: &str, key: u64) -> Ids {
    Ids {
        stream: format!("viso-{key}"),
        track: planned_track_id(kind, key),
    }
}

/// `sdp` with each section this side sends a track of its own on naming
/// it by the track's own ids, in its `a=msid` and the `msid:` of its
/// `a=ssrc` lines: a section the other side added keeps the other side's
/// ids in the stack, which would hand them back as this side's.
fn with_own_msids(sdp: &str, own: &[(Mid, Ids)]) -> String {
    if own.is_empty() {
        return sdp.to_owned();
    }
    let mut out = String::with_capacity(sdp.len() + 64);
    let mut section: Vec<&str> = Vec::new();
    let mut flush = |section: &mut Vec<&str>| {
        let mid = section.iter().find_map(|l| l.strip_prefix("a=mid:"));
        let ids = mid
            .and_then(|mid| own.iter().find(|(m, _)| **m == *mid))
            .map(|(_, ids)| ids);
        for line in section.drain(..) {
            match ids {
                Some(ids) if line.starts_with("a=msid:") => {
                    out.push_str(&format!("a=msid:{} {}", ids.stream, ids.track));
                }
                Some(ids) if line.starts_with("a=ssrc:") && line.contains(" msid:") => {
                    let (head, _) = line.split_once(" msid:").unwrap_or((line, ""));
                    out.push_str(&format!("{head} msid:{} {}", ids.stream, ids.track));
                }
                _ => out.push_str(line),
            }
            out.push_str("\r\n");
        }
    };
    for line in sdp.lines() {
        if line.starts_with("m=") {
            flush(&mut section);
        }
        section.push(line);
    }
    flush(&mut section);
    out
}

/// How long a closed call keeps trying to tell the other side, where the
/// stack cannot close it yet.
const CLOSING: Duration = Duration::from_secs(2);

/// How often a path is checked once found, at the most.
const CONSENT: Duration = Duration::from_secs(1);

/// How many checks in a row go unanswered before a path is lost.
const CONSENT_TRIES: usize = 6;

/// How long a connected call may hear nothing from the other side before
/// it is taken as disconnected: the stack, taking a path as alive while
/// the other side was checking it lately, is slower to tell.
const SILENCE: Duration = Duration::from_secs(5);

/// How much the channels of a call hold unsent, together: room for a
/// message of the longest a channel takes, several times over.
const BUFFERED: usize = 4 * DataChannel::MAX_MESSAGE;

/// A call as both the app and the network thread reach it.
pub(crate) struct Shared {
    inner: Mutex<Inner>,
}

/// A socket of a call's, bound on one interface.
struct Socket {
    addr: SocketAddr,
    udp: Arc<mio::net::UdpSocket>,
    token: mio::Token,
}

struct Inner {
    /// The call itself, for the connections it makes to be read.
    me: Weak<Shared>,
    rtc: Rtc,
    sockets: Vec<Socket>,
    /// The candidates of this side's the stack took, to be let go of with
    /// the interface they are on.
    locals: Vec<Candidate>,
    /// The ICE servers, each with its addresses once they are known.
    servers: Vec<(Server, Vec<SocketAddr>)>,
    /// Whether the servers' names are still being resolved.
    resolving: bool,
    policy: IcePolicy,
    /// How long the call may be without a path before it failed.
    patience: Duration,
    /// The Binding requests out to STUN servers.
    bindings: Vec<Binding>,
    relays: Vec<Relay>,
    /// Whether this round of gathering is over and its end told.
    gathered: bool,
    /// An ICE restart, for the next offer to carry.
    restart: bool,
    /// Whether this side made the first offer: it restarts ICE as the
    /// network changes.
    offerer: bool,
    /// Where a message to a relay's server is written.
    scratch: Vec<u8>,
    /// The other side's addresses so far, for the relays to take what
    /// comes from them.
    remotes: Vec<IpAddr>,
    /// When the stack next wants its timeout.
    timeout: Instant,
    state: State,
    /// When a call looking for a path, or without the one it had, failed.
    lost_at: Option<Instant>,
    /// Until when a call closed by the app tries again to tell the other
    /// side: the stack cannot close while its channels' association is
    /// still being set up.
    closing: Option<Instant>,
    /// Whether the call was secured: a path found, DTLS through.
    secured: bool,
    /// Whether the stack has a path.
    ice_up: bool,
    /// When the other side was last heard from.
    heard: Instant,
    /// Whether the call is disconnected for hearing nothing, the stack
    /// still having a path.
    silent: bool,
    events: VecDeque<Told>,
    /// The candidates found before this side made a description, told once
    /// it made one: the other side takes none before it has a description.
    held: Option<Vec<Told>>,
    reader: Option<Waker>,
    /// What to wake once the lock is let go.
    wake: Vec<Waker>,
    /// This side's offer, waiting for its answer.
    offered: Option<SdpPendingOffer>,
    /// Whether a description was exchanged, so that a change must be
    /// offered again.
    negotiated: bool,
    /// Whether the call carries channels: they open without an offer.
    carries: bool,
    channels: HashMap<u64, Chan>,
    ids: HashMap<ChannelId, u64>,
    /// The ids the other side gave what it sends on each section, by
    /// mid, as its last description said.
    heard_ids: Vec<(Mid, Arc<Ids>)>,
    /// The call's audio sections.
    audio: Vec<Audio>,
    /// What is let go of once the lock is.
    released: Vec<Release>,
    /// The call's video sections, what puts their pictures in step with
    /// the sound, and the path's estimate they share.
    video: Vec<Video>,
    lip: Lip,
    estimate: str0m::bwe::Bitrate,
    /// What the stack reported of the call.
    reports: Reports,
    /// The codecs this side sends pictures in, the better first.
    encoded: Vec<VideoCodec>,
    next_key: u64,
}

/// An event as the call keeps it, until the app takes it.
enum Told {
    Candidate(String),
    CandidatesDone,
    State(State),
    Channel(u64),
    Audio(u64),
    Video(u64),
    Quality(Quality),
    NegotiationNeeded,
}

struct Chan {
    config: ChannelConfig,
    delivery: Delivery,
    /// The stack's id, once the channel is in an offer or opened; `None`
    /// while it waits for one.
    id: Option<ChannelId>,
    /// Whether the id is the offer's, the answer still to confirm it.
    offered: bool,
    open: bool,
    closed: bool,
    incoming: VecDeque<Message>,
    reader: Option<Waker>,
    writers: Vec<Waker>,
}

impl Chan {
    fn new(config: ChannelConfig, delivery: Delivery) -> Chan {
        Chan {
            config,
            delivery,
            id: None,
            offered: false,
            open: false,
            closed: false,
            incoming: VecDeque::new(),
            reader: None,
            writers: Vec::new(),
        }
    }

    /// Ends it, waking what waits on it.
    fn end(&mut self, wake: &mut Vec<Waker>) {
        self.closed = true;
        self.open = false;
        wake.extend(self.reader.take());
        wake.append(&mut self.writers);
    }
}

fn config_of(label: &str, delivery: Delivery) -> ChannelConfig {
    let (ordered, reliability) = match delivery {
        Delivery::Ordered => (true, Reliability::Reliable),
        Delivery::Unordered => (false, Reliability::Reliable),
        Delivery::Unreliable => (false, Reliability::MaxRetransmits { retransmits: 0 }),
    };
    ChannelConfig {
        label: label.to_owned(),
        ordered,
        reliability,
        ..ChannelConfig::default()
    }
}

fn delivery_of(config: &ChannelConfig) -> Delivery {
    match (config.ordered, &config.reliability) {
        (true, Reliability::Reliable) => Delivery::Ordered,
        (false, Reliability::Reliable) => Delivery::Unordered,
        _ => Delivery::Unreliable,
    }
}

/// Whether a description carries channels: an application section the
/// answer did not turn down.
fn carries_channels(sdp: &str) -> bool {
    sdp.lines().any(|line| {
        line.strip_prefix("m=application ")
            .is_some_and(|rest| !rest.starts_with("0 "))
    })
}

fn wake_all(wake: Vec<Waker>) {
    for waker in wake {
        waker.wake();
    }
}

/// What is done once a call's lock is let go: what waits woken, the
/// device's sides of ended tracks let go of.
struct After {
    wake: Vec<Waker>,
    released: Vec<Release>,
}

impl After {
    fn run(self) {
        wake_all(self.wake);
        media::release(self.released);
    }
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Runs `f` on the call, has the stack send what it then asks for, and
    /// wakes what waits once the lock is let go, the network thread too,
    /// for the timers.
    fn act<T>(&self, f: impl FnOnce(&mut Inner) -> T) -> T {
        let (out, wake) = {
            let mut inner = self.lock();
            let out = f(&mut inner);
            inner.drive();
            (out, inner.after())
        };
        wake.run();
        net::nudge();
        out
    }

    /// A datagram came from `from` on the socket bound at `local`.
    fn receive(&self, from: SocketAddr, local: SocketAddr, bytes: &[u8]) {
        let wake = {
            let mut inner = self.lock();
            if inner.rtc.is_alive() {
                let now = Instant::now();
                inner.receive(from, local, bytes, now);
                inner.drive();
                inner.retry_writers();
                inner.shut(now);
            }
            inner.after()
        };
        wake.run();
    }

    /// Runs the call's due timers; answers when the next is due, or `None`
    /// once the call is done and its sockets let go.
    fn tick(&self, now: Instant) -> Option<Instant> {
        let (next, wake) = {
            let mut inner = self.lock();
            if inner.rtc.is_alive() && inner.timeout <= now {
                if let Err(error) = inner.rtc.handle_input(Input::Timeout(now)) {
                    log::debug!("viso-rtc: a timeout failed: {error}");
                }
                inner.drive();
                inner.retry_writers();
            }
            inner.shut(now);
            let servers = inner.run_servers(now);
            inner.drive();
            let silence = inner.listen(now);
            if inner.lost_at.is_some_and(|at| at <= now) {
                inner.set_state(State::Failed);
            }
            let next = if inner.rtc.is_alive() {
                let next = [inner.lost_at, inner.closing, servers, silence]
                    .into_iter()
                    .flatten()
                    .fold(inner.timeout, Instant::min);
                Some(next)
            } else {
                inner.finish();
                inner.let_go(now);
                None
            };
            (next, inner.after())
        };
        wake.run();
        next
    }
}

impl Inner {
    /// What to do once the lock is let go.
    fn after(&mut self) -> After {
        After {
            wake: std::mem::take(&mut self.wake),
            released: std::mem::take(&mut self.released),
        }
    }

    /// Has the stack do all it asks for now: send, tell, and say when it
    /// next wants its timeout.
    fn drive(&mut self) {
        while self.rtc.is_alive() {
            match self.rtc.poll_output() {
                Ok(Output::Timeout(at)) => {
                    self.timeout = at;
                    break;
                }
                Ok(Output::Transmit(transmit)) => self.transmit(&transmit),
                Ok(Output::Event(event)) => self.event(event),
                Err(error) => {
                    log::warn!("viso-rtc: the call failed: {error}");
                    self.set_state(State::Failed);
                    self.rtc.disconnect();
                }
            }
        }
        if !self.rtc.is_alive() {
            self.finish();
        }
    }

    fn event(&mut self, event: RtcEvent) {
        // A call the app closed tells it nothing more.
        if self.state == State::Closed {
            return;
        }
        match event {
            RtcEvent::IceConnectionStateChange(ice) => match ice {
                IceConnectionState::Connected | IceConnectionState::Completed => {
                    self.ice_up = true;
                    self.silent = false;
                    if self.secured {
                        self.set_state(State::Connected);
                    }
                }
                IceConnectionState::Disconnected => {
                    self.ice_up = false;
                    if self.state == State::Connected {
                        self.set_state(State::Disconnected);
                    }
                }
                // A call is looking for a path once a description was
                // exchanged, not as the stack starts checking.
                IceConnectionState::New | IceConnectionState::Checking => self.ice_up = false,
            },
            RtcEvent::Connected => {
                self.secured = true;
                self.set_state(State::Connected);
            }
            RtcEvent::ChannelOpen(id, label) => self.channel_open(id, label),
            RtcEvent::ChannelData(data) => {
                let Some(chan) = self
                    .ids
                    .get(&data.id)
                    .and_then(|k| self.channels.get_mut(k))
                else {
                    return;
                };
                let message = if data.binary {
                    Message::Binary(data.data)
                } else {
                    match String::from_utf8(data.data) {
                        Ok(text) => Message::Text(text),
                        Err(bad) => Message::Text(String::from_utf8_lossy(bad.as_bytes()).into()),
                    }
                };
                chan.incoming.push_back(message);
                self.wake.extend(chan.reader.take());
            }
            RtcEvent::ChannelClose(id) => {
                if let Some(chan) = self.ids.remove(&id).and_then(|k| self.channels.get_mut(&k)) {
                    chan.end(&mut self.wake);
                }
            }
            RtcEvent::ChannelBufferedAmountLow(_) => self.retry_writers(),
            RtcEvent::MediaAdded(added) => match added.kind {
                MediaKind::Audio => self.media_added(added),
                MediaKind::Video => self.video_added(added),
            },
            RtcEvent::MediaData(data) => {
                if self.is_video(data.mid) {
                    self.video_data(data);
                } else {
                    self.media_data(data);
                }
            }
            RtcEvent::MediaChanged(changed) => self.media_changed(changed),
            RtcEvent::KeyframeRequest(request) => self.keyframe_asked(request),
            RtcEvent::EgressBitrateEstimate(kind) => self.estimated(kind),
            RtcEvent::MediaEgressStats(stats) => self.media_egress(stats),
            RtcEvent::MediaIngressStats(stats) => self.media_ingress(stats),
            RtcEvent::PeerStats(stats) => self.peer_stats(stats),
            RtcEvent::Closed => self.set_state(State::Closed),
            _ => {}
        }
    }

    fn channel_open(&mut self, id: ChannelId, label: String) {
        if let Some(chan) = self.ids.get(&id).and_then(|k| self.channels.get_mut(k)) {
            chan.open = true;
            self.wake.append(&mut chan.writers);
            return;
        }
        let config = self
            .rtc
            .channel(id)
            .and_then(|channel| channel.config().cloned())
            .unwrap_or_else(|| ChannelConfig {
                label,
                ..ChannelConfig::default()
            });
        let mut chan = Chan::new(config, Delivery::Ordered);
        chan.delivery = delivery_of(&chan.config);
        chan.id = Some(id);
        chan.open = true;
        let key = self.key();
        self.channels.insert(key, chan);
        self.ids.insert(id, key);
        self.tell(Told::Channel(key));
    }

    /// This side made a description: the candidates held until then are
    /// told.
    fn described(&mut self) {
        if let Some(held) = self.held.take() {
            self.events.extend(held);
            self.wake.extend(self.reader.take());
        }
    }

    fn key(&mut self) -> u64 {
        self.next_key += 1;
        self.next_key
    }

    /// The ids the section `mid` gives its track, its stream's and its
    /// own, where it is negotiated.
    /// Has each section the other side's offer `offer` added, that this
    /// side sends on, taken by a track of this side's waiting for one, in
    /// order, as it would be once the stack tells of the section: the
    /// answer then names the track by its own ids.
    fn take_offered(&mut self, offer: &str) {
        for (mid, kind) in media_sections(offer) {
            let mid = Mid::from(mid.as_str());
            let sending = self
                .rtc
                .media(mid)
                .is_some_and(|m| m.direction().is_sending());
            if !sending {
                continue;
            }
            match kind {
                MediaKind::Audio => media::take_section(&mut self.audio, mid),
                MediaKind::Video => video::take_section(&mut self.video, mid),
            }
        }
    }

    /// The ids of this side's own tracks, on the sections they go on.
    fn own_sections(&self) -> Vec<(Mid, Ids)> {
        media::own(&self.audio)
            .map(|(mid, key)| (mid, own_ids("audio", key)))
            .chain(video::own(&self.video).map(|(mid, key)| (mid, own_ids("video", key))))
            .collect()
    }

    fn ids(&self, mid: Option<str0m::media::Mid>) -> Option<Ids> {
        let media = self.rtc.media(mid?)?;
        Some(Ids {
            stream: media.stream_id().to_owned(),
            track: media.track_id().to_owned(),
        })
    }

    /// The ids the other side gives what it sends on the section `mid`:
    /// those its last description said, else the section's own, which a
    /// section it added took from it.
    fn heard_ids(&self, mid: Option<Mid>) -> Arc<Ids> {
        let heard = mid.and_then(|mid| self.heard_ids.iter().find(|(m, _)| *m == mid));
        match heard {
            Some((_, ids)) => ids.clone(),
            None => Arc::new(self.ids(mid).unwrap_or_default()),
        }
    }

    /// Takes the ids the other side's description `sdp` gives its tracks.
    /// The stack keeps those a section first had, where the other side
    /// may send another track on it later, as an SFU does.
    fn ids_in(&mut self, sdp: &str) {
        for (mid, ids) in msids(sdp) {
            let mid = Mid::from(mid.as_str());
            self.heard_ids.retain(|(m, _)| *m != mid);
            self.heard_ids.push((mid, Arc::new(ids)));
        }
    }

    /// What the other side sends on each section, as the description just
    /// taken says: what it sends no more ends, what it sends anew comes.
    fn renew_remotes(&mut self) {
        for at in 0..self.audio.len() {
            let direction = self.audio[at]
                .mid
                .and_then(|mid| self.rtc.media(mid))
                .map(|m| m.direction());
            if let Some(direction) = direction.filter(|_| !self.audio[at].offered) {
                self.renew_audio(at, direction);
            }
        }
        for at in 0..self.video.len() {
            let direction = self.video[at]
                .mid
                .and_then(|mid| self.rtc.media(mid))
                .map(|m| m.direction());
            if let Some(direction) = direction.filter(|_| !self.video[at].offered) {
                self.renew_video(at, direction);
            }
        }
    }

    fn tell(&mut self, told: Told) {
        self.events.push_back(told);
        self.wake.extend(self.reader.take());
    }

    /// A description was exchanged: the call looks for a path.
    fn begin(&mut self) {
        if self.state == State::New {
            self.set_state(State::Connecting);
        }
    }

    fn set_state(&mut self, state: State) {
        if self.state == state || self.state == State::Closed {
            return;
        }
        self.state = state;
        self.lost_at = match state {
            State::Connecting | State::Disconnected => Some(Instant::now() + self.patience),
            _ => None,
        };
        self.tell(Told::State(state));
        if matches!(state, State::Disconnected | State::Failed) {
            self.set_quality(Quality::Bad);
        }
        // The side that offered looks for another path, the other side
        // answering it.
        if state == State::Disconnected && self.offerer {
            self.ask_restart();
        }
        if state == State::Closed {
            for chan in self.channels.values_mut() {
                chan.end(&mut self.wake);
            }
            self.end_audio();
            self.end_video();
        }
    }

    /// Closes the call on the stack, telling the other side; where the stack
    /// cannot close it yet, tries again as the call goes on, until
    /// [`CLOSING`] has passed.
    fn shut(&mut self, now: Instant) {
        let Some(until) = self.closing else {
            return;
        };
        match self.rtc.close() {
            Ok(()) => {
                self.closing = None;
                self.drive();
            }
            Err(error) if now >= until => {
                log::debug!("viso-rtc: the call could not be closed: {error}");
                self.closing = None;
                self.rtc.disconnect();
            }
            Err(_) => {}
        }
    }

    /// Takes a connected call that heard nothing from the other side for
    /// [`SILENCE`] as disconnected; answers when that is next due.
    fn listen(&mut self, now: Instant) -> Option<Instant> {
        if self.state != State::Connected {
            return None;
        }
        let due = self.heard + SILENCE;
        if now < due {
            return Some(due);
        }
        log::debug!("viso-rtc: nothing heard from the other side for {SILENCE:?}");
        self.silent = true;
        self.set_state(State::Disconnected);
        None
    }

    /// The other side was heard from: a call disconnected for hearing
    /// nothing is connected again, where the stack kept its path.
    fn heard(&mut self, now: Instant) {
        self.heard = now;
        if self.silent && self.ice_up && self.state == State::Disconnected {
            self.silent = false;
            self.set_state(State::Connected);
        }
    }

    /// The stack is done with the call.
    fn finish(&mut self) {
        self.set_state(State::Closed);
    }

    /// Wakes the senders waiting for room, to try again.
    fn retry_writers(&mut self) {
        for chan in self.channels.values_mut() {
            self.wake.append(&mut chan.writers);
        }
    }

    /// Opens the channels waiting for a description where the call now
    /// carries channels; asks for an offer where it does not.
    fn open_waiting(&mut self) {
        let mut waiting = false;
        let Inner {
            rtc,
            channels,
            ids,
            carries,
            ..
        } = self;
        for (key, chan) in channels.iter_mut() {
            if chan.id.is_some() || chan.closed {
                continue;
            }
            if *carries {
                let id = rtc.direct_api().create_data_channel(chan.config.clone());
                chan.id = Some(id);
                ids.insert(id, *key);
            } else {
                waiting = true;
            }
        }
        if waiting {
            self.tell(Told::NegotiationNeeded);
        }
    }

    /// The channels of an offer that will not be answered wait again.
    fn withdraw_offer(&mut self) {
        self.offered = None;
        self.audio_withdrawn();
        self.video_withdrawn();
        for chan in self.channels.values_mut() {
            if chan.offered {
                if let Some(id) = chan.id.take() {
                    self.ids.remove(&id);
                }
                chan.offered = false;
            }
        }
    }

    fn open(&self) -> Result<()> {
        if self.state == State::Closed {
            Err(Error::Closed)
        } else {
            Ok(())
        }
    }
}

/// Has the calls bind on `ips` in place of the device's addresses.
pub(crate) fn set_interfaces(ips: Option<Vec<std::net::IpAddr>>) {
    gather::force(ips);
    net::rescan();
}

/// The app's side of a call; dropping it closes the call.
pub(crate) struct Peer {
    shared: Arc<Shared>,
}

impl Peer {
    pub(crate) fn new(config: Config) -> Result<Peer> {
        let now = Instant::now();
        let servers = servers::parse(&config.servers)?;
        let net = net::net()?;
        // Audio is handed on as it comes, the call's jitter buffer putting
        // it in order.
        // Opus, its sender told of loss by the other side's reports: no
        // per-packet feedback, which a voice call would pay a third more
        // for. Pictures go in the codecs this side decodes, the better
        // first (H.264's better profiles first among its own), for the
        // other side to send the best it can; their feedback per packet
        // steers the path's estimate, a call with them paying it.
        let mut codecs = CodecConfig::empty();
        codecs.enable_opus(true, false);
        let decoded = video::decoded(&config.video_codecs);
        for codec in &decoded {
            match codec {
                VideoCodec::Av1 => codecs.enable_av1(true),
                VideoCodec::H265 => codecs.enable_h265(true),
                VideoCodec::H264 => codecs.enable_h264(true),
                VideoCodec::Vp8 => codecs.enable_vp8(true),
            }
        }
        let mut params: Vec<_> = codecs
            .params()
            .iter()
            .cloned()
            .map(|mut params| {
                if params.spec().codec == str0m::format::Codec::Opus {
                    params.set_fb_transport_cc(false);
                }
                params
            })
            .collect();
        params.sort_by_key(|p| video::rank(p, &decoded));
        let mut builder = Rtc::builder()
            .clear_extension_map()
            .set_extension(1, Extension::AudioLevel)
            .set_extension(3, Extension::TransportSequenceNumber)
            .set_extension(4, Extension::RtpMid)
            .enable_bwe(Some(video::FIRST_ESTIMATE))
            .set_sctp_max_buffered_amount(BUFFERED)
            .set_reordering_size_audio(0)
            // The other side's reports of loss each second, for the
            // encoder.
            .set_rtcp_report_interval_audio(Duration::from_secs(1))
            .set_stats_interval(Some(Duration::from_secs(1)));
        // The path is checked each second, and taken as lost some five
        // seconds after it last answered, as browsers do.
        *builder.codec_config() = CodecConfig::new_from_payload_params(params);
        builder.set_max_stun_rto(CONSENT);
        builder.set_max_stun_retransmits(CONSENT_TRIES);
        #[cfg(not(any(target_vendor = "apple", windows)))]
        let builder = builder.set_crypto_provider(crypto::provider());
        let rtc = builder.build(now);
        let mut bound = Vec::new();
        let mut failed = None;
        for ip in gather::interfaces() {
            match net.bind(ip) {
                Ok(socket) => bound.push(socket),
                Err(error) => failed = Some(format!("{ip}: {error}")),
            }
        }
        if bound.is_empty() {
            return Err(Error::Network(
                failed.unwrap_or_else(|| "no interface to bind".into()),
            ));
        }
        // Servers named by address are known at once; names wait for the
        // resolver, off the app's thread and the network thread alike.
        let literal = servers.iter().all(Server::is_literal);
        let known = if literal {
            servers.iter().map(|s| (s.clone(), s.resolve())).collect()
        } else {
            servers.iter().map(|s| (s.clone(), Vec::new())).collect()
        };
        let sockets = bound
            .iter()
            .map(|b| Socket {
                addr: b.addr,
                udp: b.socket.clone(),
                token: b.token,
            })
            .collect();
        let shared = Arc::new_cyclic(|me| Shared {
            inner: Mutex::new(Inner {
                me: me.clone(),
                rtc,
                sockets,
                locals: Vec::new(),
                servers: known,
                resolving: !literal,
                policy: config.policy,
                patience: config.timeout,
                bindings: Vec::new(),
                relays: Vec::new(),
                gathered: false,
                restart: false,
                offerer: false,
                scratch: vec![0; relay::MESSAGE],
                remotes: Vec::new(),
                timeout: now,
                state: State::New,
                lost_at: None,
                closing: None,
                secured: false,
                ice_up: false,
                heard: now,
                silent: false,
                events: VecDeque::new(),
                held: Some(Vec::new()),
                reader: None,
                wake: Vec::new(),
                offered: None,
                negotiated: false,
                carries: false,
                channels: HashMap::new(),
                ids: HashMap::new(),
                heard_ids: Vec::new(),
                audio: Vec::new(),
                released: Vec::new(),
                video: Vec::new(),
                lip: Lip::new(now),
                estimate: video::FIRST_ESTIMATE,
                reports: Reports::new(config.audio_bitrate),
                encoded: video::encoded(&config.video_codecs),
                next_key: 0,
            }),
        });
        {
            let mut inner = shared.lock();
            // The servers are asked once the network thread reads the
            // sockets, for their answers to be taken.
            for at in 0..inner.sockets.len() {
                inner.gather_on(at, now);
            }
            inner.settle();
            inner.drive();
        }
        net.add(&shared, &bound);
        if !literal {
            let resolving = shared.clone();
            let spawned = std::thread::Builder::new()
                .name("viso-rtc-resolve".into())
                .spawn(move || {
                    let found = servers.iter().map(|s| (s.clone(), s.resolve())).collect();
                    resolving.act(|inner| inner.resolved(found, Instant::now()));
                });
            if spawned.is_err() {
                shared.act(|inner| inner.resolved(Vec::new(), Instant::now()));
            }
        }
        Ok(Peer { shared })
    }

    pub(crate) async fn create_offer(&self) -> Result<String> {
        self.shared.act(|inner| {
            inner.open()?;
            let Inner {
                rtc,
                channels,
                ids,
                restart,
                audio,
                video,
                ..
            } = &mut *inner;
            let mut api = rtc.sdp_api();
            if *restart {
                api.ice_restart(true);
            }
            for (key, chan) in channels.iter_mut() {
                if chan.closed || (chan.id.is_some() && !chan.offered) {
                    continue;
                }
                if let Some(id) = chan.id.take() {
                    ids.remove(&id);
                }
                let id = api.add_channel_with_config(chan.config.clone());
                chan.id = Some(id);
                chan.offered = true;
                ids.insert(id, *key);
            }
            media::offer(audio, &mut api);
            video::offer(video, &mut api);
            match api.apply() {
                Some((offer, pending)) => {
                    inner.offered = Some(pending);
                    inner.restart = false;
                    if !inner.negotiated {
                        inner.offerer = true;
                    }
                    inner.described();
                    Ok(with_own_msids(
                        &offer.to_sdp_string(),
                        &inner.own_sections(),
                    ))
                }
                None => {
                    for chan in inner.channels.values_mut() {
                        chan.offered = false;
                    }
                    Err(Error::NothingToOffer)
                }
            }
        })
    }

    pub(crate) async fn accept_offer(&self, offer: &str) -> Result<String> {
        let parsed =
            SdpOffer::from_sdp_string(offer).map_err(|e| Error::Description(e.to_string()))?;
        self.shared.act(|inner| {
            inner.open()?;
            inner.withdraw_offer();
            let answer = inner
                .rtc
                .sdp_api()
                .accept_offer(parsed)
                .map_err(|e| Error::Description(e.to_string()))?;
            if !inner.negotiated {
                inner.offerer = false;
            }
            // An offer restarting ICE is answered with a restart.
            inner.restart = false;
            inner.negotiated = true;
            inner.carries |= carries_channels(offer);
            inner.ids_in(offer);
            inner.renew_remotes();
            inner.remotes_in(offer, Instant::now());
            inner.open_waiting();
            inner.begin();
            inner.described();
            inner.take_offered(offer);
            Ok(with_own_msids(
                &answer.to_sdp_string(),
                &inner.own_sections(),
            ))
        })
    }

    pub(crate) fn withdraw_offer(&self) {
        self.shared.act(|inner| {
            if inner.offered.is_some() {
                inner.withdraw_offer();
                inner.tell(Told::NegotiationNeeded);
            }
        });
    }

    pub(crate) async fn accept_answer(&self, answer: &str) -> Result<()> {
        let parsed =
            SdpAnswer::from_sdp_string(answer).map_err(|e| Error::Description(e.to_string()))?;
        self.shared.act(|inner| {
            inner.open()?;
            let Some(pending) = inner.offered.take() else {
                return Err(Error::NoOffer);
            };
            if let Err(error) = inner.rtc.sdp_api().accept_answer(pending, parsed) {
                inner.withdraw_offer();
                return Err(Error::Description(error.to_string()));
            }
            for chan in inner.channels.values_mut() {
                chan.offered = false;
            }
            inner.ids_in(answer);
            inner.audio_answered();
            inner.video_answered();
            inner.renew_remotes();
            inner.negotiated = true;
            inner.carries |= carries_channels(answer);
            inner.remotes_in(answer, Instant::now());
            inner.open_waiting();
            inner.begin();
            Ok(())
        })
    }

    pub(crate) fn add_candidate(&self, candidate: &str) -> Result<()> {
        let line = candidate.trim();
        let line = line.strip_prefix("a=").unwrap_or(line);
        if line.is_empty() {
            return Ok(());
        }
        // An address other than an IP, a browser's `.local` name, is not
        // one this side can reach.
        let address = line.split_whitespace().nth(4);
        if address.is_some_and(|a| a.parse::<IpAddr>().is_err()) {
            log::debug!("viso-rtc: passed over the candidate {line}");
            return Ok(());
        }
        let parsed =
            Candidate::from_sdp_string(line).map_err(|e| Error::Candidate(e.to_string()))?;
        let ip = parsed.addr().ip();
        self.shared.act(|inner| {
            inner.open()?;
            inner.reports.remote(&parsed);
            inner.rtc.add_remote_candidate(parsed);
            inner.remote_at(ip, Instant::now());
            Ok(())
        })
    }

    pub(crate) fn restart_ice(&self) -> Result<()> {
        self.shared.act(|inner| {
            inner.open()?;
            inner.ask_restart();
            Ok(())
        })
    }

    pub(crate) fn open_channel(&self, label: &str, delivery: Delivery) -> Result<Channel> {
        let key = self.shared.act(|inner| {
            inner.open()?;
            let key = inner.key();
            inner
                .channels
                .insert(key, Chan::new(config_of(label, delivery), delivery));
            if inner.carries || inner.negotiated {
                inner.open_waiting();
            }
            Ok(key)
        })?;
        Ok(Channel {
            shared: self.shared.clone(),
            key,
        })
    }

    pub(crate) fn add_audio(&self, source: AudioSource) -> Result<LocalAudio> {
        LocalAudio::add(&self.shared, source)
    }

    pub(crate) fn add_video(
        &self,
        input: VideoInput,
        codecs: &[VideoCodec],
        of: Option<&LocalVideo>,
    ) -> Result<LocalVideo> {
        LocalVideo::add(&self.shared, input, codecs, of)
    }

    pub(crate) fn poll_event(&self, cx: &mut Context<'_>) -> Poll<Option<Event>> {
        let mut inner = self.shared.lock();
        let Some(told) = inner.events.pop_front() else {
            if inner.state == State::Closed {
                return Poll::Ready(None);
            }
            inner.reader = Some(cx.waker().clone());
            return Poll::Pending;
        };
        let event = match told {
            Told::Candidate(candidate) => Event::Candidate(candidate),
            Told::CandidatesDone => Event::CandidatesDone,
            Told::State(state) => Event::State(state),
            Told::Channel(key) => Event::Channel(DataChannel::new(Channel {
                shared: self.shared.clone(),
                key,
            })),
            Told::Audio(key) => {
                let Some((audio, player)) = inner.remote_audio(key) else {
                    drop(inner);
                    return self.poll_event(cx);
                };
                // The device opens with the call's lock let go.
                drop(inner);
                if let Some(player) = player {
                    audio.start(player);
                }
                Event::Audio(crate::RemoteAudio { audio })
            }
            Told::Video(key) => match inner.remote_video(key) {
                Some(video) => Event::Video(crate::RemoteVideo { video }),
                None => {
                    drop(inner);
                    return self.poll_event(cx);
                }
            },
            Told::Quality(quality) => Event::Quality(quality),
            Told::NegotiationNeeded => Event::NegotiationNeeded,
        };
        Poll::Ready(Some(event))
    }

    pub(crate) fn state(&self) -> State {
        self.shared.lock().state
    }

    pub(crate) fn stats(&self) -> Stats {
        self.shared.lock().stats()
    }

    pub(crate) fn close(&self) {
        self.shared.act(|inner| {
            if inner.state == State::Closed {
                return;
            }
            inner.set_state(State::Closed);
            let now = Instant::now();
            inner.closing = Some(now + CLOSING);
            inner.shut(now);
        });
    }
}

impl Drop for Peer {
    fn drop(&mut self) {
        self.close();
    }
}

/// A data channel of a call's.
#[derive(Clone)]
pub(crate) struct Channel {
    shared: Arc<Shared>,
    key: u64,
}

impl Channel {
    fn with<T>(&self, f: impl FnOnce(&Chan) -> T) -> Option<T> {
        self.shared.lock().channels.get(&self.key).map(f)
    }

    pub(crate) fn label(&self) -> String {
        self.with(|chan| chan.config.label.clone())
            .unwrap_or_default()
    }

    pub(crate) fn delivery(&self) -> Delivery {
        self.with(|chan| chan.delivery).unwrap_or_default()
    }

    pub(crate) fn is_open(&self) -> bool {
        self.with(|chan| chan.open).unwrap_or(false)
    }

    pub(crate) fn poll_send(&self, message: &Message, cx: &mut Context<'_>) -> Poll<Result<()>> {
        let bytes = message.as_bytes();
        if bytes.len() > DataChannel::MAX_MESSAGE {
            return Poll::Ready(Err(Error::TooLarge {
                len: bytes.len(),
                max: DataChannel::MAX_MESSAGE,
            }));
        }
        let mut guard = self.shared.lock();
        if guard.state == State::Closed {
            return Poll::Ready(Err(Error::Closed));
        }
        let inner = &mut *guard;
        let Some(chan) = inner.channels.get_mut(&self.key) else {
            return Poll::Ready(Err(Error::ChannelClosed));
        };
        if chan.closed {
            return Poll::Ready(Err(Error::ChannelClosed));
        }
        let binary = matches!(message, Message::Binary(_));
        let written = match chan.id.and_then(|id| inner.rtc.channel(id)) {
            Some(mut channel) => channel.write(binary, bytes),
            None => Ok(false),
        };
        match written {
            Ok(true) => {
                chan.open = true;
                inner.drive();
                let after = inner.after();
                drop(guard);
                after.run();
                net::nudge();
                Poll::Ready(Ok(()))
            }
            Ok(false) => {
                if !chan.writers.iter().any(|w| w.will_wake(cx.waker())) {
                    chan.writers.push(cx.waker().clone());
                }
                Poll::Pending
            }
            Err(error) => Poll::Ready(Err(Error::Rtc(error.to_string()))),
        }
    }

    pub(crate) fn poll_receive(&self, cx: &mut Context<'_>) -> Poll<Option<Message>> {
        let mut inner = self.shared.lock();
        let Some(chan) = inner.channels.get_mut(&self.key) else {
            return Poll::Ready(None);
        };
        if let Some(message) = chan.incoming.pop_front() {
            return Poll::Ready(Some(message));
        }
        if chan.closed {
            return Poll::Ready(None);
        }
        chan.reader = Some(cx.waker().clone());
        Poll::Pending
    }

    pub(crate) fn buffered(&self) -> usize {
        let mut inner = self.shared.lock();
        let inner = &mut *inner;
        let id = inner.channels.get(&self.key).and_then(|chan| chan.id);
        id.and_then(|id| inner.rtc.channel(id))
            .map_or(0, |mut channel| channel.buffered_amount())
    }

    pub(crate) fn close(&self) {
        self.shared.act(|inner| {
            let Some(chan) = inner.channels.get_mut(&self.key) else {
                return;
            };
            if chan.closed {
                return;
            }
            let id = chan.id;
            chan.end(&mut inner.wake);
            if let Some(id) = id {
                inner.rtc.direct_api().close_data_channel(id);
            }
        });
    }
}

/// Whether this side sends pictures in `codec`.
pub(crate) fn encodable(codec: VideoCodec) -> bool {
    !video::encoded(&[codec]).is_empty()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn this_sides_sections_name_its_own_tracks() {
        let sdp = "v=0\r\n\
            m=audio 9 UDP/TLS/RTP/SAVPF 111\r\n\
            a=mid:0\r\n\
            a=msid:theirs mic\r\n\
            a=ssrc:5 cname:x\r\n\
            a=ssrc:5 msid:theirs mic\r\n\
            m=video 9 UDP/TLS/RTP/SAVPF 96\r\n\
            a=mid:1\r\n\
            a=msid:theirs cam\r\n";
        let own = [(Mid::from("0"), own_ids("audio", 3))];
        let out = with_own_msids(sdp, &own);
        assert!(
            out.contains("a=mid:0\r\na=msid:viso-3 audio-3\r\n"),
            "{out}"
        );
        assert!(out.contains("a=ssrc:5 cname:x\r\na=ssrc:5 msid:viso-3 audio-3\r\n"));
        assert!(out.contains("a=mid:1\r\na=msid:theirs cam\r\n"));
        assert_eq!(with_own_msids(sdp, &[]), sdp);
    }

    #[test]
    fn each_sections_ids_are_its_msid_else_its_ssrcs() {
        let sdp = "v=0\r\n\
            m=application 9 UDP/DTLS/SCTP webrtc-datachannel\r\n\
            a=mid:0\r\n\
            m=audio 9 UDP/TLS/RTP/SAVPF 111\r\n\
            a=mid:1\r\n\
            a=ssrc:5 msid:PA_a|TR_b TR_b\r\n\
            a=msid:PA_a|TR_b TR_b\r\n\
            m=video 9 UDP/TLS/RTP/SAVPF 96\r\n\
            a=mid:2\r\n\
            a=ssrc:7 msid:- cam\r\n\
            m=video 9 UDP/TLS/RTP/SAVPF 96\r\n\
            a=mid:3\r\n\
            a=recvonly\r\n";
        let ids = msids(sdp);
        assert_eq!(ids.len(), 2, "{ids:?}");
        assert_eq!(ids[0].0, "1");
        assert_eq!(
            ids[0].1,
            Ids {
                stream: "PA_a|TR_b".into(),
                track: "TR_b".into()
            }
        );
        assert_eq!(ids[1].0, "2");
        assert_eq!(
            ids[1].1,
            Ids {
                stream: String::new(),
                track: "cam".into()
            }
        );
    }
}
