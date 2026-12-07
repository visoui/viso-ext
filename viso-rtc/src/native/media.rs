//! The call's sound on the stack: its tracks negotiated as audio sections,
//! what this side sends written to the stack as Opus frames, what comes
//! handed to the tracks' players.

use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex, Weak};
use std::time::{Duration, Instant};

use str0m::change::SdpApi;
use str0m::format::Codec;
use str0m::media::{
    Direction, Frequency, MediaAdded, MediaChanged, MediaData, MediaKind, MediaTime, Mid,
};
use str0m::stats::MediaEgressStats;

use super::{Ids, Inner, Shared, Told};
use crate::audio::engine::{self, Mic};
use crate::audio::track::{Feed, Player, Sender, TrackShared, remote};
use crate::{AudioSource, AudioStats, Result, State};

/// An audio section of the call's.
pub(super) struct Audio {
    pub(super) key: u64,
    pub(super) mid: Option<Mid>,
    /// Whether the mid is the offer's, the answer still to confirm it.
    pub(super) offered: bool,
    /// Whether this side may send on it, as negotiated.
    sends: bool,
    /// The share of what it sends the other side loses, smoothed over
    /// its reports.
    loss: f32,
    /// What this side sends on it, where it sends.
    local: Option<Arc<TrackShared>>,
    /// What the other side sends on it, where it does: where its packets
    /// go, and its player until the app takes the track.
    feed: Option<Feed>,
    player: Option<Player>,
    remote: Option<Arc<TrackShared>>,
    /// The key its device player goes by, each track the other side
    /// sends on it taking its own, and the ids it gave the track.
    remote_key: u64,
    remote_ids: Arc<Ids>,
    /// Whether this side's track on it stopped, the next offer to say so.
    stopping: bool,
}

/// How long a frame of sound lasts.
const FRAME_TIME: Duration = Duration::from_millis(20);
/// A frame louder than this, in dB below full scale, is taken as voice
/// in its packet's level.
const VOICE_LEVEL: u8 = 50;

/// What is let go of once the call's lock is: the device's side of a
/// track, which takes locks of its own.
pub(super) enum Release {
    Mic(u64),
    Player(u64),
}

/// Has the section `mid` the other side added, which this side sends
/// on, taken by the first track of this side's waiting for one.
pub(super) fn take_section(audio: &mut [Audio], mid: Mid) {
    if audio.iter().any(|a| a.mid == Some(mid)) {
        return;
    }
    if let Some(waiting) = audio
        .iter_mut()
        .find(|a| a.mid.is_none() && a.local.is_some())
    {
        waiting.mid = Some(mid);
    }
}

/// The sections this side's own tracks go on, by the tracks' keys.
pub(super) fn own(audio: &[Audio]) -> impl Iterator<Item = (Mid, u64)> + '_ {
    audio
        .iter()
        .filter(|a| a.local.is_some())
        .filter_map(|a| Some((a.mid?, a.key)))
}

/// Puts the call's tracks this side sends, not yet in a description, in
/// the offer being made.
pub(super) fn offer(audio: &mut [Audio], api: &mut SdpApi<'_>) {
    for audio in audio {
        // A track stopped sends no more on its section, which carries on
        // with what the other side sends.
        if std::mem::take(&mut audio.stopping)
            && let Some(mid) = audio.mid
        {
            let direction = if audio.remote.is_some() {
                Direction::RecvOnly
            } else {
                Direction::Inactive
            };
            api.set_direction(mid, direction);
            continue;
        }
        if audio.local.is_none() || (audio.mid.is_some() && !audio.offered) {
            continue;
        }
        let mid = api.add_media(
            MediaKind::Audio,
            Direction::SendRecv,
            Some(super::own_ids("audio", audio.key).stream),
            Some(super::planned_track_id("audio", audio.key)),
            None,
        );
        audio.mid = Some(mid);
        audio.offered = true;
    }
}

/// Lets go of what a call ended or took off.
pub(super) fn release(released: Vec<Release>) {
    for release in released {
        match release {
            Release::Mic(key) => engine::remove_mic(key),
            Release::Player(key) => drop(engine::take(key)),
        }
    }
}

impl Audio {
    pub(super) fn has_local(&self) -> bool {
        self.local.is_some()
    }

    /// What this side sends on it.
    pub(super) fn local(&self) -> Option<&Arc<TrackShared>> {
        self.local.as_ref()
    }

    /// How far behind what the other side sends on it plays.
    pub(super) fn delay(&self) -> Option<Duration> {
        let remote = self.remote.as_ref()?;
        let ms = remote.delay.get();
        (remote.decoded.load(Ordering::Relaxed) > 0).then(|| Duration::from_secs_f32(ms / 1000.0))
    }
}

impl Inner {
    /// The codecs the call's sections carry, as media types.
    pub(super) fn codecs(&mut self) -> Vec<String> {
        let mut codecs = Vec::new();
        let mids: Vec<Mid> = self
            .audio
            .iter()
            .filter(|a| !a.offered)
            .filter_map(|a| a.mid)
            .collect();
        for mid in mids {
            let Some(writer) = self.rtc.writer(mid) else {
                continue;
            };
            if let Some(params) = writer.payload_params().next() {
                let codec = format!("audio/{}", params.spec().codec).to_lowercase();
                if !codecs.contains(&codec) {
                    codecs.push(codec);
                }
            }
        }
        self.video_codecs(&mut codecs);
        codecs
    }

    /// A section the stack added, offered by either side: one of this
    /// side's waiting tracks goes on it, and what the other side sends
    /// on it is a track the app is told of.
    pub(super) fn media_added(&mut self, added: MediaAdded) {
        let at =
            match self.audio.iter().position(|a| a.mid == Some(added.mid)) {
                Some(at) => at,
                None => match self.audio.iter().position(|a| {
                    a.mid.is_none() && a.local.is_some() && added.direction.is_sending()
                }) {
                    Some(waiting) => {
                        self.audio[waiting].mid = Some(added.mid);
                        waiting
                    }
                    None => {
                        let key = self.key();
                        self.audio.push(Audio {
                            key,
                            mid: Some(added.mid),
                            offered: false,
                            sends: false,
                            loss: 0.0,
                            local: None,
                            feed: None,
                            player: None,
                            remote: None,
                            remote_key: 0,
                            remote_ids: Arc::default(),
                            stopping: false,
                        });
                        self.audio.len() - 1
                    }
                },
            };
        self.renew_audio(at, added.direction);
    }

    /// A section's direction was negotiated, as `direction` from this
    /// side: what the other side sends on it is a track the app is told
    /// of, once; one it sends no more, or sends another in place of, ends.
    pub(super) fn renew_audio(&mut self, at: usize, direction: Direction) {
        let ids = self.heard_ids(self.audio[at].mid);
        let receiving = direction.is_receiving();
        let audio = &mut self.audio[at];
        audio.sends = direction.is_sending();
        if let Some(track) = audio.remote.as_ref()
            && (!receiving || audio.remote_ids != ids)
        {
            track.ended.store(true, Ordering::Relaxed);
            audio.remote = None;
            audio.feed = None;
            audio.player = None;
            self.released.push(Release::Player(audio.remote_key));
        }
        if receiving && self.audio[at].remote.is_none() {
            let key = self.key();
            let shared = TrackShared::new();
            let (feed, player) = remote(shared.clone());
            let audio = &mut self.audio[at];
            audio.feed = Some(feed);
            audio.player = Some(player);
            audio.remote = Some(shared);
            audio.remote_key = key;
            audio.remote_ids = ids;
            self.tell(Told::Audio(key));
        }
    }

    /// A section's direction changed in a later negotiation.
    pub(super) fn media_changed(&mut self, changed: MediaChanged) {
        if let Some(at) = self.audio.iter().position(|a| a.mid == Some(changed.mid)) {
            self.renew_audio(at, changed.direction);
        } else if let Some(at) = self.video.iter().position(|v| v.mid == Some(changed.mid)) {
            self.renew_video(at, changed.direction);
        }
    }

    /// A packet came on an audio section: its player takes it, and the
    /// pictures are put in step with when it plays.
    pub(super) fn media_data(&mut self, data: MediaData) {
        let Some(audio) = self.audio.iter_mut().find(|a| a.mid == Some(data.mid)) else {
            return;
        };
        let Some(feed) = audio.feed.as_mut() else {
            return;
        };
        feed.deliver(data.time.numer() as u32, data.network_time, &data.data);
        let held = audio.remote.as_ref().map_or(0.0, |r| r.delay.get());
        let delay = Duration::from_secs_f32(held.max(0.0) / 1000.0);
        self.lip.heard(&data, delay);
    }

    /// The other side reported how much of a section's packets it lost:
    /// the encoder sends as much redundancy as that asks.
    pub(super) fn media_egress(&mut self, stats: MediaEgressStats) {
        self.sound_report(&stats);
        let Some(loss) = stats.loss else {
            return;
        };
        let Some(audio) = self.audio.iter_mut().find(|a| a.mid == Some(stats.mid)) else {
            return;
        };
        // A second's report counts few packets: a rise is taken at once
        // in part, a fall slowly, for the redundancy to be there as the
        // next loss comes.
        let weight = if loss > audio.loss { 0.5 } else { 0.1 };
        audio.loss += (loss - audio.loss) * weight;
        if let Some(track) = &audio.local {
            let percent = (audio.loss * 100.0).round().clamp(0.0, 100.0) as u8;
            track.loss.store(percent, Ordering::Relaxed);
        }
    }

    /// Writes the frame `bytes` at RTP time `ts` of the local track `key`,
    /// telling its level for an SFU to tell who speaks.
    fn send_audio(&mut self, key: u64, ts: u64, bytes: &[u8], level: u8) {
        if self.state != State::Connected {
            return;
        }
        // A frame coded as its track stopped goes no more.
        let Some(mid) = self
            .audio
            .iter()
            .find(|a| a.key == key && a.sends)
            .and_then(|a| a.mid)
        else {
            return;
        };
        let Some(writer) = self.rtc.writer(mid) else {
            return;
        };
        let Some(pt) = writer
            .payload_params()
            .find(|p| p.spec().codec == Codec::Opus)
            .map(|p| p.pt())
        else {
            return;
        };
        let time = MediaTime::new(ts, Frequency::FORTY_EIGHT_KHZ);
        // The frame's first sample was taken a frame ago, for the other
        // side to put pictures in step with it.
        let now = Instant::now();
        let taken = now.checked_sub(FRAME_TIME).unwrap_or(now);
        let voice = level < VOICE_LEVEL;
        let writer = writer.audio_level(-(level as i8), voice);
        if let Err(error) = writer.write(pt, taken, time, bytes.to_vec()) {
            log::debug!("viso-rtc: an audio frame was refused: {error}");
        }
    }

    /// The offer was answered: its sections are the call's, the stack
    /// telling nothing of those this side added.
    pub(super) fn audio_answered(&mut self) {
        for at in 0..self.audio.len() {
            let audio = &mut self.audio[at];
            if !std::mem::take(&mut audio.offered) {
                continue;
            }
            let direction = audio
                .mid
                .and_then(|mid| self.rtc.media(mid))
                .map(|media| media.direction());
            if let Some(direction) = direction {
                self.renew_audio(at, direction);
            }
        }
    }

    /// The offer will not be answered: its new sections wait again.
    pub(super) fn audio_withdrawn(&mut self) {
        for audio in &mut self.audio {
            if audio.offered {
                audio.mid = None;
                audio.offered = false;
            }
        }
    }

    /// The call is over: its tracks end, and the device's sides of them
    /// are let go of.
    pub(super) fn end_audio(&mut self) {
        for audio in &mut self.audio {
            for track in audio.local.iter().chain(&audio.remote) {
                track.ended.store(true, Ordering::Relaxed);
            }
            if audio.local.is_some() {
                self.released.push(Release::Mic(audio.key));
            }
            if audio.remote.is_some() {
                self.released.push(Release::Player(audio.remote_key));
            }
            audio.feed = None;
        }
    }

    /// Adds a track this side sends: on a section the other side offered
    /// that this side sends nothing on yet, else on one the next offer
    /// carries.
    fn add_local_audio(&mut self, shared: Arc<TrackShared>) -> u64 {
        shared
            .bitrate
            .store(self.reports.rate.bitrate, Ordering::Relaxed);
        if let Some(audio) = self
            .audio
            .iter_mut()
            .find(|a| a.local.is_none() && a.mid.is_some() && a.sends)
        {
            audio.local = Some(shared);
            return audio.key;
        }
        let key = self.key();
        self.audio.push(Audio {
            key,
            mid: None,
            offered: false,
            sends: true,
            loss: 0.0,
            local: Some(shared),
            feed: None,
            player: None,
            remote: None,
            remote_key: 0,
            remote_ids: Arc::default(),
            stopping: false,
        });
        if self.negotiated {
            self.tell(Told::NegotiationNeeded);
        }
        key
    }

    /// Stops the local track `key`: a section negotiated says so in the
    /// next offer, one not yet offered is let go of; the microphone is let
    /// go of either way.
    fn stop_audio(&mut self, key: u64) {
        let Some(at) = self.audio.iter().position(|a| a.key == key) else {
            return;
        };
        let audio = &mut self.audio[at];
        let Some(local) = audio.local.take() else {
            return;
        };
        local.ended.store(true, Ordering::Relaxed);
        audio.sends = false;
        self.released.push(Release::Mic(key));
        if audio.mid.is_none() {
            self.audio.remove(at);
        } else {
            audio.stopping = true;
            if self.negotiated {
                self.tell(Told::NegotiationNeeded);
            }
        }
        self.allocate(None);
    }

    /// The track the other side sends whose player goes by `key`, for
    /// the app, and its player to start, where it still sends it.
    pub(super) fn remote_audio(&mut self, key: u64) -> Option<(RemoteAudio, Option<Player>)> {
        let audio = self.audio.iter_mut().find(|a| a.remote_key == key)?;
        let track = audio.remote.clone()?;
        let player = audio.player.take();
        let remote = RemoteAudio {
            key,
            track,
            own: Arc::new(Mutex::new(None)),
            ids: audio.remote_ids.clone(),
        };
        Some((remote, player))
    }
}

impl Shared {
    /// Sends the local track `key`'s frame `bytes` at RTP time `ts`, at
    /// `level` (RFC 6464).
    fn send_audio(&self, key: u64, ts: u64, bytes: &[u8], level: u8) {
        let after = {
            let mut inner = self.lock();
            inner.send_audio(key, ts, bytes, level);
            inner.drive();
            inner.after()
        };
        // A call ended meanwhile lets go of the microphone, which the
        // thread sending from it holds: another thread does.
        if after.released.is_empty() {
            after.run();
        } else {
            std::thread::spawn(move || after.run());
        }
        super::net::nudge();
    }
}

/// Where a local track's samples come from.
enum Source {
    Microphone,
    Samples(Box<Mutex<Sender>>),
}

#[derive(Clone)]
pub(crate) struct LocalAudio {
    call: Weak<Shared>,
    key: u64,
    track: Arc<TrackShared>,
    source: Arc<Source>,
}

impl LocalAudio {
    pub(super) fn add(call: &Arc<Shared>, source: AudioSource) -> Result<LocalAudio> {
        let track = TrackShared::new();
        let key = call.act(|inner| {
            inner.open()?;
            Ok(inner.add_local_audio(track.clone()))
        })?;
        let sender = Sender::new(track.clone(), first_timestamp());
        let weak = Arc::downgrade(call);
        let source = match source {
            AudioSource::Microphone => {
                let send = {
                    let weak = weak.clone();
                    Box::new(move |ts: u64, bytes: &[u8], level: u8| {
                        if let Some(call) = weak.upgrade() {
                            call.send_audio(key, ts, bytes, level);
                        }
                    })
                };
                engine::add_mic(Mic { key, sender, send })?;
                Source::Microphone
            }
            AudioSource::Samples => Source::Samples(Box::new(Mutex::new(sender))),
        };
        Ok(LocalAudio {
            call: weak,
            key,
            track,
            source: Arc::new(source),
        })
    }

    pub(crate) fn set_muted(&self, muted: bool) {
        self.track.muted.store(muted, Ordering::Relaxed);
    }

    pub(crate) fn is_muted(&self) -> bool {
        self.track.muted.load(Ordering::Relaxed)
    }

    pub(crate) fn level(&self) -> f32 {
        self.track.level.get()
    }

    pub(crate) fn push(&self, samples: &[f32], rate: u32) {
        let Source::Samples(sender) = &*self.source else {
            return;
        };
        if self.track.ended.load(Ordering::Relaxed) {
            return;
        }
        let Some(call) = self.call.upgrade() else {
            return;
        };
        let key = self.key;
        sender
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(samples, rate, |ts, bytes, level| {
                call.send_audio(key, ts, bytes, level)
            });
    }

    pub(crate) fn stop(&self) {
        if let Some(call) = self.call.upgrade() {
            call.act(|inner| inner.stop_audio(self.key));
        }
    }

    pub(crate) fn track_id(&self) -> String {
        super::planned_track_id("audio", self.key)
    }
}

/// Where a track's RTP timestamps start: anywhere, as RFC 3550 asks.
fn first_timestamp() -> u64 {
    use std::hash::{BuildHasher, Hasher};
    let mut hasher = std::collections::hash_map::RandomState::new().build_hasher();
    hasher.write_u8(0);
    u64::from(hasher.finish() as u32)
}

#[derive(Clone)]
pub(crate) struct RemoteAudio {
    key: u64,
    track: Arc<TrackShared>,
    /// Its player, once the app reads it itself.
    own: Arc<Mutex<Option<Player>>>,
    ids: Arc<Ids>,
}

impl RemoteAudio {
    /// Plays the track on the device, or holds its player for the app
    /// where the device cannot or the call is over.
    pub(super) fn start(&self, player: Player) {
        let held = if self.track.ended.load(Ordering::Relaxed) || !engine::on_device() {
            Some(player)
        } else {
            match engine::play(self.key, player) {
                Ok(()) => None,
                Err((error, player)) => {
                    log::warn!("viso-rtc: the call's sound cannot be played: {error}");
                    Some(*player)
                }
            }
        };
        // A call ended as it started plays no more.
        let held = held.or_else(|| {
            self.track
                .ended
                .load(Ordering::Relaxed)
                .then(|| engine::take(self.key))
                .flatten()
        });
        if held.is_some() {
            *self.own.lock().unwrap_or_else(|e| e.into_inner()) = held;
        }
    }

    pub(crate) fn is_ended(&self) -> bool {
        self.track.ended.load(Ordering::Relaxed)
    }

    pub(crate) fn set_muted(&self, muted: bool) {
        self.track.muted.store(muted, Ordering::Relaxed);
    }

    pub(crate) fn is_muted(&self) -> bool {
        self.track.muted.load(Ordering::Relaxed)
    }

    pub(crate) fn set_volume(&self, volume: f32) {
        self.track.volume.set(volume.max(0.0));
    }

    pub(crate) fn level(&self) -> f32 {
        self.track.level.get()
    }

    pub(crate) fn read(&self, out: &mut [f32]) {
        let mut own = self.own.lock().unwrap_or_else(|e| e.into_inner());
        if own.is_none() {
            *own = engine::take(self.key);
        }
        match own.as_mut() {
            Some(player) => player.pull(out, Instant::now()),
            None => out.fill(0.0),
        }
    }

    pub(crate) fn stream_id(&self) -> &str {
        &self.ids.stream
    }

    pub(crate) fn track_id(&self) -> &str {
        &self.ids.track
    }

    pub(crate) fn stats(&self) -> AudioStats {
        let track = &self.track;
        AudioStats {
            decoded: track.decoded.load(Ordering::Relaxed),
            concealed: track.concealed.load(Ordering::Relaxed),
            recovered: track.recovered.load(Ordering::Relaxed),
            late: track.late.load(Ordering::Relaxed),
            target_delay: track.target.get(),
            delay: track.delay.get(),
        }
    }
}
