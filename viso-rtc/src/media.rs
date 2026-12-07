//! A call's sound: the tracks this side sends, and those the other side
//! does.

use crate::backend;

/// Where a local audio track's sound comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum AudioSource {
    /// The device's microphone, its echo of what the call plays taken out
    /// where the platform can. The app declares it
    /// (`[package.permissions] microphone`); the user is asked as it
    /// opens.
    Microphone,
    /// What the app hands in with [`LocalAudio::push`]: a file's sound, a
    /// synthesizer's, its own capture's.
    Samples,
}

/// A track of sound this side sends. Clones share it; it is sent for as
/// long as the call lasts.
#[derive(Clone)]
pub struct LocalAudio {
    pub(crate) audio: backend::LocalAudio,
}

impl std::fmt::Debug for LocalAudio {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LocalAudio")
            .field("muted", &self.is_muted())
            .finish_non_exhaustive()
    }
}

impl LocalAudio {
    /// Mutes or unmutes it. Muted, it sends next to nothing — silence the
    /// codec leaves out — and the other side plays its comfort noise.
    pub fn set_muted(&self, muted: bool) {
        self.audio.set_muted(muted);
    }

    pub fn is_muted(&self) -> bool {
        self.audio.is_muted()
    }

    /// How loud it is now, `0.0` to `1.0`: its peak, falling slowly after,
    /// for a speaking indicator. Silent while muted.
    pub fn level(&self) -> f32 {
        self.audio.level()
    }

    /// Sends `samples`, mono at `sample_rate`, `-1.0..=1.0`: for an
    /// [`AudioSource::Samples`] track, in blocks as they come, a few
    /// milliseconds to a few tens each. A microphone's track passes them
    /// over.
    pub fn push(&self, samples: &[f32], sample_rate: u32) {
        self.audio.push(samples, sample_rate);
    }

    /// Its id in this side's descriptions (`a=msid`), which the other side
    /// knows it by.
    pub fn track_id(&self) -> String {
        self.audio.track_id()
    }

    /// Stops it for good: the microphone is let go of, and the next offer
    /// ([`Event::NegotiationNeeded`](crate::Event::NegotiationNeeded) asks
    /// for one) tells the other side it sends no more.
    pub fn stop(&self) {
        self.audio.stop();
    }
}

/// A track of sound from the other side, from [`Event::Audio`](crate::Event::Audio).
/// It plays on the device's output, mixed with the call's other tracks,
/// until the app reads it itself with [`read`](Self::read). Clones share
/// it.
#[derive(Clone)]
pub struct RemoteAudio {
    pub(crate) audio: backend::RemoteAudio,
}

impl std::fmt::Debug for RemoteAudio {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RemoteAudio")
            .field("muted", &self.is_muted())
            .finish_non_exhaustive()
    }
}

impl RemoteAudio {
    /// Whether it ended: the other side sends it no more, sends another
    /// track in its place, or the call is over.
    pub fn is_ended(&self) -> bool {
        self.audio.is_ended()
    }

    /// Mutes or unmutes it, for this side alone.
    pub fn set_muted(&self, muted: bool) {
        self.audio.set_muted(muted);
    }

    pub fn is_muted(&self) -> bool {
        self.audio.is_muted()
    }

    /// Plays it louder or softer: `1.0` as it comes.
    pub fn set_volume(&self, volume: f32) {
        self.audio.set_volume(volume);
    }

    /// How loud it is now, `0.0` to `1.0`, as [`LocalAudio::level`].
    pub fn level(&self) -> f32 {
        self.audio.level()
    }

    /// Fills `out` with what plays now, mono at 48 kHz, taking the track
    /// off the device from the first call on: the app plays it, or does
    /// what it will with it, reading as the time passes, 10 ms or so at a
    /// time.
    pub fn read(&self, out: &mut [f32]) {
        self.audio.read(out);
    }

    /// What its jitter buffer did so far.
    pub fn stats(&self) -> AudioStats {
        self.audio.stats()
    }

    /// The stream the other side puts it in, as its description names it
    /// (`a=msid`): tracks of one stream are of one source.
    pub fn stream_id(&self) -> &str {
        self.audio.stream_id()
    }

    /// Its id in the other side's description.
    pub fn track_id(&self) -> &str {
        self.audio.track_id()
    }
}

/// What a remote track's jitter buffer did.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
#[non_exhaustive]
pub struct AudioStats {
    /// Frames of 20 ms played from their packets.
    pub decoded: u64,
    /// Frames concealed, their packets lost or too late.
    pub concealed: u64,
    /// Lost frames recovered from the packet after them.
    pub recovered: u64,
    /// Packets that came after their time.
    pub late: u64,
    /// The delay the buffer aims at, and the one it has, in milliseconds.
    pub target_delay: f32,
    pub delay: f32,
}
