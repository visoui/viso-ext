//! The call's pictures on the stack: its tracks negotiated as video
//! sections, what this side codes written to the stack in the best codec
//! both sides handle, what comes handed to the tracks' decoders, in step
//! with the call's sound; and the path's estimate shared among the tracks
//! sent.

use std::sync::atomic::Ordering;
use std::sync::mpsc::{SyncSender, TrySendError, sync_channel};
use std::sync::{Arc, Weak};
use std::time::{Duration, Instant, UNIX_EPOCH};

use str0m::Rtc;
use str0m::bwe::{Bitrate, BweKind};
use str0m::change::SdpApi;
use str0m::format::{Codec, PayloadParams};
use str0m::media::{
    Direction, Frequency, KeyframeRequest, KeyframeRequestKind, MediaAdded, MediaData, MediaKind,
    MediaTime, Mid, Pt,
};
use str0m::rtp::rtcp::SenderInfo;
use viso_video::{Engine, H264Profile};

use super::{Ids, Inner, Shared, Told};
use crate::video::receive::{self, Incoming, ReceiveShared};
use crate::video::send::{self, Coded, Format, VideoShared};
use crate::{Result, State, VideoCodec, VideoFrame, VideoInput, VideoStats};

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
    /// The key the app is told of the remote track by, each the other
    /// side sends on it taking its own, and the ids it gave the track.
    remote_key: u64,
    remote_ids: Arc<Ids>,
    /// Whether the path was last shared out with this side's track
    /// sending.
    shared_out: bool,
    /// Whether this side's track on it stopped, the next offer to say so.
    stopping: bool,
    /// The codec the other side's pictures last came in.
    receiving: Option<VideoCodec>,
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
            remote_key: 0,
            remote_ids: Arc::default(),
            shared_out: false,
            receiving: None,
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

/// The encoder's profile for a `profile_idc`.
fn profile_of(idc: u8) -> H264Profile {
    match idc {
        100 => H264Profile::High,
        77 => H264Profile::Main,
        _ => H264Profile::ConstrainedBaseline,
    }
}

/// The codec of the stack's `codec`, among those pictures go in.
fn video_codec(codec: Codec) -> Option<VideoCodec> {
    match codec {
        Codec::Av1 => Some(VideoCodec::Av1),
        Codec::H265 => Some(VideoCodec::H265),
        Codec::H264 => Some(VideoCodec::H264),
        Codec::Vp8 => Some(VideoCodec::Vp8),
        _ => None,
    }
}

fn platform(codec: VideoCodec) -> viso_video::Codec {
    match codec {
        VideoCodec::Av1 => viso_video::Codec::Av1,
        VideoCodec::H265 => viso_video::Codec::Hevc,
        VideoCodec::H264 => viso_video::Codec::H264,
        VideoCodec::Vp8 => viso_video::Codec::Vp8,
    }
}

/// The codecs of `wanted` this side decodes, in its order: H.264 and VP8
/// everywhere, the others where the platform decodes them.
pub(super) fn decoded(wanted: &[VideoCodec]) -> Vec<VideoCodec> {
    wanted
        .iter()
        .copied()
        .filter(|&c| c == VideoCodec::H264 || viso_video::support(platform(c)).decode.is_some())
        .collect()
}

/// The codecs of `wanted` this side sends pictures in, in its order:
/// H.264 everywhere, AV1 and H.265 on a hardware encoder only, VP8 never.
pub(super) fn encoded(wanted: &[VideoCodec]) -> Vec<VideoCodec> {
    wanted
        .iter()
        .copied()
        .filter(|&c| {
            c == VideoCodec::H264
                || viso_video::support(platform(c)).encode == Some(Engine::Hardware)
        })
        .collect()
}

/// The payload types a section may send on, with what each codes and,
/// for H.264, its profile: of the codecs this side sends (H.264
/// packetized as this side does), in the order the other side prefers
/// them, which is the order a sender is to take them in (RFC 3264). An
/// SFU drops what comes on any but the one it put first.
fn send_pts<'a>(
    rtc: &'a Rtc,
    mid: Mid,
    encoded: &'a [VideoCodec],
) -> impl Iterator<Item = (Pt, Format, u8)> + 'a {
    let params = rtc.codec_config().params();
    rtc.media(mid)
        .into_iter()
        .flat_map(|media| media.remote_pts())
        .filter_map(move |pt| {
            let found = params.iter().find(|p| p.pt() == *pt)?;
            let codec = video_codec(found.spec().codec)?;
            if !encoded.contains(&codec) {
                return None;
            }
            Some(match codec {
                VideoCodec::Av1 => (*pt, Format::Av1, 0),
                VideoCodec::H265 => (*pt, Format::Hevc, 0),
                VideoCodec::H264 => {
                    let idc = profile_idc(found)?;
                    (*pt, Format::H264(profile_of(idc)), idc)
                }
                VideoCodec::Vp8 => return None,
            })
        })
}

/// Where `params` goes among the payload types this side offers and
/// answers: sound first, then pictures in `order`, H.264's better
/// profiles first among its own, for the other side to send those.
pub(super) fn rank(params: &PayloadParams, order: &[VideoCodec]) -> (usize, std::cmp::Reverse<u8>) {
    let at = video_codec(params.spec().codec)
        .and_then(|c| order.iter().position(|o| *o == c))
        .map_or(0, |at| at + 1);
    (at, h264_rank(params))
}

fn h264_rank(params: &PayloadParams) -> std::cmp::Reverse<u8> {
    let rank = if params.spec().codec != Codec::H264 {
        0
    } else {
        match params
            .spec()
            .format
            .profile_level_id
            .map(|id| (id >> 16) as u8)
        {
            Some(100) => 3,
            Some(77) => 2,
            _ => 1,
        }
    };
    std::cmp::Reverse(rank)
}

/// Has the section `mid` the other side added, which this side sends
/// on, taken by the first track of this side's waiting for one.
pub(super) fn take_section(video: &mut [Video], mid: Mid) {
    if video.iter().any(|v| v.mid == Some(mid)) {
        return;
    }
    if let Some(waiting) = video
        .iter_mut()
        .find(|v| v.mid.is_none() && v.local.is_some())
    {
        waiting.mid = Some(mid);
    }
}

/// The sections this side's own tracks go on, by the tracks' keys.
pub(super) fn own(video: &[Video]) -> impl Iterator<Item = (Mid, u64)> + '_ {
    video
        .iter()
        .filter(|v| v.local.is_some())
        .filter_map(|v| Some((v.mid?, v.key)))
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
            Some(super::own_ids("video", video.key).stream),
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
    pub(super) fn video_codecs(&self, codecs: &mut Vec<String>) {
        for video in self.video.iter().filter(|v| !v.offered && v.mid.is_some()) {
            let sent = video
                .local
                .as_ref()
                .filter(|_| video.sends)
                .and_then(|l| l.format())
                .map(|f| match f {
                    Format::Av1 => VideoCodec::Av1,
                    Format::Hevc => VideoCodec::H265,
                    Format::H264(_) => VideoCodec::H264,
                });
            for codec in sent.into_iter().chain(video.receiving) {
                let codec = codec.media_type().to_owned();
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
        self.renew_video(at, added.direction);
    }

    /// A section's direction was negotiated, as `direction` from this
    /// side: what the other side sends on it is decoded from now, a track
    /// the app is told of once.
    pub(super) fn renew_video(&mut self, at: usize, direction: Direction) {
        let ids = self.heard_ids(self.video[at].mid);
        let receiving = direction.is_receiving();
        let video = &mut self.video[at];
        video.sends = direction.is_sending();
        // One the other side sends no more, or sends another in place of,
        // ends, its decoder with it.
        if let Some(remote) = video.remote.as_ref()
            && (!receiving || video.remote_ids != ids)
        {
            remote.ended.store(true, Ordering::Relaxed);
            video.remote = None;
            video.feed = None;
        }
        let video = &self.video[at];
        if receiving && video.remote.is_none() {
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
            let told = self.key();
            let video = &mut self.video[at];
            video.remote = Some(shared);
            video.feed = Some(feed);
            video.gap = false;
            video.remote_key = told;
            video.remote_ids = ids;
            self.tell(Told::Video(told));
        }
        self.set_formats();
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
                self.renew_video(at, direction);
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

    /// What each track this side sends is coded as: the codec, and
    /// profile, the other side prefers of those its section negotiated
    /// that this side sends.
    fn set_formats(&mut self) {
        for at in 0..self.video.len() {
            let Some((mid, local)) = self.video[at]
                .mid
                .zip(self.video[at].local.clone())
                .filter(|_| self.video[at].sends && !self.video[at].offered)
            else {
                continue;
            };
            if self.rtc.media(mid).is_none() {
                continue;
            }
            let encoded: Vec<VideoCodec> = self
                .encoded
                .iter()
                .copied()
                .filter(|&c| local.allows(c))
                .collect();
            let preferred = send_pts(&self.rtc, mid, &encoded).next();
            local.set_format(preferred.map(|(_, format, _)| format));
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
        let params = self.rtc.codec_config().params();
        let Some(codec) = params
            .iter()
            .find(|p| p.pt() == data.pt)
            .and_then(|p| video_codec(p.spec().codec))
        else {
            return;
        };
        video.receiving = Some(codec);
        let incoming = Incoming {
            ts: data.time.numer(),
            contiguous: data.contiguous && !video.gap,
            codec: platform(codec),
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
        // The path kept carrying what the tracks climb at: an encoder that
        // spends less than it is given leaves the estimate nothing to hold
        // to, and it falls.
        let climbs: u64 = sending
            .iter()
            .zip(&active)
            .filter(|(_, active)| **active)
            .map(|(v, _)| u64::from(v.climbs_at()))
            .sum();
        let floor = if climbs > 0 { climbs + sound } else { 0 };
        self.rtc
            .bwe()
            .set_bitrate(Bitrate::bps(floor), Bitrate::bps(wants.max(1) + sound));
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
        // The payload type of the picture's codec the other side prefers;
        // for H.264 of its profile, a constrained baseline one taken for
        // baseline.
        let pt = send_pts(&self.rtc, mid, &self.encoded)
            .find(|(_, format, idc)| {
                format.codec() == coded.codec
                    && (coded.codec != viso_video::Codec::H264 || *idc == coded.profile)
            })
            .map(|(pt, _, _)| pt);
        let Some(writer) = self.rtc.writer(mid) else {
            return;
        };
        let Some(pt) = pt else {
            log::debug!(
                "viso-rtc: no payload type for {:?} (profile {})",
                coded.codec,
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
        self.set_formats();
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

    /// The track the other side sends the app is told of by `key`, for
    /// the app, where it still sends it.
    pub(super) fn remote_video(&self, key: u64) -> Option<RemoteVideo> {
        let video = self.video.iter().find(|v| v.remote_key == key)?;
        Some(RemoteVideo {
            shared: video.remote.clone()?,
            ids: video.remote_ids.clone(),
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
    /// A track of `input`'s pictures, in one of `codecs` (the call's
    /// where empty); `of`'s pictures where it is a copy of that.
    pub(super) fn add(
        call: &Arc<Shared>,
        input: VideoInput,
        codecs: &[VideoCodec],
        of: Option<&LocalVideo>,
    ) -> Result<LocalVideo> {
        let input = of.map_or(input, |of| of.shared.input);
        let shared = VideoShared::new(input, LEAST_VIDEO, codecs);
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
        if let Some(of) = of {
            of.shared.copy_to(&shared);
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

    pub(crate) fn set_paused(&self, paused: bool) {
        let was = self.shared.paused.swap(paused, Ordering::Relaxed);
        if was != paused {
            // What comes after a pause begins anew.
            if !paused {
                self.shared.keyframe.store(true, Ordering::Relaxed);
            }
            if let Some(call) = self.call.upgrade() {
                call.act(|inner| inner.allocate(None));
            }
        }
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
        super::planned_track_id("video", self.key)
    }
}

#[derive(Clone)]
pub(crate) struct RemoteVideo {
    shared: Arc<ReceiveShared>,
    ids: Arc<Ids>,
}

impl RemoteVideo {
    pub(crate) fn is_ended(&self) -> bool {
        self.shared.ended.load(Ordering::Relaxed)
    }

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
