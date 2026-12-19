# viso-print

[![crates.io](https://img.shields.io/crates/v/viso-print.svg)](https://crates.io/crates/viso-print)
[![docs.rs](https://docs.rs/viso-print/badge.svg)](https://docs.rs/viso-print)
[![license](https://img.shields.io/crates/l/viso-print.svg)](#license)

Print a PDF document through the operating system's own print dialog. The
crate takes the document's bytes, however they were made, and hands them to
the platform's print system.

```rust
let pdf: Vec<u8> = std::fs::read("invoice.pdf")?;
if viso_print::is_supported() {
    match viso_print::PrintJob::new(pdf).title("Invoice").print().await {
        Ok(()) => println!("sent to the printer"),
        Err(viso_print::ServiceError::Cancelled) => println!("cancelled"),
        Err(e) => println!("could not print: {e}"),
    }
}
```

`print` hands back a `Reply` at once, a future that needs no runtime;
without an executor, take the answer through `Reply::try_take`. It answers
`Ok(())` once the document was handed to the print system, `Cancelled` when
the user dismissed the dialog, `Unsupported` where there is no print system
to reach, and `Failed` for bytes that are not a PDF or an error the OS
reported.

| Platform | Through | `Ok` means |
|---|---|---|
| macOS | PDFKit's `printOperationForPrintInfo:scalingMode:autoRotate:`, as a sheet on the key window, else app-modal | the job was spooled, or saved by "Save as PDF"; AppKit reports a failed job like a cancelled one |
| iOS | `UIPrintInteractionController` with the PDF as its printing item; anchored on the key window on iPad | the user tapped Print |
| Android 8+ | `PrintManager.print` with the crate's `PrintDocumentAdapter` | the job was queued, or the "Save as PDF" service took it, once the print UI closed |
| Windows 10+ | `PrintDlgEx`, then `Windows.Data.Pdf` pages drawn as vectors through Direct2D's `ID2D1PrintControl`, with the dialog's settings as the print ticket | the spooler accepted every page |
| Linux | the XDG desktop portal's `Print` (`PreparePrint`, then `Print`) | the portal accepted the job |
| Web | a hidden frame showing the document, and the browser's print dialog over it | the dialog was asked for; browsers do not tell whether the user printed |

The document is scaled to the paper by the system where it does so (macOS
scales pages down to fit and turns them to the paper's orientation); the
dialog offers copies, page ranges and paper as each platform does.

## What the app needs

- **Android**: nothing in the manifest. The crate's Java is embedded and
  loaded from memory, so the app's `minSdk` must be at least 26; the
  activity comes from `viso-android-env`, which Viso sets.
- **Linux**: a running `xdg-desktop-portal` with a backend that implements
  printing (GTK, GNOME, KDE). Without one `is_supported` is `false` and
  printing is `Unsupported`.
- **Web**: printing a PDF in a frame needs a browser that shows PDFs
  inline (Chrome, Edge, Firefox). Safari and browsers set to download PDFs
  print nothing useful.

## Threads

AppKit and UIKit show their dialogs on the main thread: a job printed from
another thread is posted to the main queue. On macOS without a key window
the panel is app-modal, so `print` called on the main thread returns only
once the user closed it. On Windows and Linux the dialog runs on a thread of
its own and `print` returns at once.

## Example

`cargo run -p viso-print --example print [file.pdf]` prints the file, or a
generated page, and reports the answer. On macOS `--window` opens a window
first so the dialog is a sheet on it.

## Installation

```toml
[dependencies]
viso-print = "0.3"
```

## License

Licensed under either of [Apache License, Version 2.0](LICENSE-APACHE) or
[MIT license](LICENSE-MIT) at your option.

Unless you explicitly state otherwise, any contribution intentionally submitted
for inclusion in this crate by you, as defined in the Apache-2.0 license, shall
be dual licensed as above, without any additional terms or conditions.
