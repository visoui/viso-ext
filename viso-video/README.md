# viso-video

[![crates.io](https://img.shields.io/crates/v/viso-video.svg)](https://crates.io/crates/viso-video)
[![docs.rs](https://docs.rs/viso-video/badge.svg)](https://docs.rs/viso-video)
[![license](https://img.shields.io/crates/l/viso-video.svg)](#license)

Video files decoded frame by frame, exactly.

A `VideoDecoder` opens a file and hands out its pictures one at a time,
in presentation order, as 4:2:0 Y′CbCr planes ([`Nv12`]: 8-bit NV12, or
P010 when the stream is 10-bit), with their presentation time. A
`seek` lands on the very frame asked for, by time or
by index: the decoder starts at the sync frame before it and drops the
pictures up to it. Decoding is the platform's own, in hardware where it
has one: AVAssetReader over VideoToolbox on macOS and iOS, GStreamer
(opened at run time) on Linux, Media Foundation's source reader on
Windows, the NDK's `AMediaExtractor` and `AMediaCodec` on Android.

```rust
let mut video = viso_video::VideoDecoder::open("clip.mp4")?;
video.seek(Seek::Frame(37))?;
while let Some(frame) = video.next_frame()? {
    upload(frame.pts, &frame.picture);
}
```

A `VideoEncoder` writes pictures into an MP4 file as H.264 or HEVC
(10-bit HEVC for HDR), and a `StreamEncoder` hands them out as
`Packet`s for a stream sent as it is made, both through the platform's
encoder: VideoToolbox on macOS and iOS, GStreamer on Linux,
`AMediaCodec` on Android, a Media Foundation transform on Windows.
Pictures are never reordered, so each packet leaves as its picture is
coded. A `StreamDecoder` is the receiving end: the packets decoded as
they come, each picture handed out as soon as it is. Streams go in
H.264, HEVC or AV1, where the platform has a coder for it; VP8 streams
(as browsers send them) are decoded too, in software on every
platform, by the pure-Rust `vp8-decoder` crate, and never encoded;
`viso_video::support(codec)` tells which this device encodes and
decodes, and whether in hardware, for a call to pick the codecs it
offers.

A live stream's bitrate and frame rate change as it runs
(`StreamEncoder::set_bitrate`, `StreamEncoder::set_frame_rate`), as
a call's congestion control asks. A receiver putting the stream back
together off the network makes a packet of each Annex B access unit
(`Packet::from_annex_b`), of each AV1 temporal unit
(`Packet::from_obus`), or of each VP8 frame (`Packet::from_vp8`), and
learns the stream from the parameter sets, the sequence header, or the
size its keyframes bring (`ParameterSets::from_annex_b`,
`ParameterSets::from_obus`, `ParameterSets::from_vp8`,
`StreamFormat::from_parameter_sets`).

```rust
let config = EncoderConfig::new(1920, 1080, 60.0).realtime(true);
let mut stream = viso_video::StreamEncoder::new(config)?;
stream.push(Picture::Nv12(picture), pts)?;
while let Some(packet) = stream.wait_packet(Duration::from_millis(30))? {
    send(packet.annex_b(&stream.parameter_sets().unwrap()));
}
```

`mock` stands in for a file in headless tests: a decoder of synthetic
pictures, and the pattern they carry, which stamps each picture's index
into blocks that survive lossy coding (`mock::counter`).

## Installation

```toml
[dependencies]
viso-video = "0.3"
```

## License

Licensed under either of [Apache License, Version 2.0](LICENSE-APACHE) or
[MIT license](LICENSE-MIT) at your option.

Unless you explicitly state otherwise, any contribution intentionally submitted
for inclusion in this crate by you, as defined in the Apache-2.0 license, shall
be dual licensed as above, without any additional terms or conditions.
