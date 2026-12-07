//! The call's pictures on the stack: its tracks negotiated as video
//! sections, what this side codes written to the stack as H.264, what
//! comes handed to the tracks' decoders, in step with the call's sound;
//! and the path's estimate shared among the tracks sent.

use std::sync::atomic::Ordering;
use std::sync::mpsc::{SyncSender, TrySendError, sync_channel};
use std::sync::{Arc, Weak};
use std::time::{Duration, Instant, UNIX_EPOCH};

use str0m::bwe::{Bitrate, BweKind};
use str0m::change::SdpApi;
use str0m::format::{Codec, PayloadParams};
use str0m::media::{
    Direction, Frequency, KeyframeRequest, KeyframeRequestKind, MediaAdded, MediaData, MediaKind,
    MediaTime, Mid,
};
use str0m::rtp::rtcp::SenderInfo;
use viso_video::H264Profile;

use super::{Ids, Inner, Shared, Told};
use crate::video::receive::{self, Incoming, ReceiveShared};
use crate::video::send::{self, Coded, VideoShared};
use crate::{Result, State, VideoFrame, VideoInput, VideoStats};

/// What the path is taken to carry before its estimate comes.
pub(super) const FIRST_ESTIMATE: Bitrate = Bitrate::kbps(600);

/// What the path's estimate keeps back, as a share of it, for headers
/// and retransmission.
const HEADROOM: f64 = 0.85;

/// What a track of sound takes past its bitrate, in headers.
const AUDIO_HEADERS: u64 = 16_000;

/// The least and most a track of pictures is sent at.
const LEAST_VIDEO: u32 = 60_000;
const MOST_VIDEO: u32 = 2_500_000;

/// Frames on their way from the network thread to a decoder: some two
/// seconds' worth.
const FEED: usize = 64;

/// The longest a picture is held for the call's sound.
const MOST_HELD: Duration = Duration::from_millis(500);

/// A video section of the call's.
pub(super) struct Video {
    pub(super) key: u64,
    pub(super) mid: Option<Mid>,
    /// Whether the mid is the offer's, the answer still to confirm it.
    pub(super) offered: bool,
    sends: bool,
    /// What this side sends on it, where it sends, and the RTP time its
    /// first picture goes at.
    local: Option<Arc<VideoShared>>,
    base: u64,
    /// What the other side sends on it, where it does, and where its
    /// frames go; whether one was lost on the way.
    remote: Option<Arc<ReceiveShared>>,
    feed: Option<SyncSender<Incoming>>,
    gap: bool,
    /// Whether the path was last shared out with this side's track
    /// sending.
    shared_out: bool,
    /// Whether this side's track on it stopped, the next offer to say so.
    stopping: bool,
}

impl Video {
    fn new(key: u64, mid: Option<Mid>, local: Option<Arc<VideoShared>>) -> Video {
        Video {
            key,
            mid,
            offered: false,
            sends: local.is_some(),
            local,
            base: first_timestamp(),
            remote: None,
            stopping: false,
            feed: None,
            gap: false,
            shared_out: false,
        }
    }
}

/// What puts the other side's pictures in step with its sound: when its
/// sound plays here, against when the other side sent it.
pub(super) struct Lip {
    origin: Instant,
    /// The time here, less the other side's, its sound plays at, in
    /// seconds, smoothed.
    offset: Option<f64>,
}

impl Lip {
    pub(super) fn new(origin: Instant) -> Lip {
        Lip {
            origin,
            offset: None,
        }
    }

    /// A packet of the other side's sound came, to play `delay` after.
    pub(super) fn heard(&mut self, data: &MediaData, delay: Duration) {
        let Some(sent) = sent_at(data.last_sender_info.as_ref(), data.time) else {
            return;
        };
        let plays = (data.network_time - self.origin + delay).as_secs_f64();
        let offset = plays - sent;
        self.offset = Some(match self.offset {
            Some(was) if (offset - was).abs() < 1.0 => was + (offset - was) * 0.05,
            _ => offset,
        });
    }

    /// When a picture of `data`'s is shown, for the sound: at once where
    /// the sound gives nothing to go by.
    fn due(&self, data: &MediaData) -> Option<Instant> {
        let offset = self.offset?;
        let sent = sent_at(data.last_sender_info.as_ref(), data.time)?;
        let at = sent + offset;
        if !(0.0..1e9).contains(&at) {
            return None;
        }
        let due = self.origin + Duration::from_secs_f64(at);
        Some(due.min(data.network_time + MOST_HELD))
    }
}

/// When the other side sent what goes at `time`, in seconds of its clock,
/// as its last report maps the two.
fn sent_at(info: Option<&SenderInfo>, time: MediaTime) -> Option<f64> {
    let info = info?;
    let ntp = info.ntp_time.duration_since(UNIX_EPOCH).ok()?.as_secs_f64();
    let since = (time.numer() as u32).wrapping_sub(info.rtp_time.numer() as u32) as i32;
    Some(ntp + f64::from(since) / f64::from(time.denom()))
}

/// Where a track's RTP timestamps start: anywhere, as RFC 3550 asks.
fn first_timestamp() -> u64 {
    use std::hash::{BuildHasher, Hasher};
    let mut hasher = std::collections::hash_map::RandomState::new().build_hasher();
    hasher.write_u8(1);
    u64::from(hasher.finish() as u32)
}

/// The profile of an H.264 payload type, where it is one: its
/// `profile_idc`.
fn profile_idc(params: &PayloadParams) -> Option<u8> {
    let spec = params.spec();
    if spec.codec != Codec::H264 || spec.format.packetization_mode != Some(1) {
        return None;
    }
    Some((spec.format.profile_level_id? >> 16) as u8)
}

/// Puts the call's tracks this side sends, not yet in a description, in
/// the offer being made.
pub(super) fn offer(video: &mut [Video], api: &mut SdpApi<'_>) {
    for video in video {
        // A track stopped sends no more on its section, which carries on
        // with what the other side sends.
        if std::mem::take(&mut video.stopping)
            && let Some(mid) = video.mid
        {
            let direction = if video.remote.is_some() {
                Direction::RecvOnly
            } else {
                Direction::Inactive
            };
            api.set_direction(mid, direction);
            continue;
        }
        if video.local.is_none() || (video.mid.is_some() && !video.offered) {
            continue;
        }
        let mid = api.add_media(
            MediaKind::Video,
            Direction::SendRecv,
            Some(format!("viso-{}", video.key)),
            Some(super::planned_track_id("video", video.key)),
            None,
        );
        video.mid = Some(mid);
        video.offered = true;
    }
}

impl Inner {
    pub(super) fn is_video(&self, mid: Mid) -> bool {
        self.video.iter().any(|v| v.mid == Some(mid))
    }

    /// The video codecs the call's sections carry, as media types.
    pub(super) fn video_codecs(&mut self, codecs: &mut Vec<String>) {
        let mids: Vec<Mid> = self
            .video
            .iter()
            .filter(|v| !v.offered)
            .filter_map(|v| v.mid)
            .collect();
        for mid in mids {
            let Some(writer) = self.rtc.writer(mid) else {
                continue;
            };
            if writer.payload_params().any(|p| profile_idc(p).is_some()) {
                let codec = "video/h264".to_owned();
                if !codecs.contains(&codec) {
                    codecs.push(codec);
                }
            }
        }
    }

    /// A video section the stack added, offered by either side.
    pub(super) fn video_added(&mut self, added: MediaAdded) {
        let at =
            match self.video.iter().position(|v| v.mid == Some(added.mid)) {
                Some(at) => at,
                None => match self.video.iter().position(|v| {
                    v.mid.is_none() && v.local.is_some() && added.direction.is_sending()
                }) {
                    Some(waiting) => {
                        self.video[waiting].mid = Some(added.mid);
                        waiting
                    }
                    None => {
                        let key = self.key();
                        self.video.push(Video::new(key, Some(added.mid), None));
                        self.video.len() - 1
                    }
                },
            };
        self.negotiated_video(at, added.direction);
    }

    /// A section's direction was negotiated, as `direction` from this
    /// side: what the other side sends on it is decoded from now, a track
    /// the app is told of once.
    pub(super) fn negotiated_video(&mut self, at: usize, direction: Direction) {
        self.video[at].sends = direction.is_sending();
        let video = &self.video[at];
        if direction.is_receiving() && video.remote.is_none() {
            let shared = Arc::new(ReceiveShared::default());
            let (feed, incoming) = sync_channel(FEED);
            let key = video.key;
            let call = self.me.clone();
            let decoding = shared.clone();
            let spawned = std::thread::Builder::new()
                .name("viso-rtc-video-in".into())
                .spawn(move || {
                    receive::run(decoding, incoming, || {
                        if let Some(call) = call.upgrade() {
                            call.act(|inner| inner.ask_keyframe(key));
                        }
                    });
                });
            if let Err(error) = spawned {
                log::warn!("viso-rtc: the other side's pictures cannot be decoded: {error}");
                return;
            }
            let video = &mut self.video[at];
            video.remote = Some(shared);
            video.feed = Some(feed);
            self.tell(Told::Video(key));
        }
        self.set_profiles();
        self.allocate(None);
    }

    /// The offer was answered: its video sections are the call's.
    pub(super) fn video_answered(&mut self) {
        for at in 0..self.video.len() {
            let video = &mut self.video[at];
            if !std::mem::take(&mut video.offered) {
                continue;
            }
            let direction = video
                .mid
                .and_then(|mid| self.rtc.media(mid))
                .map(|media| media.direction());
            if let Some(direction) = direction {
                self.negotiated_video(at, direction);
            }
        }
    }

    /// The offer will not be answered: its new sections wait again.
    pub(super) fn video_withdrawn(&mut self) {
        for video in &mut self.video {
            if video.offered {
                video.mid = None;
                video.offered = false;
            }
        }
    }

    /// The call is over: its tracks end, their threads with them.
    pub(super) fn end_video(&mut self) {
        for video in &mut self.video {
            if let Some(local) = &video.local {
                local.end();
            }
            if let Some(remote) = &video.remote {
                remote.ended.store(true, Ordering::Relaxed);
            }
            video.feed = None;
        }
    }

    /// The profile each track this side sends is coded at: the best its
    /// section negotiated.
    fn set_profiles(&mut self) {
        for at in 0..self.video.len() {
            let Some((mid, local)) = self.video[at]
                .mid
                .zip(self.video[at].local.clone())
                .filter(|_| self.video[at].sends && !self.video[at].offered)
            else {
                continue;
            };
            let Some(writer) = self.rtc.writer(mid) else {
                continue;
            };
            let best = writer
                .payload_params()
                .filter_map(profile_idc)
                .map(|idc| match idc {
                    100 => (2, H264Profile::High),
                    77 => (1, H264Profile::Main),
                    _ => (0, H264Profile::ConstrainedBaseline),
                })
                .max_by_key(|(rank, _)| *rank)
                .map(|(_, profile)| profile);
            local.set_profile(best);
        }
    }

    /// A packet came on a video section.
    pub(super) fn video_data(&mut self, data: MediaData) {
        let due = self.lip.due(&data);
        let Some(video) = self.video.iter_mut().find(|v| v.mid == Some(data.mid)) else {
            return;
        };
        let Some(feed) = &video.feed else {
            return;
        };
        let incoming = Incoming {
            ts: data.time.numer(),
            contiguous: data.contiguous && !video.gap,
            data: data.data,
            due,
        };
        match feed.try_send(incoming) {
            Ok(()) => video.gap = false,
            // A decoder behind loses a frame, and waits for a keyframe.
            Err(TrySendError::Full(_)) => video.gap = true,
            Err(TrySendError::Disconnected(_)) => video.feed = None,
        }
    }

    /// The other side asked for a keyframe on a section this side sends on.
    pub(super) fn keyframe_asked(&mut self, request: KeyframeRequest) {
        let local = self
            .video
            .iter()
            .find(|v| v.mid == Some(request.mid))
            .and_then(|v| v.local.as_ref());
        if let Some(local) = local {
            local.keyframe.store(true, Ordering::Relaxed);
            local
                .counters
                .keyframes_asked
                .fetch_add(1, Ordering::Relaxed);
        }
    }

    /// Asks the other side for a keyframe of the remote track `key`.
    fn ask_keyframe(&mut self, key: u64) {
        let Some(mid) = self.video.iter().find(|v| v.key == key).and_then(|v| v.mid) else {
            return;
        };
        let Some(mut writer) = self.rtc.writer(mid) else {
            return;
        };
        let kind = if writer.is_request_keyframe_possible(KeyframeRequestKind::Pli) {
            KeyframeRequestKind::Pli
        } else {
            KeyframeRequestKind::Fir
        };
        if let Err(error) = writer.request_keyframe(None, kind) {
            log::debug!("viso-rtc: no keyframe could be asked for: {error}");
        }
    }

    /// The path's estimate changed: it is shared among the tracks.
    pub(super) fn estimated(&mut self, kind: BweKind) {
        if let BweKind::Twcc { estimate, .. } = kind {
            self.allocate(Some(estimate));
        }
    }

    /// Shares the path's estimate, `estimate` where it changed, among the
    /// tracks this side sends, the sound's taken first; and asks the path
    /// to be probed toward what the tracks want.
    pub(super) fn allocate(&mut self, estimate: Option<Bitrate>) {
        if let Some(estimate) = estimate {
            self.estimate = estimate;
        }
        let mut sending: Vec<Arc<VideoShared>> = Vec::new();
        for video in &mut self.video {
            let Some(local) = video
                .local
                .as_ref()
                .filter(|_| video.sends && video.mid.is_some())
            else {
                continue;
            };
            video.shared_out = local.is_active();
            if !local.muted.load(Ordering::Relaxed) {
                sending.push(local.clone());
            }
        }
        if sending.is_empty() {
            return;
        }
        let sounds = self.audio.iter().filter(|a| a.has_local()).count() as u64;
        let sound = sounds * (u64::from(self.reports.rate.bitrate) + AUDIO_HEADERS);
        let active: Vec<bool> = sending.iter().map(|v| v.is_active()).collect();
        let wants: u64 = sending
            .iter()
            .zip(&active)
            .filter(|(_, active)| **active)
            .map(|(v, _)| u64::from(v.wants()))
            .sum();
        self.rtc
            .bwe()
            .set_bitrate(Bitrate::ZERO, Bitrate::bps(wants.max(1) + sound));
        // The tracks sending share what the sound leaves; one not sending
        // yet is told the share it would have, to begin at.
        let usable = ((self.estimate.as_f64() * HEADROOM) as u64).saturating_sub(sound);
        let sharing = active.iter().filter(|a| **a).count() as u64;
        for (video, active) in sending.iter().zip(active) {
            let among = if active { sharing } else { sharing + 1 };
            let share = (usable / among.max(1)).min(u64::from(MOST_VIDEO)) as u32;
            let share = share.max(LEAST_VIDEO).min(video.wants());
            video.bitrate.store(share, Ordering::Relaxed);
        }
    }

    /// Writes the coded picture `coded` of the local track `key`.
    fn send_video(&mut self, key: u64, coded: Coded) {
        if self.state != State::Connected {
            return;
        }
        let Some(video) = self.video.iter().find(|v| v.key == key && v.sends) else {
            return;
        };
        let (Some(mid), base) = (video.mid, video.base) else {
            return;
        };
        // A track beginning to send takes its share of the path at once.
        if !video.shared_out {
            self.allocate(None);
        }
        let Some(writer) = self.rtc.writer(mid) else {
            return;
        };
        // The payload type of the picture's profile, a constrained
        // baseline one taken for baseline.
        let pt = {
            let mut fitting = writer
                .payload_params()
                .filter(|p| profile_idc(p).is_some_and(|idc| idc == coded.profile));
            fitting.next().map(|p| p.pt())
        };
        let Some(pt) = pt else {
            log::debug!(
                "viso-rtc: no payload type for H.264 profile {}",
                coded.profile
            );
            return;
        };
        let ticks = base.wrapping_add((coded.pts.as_micros() * 9 / 100) as u64);
        let time = MediaTime::new(ticks, Frequency::NINETY_KHZ);
        if let Err(error) = writer.write(pt, coded.taken, time, coded.data) {
            log::debug!("viso-rtc: a picture was refused: {error}");
        }
    }

    /// Adds a track this side sends: on a section the other side offered
    /// that this side sends nothing on yet, else on one the next offer
    /// carries.
    fn add_local_video(&mut self, shared: Arc<VideoShared>) -> u64 {
        let key = match self
            .video
            .iter_mut()
            .find(|v| v.local.is_none() && v.mid.is_some() && v.sends)
        {
            Some(video) => {
                video.local = Some(shared);
                video.key
            }
            None => {
                let key = self.key();
                self.video.push(Video::new(key, None, Some(shared)));
                if self.negotiated {
                    self.tell(Told::NegotiationNeeded);
                }
                key
            }
        };
        self.set_profiles();
        self.allocate(None);
        key
    }

    /// Stops the local track `key`: a section negotiated says so in the
    /// next offer, one not yet offered is let go of.
    fn stop_video(&mut self, key: u64) {
        let Some(at) = self.video.iter().position(|v| v.key == key) else {
            return;
        };
        let video = &mut self.video[at];
        if let Some(local) = video.local.take() {
            local.end();
        }
        video.sends = false;
        if video.mid.is_none() {
            self.video.remove(at);
        } else {
            video.stopping = true;
            if self.negotiated {
                self.tell(Told::NegotiationNeeded);
            }
        }
        self.allocate(None);
    }

    /// The remote track `key`, for the app.
    pub(super) fn remote_video(&self, key: u64) -> Option<RemoteVideo> {
        let video = self.video.iter().find(|v| v.key == key)?;
        Some(RemoteVideo {
            shared: video.remote.clone()?,
            ids: Arc::new(self.ids(video.mid).unwrap_or_default()),
        })
    }
}

impl Shared {
    /// Sends the local track `key`'s coded picture.
    fn send_video(&self, key: u64, coded: Coded) {
        let after = {
            let mut inner = self.lock();
            inner.send_video(key, coded);
            inner.drive();
            inner.after()
        };
        after.run();
        super::net::nudge();
    }
}

#[derive(Clone)]
pub(crate) struct LocalVideo {
    call: Weak<Shared>,
    key: u64,
    shared: Arc<VideoShared>,
}

impl LocalVideo {
    pub(super) fn add(call: &Arc<Shared>, input: VideoInput) -> Result<LocalVideo> {
        let shared = VideoShared::new(input, LEAST_VIDEO);
        let key = call.act(|inner| {
            inner.open()?;
            Ok(inner.add_local_video(shared.clone()))
        })?;
        let weak = Arc::downgrade(call);
        let coding = shared.clone();
        let sending = weak.clone();
        let spawned = std::thread::Builder::new()
            .name("viso-rtc-video-out".into())
            .spawn(move || {
                send::run(coding, |coded| match sending.upgrade() {
                    Some(call) => {
                        call.send_video(key, coded);
                        true
                    }
                    None => false,
                });
            });
        if let Err(error) = spawned {
            shared.end();
            return Err(crate::Error::Video(error.to_string()));
        }
        Ok(LocalVideo {
            call: weak,
            key,
            shared,
        })
    }

    pub(crate) fn push(&self, frame: VideoFrame<'_>) {
        self.shared.push(&frame);
    }

    pub(crate) fn set_muted(&self, muted: bool) {
        let was = self.shared.muted.swap(muted, Ordering::Relaxed);
        if was != muted
            && let Some(call) = self.call.upgrade()
        {
            // The others' share grows by what a muted track leaves.
            call.act(|inner| inner.allocate(None));
        }
    }

    pub(crate) fn is_muted(&self) -> bool {
        self.shared.muted.load(Ordering::Relaxed)
    }

    pub(crate) fn stats(&self) -> VideoStats {
        self.shared.counters.stats()
    }

    pub(crate) fn stop(&self) {
        self.shared.end();
        if let Some(call) = self.call.upgrade() {
            call.act(|inner| inner.stop_video(self.key));
        }
    }

    pub(crate) fn track_id(&self) -> String {
        let key = self.key;
        let negotiated = self.call.upgrade().and_then(|call| {
            let inner = call.lock();
            let mid = inner.video.iter().find(|v| v.key == key)?.mid;
            inner.ids(mid)
        });
        negotiated.map_or_else(|| super::planned_track_id("video", key), |ids| ids.track)
    }
}

#[derive(Clone)]
pub(crate) struct RemoteVideo {
    shared: Arc<ReceiveShared>,
    ids: Arc<Ids>,
}

impl RemoteVideo {
    pub(crate) fn frame(&self, show: impl FnOnce(VideoFrame<'_>)) -> bool {
        self.shared.frame(show)
    }

    pub(crate) fn size(&self) -> Option<(u32, u32)> {
        self.shared.size()
    }

    pub(crate) fn stream_id(&self) -> &str {
        &self.ids.stream
    }

    pub(crate) fn track_id(&self) -> &str {
        &self.ids.track
    }

    pub(crate) fn stats(&self) -> VideoStats {
        self.shared.counters.stats()
    }

    #[cfg(feature = "view")]
    pub(crate) fn live(&self) -> Result<Box<dyn viso_media::LiveSource>, viso_media::VideoError> {
        Ok(crate::video::view::watch(self.shared.clone()))
    }
}
