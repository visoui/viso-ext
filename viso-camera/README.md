# viso-camera

[![crates.io](https://img.shields.io/crates/v/viso-camera.svg)](https://crates.io/crates/viso-camera)
[![docs.rs](https://docs.rs/viso-camera/badge.svg)](https://docs.rs/viso-camera)
[![license](https://img.shields.io/crates/l/viso-camera.svg)](#license)

Cameras for Viso apps.

The framework shows a camera as a live video — the `CameraView` widget
and DSL node, `VideoSource::Camera`, `viso::cameras()` — and asks the
provider installed for its pictures. This crate is that provider, over
each platform's capture API: `AVCaptureSession` on macOS and iOS, Camera2
on Android, a Media Foundation source reader on Windows, GStreamer's
device providers on Linux and the BSDs, `getUserMedia` on the web. Its pictures reach the GPU in the memory they were captured
into.

Call `install` once, before the app runs:

```rust
fn main() {
    viso_camera::install();
    viso::run::<App>();
}
```

The app's package names why it captures (`[package.permissions] camera`
in `Viso.toml`), which the OS shows when it asks the user.

## Installation

```toml
[dependencies]
viso-camera = "0.1"
```

## License

Licensed under either of [Apache License, Version 2.0](LICENSE-APACHE) or
[MIT license](LICENSE-MIT) at your option.

Unless you explicitly state otherwise, any contribution intentionally submitted
for inclusion in this crate by you, as defined in the Apache-2.0 license, shall
be dual licensed as above, without any additional terms or conditions.
