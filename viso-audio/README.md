# viso-audio

[![crates.io](https://img.shields.io/crates/v/viso-audio.svg)](https://crates.io/crates/viso-audio)
[![docs.rs](https://docs.rs/viso-audio/badge.svg)](https://docs.rs/viso-audio)
[![license](https://img.shields.io/crates/l/viso-audio.svg)](#license)

Sound for Viso apps.

The devices the platform has, and streams to and from them: an output
stream asks the app for each block of samples it is about to play, an
input stream hands the app each block it captured. Both run on the
platform's realtime audio thread, in interleaved `f32` samples at the
device's rate, through CoreAudio's I/O units on macOS and iOS, AAudio on
Android, WASAPI on Windows, the PulseAudio protocol (PulseAudio or
PipeWire) on Linux and the BSDs, and Web Audio in the browser, where the
callbacks run on the page's thread.

```rust
let mut phase = 0.0f32;
let stream = viso_audio::play(&viso_audio::Config::default(), move |frames| {
    let step = 440.0 * std::f32::consts::TAU / frames.sample_rate as f32;
    for frame in frames.samples.chunks_mut(usize::from(frames.channels)) {
        frame.fill(phase.sin() * 0.2);
        phase = (phase + step) % std::f32::consts::TAU;
    }
})?;
```

A stream plays until dropped. One opened on no particular device follows
the default as the user changes it; one opened on a device stops when
that device goes, reporting `Error::DeviceLost`. The block callbacks
run where the platform calls them, against a deadline: they must not
block, lock or allocate. `watch_devices` calls its closure on a
background thread.

Sounds held in memory (`Sound`) play as voices of a `Mixer`, which
mixes them into one output stream: as many at once as `VOICES`, each
at its own volume, pan and speed, looping or not, paused and sought.
Music plays through it too, from a file's bytes decoded a little ahead
as it plays (`Mixer::play_encoded`), so it never sits decoded whole.

What an input captures records to a file or to memory (`record`), as
WAV or AAC (`Encoding`), encoded on a thread of its own so the input
never waits on the disk; decoding and encoding go through the
platform's codecs.

What the app's sound is (`Session`) tells the platform how it mixes
with other apps' and what silences it; the crate sets the platform's
session up as the first stream opens and gives it up as the last one
closes. When a call or another app takes the sound, every stream is held
until it is given back (`watch_session`).

A call's sound goes through a route (`routes`, `set_route`,
`watch_routes`): the earpiece, the speaker, a wired or Bluetooth headset,
which phones choose among for `Session::Call`; elsewhere the system's
default devices serve. Where the system's call integration owns the
session (CallKit, through `viso-call`), the session is handed to it
(`hand_session_to_system`): streams wait, held, until the system activates
it.

Capturing needs the user's leave: the app's package names why it
records (`[package.permissions] microphone` in `Viso.toml`), which the
OS shows when it asks. `permission` tells where it stands and
`request_permission` asks ahead of capturing, each a `Reply` that
needs no async runtime: macOS and iOS ask through `AVCaptureDevice`,
Android for `RECORD_AUDIO` through the app's activity, the web through
`getUserMedia` (the Permissions API telling where it stands); Windows
answers from the microphone's privacy setting, and Linux never asks.

## Installation

```toml
[dependencies]
viso-audio = "0.1"
```

## License

Licensed under either of [Apache License, Version 2.0](LICENSE-APACHE) or
[MIT license](LICENSE-MIT) at your option.

Unless you explicitly state otherwise, any contribution intentionally submitted
for inclusion in this crate by you, as defined in the Apache-2.0 license, shall
be dual licensed as above, without any additional terms or conditions.
