//! A call whose network changes under it: the sockets on the address gone
//! go with their candidates, new ones are bound, and an offer restarting
//! ICE finds the call its path again. The addresses stand for the
//! device's own: the IPv4 loopback first, then the IPv6 one.

#![cfg(not(target_arch = "wasm32"))]

mod common;

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, UdpSocket};

use common::{Call, wait};
use viso_rtc::testing::set_interfaces;
use viso_rtc::{Message, State};

#[test]
fn a_call_moves_to_another_network() {
    if UdpSocket::bind("[::1]:0").is_err() {
        eprintln!("no IPv6 loopback here: passed over");
        return;
    }
    set_interfaces(Some(vec![IpAddr::V4(Ipv4Addr::LOCALHOST)]));
    let (mut call, chat) = Call::new();
    call.connected();
    call.until(|call| !call.channels[1].is_empty());
    let theirs = call.channels[1].remove(0);
    wait(chat.send("before")).unwrap();
    assert_eq!(wait(theirs.receive()), Some(Message::Text("before".into())));

    set_interfaces(Some(vec![IpAddr::V6(Ipv6Addr::LOCALHOST)]));
    // Each side gathers on the new address; the side that offered asks
    // for an offer restarting ICE.
    let on_new = |told: &Vec<String>| told.iter().any(|c| c.contains(" ::1 "));
    call.until(|call| call.negotiate[0] > 0 && call.candidates.iter().all(on_new));
    assert_eq!(call.negotiate[1], 0);
    call.renegotiate();

    wait(chat.send("after")).unwrap();
    assert_eq!(wait(theirs.receive()), Some(Message::Text("after".into())));
    wait(theirs.send("and back")).unwrap();
    assert_eq!(wait(chat.receive()), Some(Message::Text("and back".into())));
    for side in &call.peers {
        assert_eq!(side.state(), State::Connected);
    }
    assert!(
        call.states
            .iter()
            .flatten()
            .all(|state| !matches!(state, State::Failed | State::Closed))
    );
    set_interfaces(None);
}
