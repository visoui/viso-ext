# viso-file-picker

[![crates.io](https://img.shields.io/crates/v/viso-file-picker.svg)](https://crates.io/crates/viso-file-picker)
[![docs.rs](https://docs.rs/viso-file-picker/badge.svg)](https://docs.rs/viso-file-picker)
[![license](https://img.shields.io/crates/l/viso-file-picker.svg)](#license)

Native file and media pickers, each on the OS's own API.

A `FileDialog` collects what the dialog shows; each pick or save returns a
`viso_common::Reply` at once, which the OS answers once the user is done. A
reply is a future any executor can await, and code without one takes the
answer through `Reply::try_take`. Every answer is a `ServiceResult`:
dismissing a dialog is `ServiceError::Cancelled`, a platform without the
dialog `Unsupported`, an OS error `Failed`.

## Platforms

- macOS: `NSOpenPanel` and `NSSavePanel`.
- Windows: the common item dialogs (`IFileOpenDialog`, `IFileSaveDialog`),
  each on a thread of its own, owned by the active window.
- Linux and the BSDs: the XDG desktop portal's `FileChooser` on the session
  bus, behind the default `desktop` feature. Without it, or without a portal,
  dialogs are unsupported.
- iOS: `UIDocumentPickerViewController`; media through
  `PHPickerViewController` (the document picker before iOS 14).
- Android: the storage access framework's document pickers
  (`ACTION_OPEN_DOCUMENT`, `ACTION_CREATE_DOCUMENT`); media through the system
  Photo Picker where the device has it, else the document picker. The crate
  carries its own Java class, loaded at run time; the VM and the activity come
  from the app's framework through `viso-android-env`. In Viso's own activity
  the picker's result comes through the activity's result receivers; any other
  activity gets a headless fragment, which does not survive the process being
  killed while the picker is open. **Minimum API 26.**
- Web: a file `<input>` and a download link. Browsers show the chooser only
  during a user activation, so pick from the handler of the click or key that
  asked for it.

AppKit and UIKit show their panels on the main thread; a dialog asked for on
another thread is posted to the main queue.

## Permissions

No pick asks for a permission. The system pickers run outside the app and
hand it only what the user picked: `PHPickerViewController` needs no photo
library access, Android's Photo Picker and document pickers no storage or
media permission, and a file `<input>` none either. An app that only picks
needs no `NSPhotoLibraryUsageDescription` in its `Info.plist` and no
`READ_MEDIA_IMAGES` / `READ_MEDIA_VIDEO` in its manifest.

## Picking

```rust
use viso_file_picker::{FileDialog, ServiceResult};

async fn open_note() -> ServiceResult<()> {
    let file = FileDialog::new()
        .set_title("Open a note")
        .add_filter("Text", &["txt", "md"])
        .pick_file()
        .await?;
    println!("{}: {} bytes at {:?}", file.name, file.contents.len(), file.location);
    Ok(())
}
```

A `PickedFile` carries the file's `name`, its bytes in `contents` (always read
in full: mobile and web pickers grant the contents rather than a path), and its
`location` where the OS has one: a path on the desktop, a `content://` URI on
Android, none on iOS and the web.

`pick_files` lets the user pick several. `pick_image`, `pick_video`,
`pick_image_or_video` and `pick_media(MediaKind)` show the platform's media
picker; on the desktop they show a file dialog filtered by
`DEFAULT_IMAGE_EXTENSIONS` and `DEFAULT_VIDEO_EXTENSIONS`, unless the dialog
has filters of its own. The mobile media pickers ignore filters.

## Saving

```rust
use viso_file_picker::{FileDialog, ServiceResult};

async fn save_report(pdf: Vec<u8>) -> ServiceResult<()> {
    let saved = FileDialog::new()
        .set_file_name("report.pdf")
        .set_mime_type("application/pdf")
        .save_data(pdf)
        .await?;
    println!("saved to {saved:?}");
    Ok(())
}
```

The answer is where the data went: a path on the desktop and iOS (which
exports a temporary copy through the document picker), a `content://` URI on
Android, none on the web, where the browser downloads the file.

## Options

| Option | Honored on |
| --- | --- |
| `add_filter`, `set_filters` | everywhere but the mobile media pickers |
| `set_mime_type` | open: Apple, Linux, Android, web; save: Android, web |
| `set_title` | macOS, Windows, Linux |
| `set_directory` | macOS, Windows, Linux, iOS |
| `set_start_location` | macOS, Windows, Linux, Android |
| `set_file_name` | save dialogs everywhere |

## Testing

`Mock::install()` answers the dialogs of the current thread from a script and
records each one, for headless tests of code that picks or saves files.

## Installation

```toml
[dependencies]
viso-file-picker = "0.1"
```

## License

Licensed under either of [Apache License, Version 2.0](LICENSE-APACHE) or
[MIT license](LICENSE-MIT) at your option.

Unless you explicitly state otherwise, any contribution intentionally submitted
for inclusion in this crate by you, as defined in the Apache-2.0 license, shall
be dual licensed as above, without any additional terms or conditions.
