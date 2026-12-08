//! Calls in the browser: its `RTCPeerConnection`, driven through the
//! crate's script, which wraps the connection, its channels and its tracks
//! and tells what comes of them. The browser's objects stay on the page's
//! thread, each kept under a key; what the app holds names them by their
//! key alone, so it may go to another thread, where it finds nothing.
//!
//! The browser makes the descriptions, gathers the candidates and keeps
//! the path; the crate's script holds the other side's candidates until
//! its description is there, tells the tracks it sends by their `a=msid`,
//! and reads the call's stats each second.

mod channel;
mod media;

use std::cell::RefCell;
use std::collections::{HashMap, VecDeque};
use std::future::Future;
use std::net::{IpAddr, SocketAddr};
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};
use std::task::{Context, Poll, Waker};
use std::time::Duration;

use js_sys::{Array, Function, Object, Promise, Reflect};
use wasm_bindgen::JsCast;
use wasm_bindgen::prelude::*;
use wasm_bindgen_futures::{JsFuture, spawn_local};

pub(crate) use channel::Channel;
#[cfg(feature = "camera")]
pub(crate) use media::CameraFeed;
pub(crate) use media::{LocalAudio, LocalVideo, RemoteAudio, RemoteVideo};

use crate::stats::Judge;
use crate::{
    AudioSource, CandidateKind, Config, DataChannel, Delivery, Error, Event, IcePolicy, IceServer,
    Path, Quality, Result, State, Stats, VideoCodec, VideoInput,
};

#[wasm_bindgen(module = "/src/web/rtc.js")]
extern "C" {
    type RtcPeer;
    #[wasm_bindgen(constructor, catch)]
    fn new(
        servers: &Array,
        relay: bool,
        bitrate: u32,
        codecs: &Array,
        tell: &Function,
    ) -> std::result::Result<RtcPeer, JsValue>;
    #[wasm_bindgen(method)]
    fn offer(this: &RtcPeer) -> Promise;
    #[wasm_bindgen(method)]
    fn answer(this: &RtcPeer, sdp: &str) -> Promise;
    #[wasm_bindgen(method)]
    fn accepted(this: &RtcPeer, sdp: &str) -> Promise;
    #[wasm_bindgen(method)]
    fn withdraw(this: &RtcPeer);
    #[wasm_bindgen(method)]
    fn candidate(this: &RtcPeer, line: &str);
    #[wasm_bindgen(method)]
    fn restart(this: &RtcPeer);
    #[wasm_bindgen(method, catch)]
    fn channel(
        this: &RtcPeer,
        label: &str,
        ordered: bool,
        unreliable: bool,
    ) -> std::result::Result<JsValue, JsValue>;
    #[wasm_bindgen(method, catch)]
    fn audio(this: &RtcPeer, microphone: bool) -> std::result::Result<JsValue, JsValue>;
    #[wasm_bindgen(method, catch)]
    fn video(
        this: &RtcPeer,
        screen: bool,
        codecs: &Array,
        of: &JsValue,
    ) -> std::result::Result<JsValue, JsValue>;
    fn sends(name: &str) -> bool;
    #[wasm_bindgen(method)]
    fn close(this: &RtcPeer);
}

/// `codecs` by the names the script knows them by: `av1`, `h265`, `h264`,
/// `vp8`.
fn names(codecs: &[VideoCodec]) -> Array {
    codecs
        .iter()
        .map(|c| JsValue::from_str(c.media_type().trim_start_matches("video/")))
        .collect()
}

/// Whether the browser sends pictures in `codec`.
pub(crate) fn encodable(codec: VideoCodec) -> bool {
    codec == VideoCodec::H264 || sends(codec.media_type().trim_start_matches("video/"))
}

/// What the script tells the crate through: what of, and what.
type Tell = Closure<dyn FnMut(String, JsValue)>;

/// A browser object the crate keeps.
struct Held {
    object: JsValue,
    /// The peer it is of, which lets it go as it goes.
    peer: u64,
    /// What it tells through, a channel's or a peer's.
    tell: Option<Tell>,
}

thread_local! {
    /// Each object by key.
    static HELD: RefCell<HashMap<u64, Held>> = RefCell::default();
}

static NEXT: AtomicU64 = AtomicU64::new(1);

fn next_key() -> u64 {
    NEXT.fetch_add(1, Ordering::Relaxed)
}

/// Keeps `object`, of the peer `peer`, under `key`.
fn hold_at(key: u64, object: JsValue, peer: u64, tell: Option<Tell>) {
    HELD.with_borrow_mut(|held| held.insert(key, Held { object, peer, tell }));
}

/// Keeps `object`, of the peer `peer`, under a key of its own.
fn hold(object: JsValue, peer: u64, tell: Option<Tell>) -> u64 {
    let key = next_key();
    hold_at(key, object, peer, tell);
    key
}

/// The object kept under `key`, where it is kept on this thread.
fn held<T: JsCast>(key: u64) -> Option<T> {
    HELD.with_borrow(|held| held.get(&key).map(|h| h.object.clone().unchecked_into()))
}

/// Lets go of the peer `peer` and of all that is its: a channel hears
/// nothing more first.
fn release(peer: u64) {
    let gone: Vec<(u64, Held)> = HELD.with_borrow_mut(|held| {
        let keys: Vec<u64> = held
            .iter()
            .filter(|(_, h)| h.peer == peer)
            .map(|(key, _)| *key)
            .collect();
        keys.into_iter()
            .filter_map(|key| Some((key, held.remove(&key)?)))
            .collect()
    });
    for (key, held) in &gone {
        if held.tell.is_some() && *key != peer {
            channel::unwatch(&held.object);
        }
    }
    drop(gone);
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// What a value the script threw or answered says.
fn describe(value: &JsValue) -> String {
    if let Some(text) = value.as_string() {
        return text;
    }
    Reflect::get(value, &"message".into())
        .ok()
        .and_then(|m| m.as_string())
        .unwrap_or_else(|| format!("{value:?}"))
}

/// What the script's failure `error` means: `kind:why`.
fn failure(error: &JsValue) -> Error {
    let text = describe(error);
    match text.as_str() {
        "closed" => return Error::Closed,
        "nothing" => return Error::NothingToOffer,
        "nooffer" => return Error::NoOffer,
        _ => {}
    }
    match text.split_once(':') {
        Some(("description", why)) => Error::Description(why.to_owned()),
        Some(("rtc", why)) => Error::Rtc(why.to_owned()),
        _ => Error::Rtc(text),
    }
}

/// The field `key` of `object`.
fn field(object: &JsValue, key: &str) -> JsValue {
    Reflect::get(object, &key.into()).unwrap_or(JsValue::UNDEFINED)
}

fn number(object: &JsValue, key: &str) -> Option<f64> {
    field(object, key).as_f64().filter(|n| n.is_finite())
}

fn seconds(value: Option<f64>) -> Option<Duration> {
    value.and_then(|s| Duration::try_from_secs_f64(s).ok())
}

/// What the page answers later: a promise's outcome, waited on from
/// wherever the future goes.
struct Later<T> {
    slot: Arc<Mutex<(Option<T>, Option<Waker>)>>,
}

/// Runs `work` on the page, its outcome a future of its own.
fn later<T: Send + 'static>(work: impl Future<Output = T> + 'static) -> Later<T> {
    let slot = Arc::new(Mutex::new((None::<T>, None::<Waker>)));
    let filled = slot.clone();
    spawn_local(async move {
        let value = work.await;
        let waker = {
            let mut slot = lock(&filled);
            slot.0 = Some(value);
            slot.1.take()
        };
        if let Some(waker) = waker {
            waker.wake();
        }
    });
    Later { slot }
}

impl<T> Future for Later<T> {
    type Output = T;

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<T> {
        let mut slot = lock(&self.slot);
        match slot.0.take() {
            Some(value) => Poll::Ready(value),
            None => {
                slot.1 = Some(cx.waker().clone());
                Poll::Pending
            }
        }
    }
}

/// A server as `RTCIceServer` takes it.
fn server(server: &IceServer) -> Object {
    let object = Object::new();
    let urls: Array = server.urls.iter().map(|u| JsValue::from_str(u)).collect();
    let _ = Reflect::set(&object, &"urls".into(), &urls);
    if let Some(username) = &server.username {
        let _ = Reflect::set(&object, &"username".into(), &username.into());
    }
    if let Some(credential) = &server.credential {
        let _ = Reflect::set(&object, &"credential".into(), &credential.into());
    }
    object
}

/// Whether `line` is a candidate's: `candidate:` and its fields, as far
/// as the browser takes them later.
fn well_formed(line: &str) -> bool {
    let Some(rest) = line.strip_prefix("candidate:") else {
        return false;
    };
    let fields: Vec<&str> = rest.split_whitespace().collect();
    fields.len() >= 8
        && fields[1].parse::<u16>().is_ok()
        && fields[3].parse::<u32>().is_ok()
        && fields[5].parse::<u16>().is_ok()
        && fields[6] == "typ"
}

/// What the call holds for the app.
struct Shared {
    events: VecDeque<Event>,
    waker: Option<Waker>,
    state: State,
    closed: bool,
    stats: Stats,
    judge: Judge,
    /// The call's channels, closed with it.
    channels: Vec<Weak<Mutex<channel::Inner>>>,
}

impl Shared {
    fn tell(&mut self, event: Event, wake: &mut Option<Waker>) {
        self.events.push_back(event);
        *wake = self.waker.take();
    }

    /// The call moved to `state`.
    fn set_state(&mut self, state: State, wake: &mut Option<Waker>) {
        if self.state == state || self.state == State::Closed {
            return;
        }
        self.state = state;
        self.tell(Event::State(state), wake);
        if matches!(state, State::Disconnected | State::Failed)
            && self.stats.quality != Quality::Bad
        {
            self.judge.reset();
            self.stats.quality = Quality::Bad;
            self.tell(Event::Quality(Quality::Bad), wake);
        }
        if state == State::Closed {
            self.closed = true;
            let mut woken = Vec::new();
            for channel in self.channels.drain(..).filter_map(|c| c.upgrade()) {
                lock(&channel).shut(&mut woken);
            }
            woken.into_iter().for_each(Waker::wake);
        }
    }
}

pub(crate) struct Peer {
    key: u64,
    shared: Arc<Mutex<Shared>>,
}

impl Peer {
    pub(crate) fn new(config: Config) -> Result<Peer> {
        let global = js_sys::global();
        if !Reflect::has(&global, &"RTCPeerConnection".into()).unwrap_or(false) {
            return Err(Error::Unsupported);
        }
        let key = next_key();
        let shared = Arc::new(Mutex::new(Shared {
            events: VecDeque::new(),
            waker: None,
            state: State::New,
            closed: false,
            stats: Stats::default(),
            judge: Judge::default(),
            channels: Vec::new(),
        }));
        let heard = shared.clone();
        let tell = Tell::new(move |kind: String, value: JsValue| told(key, &heard, &kind, value));
        let servers: Array = config.servers.iter().map(server).collect();
        let codecs = names(&config.video_codecs);
        let peer = RtcPeer::new(
            &servers,
            config.policy == IcePolicy::Relay,
            config.audio_bitrate,
            &codecs,
            tell.as_ref().unchecked_ref(),
        )
        .map_err(|e| Error::Server(describe(&e)))?;
        hold_at(key, peer.into(), key, Some(tell));
        Ok(Peer { key, shared })
    }

    fn rtc(&self) -> Result<RtcPeer> {
        if lock(&self.shared).closed {
            return Err(Error::Closed);
        }
        held(self.key).ok_or(Error::Closed)
    }

    pub(crate) async fn create_offer(&self) -> Result<String> {
        let made = {
            let promise = self.rtc()?.offer();
            later(async move { description(JsFuture::from(promise).await) })
        };
        made.await
    }

    pub(crate) async fn accept_offer(&self, offer: &str) -> Result<String> {
        let made = {
            let promise = self.rtc()?.answer(offer);
            later(async move { description(JsFuture::from(promise).await) })
        };
        made.await
    }

    pub(crate) async fn accept_answer(&self, answer: &str) -> Result<()> {
        let taken = {
            let promise = self.rtc()?.accepted(answer);
            later(async move {
                JsFuture::from(promise)
                    .await
                    .map(|_| ())
                    .map_err(|e| failure(&e))
            })
        };
        taken.await
    }

    pub(crate) fn withdraw_offer(&self) {
        if let Ok(rtc) = self.rtc() {
            rtc.withdraw();
        }
    }

    pub(crate) fn add_candidate(&self, candidate: &str) -> Result<()> {
        let line = candidate.trim();
        let line = line.strip_prefix("a=").unwrap_or(line);
        if !line.is_empty() && !well_formed(line) {
            return Err(Error::Candidate(line.to_owned()));
        }
        self.rtc()?.candidate(line);
        Ok(())
    }

    pub(crate) fn restart_ice(&self) -> Result<()> {
        self.rtc()?.restart();
        Ok(())
    }

    pub(crate) fn open_channel(&self, label: &str, delivery: Delivery) -> Result<Channel> {
        let (ordered, unreliable) = match delivery {
            Delivery::Ordered => (true, false),
            Delivery::Unordered => (false, false),
            Delivery::Unreliable => (false, true),
        };
        let channel = self
            .rtc()?
            .channel(label, ordered, unreliable)
            .map_err(|e| Error::Rtc(describe(&e)))?;
        let channel = Channel::watch(channel, self.key);
        lock(&self.shared).channels.push(channel.weak());
        Ok(channel)
    }

    pub(crate) fn add_audio(&self, source: AudioSource) -> Result<LocalAudio> {
        let track = self
            .rtc()?
            .audio(source == AudioSource::Microphone)
            .map_err(|e| Error::Audio(describe(&e)))?;
        Ok(LocalAudio::hold(track, self.key))
    }

    pub(crate) fn add_video(
        &self,
        input: VideoInput,
        codecs: &[VideoCodec],
        of: Option<&LocalVideo>,
    ) -> Result<LocalVideo> {
        let of = of
            .and_then(LocalVideo::object)
            .unwrap_or(JsValue::UNDEFINED);
        let track = self
            .rtc()?
            .video(input == VideoInput::Screen, &names(codecs), &of)
            .map_err(|e| Error::Video(describe(&e)))?;
        Ok(LocalVideo::hold(track, self.key))
    }

    pub(crate) fn poll_event(&self, cx: &mut Context<'_>) -> Poll<Option<Event>> {
        let mut shared = lock(&self.shared);
        if let Some(event) = shared.events.pop_front() {
            return Poll::Ready(Some(event));
        }
        if shared.closed {
            return Poll::Ready(None);
        }
        shared.waker = Some(cx.waker().clone());
        Poll::Pending
    }

    pub(crate) fn state(&self) -> State {
        lock(&self.shared).state
    }

    pub(crate) fn stats(&self) -> Stats {
        lock(&self.shared).stats.clone()
    }

    pub(crate) fn close(&self) {
        if let Some(rtc) = held::<RtcPeer>(self.key) {
            rtc.close();
        }
        let mut wake = None;
        lock(&self.shared).set_state(State::Closed, &mut wake);
        if let Some(waker) = wake {
            waker.wake();
        }
    }
}

impl Drop for Peer {
    fn drop(&mut self) {
        self.close();
        release(self.key);
    }
}

/// A description the script made, or why not.
fn description(made: std::result::Result<JsValue, JsValue>) -> Result<String> {
    made.map(|sdp| sdp.as_string().unwrap_or_default())
        .map_err(|e| failure(&e))
}

/// What the script told of the peer `key`.
fn told(key: u64, shared: &Mutex<Shared>, kind: &str, value: JsValue) {
    let event = match kind {
        "candidate" => value.as_string().map(Event::Candidate),
        "done" => Some(Event::CandidatesDone),
        "negotiate" => Some(Event::NegotiationNeeded),
        "channel" => {
            let channel = Channel::watch(value, key);
            lock(shared).channels.push(channel.weak());
            Some(Event::Channel(DataChannel::new(channel)))
        }
        "audio" => Some(Event::Audio(crate::RemoteAudio {
            audio: RemoteAudio::hold(value, key),
        })),
        "video" => Some(Event::Video(crate::RemoteVideo {
            video: RemoteVideo::hold(value, key),
        })),
        "state" => {
            let state = match value.as_string().as_deref() {
                Some("connecting") => State::Connecting,
                Some("connected") => State::Connected,
                Some("disconnected") => State::Disconnected,
                Some("failed") => State::Failed,
                Some("closed") => State::Closed,
                _ => State::New,
            };
            let mut wake = None;
            lock(shared).set_state(state, &mut wake);
            if let Some(waker) = wake {
                waker.wake();
            }
            None
        }
        "stats" => {
            let mut shared = lock(shared);
            let quality = shared.stats.quality;
            shared.stats = report(&value);
            shared.stats.quality = quality;
            let state = shared.state;
            let Shared { judge, stats, .. } = &mut *shared;
            judge.judge(stats, state).map(|quality| {
                stats.quality = quality;
                Event::Quality(quality)
            })
        }
        _ => None,
    };
    if let Some(event) = event {
        let mut wake = None;
        lock(shared).tell(event, &mut wake);
        if let Some(waker) = wake {
            waker.wake();
        }
    }
}

/// The call's stats as the script read them.
fn report(value: &JsValue) -> Stats {
    let loss = |key| number(value, key).map(|l| l.clamp(0.0, 1.0) as f32);
    let codecs = field(value, "codecs");
    Stats {
        rtt: seconds(number(value, "rtt")),
        sent_loss: loss("sentLoss"),
        received_loss: loss("receivedLoss"),
        jitter: seconds(number(value, "jitter")),
        send_bitrate: number(value, "sendBitrate").unwrap_or(0.0) as u64,
        receive_bitrate: number(value, "receiveBitrate").unwrap_or(0.0) as u64,
        audio_bitrate: number(value, "audioBitrate").unwrap_or(0.0) as u32,
        audio_delay: seconds(number(value, "audioDelay")),
        path: path(&field(value, "path")),
        codecs: if Array::is_array(&codecs) {
            Array::from(&codecs)
                .iter()
                .filter_map(|c| c.as_string())
                .collect()
        } else {
            Vec::new()
        },
        quality: Quality::Good,
    }
}

/// The path the script read: where an end is a name the browser keeps
/// to itself, none.
fn path(value: &JsValue) -> Option<Path> {
    if !value.is_object() {
        return None;
    }
    // The browser withholds the address of a peer-reflexive or mDNS
    // candidate: that end reads as unspecified, its kind still known.
    let end = |address: &str, port: &str| {
        let ip = field(value, address)
            .as_string()
            .and_then(|ip| ip.parse().ok())
            .unwrap_or(IpAddr::V4(std::net::Ipv4Addr::UNSPECIFIED));
        let port = number(value, port).map_or(0, |port| port as u16);
        Some(SocketAddr::new(ip, port))
    };
    let kind = |key: &str| match field(value, key).as_string().as_deref() {
        Some("srflx") => CandidateKind::ServerReflexive,
        Some("prflx") => CandidateKind::PeerReflexive,
        Some("relay") => CandidateKind::Relay,
        _ => CandidateKind::Host,
    };
    Some(Path {
        local: end("local", "localPort")?,
        local_kind: kind("localKind"),
        remote: end("remote", "remotePort")?,
        remote_kind: kind("remoteKind"),
        tcp: field(value, "tcp").as_bool().unwrap_or(false),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn candidates_are_checked_before_the_browser_takes_them() {
        assert!(well_formed(
            "candidate:1 1 udp 2122260223 192.168.1.2 54321 typ host"
        ));
        assert!(well_formed(
            "candidate:2 1 tcp 1518280447 10.0.0.1 9 typ host tcptype active"
        ));
        assert!(!well_formed("candidate:1 1 udp nope 1.2.3.4 5 typ host"));
        assert!(!well_formed("1 1 udp 1 1.2.3.4 5 typ host"));
    }
}
