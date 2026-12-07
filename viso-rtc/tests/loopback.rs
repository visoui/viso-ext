//! Two calls in one process, over this machine's own networks, each the
//! other's signaling: one offers, the other answers, and each passes its
//! candidates to the other.

#![cfg(not(target_arch = "wasm32"))]

mod common;

use std::time::{Duration, Instant};

use common::{Call, block_on, wait};
use viso_rtc::{DataChannel, Delivery, Error, Event, Message, Peer, State};

#[test]
fn two_calls_connect_and_carry_channels_both_ways() {
    let (mut call, chat) = Call::new();
    call.connected();
    call.until(|call| !call.channels[1].is_empty());
    let theirs = call.channels[1].remove(0);
    assert_eq!(theirs.label(), "chat");
    assert_eq!(theirs.delivery(), Delivery::Ordered);
    assert!(call.states[0].starts_with(&[State::Connecting]));

    wait(chat.send("hello")).unwrap();
    assert_eq!(wait(theirs.receive()), Some(Message::Text("hello".into())));
    wait(theirs.send(vec![1u8, 2, 3])).unwrap();
    assert_eq!(wait(chat.receive()), Some(Message::Binary(vec![1, 2, 3])));
    assert!(chat.is_open());

    // More than the channels hold unsent: sending waits for room, and
    // every byte arrives in order.
    let total = 4 << 20;
    let piece = 64 << 10;
    let sender = {
        let chat = chat.clone();
        std::thread::spawn(move || {
            for n in 0..total / piece {
                let bytes: Vec<u8> = (0..piece).map(|i| (n + i) as u8).collect();
                wait(chat.send(bytes)).unwrap();
            }
        })
    };
    let mut got = 0;
    while got < total {
        let Some(Message::Binary(bytes)) = wait(theirs.receive()) else {
            panic!("the stream ended at {got}");
        };
        assert_eq!(bytes.len(), piece);
        let n = got / piece;
        assert!(
            bytes.iter().enumerate().all(|(i, b)| *b == (n + i) as u8),
            "piece {n} out of order"
        );
        got += piece;
    }
    sender.join().unwrap();
    let longest = vec![9u8; DataChannel::MAX_MESSAGE];
    wait(chat.send(longest.clone())).unwrap();
    assert_eq!(wait(theirs.receive()), Some(Message::Binary(longest)));
    let too_long = vec![0u8; DataChannel::MAX_MESSAGE + 1];
    assert!(matches!(
        wait(chat.send(too_long)),
        Err(Error::TooLarge { .. })
    ));
    // What was sent is taken in a moment, once the other side says so.
    let deadline = Instant::now() + Duration::from_secs(5);
    while chat.buffered() > 0 {
        assert!(
            Instant::now() < deadline,
            "{} bytes stayed unsent",
            chat.buffered()
        );
        std::thread::sleep(Duration::from_millis(10));
    }

    // Channels opened once the call carries them open at once, from
    // either side.
    let state = call.peers[1]
        .open_channel("state", Delivery::Unreliable)
        .unwrap();
    call.until(|call| !call.channels[0].is_empty());
    let their_state = call.channels[0].remove(0);
    assert_eq!(their_state.label(), "state");
    assert_eq!(their_state.delivery(), Delivery::Unreliable);
    wait(state.send("x=1")).unwrap();
    assert_eq!(
        wait(their_state.receive()),
        Some(Message::Text("x=1".into()))
    );

    // A channel closed on one side ends on the other.
    state.close();
    assert_eq!(wait(their_state.receive()), None);
    assert!(matches!(wait(state.send("x")), Err(Error::ChannelClosed)));

    // Closing ends the call on both sides.
    call.peers[0].close();
    assert_eq!(call.peers[0].state(), State::Closed);
    call.until(|call| call.states[1].last() == Some(&State::Closed));
    assert_eq!(wait(theirs.receive()), None);
    assert!(matches!(wait(chat.send("x")), Err(Error::Closed)));
    assert_eq!(call.states[0].last(), Some(&State::Closed));
    assert!(wait(call.peers[0].next_event()).is_none());
}

#[test]
fn dropping_a_side_closes_the_call() {
    let (mut call, _chat) = Call::new();
    call.connected();
    let [a, b] = call.peers;
    drop(a);
    let mut states = Vec::new();
    while let Some(event) = wait(b.next_event()) {
        if let Event::State(state) = event {
            states.push(state);
        }
    }
    assert_eq!(states.last(), Some(&State::Closed));
}

#[test]
fn what_cannot_be_taken_fails() {
    let peer = Peer::new(Default::default()).unwrap();
    assert_eq!(peer.state(), State::New);
    assert!(matches!(
        wait(peer.create_offer()),
        Err(Error::NothingToOffer)
    ));
    assert!(matches!(
        wait(peer.accept_answer("v=0\r\n")),
        Err(Error::Description(_)) | Err(Error::NoOffer)
    ));
    assert!(matches!(
        wait(peer.accept_offer("nonsense")),
        Err(Error::Description(_))
    ));
    assert!(matches!(
        peer.add_candidate("candidate:1 1 udp nope 1.2.3.4 5 typ host"),
        Err(Error::Candidate(_))
    ));
    // A browser's name for its address, and the end of candidates, are
    // passed over.
    peer.add_candidate("candidate:1 1 udp 2122260223 3f2a-b1.local 54321 typ host")
        .unwrap();
    peer.add_candidate("").unwrap();

    let b = Peer::new(Default::default()).unwrap();
    let _chat = b.open_channel("chat", Delivery::Ordered).unwrap();
    // Its candidates wait for its first description, then come each as a
    // `candidate:` line, then the end of them.
    assert!(block_on(b.next_event(), Duration::from_millis(200)).is_none());
    let offer = wait(b.create_offer()).unwrap();
    let mut found = Vec::new();
    loop {
        match wait(b.next_event()) {
            Some(Event::Candidate(candidate)) => found.push(candidate),
            Some(Event::CandidatesDone) => break,
            other => panic!("unexpected {other:?}"),
        }
    }
    assert!(!found.is_empty());
    assert!(
        found
            .iter()
            .all(|c| c.starts_with("candidate:") && c.contains(" typ host"))
    );
    assert!(matches!(
        wait(peer.accept_answer(&offer.replace("a=setup:actpass", "a=setup:active"))),
        Err(Error::NoOffer)
    ));
    peer.close();
    assert!(matches!(wait(peer.create_offer()), Err(Error::Closed)));
    assert!(matches!(
        peer.open_channel("x", Delivery::Ordered),
        Err(Error::Closed)
    ));
}
