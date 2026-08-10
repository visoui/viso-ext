# viso-android-env

[![crates.io](https://img.shields.io/crates/v/viso-android-env.svg)](https://crates.io/crates/viso-android-env)
[![docs.rs](https://docs.rs/viso-android-env/badge.svg)](https://docs.rs/viso-android-env)
[![license](https://img.shields.io/crates/l/viso-android-env.svg)](#license)

Rust access to Android state and native Java objects managed by UI toolkits.

## Usage

This crate is intended for two main use cases:

1. **UI toolkits and applications** that expose or initialize the current Android activity and Java VM / JNI environment.
2. **Platform integration crates** that need access to the current activity and JNI environment from Rust in order to call Android APIs.

The Android context must be initialized during application startup. This can be done either by the UI toolkit, by the application itself, or through a toolkit-specific integration.

## Supported UI toolkits

UI toolkits that use [`ndk-context`] are supported by default and do not require additional Cargo features.

## Other UI toolkits

If your UI toolkit supports [`ndk-context`] but does not initialize it automatically, your application must initialize the Android context explicitly:

```rust
ndk_context::initialize_android_context(...);
```

See [`initialize_android_context()`] for details.

Some UI toolkits perform this initialization automatically, often through [`ndk-glue`].

[`ndk-context`]: https://docs.rs/ndk-context/latest/ndk_context/
[`initialize_android_context()`]: https://docs.rs/ndk-context/latest/ndk_context/fn.initialize_android_context.html
[`ndk-glue`]: https://crates.io/crates/ndk-glue

## Installation

```toml
[dependencies]
viso-android-env = "0.1"
```

## License

Licensed under either of [Apache License, Version 2.0](LICENSE-APACHE) or
[MIT license](LICENSE-MIT) at your option.

Unless you explicitly state otherwise, any contribution intentionally submitted
for inclusion in this crate by you, as defined in the Apache-2.0 license, shall
be dual licensed as above, without any additional terms or conditions.
