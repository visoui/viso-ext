# viso-screen-capture

[![crates.io](https://img.shields.io/crates/v/viso-screen-capture.svg)](https://crates.io/crates/viso-screen-capture)
[![docs.rs](https://docs.rs/viso-screen-capture/badge.svg)](https://docs.rs/viso-screen-capture)
[![license](https://img.shields.io/crates/l/viso-screen-capture.svg)](#license)

A display or a window as a stream of frames.

`sources` lists what can be captured; `start` captures one, handing
each new frame to a callback on a capture thread as 8-bit BGRA rows, until
the `Capture` is dropped. Over each platform's API: ScreenCaptureKit on
macOS, Windows Graphics Capture on Windows, Xlib on Linux under X11, and
`getDisplayMedia` on the web (where the browser asks the user what to
share, so `sources` answers one source standing for that choice).

```rust
let screens = viso_screen_capture::sources().try_take();
if let Some(Ok(list)) = screens {
    let capture = viso_screen_capture::start(
        &list[0],
        CaptureOptions::default(),
        Box::new(|frame| encode(frame.width, frame.height, frame.pixels)),
    );
}
```

`mock` stands in for the platform in tests: a source painting a moving
pattern at the rate asked.

## Installation

```toml
[dependencies]
viso-screen-capture = "0.2"
```

## License

Licensed under either of [Apache License, Version 2.0](LICENSE-APACHE) or
[MIT license](LICENSE-MIT) at your option.

Unless you explicitly state otherwise, any contribution intentionally submitted
for inclusion in this crate by you, as defined in the Apache-2.0 license, shall
be dual licensed as above, without any additional terms or conditions.
