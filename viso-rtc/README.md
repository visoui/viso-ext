# viso-rtc

[![crates.io](https://img.shields.io/crates/v/viso-rtc.svg)](https://crates.io/crates/viso-rtc)
[![docs.rs](https://docs.rs/viso-rtc/badge.svg)](https://docs.rs/viso-rtc)
[![license](https://img.shields.io/crates/l/viso-rtc.svg)](#license)

Calls for Viso apps over WebRTC: a peer connection to another app, or
to a browser, carrying voice and data channels, peer to peer.

The app brings the signaling, a WebSocket of its own server's say, and
passes through it what the call asks: one side's offer to the other,
the other's answer back, and each side's candidates as they are found.
The call then finds a path between the two over the networks each is
on, and secures it with DTLS before anything is carried.

```rust
use viso_rtc::{Delivery, Event, Peer};

let peer = Peer::new(Default::default())?;
let chat = peer.open_channel("chat", Delivery::Ordered)?;
signal.send(peer.create_offer()?).await?;
peer.accept_answer(&signal.answer().await?)?;

while let Some(event) = peer.next_event().await {
    match event {
        Event::Candidate(candidate) => signal.send(candidate).await?,
        Event::Channel(theirs) => spawn(read(theirs)),
        Event::State(state) => show(state),
        _ => {}
    }
}
chat.send("hello").await?;
```

The other side answers with `accept_offer`, which gives the answer to
send back, and takes the candidates with `add_candidate`. A browser's
`RTCPeerConnection` is such a side as it is: its candidates go to
`add_candidate` as their `candidate` line, and this side's go to its
`addIceCandidate` with `sdpMLineIndex: 0`.

A data channel delivers every message in order (`Delivery::Ordered`),
every message as soon as it arrives (`Unordered`), or each message once,
never sent again (`Unreliable`), for state the next message replaces.
Sending waits for the channel to open and, while more than the call
holds is unsent, for room; a message takes up to 256 KiB, as browsers
do.

A call carries voice once a track is added: the microphone's, or
samples the app pushes.

```rust
use viso_rtc::{AudioSource, Event};

let mic = peer.add_audio(AudioSource::Microphone)?;
// ... and among the events:
Event::Audio(theirs) => show_speaking(theirs.level()),
```

The other side's tracks play on the device as they come, mixed; the
app mutes or softens one, or reads it itself instead. Voice goes as
Opus at 48 kHz, in-band FEC and DTX on, its echo cancelled where the
platform can, and it plays through a jitter buffer of the crate's own:
its delay follows the path's jitter, between 20 and 200 ms, slowing or
quickening speech unnoticed to keep it, a lost packet concealed or
recovered from the next. Over loopback a voice is heard some 60 ms
after it is spoken. The app declares the microphone in its manifest
(`[package.permissions] microphone`); the user is asked as it opens.

The voice's bitrate follows the path: it falls as the other side
reports loss or a queue building, down to 16 kbit/s, and climbs back as
the path clears, up to `Config::max_audio_bitrate` (32 kbit/s unless
set). `Peer::stats` tells how the call is doing, second by second: the
round trip, the loss each way, the bitrates, the jitter buffer's delay,
the path (each end a host, server-reflexive or relayed address) and the
codecs; `Event::Quality` tells when the path fares better or worse,
`Good`, `Poor` or `Bad`, for the call's UI.

Across the internet a call needs servers: STUN to learn the address
its network shows the world, TURN to relay through where no other side
can reach it, over UDP or TCP.

```rust
use viso_rtc::{Config, IcePolicy, IceServer, Peer};

let peer = Peer::new(
    Config::new()
        .ice_server(IceServer::new("stun:stun.example.com"))
        .ice_server(
            IceServer::new("turn:turn.example.com")
                .url("turn:turn.example.com?transport=tcp")
                .credentials("user", "secret"),
        ),
)?;
```

`IcePolicy::Relay` relays everything, so the other side learns no
address of the device's. A call that hears nothing from the other side
for five seconds is `Disconnected`, and `Failed` once `Config::timeout`
passes; the side that offered first asks for an offer restarting ICE
(`Event::NegotiationNeeded`) as the path is lost or the device's
networks change, and the call finds its path again.

The call is the crate's own WebRTC stack ([str0m]) on a network thread
of the crate's own: the futures need no async runtime and wake on
whatever polls them. Its crypto is the system's on Apple platforms and
Windows and pure Rust elsewhere, so the crate builds with no C
toolchain on any target. Dropping the last clone of a `Peer` closes the
call, telling the other side.

[str0m]: https://github.com/algesten/str0m

## Installation

```toml
[dependencies]
viso-rtc = "0.1"
```

## License

Licensed under either of [Apache License, Version 2.0](LICENSE-APACHE) or
[MIT license](LICENSE-MIT) at your option.

Unless you explicitly state otherwise, any contribution intentionally submitted
for inclusion in this crate by you, as defined in the Apache-2.0 license, shall
be dual licensed as above, without any additional terms or conditions.
