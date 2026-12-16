# viso-midi

[![crates.io](https://img.shields.io/crates/v/viso-midi.svg)](https://crates.io/crates/viso-midi)
[![docs.rs](https://docs.rs/viso-midi/badge.svg)](https://docs.rs/viso-midi)
[![license](https://img.shields.io/crates/l/viso-midi.svg)](#license)

MIDI ports on the platform's own MIDI service.

`inputs` and `outputs` list the ports; `open_input` calls a handler
with each message a port receives (on the service's own thread, with a
timestamp in nanoseconds of the monotonic clock where the service gives
one) until the returned `Input` is dropped; `open_output` gives an
`Output` that sends messages. Messages are whole: a channel message, a
system message, or a system-exclusive message from `F0` to `F7`.

* **macOS, iOS**: CoreMIDI — a client, an input port connected to the
  source, an output port sending to the destination.
* **Linux**: the ALSA raw MIDI devices (`/dev/snd/midiC*D*`), named from
  `/proc/asound`; a reader thread for an input.
* **Windows**: the multimedia MIDI API (`midiIn*`, `midiOut*`), short
  messages and system exclusive through long buffers.
* Elsewhere every list is empty and every open fails.

`Loopback` is a pair of ports in memory, an output whose messages arrive
at its input, for tests.

## Installation

```toml
[dependencies]
viso-midi = "0.2"
```

## License

Licensed under either of [Apache License, Version 2.0](LICENSE-APACHE) or
[MIT license](LICENSE-MIT) at your option.

Unless you explicitly state otherwise, any contribution intentionally submitted
for inclusion in this crate by you, as defined in the Apache-2.0 license, shall
be dual licensed as above, without any additional terms or conditions.
