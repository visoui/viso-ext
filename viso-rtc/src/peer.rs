//! A peer connection: the call to one other side.

use std::future::poll_fn;
use std::sync::Arc;

use crate::{
    AudioSource, Config, DataChannel, Delivery, LocalAudio, LocalVideo, Quality, RemoteAudio,
    RemoteVideo, Result, Stats, VideoCodec, VideoInput, backend,
};

/// Where a call is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum State {
    /// Not yet offered or answered.
    New,
    /// The descriptions were exchanged; the two sides look for a path to
    /// each other.
    Connecting,
    /// Up: channels and tracks carry.
    Connected,
    /// The path went quiet; it may come back.
    Disconnected,
    /// No path was found, or the one there was stayed lost; an ICE
    /// restart may still find one.
    Failed,
    /// Closed by either side. Nothing comes after it.
    Closed,
}

/// What a call tells the app, from [`Peer::next_event`].
#[derive(Debug)]
#[non_exhaustive]
pub enum Event {
    /// A candidate of this side's, to send to the other through the
    /// signaling, for its [`add_candidate`](Peer::add_candidate). They
    /// come once this side made its first description, offer or answer, so
    /// that the other side has one when they arrive; a description made
    /// after a candidate was found carries it as well, and the other side
    /// taking it twice is harmless.
    Candidate(String),
    /// This side found every candidate it will: its servers answered or
    /// were given up on. It comes again after the device's networks
    /// changed, once the candidates on the new ones are found.
    CandidatesDone,
    /// The call moved to `State`.
    State(State),
    /// The other side opened a data channel.
    Channel(DataChannel),
    /// The other side sends a track of sound. It plays on the device at
    /// once; the app keeps it to mute it, or reads it itself.
    Audio(RemoteAudio),
    /// The other side sends a track of pictures. They are decoded as they
    /// come, for the app to show with [`RemoteVideo::frame`].
    Video(RemoteVideo),
    /// The call's path fares better or worse: [`Peer::stats`] tells
    /// more.
    Quality(Quality),
    /// What the call carries changed so that the other side must hear of
    /// it, or the call is to look for a path anew: make an offer with
    /// [`create_offer`](Peer::create_offer).
    NegotiationNeeded,
}

/// A peer connection, the call to one other side. Clones share it;
/// dropping the last closes it, as [`close`](Self::close) does.
///
/// The app exchanges the descriptions and candidates with the other side
/// through a signaling channel of its own: one side's
/// [`create_offer`](Self::create_offer) goes to the other's
/// [`accept_offer`](Self::accept_offer), whose answer comes back to
/// [`accept_answer`](Self::accept_answer), and each side's
/// [`Event::Candidate`]s go to the other's
/// [`add_candidate`](Self::add_candidate).
#[derive(Clone)]
pub struct Peer {
    peer: Arc<backend::Peer>,
}

impl std::fmt::Debug for Peer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Peer")
            .field("state", &self.state())
            .finish_non_exhaustive()
    }
}

impl Peer {
    /// A call, set up by `config`, its candidates on the networks the
    /// device is on found at once.
    pub fn new(config: Config) -> Result<Peer> {
        Ok(Peer {
            peer: Arc::new(backend::Peer::new(config)?),
        })
    }

    /// An offer, as SDP, for the other side's
    /// [`accept_offer`](Self::accept_offer): what the call carries now,
    /// its channels and tracks, and where this side can be reached.
    ///
    /// The descriptions are made at once natively; in the browser, as
    /// its `RTCPeerConnection` makes them, a moment later.
    pub async fn create_offer(&self) -> Result<String> {
        self.peer.create_offer().await
    }

    /// Takes the other side's offer, answering it in SDP for the other
    /// side's [`accept_answer`](Self::accept_answer).
    pub async fn accept_offer(&self, offer: &str) -> Result<String> {
        self.peer.accept_offer(offer).await
    }

    /// Takes the other side's answer to this side's latest offer.
    pub async fn accept_answer(&self, answer: &str) -> Result<()> {
        self.peer.accept_answer(answer).await
    }

    /// Withdraws this side's offer, where its answer will not come, as
    /// where the signaling lost it: what it carried waits for the next,
    /// [`Event::NegotiationNeeded`] asking for one.
    pub fn withdraw_offer(&self) {
        self.peer.withdraw_offer();
    }

    /// Takes a candidate of the other side's, as its `candidate:` line;
    /// an empty one, the end of them, is taken as such. One of an address
    /// this side cannot reach, a browser's `.local` name, is passed over.
    pub fn add_candidate(&self, candidate: &str) -> Result<()> {
        self.peer.add_candidate(candidate)
    }

    /// Opens a data channel named `label`, delivering as `delivery` says.
    /// One opened before the first offer goes in it; one opened later
    /// opens at once, where the call carries channels already, else asks
    /// for an offer by [`Event::NegotiationNeeded`]. Sending waits for it
    /// to open.
    pub fn open_channel(&self, label: &str, delivery: Delivery) -> Result<DataChannel> {
        let channel = self.peer.open_channel(label, delivery)?;
        Ok(DataChannel::new(channel))
    }

    /// Adds a track of sound this side sends, from `source`. Added before
    /// the first offer or answer, it goes in it, on a section the other
    /// side's offer has for one where there is; later, where the other side
    /// offered such a section, it goes on that at once, else
    /// [`Event::NegotiationNeeded`] asks for an offer. It is heard once the
    /// call connects.
    pub fn add_audio(&self, source: AudioSource) -> Result<LocalAudio> {
        let audio = self.peer.add_audio(source)?;
        Ok(LocalAudio { audio })
    }

    /// Adds a track of pictures this side sends, the app pushing them in
    /// as `input` says they are; it is negotiated as a track of sound is
    /// ([`add_audio`](Self::add_audio)). Pictures go in the first codec
    /// of the other side's this side sends (see
    /// [`Config::video_codecs`]), coded by the platform's encoder at the
    /// size and rate the path carries.
    pub fn add_video(&self, input: VideoInput) -> Result<LocalVideo> {
        let video = self.peer.add_video(input, &[], None)?;
        Ok(LocalVideo { video })
    }

    /// Adds a track of pictures as [`add_video`](Self::add_video) does,
    /// that goes in one of `codecs` only (of the call's): what a server
    /// that forwards tracks is told before it takes one. Where the other
    /// side takes none of them it sends nothing.
    pub fn add_video_in(&self, input: VideoInput, codecs: &[VideoCodec]) -> Result<LocalVideo> {
        let video = self.peer.add_video(input, codecs, None)?;
        Ok(LocalVideo { video })
    }

    /// Adds a track carrying `track`'s pictures, those pushed to it and
    /// its camera's, while `track` is not muted, coded again in one of
    /// `codecs`: what a server that forwards tracks gives those that do
    /// not decode `track`'s codec. It is muted, paused and stopped on its
    /// own.
    pub fn add_video_copy(&self, track: &LocalVideo, codecs: &[VideoCodec]) -> Result<LocalVideo> {
        let video = self
            .peer
            .add_video(VideoInput::Pictures, codecs, Some(&track.video))?;
        Ok(LocalVideo { video })
    }

    /// The next event; `None` once the call closed and every event before
    /// was taken. One task takes them.
    pub async fn next_event(&self) -> Option<Event> {
        poll_fn(|cx| self.peer.poll_event(cx)).await
    }

    /// Asks for an offer that restarts ICE, the call looking for a path
    /// anew: [`Event::NegotiationNeeded`] says to make it. The side that
    /// made the first offer asks for one by itself where the call lost its
    /// path, or the device's networks changed.
    pub fn restart_ice(&self) -> Result<()> {
        self.peer.restart_ice()
    }

    /// Where the call is now.
    pub fn state(&self) -> State {
        self.peer.state()
    }

    /// How the call is doing: its path, what it carries each way, and
    /// what it loses, as of the last second.
    pub fn stats(&self) -> Stats {
        self.peer.stats()
    }

    /// Closes the call and its channels, telling the other side.
    pub fn close(&self) {
        self.peer.close();
    }
}
