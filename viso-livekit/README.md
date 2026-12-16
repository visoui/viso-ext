# viso-livekit

[![crates.io](https://img.shields.io/crates/v/viso-livekit.svg)](https://crates.io/crates/viso-livekit)
[![docs.rs](https://docs.rs/viso-livekit/badge.svg)](https://docs.rs/viso-livekit)
[![license](https://img.shields.io/crates/l/viso-livekit.svg)](#license)

LiveKit rooms for Viso apps: group calls, voice rooms and live streams
through a [LiveKit] server, the SFU that forwards each participant's
tracks to the others. Where `viso-rtc` calls one other side peer to
peer, a room holds as many as the server does, each sending its tracks
once.

```rust
use viso_livekit::{PublishOptions, RemoteTrack, Room, RoomEvent, RoomOptions};
use viso_rtc::AudioSource;

let room = Room::connect("wss://example.livekit.cloud", &token, RoomOptions::default()).await?;
let mic = room
    .publish_audio(AudioSource::Microphone, PublishOptions::default())
    .await?;

while let Some(event) = room.next_event().await {
    match event {
        RoomEvent::ParticipantJoined(who) => show_joined(&who.identity),
        RoomEvent::TrackSubscribed { track: RemoteTrack::Video(video), .. } => {
            // Shown in a `Video` view named "speaker".
            keep(video.show_as("speaker"));
        }
        RoomEvent::ActiveSpeakers(now) => show_speaking(&now),
        RoomEvent::Data(message) => chat(message.from, message.payload),
        RoomEvent::Disconnected(why) => break,
        _ => {}
    }
}
```

The token is the app server's to give: a JWT naming the room, the
participant and what it may do, signed with the server's API secret.
The `token` feature makes one (`AccessToken`), for tests and tools; an
app shipped to users gets its token from its own server, which keeps the
secret.

The room tells of its participants as they come and go, of the tracks
they publish, mute and take back, of who speaks, and of each
participant's connection quality. Tracks are subscribed to as they are
published, or, with `RoomOptions::auto_subscribe(false)`, as
`Room::set_subscribed` asks. A track subscribed to is a `viso-rtc`
remote track: sound plays on the device as it comes, pictures are
decoded for a view or for the app. `Room::set_video_size` tells the
server the size a video is shown at, for it to send the layer that fits
where the publisher sends several, as browsers do; `set_track_enabled`
pauses a track, the server sending none of it meanwhile.

This side publishes sound from the microphone or samples the app
pushes, and pictures from the camera, a shared screen, or pictures the
app pushes (`publish_video`), coded by the platform's encoder in the
best codec this side sends and the server takes: AV1, then H.265 (on a
hardware encoder only), then H.264. A track in AV1 or H.265 names H.264
as its backup: once a participant that cannot decode it subscribes,
the server asks, and its pictures are coded in H.264 too, each coding
held back while no one takes it. `RoomOptions::video_codecs` narrows
the list, each way.
Data goes to everyone or to the participants named, reliable and in
order or lossy (`DataOptions::lossy`), with a topic.

A connection lost, the signal's or the media's, is resumed on its own:
the room tells `ConnectionState::Reconnecting`, opens the signal again,
looks for a path anew, and goes on as it was, tracks and subscriptions
kept, with `ConnectionState::Connected`. A session that cannot be
resumed is left, `RoomEvent::Disconnected` saying why; the app joins
again.

The client is the crate's own, on `viso-rtc`'s WebRTC stack: LiveKit's
signaling over a `viso-net` WebSocket, and two peer connections to the
server, one this side publishes on and one it subscribes on, driven on
a thread of the room's own. The futures need no async runtime. In the
browser the same client runs on the page: its peer connections are the
browser's, through `viso-rtc`'s web backend, its signal the page's
WebSocket, and it is driven on the page's event loop. Browsers on
LiveKit's web client share the room publishing as they will: in VP8,
their default, decoded here in software on every platform; in H.264
(`videoCodec: "h264"`); in AV1 or H.265 where this device decodes them;
or in AV1 with H.264 as its backup (`backupCodec`, which that client
honours with `dynacast` on).

[LiveKit]: https://livekit.io

## Installation

```toml
[dependencies]
viso-livekit = { version = "0.2", features = ["camera"] }
```

Features: `view` (on by default) shows remote tracks in `Video` views;
`camera` and `screen` publish the camera and shared screens; `token`
makes access tokens.

## License

Licensed under either of [Apache License, Version 2.0](LICENSE-APACHE) or
[MIT license](LICENSE-MIT) at your option.

Unless you explicitly state otherwise, any contribution intentionally submitted
for inclusion in this crate by you, as defined in the Apache-2.0 license, shall
be dual licensed as above, without any additional terms or conditions.
