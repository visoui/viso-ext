# viso-open

[![crates.io](https://img.shields.io/crates/v/viso-open.svg)](https://crates.io/crates/viso-open)
[![docs.rs](https://docs.rs/viso-open/badge.svg)](https://docs.rs/viso-open)
[![license](https://img.shields.io/crates/l/viso-open.svg)](#license)

Rust abstractions for opening URIs with the platform's native APIs.

## Platform support

`viso-open` supports:

- **macOS** — `NSWorkspace`
- **iOS** — `UIApplication`
- **Android** — `android/content/Intent`
- **Linux** — `xdg-open`
- **Windows** — `start`

## URI support

The crate can open any URI scheme supported by the operating system, including:

- `http://` and `https://`
- `tel:`
- `mailto:`
- `file://`
- other registered URI schemes

See the [IANA URI scheme registry](https://www.iana.org/assignments/uri-schemes/uri-schemes.xhtml) for a broader list of schemes.

## Examples

Open a URI:

```rust
use viso_open::Uri;

Uri::new("tel:+86 123 456 789")
    .open()
    .expect("failed to open telephone URI");
```

Open a URI and receive a completion callback:

```rust
use viso_open::Uri;

Uri::new("https://www.google.com")
    .open_with_completion(|success| {
        log!("Opened? {success}");
    })
    .expect("failed to open resource");
```

## Installation

```toml
[dependencies]
viso-open = "0.1"
```

## License

Licensed under either of [Apache License, Version 2.0](LICENSE-APACHE) or
[MIT license](LICENSE-MIT) at your option.

Unless you explicitly state otherwise, any contribution intentionally submitted
for inclusion in this crate by you, as defined in the Apache-2.0 license, shall
be dual licensed as above, without any additional terms or conditions.
