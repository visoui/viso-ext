//! What the tests of calls in one process share: running futures on the
//! test's thread, and two sides each the other's signaling.

#![allow(dead_code)]

pub mod chrome;

use std::future::Future;
use std::pin::pin;
use std::sync::Arc;
use std::task::{Context, Poll, Wake, Waker};
use std::time::{Duration, Instant};

use viso_rtc::{
    AudioSource, Config, DataChannel, Delivery, Event, LocalAudio, Peer, Quality, RemoteAudio,
    RemoteVideo, State,
};

/// The codec two calls on this device send pictures in: the first of AV1
/// and H.265 it encodes in hardware and decodes, else H.264.
#[allow(dead_code)]
pub fn best_codec() -> &'static str {
    use viso_video::{Codec, Engine, support};
    let both = |c| support(c).encode == Some(Engine::Hardware) && support(c).decode.is_some();
    if both(Codec::Av1) {
        "video/av1"
    } else if both(Codec::Hevc) {
        "video/h265"
    } else {
        "video/h264"
    }
}

/// Runs `future` on this thread; `None` where it did not finish
/// `within`.
pub fn block_on<F: Future>(future: F, within: Duration) -> Option<F::Output> {
    struct Unpark(std::thread::Thread);
    impl Wake for Unpark {
        fn wake(self: Arc<Self>) {
            self.0.unpark();
        }
    }
    let deadline = Instant::now() + within;
    let waker = Waker::from(Arc::new(Unpark(std::thread::current())));
    let mut cx = Context::from_waker(&waker);
    let mut future = pin!(future);
    loop {
        if let Poll::Ready(out) = future.as_mut().poll(&mut cx) {
            return Some(out);
        }
        let now = Instant::now();
        if now >= deadline {
            return None;
        }
        std::thread::park_timeout(deadline - now);
    }
}

pub fn wait<F: Future>(future: F) -> F::Output {
    block_on(future, Duration::from_secs(20)).expect("timed out")
}

/// The next event of either side still telling, by its index.
pub fn next(peers: &[Peer; 2], ended: [bool; 2]) -> (usize, Option<Event>) {
    wait(async {
        let (mut first, mut second) = (pin!(peers[0].next_event()), pin!(peers[1].next_event()));
        std::future::poll_fn(|cx| {
            if !ended[0]
                && let Poll::Ready(event) = first.as_mut().poll(cx)
            {
                return Poll::Ready((0, event));
            }
            if !ended[1]
                && let Poll::Ready(event) = second.as_mut().poll(cx)
            {
                return Poll::Ready((1, event));
            }
            Poll::Pending
        })
        .await
    })
}

/// The two sides of a call, and what each was told so far.
pub struct Call {
    pub peers: [Peer; 2],
    pub states: [Vec<State>; 2],
    pub channels: [Vec<DataChannel>; 2],
    /// The tracks of sound each side heard of.
    pub audio: [Vec<RemoteAudio>; 2],
    /// The tracks of pictures each side was sent.
    pub video: [Vec<RemoteVideo>; 2],
    /// The qualities each side told.
    pub quality: [Vec<Quality>; 2],
    pub candidates: [Vec<String>; 2],
    /// How many times each side told the end of its candidates.
    pub gathered: [usize; 2],
    /// How many times each side asked for an offer.
    pub negotiate: [usize; 2],
    /// Which sides told all they will.
    pub ended: [bool; 2],
}

impl Call {
    /// Two sides, `a` offering with a channel `chat` of its own.
    pub fn new() -> (Call, DataChannel) {
        Call::with(Config::default(), Config::default())
    }

    /// Two sides as `a` and `b` say, `a` offering with a channel `chat`
    /// of its own.
    pub fn with(a: Config, b: Config) -> (Call, DataChannel) {
        let a = Peer::new(a).unwrap();
        let b = Peer::new(b).unwrap();
        let chat = a.open_channel("chat", Delivery::Ordered).unwrap();
        assert!(!chat.is_open());
        let offer = wait(a.create_offer()).unwrap();
        assert!(offer.contains("m=application"), "{offer}");
        let answer = wait(b.accept_offer(&offer)).unwrap();
        wait(a.accept_answer(&answer)).unwrap();
        assert_eq!(a.state(), State::Connecting);
        let call = Call {
            peers: [a, b],
            states: Default::default(),
            channels: Default::default(),
            audio: Default::default(),
            video: Default::default(),
            quality: Default::default(),
            candidates: Default::default(),
            gathered: [0; 2],
            negotiate: [0; 2],
            ended: [false; 2],
        };
        (call, chat)
    }

    /// Takes events, passing candidates across, until `done`.
    pub fn until(&mut self, mut done: impl FnMut(&Call) -> bool) {
        while !done(self) {
            let (side, event) = next(&self.peers, self.ended);
            let Some(event) = event else {
                self.ended[side] = true;
                assert!(!self.ended.iter().all(|e| *e), "both sides ended early");
                continue;
            };
            match event {
                Event::Candidate(candidate) => {
                    self.peers[1 - side].add_candidate(&candidate).unwrap();
                    self.candidates[side].push(candidate);
                }
                Event::State(state) => self.states[side].push(state),
                Event::Channel(channel) => self.channels[side].push(channel),
                Event::Audio(audio) => self.audio[side].push(audio),
                Event::Video(video) => self.video[side].push(video),
                Event::Quality(quality) => self.quality[side].push(quality),
                Event::CandidatesDone => self.gathered[side] += 1,
                Event::NegotiationNeeded => self.negotiate[side] += 1,
                other => panic!("unexpected {other:?}"),
            }
        }
    }

    pub fn connected(&mut self) {
        self.until(|call| {
            call.states
                .iter()
                .all(|states| states.last() == Some(&State::Connected))
        });
    }

    /// `a` offers again, `b` answers.
    pub fn renegotiate(&mut self) {
        let offer = wait(self.peers[0].create_offer()).unwrap();
        let answer = wait(self.peers[1].accept_offer(&offer)).unwrap();
        wait(self.peers[0].accept_answer(&answer)).unwrap();
    }
}

/// A call between two sides each sending a track of sound, connected,
/// each hearing the other's.
pub struct Voice {
    pub peers: [Peer; 2],
    pub local: [LocalAudio; 2],
    /// What each side hears of the other.
    pub remote: [RemoteAudio; 2],
}

impl Voice {
    /// Each side sending samples the test pushes, heard by the test
    /// rather than the device, on this machine's loopback; `map` rewrites
    /// what one side, by its index, tells the other.
    pub fn samples(map: impl Fn(usize, &str) -> String) -> Voice {
        viso_rtc::testing::play_on_device(false);
        viso_rtc::testing::set_interfaces(Some(vec![std::net::Ipv4Addr::LOCALHOST.into()]));
        Voice::new([AudioSource::Samples; 2], map)
    }

    /// Each side sending from `sources`.
    pub fn new(sources: [AudioSource; 2], map: impl Fn(usize, &str) -> String) -> Voice {
        let peers = [
            Peer::new(Config::default()).unwrap(),
            Peer::new(Config::default()).unwrap(),
        ];
        let local = [
            peers[0].add_audio(sources[0]).unwrap(),
            peers[1].add_audio(sources[1]).unwrap(),
        ];
        let offer = wait(peers[0].create_offer()).unwrap();
        assert!(offer.contains("m=audio"), "{offer}");
        let answer = wait(peers[1].accept_offer(&map(0, &offer))).unwrap();
        assert!(answer.contains("m=audio"), "{answer}");
        wait(peers[0].accept_answer(&map(1, &answer))).unwrap();

        let mut remote: [Option<RemoteAudio>; 2] = [None, None];
        let mut connected = [false; 2];
        while !(connected[0] && connected[1] && remote.iter().all(Option::is_some)) {
            let (side, event) = next(&peers, [false; 2]);
            match event.expect("a side ended") {
                Event::Candidate(candidate) => peers[1 - side]
                    .add_candidate(&map(side, &candidate))
                    .unwrap(),
                Event::State(state) => connected[side] = state == State::Connected,
                Event::Audio(audio) => {
                    assert!(remote[side].is_none(), "a second track");
                    remote[side] = Some(audio);
                }
                _ => {}
            }
        }
        let [Some(a), Some(b)] = remote else {
            unreachable!()
        };
        Voice {
            peers,
            local,
            remote: [a, b],
        }
    }
}
