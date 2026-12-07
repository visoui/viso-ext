//! What the tests of calls in one process share: running futures on the
//! test's thread, and two sides each the other's signaling.

#![allow(dead_code)]

use std::future::Future;
use std::pin::pin;
use std::sync::Arc;
use std::task::{Context, Poll, Wake, Waker};
use std::time::{Duration, Instant};

use viso_rtc::{Config, DataChannel, Delivery, Event, Peer, State};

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
        let offer = a.create_offer().unwrap();
        assert!(offer.contains("m=application"), "{offer}");
        let answer = b.accept_offer(&offer).unwrap();
        a.accept_answer(&answer).unwrap();
        assert_eq!(a.state(), State::Connecting);
        let call = Call {
            peers: [a, b],
            states: Default::default(),
            channels: Default::default(),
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
        let offer = self.peers[0].create_offer().unwrap();
        let answer = self.peers[1].accept_offer(&offer).unwrap();
        self.peers[0].accept_answer(&answer).unwrap();
    }
}
