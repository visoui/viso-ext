# viso-scanner

[![crates.io](https://img.shields.io/crates/v/viso-scanner.svg)](https://crates.io/crates/viso-scanner)
[![docs.rs](https://docs.rs/viso-scanner/badge.svg)](https://docs.rs/viso-scanner)
[![license](https://img.shields.io/crates/l/viso-scanner.svg)](#license)

Barcodes and QR codes for Viso apps, read from the camera's pictures as
they are captured or from an image. Each code comes with its format, its
text and its four corners in the picture. Apple's systems read with Vision.
Android, Windows, Linux and the web read with rxing, a pure-Rust port of
ZXing, so no Play services or ML Kit are needed.

```rust
use viso_scanner::{Format, Options, Scanner};

// While a `CameraView` shows the camera:
let mut scanner = Scanner::start(Options::new().formats(&[Format::Qr, Format::Ean13]));
loop {
    let scan = scanner.next().await;
    if let Some(code) = scan.codes.first() {
        println!("{} {}", code.format.as_str(), code.text);
        break;
    }
}
```

The scanner reads the pictures of the cameras that are open and playing,
as a `CameraView` shows them, through `viso-camera`'s taps. It opens no
camera itself. A picture is read on a thread of its own, so the capture
never waits on it. A picture that arrives while another is being read is
skipped, so the scans keep pace with the camera however slow the reading.
`next` answers the newest scan, and `try_next` polls for it.

`read` reads a picture already in memory (luma, BGRA or RGBA rows), on the
calling thread. `read_image` reads an image file's bytes (PNG, JPEG and the
other formats the platform decodes) on a thread of its own, and answers a
`Reply` that any executor awaits. A picture held in memory, such as a
video's frame, can also be handed in with `Scanner::offer`.

## In `.vs`

With the `dsl` feature, views use `CodeScanner` and need no Rust of the
app's own:

```toml
[dependencies]
viso-scanner = { version = "0.2", features = ["dsl"] }
```

```vs
export component Scan {
    state found = "Point the camera at a code"
    state scanning = true

    view {
        Column {
            CodeScanner {
                formats: ["qr", "ean_13"]
                playing: scanning
                width: 320dp
                height: 320dp
                on scanned(code) {
                    found = "{code.format}: {code.text}"
                    scanning = false
                }
            }
            Text(found)
            Button("Scan again") {
                on click { scanning = true }
            }
        }
    }
}
```

`CodeScanner` shows the camera covering its box, the back camera unless
`facing` says otherwise. Over it are a viewfinder (unless
`viewfinder: false`) and an outline round each code of its `formats` (every
format when none is listed) inside the viewfinder.

`scanned` reports each code as it comes into view. A code is reported once,
and again only after it has been out of view for a second. `playing: false`
releases the camera, and the scanning stops with it. `mirror` works as on a
`CameraView`.

`import viso::scanner::{scan_file}` reads the codes in an image file:
`await scan_file(path, ["qr"])`.

## Formats

`Format` names them as `.vs` does:

| Format | Name |
|---|---|
| QR | `qr` |
| Micro QR | `micro_qr` |
| Data Matrix | `data_matrix` |
| Aztec | `aztec` |
| PDF417 | `pdf417` |
| EAN-13 | `ean_13` |
| EAN-8 | `ean_8` |
| UPC-A | `upc_a` |
| UPC-E | `upc_e` |
| Code 128 | `code_128` |
| Code 39 | `code_39` |
| Code 93 | `code_93` |
| Codabar | `codabar` |
| ITF, ITF-14 | `itf` |
| GS1 DataBar | `databar` |
| GS1 DataBar Expanded | `databar_expanded` |

Naming only the formats the app wants makes reading faster. A UPC-A comes
as `upc_a`, its twelve digits, on every platform.

A code's corners run clockwise from its own top left where its format marks
one (a QR code's finder patterns). A barcode's start at its first bar, at
the top.

## Platforms

| Platform | Reader |
|---|---|
| macOS, iOS, tvOS, visionOS | Vision (`VNDetectBarcodesRequest`) |
| Android, Windows, Linux, the BSDs | rxing, on a thread of its own |
| Web | rxing, on the page's thread, five pictures a second, at most 800 texels across |

- The camera comes from `viso-camera`, installed as the app starts.
  `Viso.toml` gives the reason the app uses it
  (`[package.permissions] camera`), as for any `CameraView`.
- Vision reads Codabar, DataBar and Micro QR from macOS 12 and iOS 15. It
  also reads the limited DataBar and the micro PDF417, which rxing does not.
- On the web, the camera's pictures are read back from the page, so the
  scanner reads them on the page's thread, a few times a second.

## Installation

```toml
[dependencies]
viso-scanner = "0.2"
```

## License

Licensed under either of [Apache License, Version 2.0](LICENSE-APACHE) or
[MIT license](LICENSE-MIT) at your option.

Unless you explicitly state otherwise, any contribution intentionally submitted
for inclusion in this crate by you, as defined in the Apache-2.0 license, shall
be dual licensed as above, without any additional terms or conditions.
