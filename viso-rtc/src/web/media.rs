//! A call's tracks in the browser. Sound this side sends comes from the
//! microphone `getUserMedia` opens, echo cancelled, or from the samples
//! the app pushes, played into a track of the page's `AudioContext`;
//! pictures from the camera, or those the app pushes, drawn into a canvas
//! the call sends. The other side's sound plays through an `<audio>` of
//! each track's own, and its pictures are read back from a `<video>`
//! where the app asks for them, or shown by the framework's `video` view.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use js_sys::{Array, Uint8Array};
use wasm_bindgen::prelude::*;

use super::{field, held, hold, lock, number};
use crate::{AudioStats, Pixels, VideoFrame, VideoStats};

#[wasm_bindgen(module = "/src/web/rtc.js")]
extern "C" {
    type RtcLocalAudio;
    #[wasm_bindgen(method)]
    fn push(this: &RtcLocalAudio, samples: &[f32], rate: u32);
    #[wasm_bindgen(method, js_name = setMuted)]
    fn set_muted(this: &RtcLocalAudio, muted: bool);
    #[wasm_bindgen(method)]
    fn muted(this: &RtcLocalAudio) -> bool;
    #[wasm_bindgen(method)]
    fn level(this: &RtcLocalAudio) -> f64;
    #[wasm_bindgen(method, getter)]
    fn id(this: &RtcLocalAudio) -> String;
    #[wasm_bindgen(method)]
    fn stop(this: &RtcLocalAudio);

    type RtcRemoteAudio;
    #[wasm_bindgen(method, js_name = setMuted)]
    fn set_muted(this: &RtcRemoteAudio, muted: bool);
    #[wasm_bindgen(method)]
    fn muted(this: &RtcRemoteAudio) -> bool;
    #[wasm_bindgen(method, js_name = setVolume)]
    fn set_volume(this: &RtcRemoteAudio, volume: f64);
    #[wasm_bindgen(method)]
    fn level(this: &RtcRemoteAudio) -> f64;
    #[wasm_bindgen(method, getter)]
    fn ended(this: &RtcRemoteAudio) -> bool;
    #[wasm_bindgen(method, getter, js_name = streamId)]
    fn stream_id(this: &RtcRemoteAudio) -> String;
    #[wasm_bindgen(method, getter, js_name = trackId)]
    fn track_id(this: &RtcRemoteAudio) -> String;
    #[wasm_bindgen(method, getter)]
    fn stats(this: &RtcRemoteAudio) -> JsValue;

    type RtcLocalVideo;
    #[wasm_bindgen(method)]
    fn push(this: &RtcLocalVideo, width: u32, height: u32, rgba: &[u8]);
    #[wasm_bindgen(method, js_name = sendCamera)]
    fn send_camera(this: &RtcLocalVideo) -> u32;
    #[wasm_bindgen(method, js_name = stopCamera)]
    fn stop_camera(this: &RtcLocalVideo, n: u32);
    #[wasm_bindgen(method, js_name = setMuted)]
    fn set_muted(this: &RtcLocalVideo, muted: bool);
    #[wasm_bindgen(method, js_name = setPaused)]
    fn set_paused(this: &RtcLocalVideo, paused: bool);
    #[wasm_bindgen(method)]
    fn muted(this: &RtcLocalVideo) -> bool;
    #[wasm_bindgen(method, getter)]
    fn id(this: &RtcLocalVideo) -> String;
    #[wasm_bindgen(method, getter)]
    fn stats(this: &RtcLocalVideo) -> JsValue;
    #[wasm_bindgen(method)]
    fn stop(this: &RtcLocalVideo);

    type RtcRemoteVideo;
    #[wasm_bindgen(method)]
    fn frame(this: &RtcRemoteVideo) -> JsValue;
    #[wasm_bindgen(method)]
    fn size(this: &RtcRemoteVideo) -> JsValue;
    #[wasm_bindgen(method)]
    fn stream(this: &RtcRemoteVideo) -> JsValue;
    #[wasm_bindgen(method, getter)]
    fn ended(this: &RtcRemoteVideo) -> bool;
    #[wasm_bindgen(method, getter, js_name = streamId)]
    fn stream_id(this: &RtcRemoteVideo) -> String;
    #[wasm_bindgen(method, getter, js_name = trackId)]
    fn track_id(this: &RtcRemoteVideo) -> String;
    #[wasm_bindgen(method, getter)]
    fn stats(this: &RtcRemoteVideo) -> JsValue;
}

/// A remote track's ids in the other side's description.
struct Ids {
    stream: String,
    track: String,
}

fn count(stats: &JsValue, key: &str) -> u64 {
    number(stats, key).unwrap_or(0.0).max(0.0) as u64
}

/// A video track's stats as the script counted them.
fn video_stats(stats: &JsValue) -> VideoStats {
    VideoStats {
        frames: count(stats, "frames"),
        dropped: count(stats, "dropped"),
        keyframes_asked: count(stats, "keyframesAsked"),
        width: count(stats, "width") as u32,
        height: count(stats, "height") as u32,
        frame_rate: number(stats, "frameRate").unwrap_or(0.0) as f32,
        bitrate: count(stats, "bitrate") as u32,
    }
}

#[derive(Clone)]
pub(crate) struct LocalAudio {
    key: u64,
}

impl LocalAudio {
    pub(super) fn hold(track: JsValue, peer: u64) -> LocalAudio {
        LocalAudio {
            key: hold(track, peer, None),
        }
    }

    fn track(&self) -> Option<RtcLocalAudio> {
        held(self.key)
    }

    pub(crate) fn set_muted(&self, muted: bool) {
        if let Some(track) = self.track() {
            track.set_muted(muted);
        }
    }

    pub(crate) fn is_muted(&self) -> bool {
        self.track().is_some_and(|t| t.muted())
    }

    pub(crate) fn level(&self) -> f32 {
        self.track().map_or(0.0, |t| t.level() as f32)
    }

    pub(crate) fn push(&self, samples: &[f32], rate: u32) {
        if let Some(track) = self.track() {
            track.push(samples, rate);
        }
    }

    pub(crate) fn track_id(&self) -> String {
        self.track().map(|t| t.id()).unwrap_or_default()
    }

    pub(crate) fn stop(&self) {
        if let Some(track) = self.track() {
            track.stop();
        }
    }
}

#[derive(Clone)]
pub(crate) struct RemoteAudio {
    key: u64,
    ids: Arc<Ids>,
}

impl RemoteAudio {
    pub(super) fn hold(track: JsValue, peer: u64) -> RemoteAudio {
        let remote: &RtcRemoteAudio = track.unchecked_ref();
        let ids = Arc::new(Ids {
            stream: remote.stream_id(),
            track: remote.track_id(),
        });
        RemoteAudio {
            key: hold(track, peer, None),
            ids,
        }
    }

    fn track(&self) -> Option<RtcRemoteAudio> {
        held(self.key)
    }

    pub(crate) fn is_ended(&self) -> bool {
        self.track().is_none_or(|t| t.ended())
    }

    pub(crate) fn set_muted(&self, muted: bool) {
        if let Some(track) = self.track() {
            track.set_muted(muted);
        }
    }

    pub(crate) fn is_muted(&self) -> bool {
        self.track().is_some_and(|t| t.muted())
    }

    pub(crate) fn set_volume(&self, volume: f32) {
        if let Some(track) = self.track() {
            track.set_volume(f64::from(volume));
        }
    }

    pub(crate) fn level(&self) -> f32 {
        self.track().map_or(0.0, |t| t.level() as f32)
    }

    /// The browser plays the track itself: what reaches the app is
    /// silence.
    pub(crate) fn read(&self, out: &mut [f32]) {
        out.fill(0.0);
    }

    pub(crate) fn stats(&self) -> AudioStats {
        let Some(track) = self.track() else {
            return AudioStats::default();
        };
        let stats = track.stats();
        AudioStats {
            decoded: count(&stats, "decoded"),
            concealed: count(&stats, "concealed"),
            recovered: count(&stats, "recovered"),
            late: count(&stats, "late"),
            target_delay: number(&stats, "targetDelay").unwrap_or(0.0) as f32,
            delay: number(&stats, "delay").unwrap_or(0.0) as f32,
        }
    }

    pub(crate) fn stream_id(&self) -> &str {
        &self.ids.stream
    }

    pub(crate) fn track_id(&self) -> &str {
        &self.ids.track
    }
}

#[derive(Clone)]
pub(crate) struct LocalVideo {
    key: u64,
    /// The last picture's RGBA, its room kept for the next.
    rgba: Arc<Mutex<Vec<u8>>>,
}

impl LocalVideo {
    pub(super) fn hold(track: JsValue, peer: u64) -> LocalVideo {
        LocalVideo {
            key: hold(track, peer, None),
            rgba: Arc::default(),
        }
    }

    fn track(&self) -> Option<RtcLocalVideo> {
        held(self.key)
    }

    /// The script's track, for another to copy.
    pub(super) fn object(&self) -> Option<JsValue> {
        self.track().map(JsValue::from)
    }

    pub(crate) fn push(&self, frame: VideoFrame<'_>) {
        let (Some(track), Some(frame)) = (self.track(), frame.even()) else {
            return;
        };
        let mut rgba = lock(&self.rgba);
        frame.write_rgba(&mut rgba);
        track.push(frame.width, frame.height, &rgba);
    }

    pub(crate) fn set_muted(&self, muted: bool) {
        if let Some(track) = self.track() {
            track.set_muted(muted);
        }
    }

    pub(crate) fn is_muted(&self) -> bool {
        self.track().is_some_and(|t| t.muted())
    }

    pub(crate) fn set_paused(&self, paused: bool) {
        if let Some(track) = self.track() {
            track.set_paused(paused);
        }
    }

    pub(crate) fn stats(&self) -> VideoStats {
        self.track()
            .map_or_else(VideoStats::default, |t| video_stats(&t.stats()))
    }

    pub(crate) fn track_id(&self) -> String {
        self.track().map(|t| t.id()).unwrap_or_default()
    }

    pub(crate) fn stop(&self) {
        if let Some(track) = self.track() {
            track.stop();
        }
    }

    /// Sends the browser's camera in place of the pictures pushed, until
    /// the feed returned is dropped.
    #[cfg(feature = "camera")]
    pub(crate) fn send_camera(&self) -> CameraFeed {
        CameraFeed {
            key: self.key,
            n: self.track().map_or(0, |t| t.send_camera()),
        }
    }
}

/// The browser's camera going out on a local track.
#[cfg(feature = "camera")]
#[derive(Debug)]
pub(crate) struct CameraFeed {
    key: u64,
    n: u32,
}

#[cfg(feature = "camera")]
impl Drop for CameraFeed {
    fn drop(&mut self) {
        if let Some(track) = held::<RtcLocalVideo>(self.key) {
            track.stop_camera(self.n);
        }
    }
}

#[derive(Clone)]
pub(crate) struct RemoteVideo {
    key: u64,
    ids: Arc<Ids>,
    /// The last picture read back, its room kept for the next.
    bgra: Arc<Mutex<Vec<u8>>>,
}

impl RemoteVideo {
    pub(super) fn hold(track: JsValue, peer: u64) -> RemoteVideo {
        let remote: &RtcRemoteVideo = track.unchecked_ref();
        let ids = Arc::new(Ids {
            stream: remote.stream_id(),
            track: remote.track_id(),
        });
        RemoteVideo {
            key: hold(track, peer, None),
            ids,
            bgra: Arc::default(),
        }
    }

    fn track(&self) -> Option<RtcRemoteVideo> {
        held(self.key)
    }

    pub(crate) fn is_ended(&self) -> bool {
        self.track().is_none_or(|t| t.ended())
    }

    pub(crate) fn frame(&self, show: impl FnOnce(VideoFrame<'_>)) -> bool {
        let Some(track) = self.track() else {
            return false;
        };
        let picture = track.frame();
        if !picture.is_object() {
            return false;
        }
        let width = number(&picture, "width").unwrap_or(0.0) as u32;
        let height = number(&picture, "height").unwrap_or(0.0) as u32;
        let data: Uint8Array = field(&picture, "data").unchecked_into();
        let time = number(&picture, "time").unwrap_or(0.0);
        // Out of the lock while `show` runs, which may ask again.
        let mut bgra = std::mem::take(&mut *lock(&self.bgra));
        bgra.resize(data.length() as usize, 0);
        data.copy_to(&mut bgra);
        for texel in bgra.as_chunks_mut::<4>().0 {
            texel.swap(0, 2);
        }
        show(VideoFrame {
            width,
            height,
            pixels: Pixels::Bgra {
                data: &bgra,
                stride: width as usize * 4,
            },
            time: Duration::try_from_secs_f64(time).unwrap_or_default(),
        });
        *lock(&self.bgra) = bgra;
        true
    }

    pub(crate) fn size(&self) -> Option<(u32, u32)> {
        let size = self.track()?.size();
        if !Array::is_array(&size) {
            return None;
        }
        let size = Array::from(&size);
        let side = |at| size.get(at).as_f64().map(|n| n as u32);
        Some((side(0)?, side(1)?)).filter(|&(w, h)| w > 0 && h > 0)
    }

    pub(crate) fn stats(&self) -> VideoStats {
        self.track()
            .map_or_else(VideoStats::default, |t| video_stats(&t.stats()))
    }

    pub(crate) fn stream_id(&self) -> &str {
        &self.ids.stream
    }

    pub(crate) fn track_id(&self) -> &str {
        &self.ids.track
    }

    #[cfg(feature = "view")]
    pub(crate) fn live(&self) -> Result<Box<dyn viso_media::LiveSource>, viso_media::VideoError> {
        viso_media::web_live(Box::new(Streams {
            key: self.key,
            answer: None,
        }))
    }
}

/// A remote track's pictures for a view: a stream of a clone of the
/// track each time, so that the view stopping it as it pauses leaves the
/// call's own playing.
#[cfg(feature = "view")]
struct Streams {
    key: u64,
    answer: Option<Result<JsValue, viso_media::VideoError>>,
}

#[cfg(feature = "view")]
impl viso_media::MediaStreams for Streams {
    fn ask(&mut self) {
        self.answer = Some(match held::<RtcRemoteVideo>(self.key) {
            Some(track) if !track.ended() => Ok(track.stream()),
            _ => Err(viso_media::VideoError::Open("the track ended".into())),
        });
    }

    fn answer(&mut self) -> Option<Result<JsValue, viso_media::VideoError>> {
        self.answer.take()
    }

    fn facing(&self, _stream: &JsValue) -> Option<viso_media::CameraFacing> {
        None
    }
}
