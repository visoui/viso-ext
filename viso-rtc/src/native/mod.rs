//! The crate's own WebRTC: a sans-IO stack whose sockets and timers live
//! on a network thread of the crate's own. The app's calls take the same
//! lock, do what they do, and have the stack send what it then asks for,
//! so a description is there at once and a message goes out as it is sent.

#[cfg(any(test, not(any(target_vendor = "apple", windows))))]
mod crypto;
mod gather;
mod net;

use std::collections::{HashMap, VecDeque};
use std::net::SocketAddr;
use std::sync::{Arc, Mutex, MutexGuard};
use std::task::{Context, Poll, Waker};
use std::time::{Duration, Instant};

use str0m::change::{SdpAnswer, SdpOffer, SdpPendingOffer};
use str0m::channel::{ChannelConfig, ChannelId, Reliability};
use str0m::net::{Protocol, Receive, Transmit};
use str0m::{Candidate, Event as RtcEvent, IceConnectionState, Input, Output, Rtc};

use crate::{Config, DataChannel, Delivery, Error, Event, Message, Result, State};

/// How long a call may look for a path, or be without the one it had,
/// before it failed.
const LOST: Duration = Duration::from_secs(30);

/// How long a closed call keeps trying to tell the other side, where the
/// stack cannot close it yet.
const CLOSING: Duration = Duration::from_secs(2);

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
}

struct Inner {
    rtc: Rtc,
    sockets: Vec<Socket>,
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
    next_key: u64,
}

/// An event as the call keeps it, until the app takes it.
enum Told {
    Candidate(String),
    CandidatesDone,
    State(State),
    Channel(u64),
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
            (out, std::mem::take(&mut inner.wake))
        };
        wake_all(wake);
        net::nudge();
        out
    }

    /// A datagram came from `from` on the socket bound at `local`.
    fn receive(&self, from: SocketAddr, local: SocketAddr, bytes: &[u8]) {
        let Ok(receive) = Receive::new(Protocol::Udp, from, local, bytes) else {
            return;
        };
        let wake = {
            let mut inner = self.lock();
            if inner.rtc.is_alive() {
                let now = Instant::now();
                if let Err(error) = inner.rtc.handle_input(Input::Receive(now, receive)) {
                    log::debug!("viso-rtc: a datagram from {from} was refused: {error}");
                }
                inner.drive();
                inner.retry_writers();
                inner.shut(now);
            }
            std::mem::take(&mut inner.wake)
        };
        wake_all(wake);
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
            if inner.lost_at.is_some_and(|at| at <= now) {
                inner.set_state(State::Failed);
            }
            let next = if inner.rtc.is_alive() {
                let next = [inner.lost_at, inner.closing]
                    .into_iter()
                    .flatten()
                    .fold(inner.timeout, Instant::min);
                Some(next)
            } else {
                inner.finish();
                inner.sockets.clear();
                None
            };
            (next, std::mem::take(&mut inner.wake))
        };
        wake_all(wake);
        next
    }

    fn is_done(&self) -> bool {
        !self.lock().rtc.is_alive()
    }
}

impl Inner {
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

    fn transmit(&self, transmit: &Transmit) {
        let Some(socket) = self.sockets.iter().find(|s| s.addr == transmit.source) else {
            return;
        };
        // A datagram the socket has no room for is lost, as on the path.
        let _ = socket.udp.send_to(&transmit.contents, transmit.destination);
    }

    fn event(&mut self, event: RtcEvent) {
        // A call the app closed tells it nothing more.
        if self.state == State::Closed {
            return;
        }
        match event {
            RtcEvent::IceConnectionStateChange(ice) => match ice {
                IceConnectionState::Checking => self.begin(),
                IceConnectionState::Connected | IceConnectionState::Completed => {
                    if self.secured {
                        self.set_state(State::Connected);
                    }
                }
                IceConnectionState::Disconnected => {
                    if self.state == State::Connected {
                        self.set_state(State::Disconnected);
                    }
                }
                IceConnectionState::New => {}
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
            State::Connecting | State::Disconnected => Some(Instant::now() + LOST),
            _ => None,
        };
        self.tell(Told::State(state));
        if state == State::Closed {
            for chan in self.channels.values_mut() {
                chan.end(&mut self.wake);
            }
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

/// The app's side of a call; dropping it closes the call.
pub(crate) struct Peer {
    shared: Arc<Shared>,
}

impl Peer {
    pub(crate) fn new(_config: Config) -> Result<Peer> {
        let now = Instant::now();
        let net = net::net()?;
        let builder = Rtc::builder().set_sctp_max_buffered_amount(BUFFERED);
        #[cfg(not(any(target_vendor = "apple", windows)))]
        let builder = builder.set_crypto_provider(crypto::provider());
        let mut rtc = builder.build(now);
        let mut bound = Vec::new();
        let mut held = Vec::new();
        let mut failed = None;
        for ip in gather::interfaces() {
            let socket = match net.bind(ip) {
                Ok(socket) => socket,
                Err(error) => {
                    failed = Some(format!("{ip}: {error}"));
                    continue;
                }
            };
            let Ok(candidate) = Candidate::host(socket.addr, "udp") else {
                continue;
            };
            if let Some(candidate) = rtc.add_local_candidate(candidate) {
                held.push(Told::Candidate(candidate.to_sdp_string()));
            }
            bound.push(socket);
        }
        if bound.is_empty() {
            return Err(Error::Network(
                failed.unwrap_or_else(|| "no interface to bind".into()),
            ));
        }
        held.push(Told::CandidatesDone);
        let sockets = bound
            .iter()
            .map(|b| Socket {
                addr: b.addr,
                udp: b.socket.clone(),
            })
            .collect();
        let shared = Arc::new(Shared {
            inner: Mutex::new(Inner {
                rtc,
                sockets,
                timeout: now,
                state: State::New,
                lost_at: None,
                closing: None,
                secured: false,
                events: VecDeque::new(),
                held: Some(held),
                reader: None,
                wake: Vec::new(),
                offered: None,
                negotiated: false,
                carries: false,
                channels: HashMap::new(),
                ids: HashMap::new(),
                next_key: 0,
            }),
        });
        net.add(&shared, &bound);
        Ok(Peer { shared })
    }

    pub(crate) fn create_offer(&self) -> Result<String> {
        self.shared.act(|inner| {
            inner.open()?;
            let Inner {
                rtc, channels, ids, ..
            } = &mut *inner;
            let mut api = rtc.sdp_api();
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
            match api.apply() {
                Some((offer, pending)) => {
                    inner.offered = Some(pending);
                    inner.described();
                    Ok(offer.to_sdp_string())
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

    pub(crate) fn accept_offer(&self, offer: &str) -> Result<String> {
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
            inner.negotiated = true;
            inner.carries |= carries_channels(offer);
            inner.open_waiting();
            inner.begin();
            inner.described();
            Ok(answer.to_sdp_string())
        })
    }

    pub(crate) fn accept_answer(&self, answer: &str) -> Result<()> {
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
            inner.negotiated = true;
            inner.carries |= carries_channels(answer);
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
        if address.is_some_and(|a| a.parse::<std::net::IpAddr>().is_err()) {
            log::debug!("viso-rtc: passed over the candidate {line}");
            return Ok(());
        }
        let parsed =
            Candidate::from_sdp_string(line).map_err(|e| Error::Candidate(e.to_string()))?;
        self.shared.act(|inner| {
            inner.open()?;
            inner.rtc.add_remote_candidate(parsed);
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

    pub(crate) fn poll_event(&self, cx: &mut Context<'_>) -> Poll<Option<Event>> {
        let mut inner = self.shared.lock();
        let Some(told) = inner.events.pop_front() else {
            if inner.state == State::Closed {
                return Poll::Ready(None);
            }
            inner.reader = Some(cx.waker().clone());
            return Poll::Pending;
        };
        Poll::Ready(Some(match told {
            Told::Candidate(candidate) => Event::Candidate(candidate),
            Told::CandidatesDone => Event::CandidatesDone,
            Told::State(state) => Event::State(state),
            Told::Channel(key) => Event::Channel(DataChannel::new(Channel {
                shared: self.shared.clone(),
                key,
            })),
            Told::NegotiationNeeded => Event::NegotiationNeeded,
        }))
    }

    pub(crate) fn state(&self) -> State {
        self.shared.lock().state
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
        let mut inner = self.shared.lock();
        if inner.state == State::Closed {
            return Poll::Ready(Err(Error::Closed));
        }
        let inner = &mut *inner;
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
                let wake = std::mem::take(&mut inner.wake);
                wake_all(wake);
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
