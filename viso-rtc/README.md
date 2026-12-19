# viso-rtc

[![crates.io](https://img.shields.io/crates/v/viso-rtc.svg)](https://crates.io/crates/viso-rtc)
[![docs.rs](https://docs.rs/viso-rtc/badge.svg)](https://docs.rs/viso-rtc)
[![license](https://img.shields.io/crates/l/viso-rtc.svg)](#license)

Calls for Viso apps over WebRTC: a peer connection to another app, or
to a browser, carrying voice, video and data channels, peer to peer.

The app brings the signaling, a WebSocket of its own server's say, and
passes through it what the call asks: one side's offer to the other,
the other's answer back, and each side's candidates as they are found.
The call then finds a path between the two over the networks each is
on, and secures it with DTLS before anything is carried.

```rust
use viso_rtc::{Delivery, Event, Peer};

let peer = Peer::new(Default::default())?;
let chat = peer.open_channel("chat", Delivery::Ordered)?;
signal.send(peer.create_offer().await?).await?;
peer.accept_answer(&signal.answer().await?).await?;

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

A call carries pictures once a video track is added. With the
`camera` feature the track sends what the camera a `CameraView` plays
captures (in the browser, the camera `getUserMedia` opens for the
call); with `screen`, a display or window shared through
`viso-screen-capture`; else the app pushes pictures itself, NV12 or
BGRA.

```rust
use viso_rtc::{Event, VideoInput};

let camera = peer.add_video(VideoInput::Pictures)?;
let _feed = camera.send_camera();
// ... and among the events:
Event::Video(theirs) => showing = Some(theirs.show_as("far")),
```

```viso
CameraView { facing: CameraFacing::front }   // the preview, and what is sent
Video { url: "live:far"; playing: true }      // the other side
```

`show_as` shows the other side's track in every `Video` view of
`live:<name>` for as long as the returned `Showing` is held, in step
with the call's sound; a view opened first waits for it, and the next
call's track shown under the same name takes its place. The app can
also take each picture itself with `RemoteVideo::frame`.

Pictures go in the best codec the two sides share: AV1, then H.265,
then H.264, then VP8. Each side offers the codecs it decodes, the
better first, and a sender takes the first of the other side's it
encodes: AV1 and H.265 only where the platform has a hardware encoder
for them, H.264 everywhere (Constrained Baseline, Main or High as the
other side prefers), so the two ways may differ. VP8 is only taken in,
decoded in software on every platform, for browsers that send it (a
LiveKit room's web publishers do by default); natively it is never
sent. `Config::video_codecs` narrows or reorders the list;
`Peer::add_video_in` keeps a track to some of it, and
`Peer::add_video_copy` codes a track's pictures again in another, as a
server forwarding tracks asks for those that cannot decode the first.
Coding and decoding are the platform's, in hardware where it has it,
VP8's decoding aside. The path's
estimate (TWCC) is shared among the tracks sent after the voice's
share: a camera's track gives up resolution as it narrows, from 720p
down to 180p, keeping its frame rate, and takes it back once the path
has held more for a few seconds; a screen's keeps its size, for text to
stay sharp, and gives up frames instead, down to 2 a second. A picture
lost is repaired by a keyframe the receiving side asks for (PLI).
Muting a video track sends nothing; the track stays in the call. A
remote track the other side sends no more, or sends another in place
of, is ended (`is_ended`); one sent in its place comes as a new event.

Across the internet a call needs servers: STUN to learn the address
its network shows the world, TURN to relay through where no other side
can reach it, over UDP, TCP or TLS.

```rust
use viso_rtc::{Config, IcePolicy, IceServer, Peer};

let peer = Peer::new(
    Config::new()
        .ice_server(IceServer::new("stun:stun.example.com"))
        .ice_server(
            IceServer::new("turn:turn.example.com")
                .url("turns:turn.example.com:443")
                .credentials("user", "secret"),
        ),
)?;
```

A `turns:` server's certificate is checked as the system checks a
website's. TLS is carried in pure Rust (rustls over Graviola) on aarch64
and x86_64; elsewhere a server's other URLs serve.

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

In the browser the call is the browser's own `RTCPeerConnection`,
behind the same API: the descriptions come a moment later there, which
is why `create_offer`, `accept_offer` and `accept_answer` are async on
every target. The microphone opens through `getUserMedia`, its echo
cancelled; pictures the app pushes are drawn into a canvas the call
sends. The other side's sound plays through an `<audio>` element of
each track's own, so `RemoteAudio::read` hands silence there; its
pictures show in `Video` views through `show_as` as natively, and
`RemoteVideo::frame` reads them back. The browser's codecs go in the
same order, AV1, H.265, H.264, VP8, of those it has (`setCodecPreferences`
on each section), and it sends the first of the other side's it can.

[str0m]: https://github.com/algesten/str0m

## Installation

```toml
[dependencies]
viso-rtc = { version = "0.3", features = ["camera"] }
```

Features: `view` (on by default) shows remote tracks in `Video` views;
`camera` sends the camera's pictures through `viso-camera`, or the
browser's camera on the web; `screen` shares a display or window
through `viso-screen-capture`.

## License

Licensed under either of [Apache License, Version 2.0](LICENSE-APACHE) or
[MIT license](LICENSE-MIT) at your option.

Unless you explicitly state otherwise, any contribution intentionally submitted
for inclusion in this crate by you, as defined in the Apache-2.0 license, shall
be dual licensed as above, without any additional terms or conditions.
