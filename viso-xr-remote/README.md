# viso-xr-remote

[![crates.io](https://img.shields.io/crates/v/viso-xr-remote.svg)](https://crates.io/crates/viso-xr-remote)
[![docs.rs](https://docs.rs/viso-xr-remote/badge.svg)](https://docs.rs/viso-xr-remote)
[![license](https://img.shields.io/crates/l/viso-xr-remote.svg)](#license)

A headset shown frames a desktop draws.

The headset runs a [`RemoteClient`]: each frame it sends where its head
and eyes will be when the frame is shown and what the user holds
(`Tracking`), and takes back the frames drawn for it, decoded in
hardware (`RemoteClient::poll`). The desktop runs a [`RemoteHost`]:
it draws both eyes side by side with the cameras of the latest tracking
(`eye_cameras`) and hands the picture to `HostSession::send`, which
codes it (H.264 or HEVC, realtime, through `viso-video`) and sends it
back naming the tracking it was drawn for.

Where the headset shows it through OpenXR (Linux and Android), a
`Presenter` draws each picture into the eyes and hands the compositor
the views it was drawn at, so the compositor reprojects it to where the
eyes are by the time it is shown: the link's latency is seen only as
the time the picture's content lags, not as the world swimming.

The link is one TCP connection: a frame is skipped, never queued late,
while the link has not taken the ones before it, and a headset that
loses its picture asks for a keyframe.

```rust
// The desktop.
let host = RemoteHost::bind("0.0.0.0:7350")?;
let mut session = host.accept(HostOptions::default())?;
let mut seen = None;
loop {
    let Some(t) = session.wait_tracking(seen, Duration::from_millis(100))? else { continue };
    seen = Some(t.seq);
    let cameras = eye_cameras(&t, 0.05);
    let bgra = draw_side_by_side(cameras, session.config().width, session.config().height);
    session.send(Picture::Bgra { data: &bgra, stride: session.config().width as usize * 4 }, &t)?;
}
```

## Installation

```toml
[dependencies]
viso-xr-remote = "0.2"
```

## License

Licensed under either of [Apache License, Version 2.0](LICENSE-APACHE) or
[MIT license](LICENSE-MIT) at your option.

Unless you explicitly state otherwise, any contribution intentionally submitted
for inclusion in this crate by you, as defined in the Apache-2.0 license, shall
be dual licensed as above, without any additional terms or conditions.
