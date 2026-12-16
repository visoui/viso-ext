# viso-ext

Platform plugins for [Viso](https://viso.im/): each crate wraps one OS
service — HTTP, the keychain, the camera, location, push, Bluetooth… —
behind one Rust API, on each platform's own implementation. A platform
without the service answers `ServiceError::Unsupported` at run time instead
of failing to build, so one codebase builds for every target.

The plugins are plain Rust crates: they work in any Rust program, and in a
Viso app `viso build`, `viso run` and `viso package` also merge what each
one needs from the OS (manifest entries, Info.plist keys, entitlements,
Java code, a service worker) into the app.

## Crates

Platforms: **mac** macOS · **iOS** · **And** Android · **Win** Windows ·
**Lin** Linux and the BSDs · **Web** the browser.

### Network and data

| Crate | What it does | Platforms |
|---|---|---|
| [`viso-net`](viso-net) | HTTP, WebSocket and WebTransport client: base URL, interceptors, retries, JSON and ASUN bodies, multipart uploads, streamed downloads, cancellation, mocks | mac · iOS · And · Win · Lin · Web |
| [`viso-rtc`](viso-rtc) | Calls over WebRTC: peer connections and data channels, to other apps and browsers | mac · iOS · And · Win · Lin |
| [`viso-secure-storage`](viso-secure-storage) | Small secrets in the OS credential store, scoped to the app | mac · iOS · And · Win · Lin |
| [`viso-connectivity`](viso-connectivity) | Current connection types and a watch for changes | mac · iOS · And · Win · Lin · Web |
| [`viso-network`](viso-network) | The Wi-Fi network's name, BSSID, addresses, subnet mask and gateway | mac · iOS · And · Win · Lin |
| [`viso-dir`](viso-dir) | Standard directories: config, cache, data, documents, downloads… | mac · iOS · And · Win · Lin |
| [`viso-background`](viso-background) | Background tasks the OS runs while the app is suspended or closed | iOS · And · mac · Web |
| [`viso-push`](viso-push) | Push notifications over APNs, FCM and Web Push | mac · iOS · And · Web |
| [`viso-iap`](viso-iap) | In-app purchases: products, purchases, transactions, restores and subscription status, the proof handed to the app's server (StoreKit 2, Play Billing) | mac · iOS · And |
| [`viso-calendar`](viso-calendar) | The user's calendars and reminders: read, add, change and remove events (repeating ones too) and reminders (EventKit, CalendarContract) | mac · iOS · And |
| [`viso-sqlite`](viso-sqlite) | A local SQLite database: one connection per file on a thread of its own, migrations by `user_version`, typed rows, transactions (rusqlite) | mac · iOS · And · Win · Lin |

### Media and devices

| Crate | What it does | Platforms |
|---|---|---|
| [`viso-camera`](viso-camera) | The camera provider behind Viso's `CameraView` | mac · iOS · And · Win · Lin · Web |
| [`viso-scanner`](viso-scanner) | Barcodes and QR codes read from the camera or an image: format, text, corners; a `CodeScanner` with a viewfinder and outlines (Vision, rxing) | mac · iOS · And · Win · Lin · Web |
| [`viso-audio`](viso-audio) | Audio devices, realtime streams, a mixer for sounds and music, recording | mac · iOS · And · Win · Lin · Web |
| [`viso-ble`](viso-ble) | Bluetooth Low Energy central: scan, connect, GATT | mac · iOS · And · Win · Lin |
| [`viso-geolocator`](viso-geolocator) | A position fix, a watch that follows the device, permission | mac · iOS · And · Win · Lin · Web |
| [`viso-sensors`](viso-sensors) | Accelerometer, gyroscope, magnetometer, barometer, ambient light | iOS · And · Win · Lin |
| [`viso-battery`](viso-battery) | Battery level, charging state, power-save mode | mac · iOS · And · Win · Lin |
| [`viso-brightness`](viso-brightness) | Screen brightness and keeping the screen awake | mac · iOS · And · Win · Lin · Web |
| [`viso-device`](viso-device) | Device and OS information | mac · iOS · And · Win · Lin |
| [`viso-video`](viso-video) | Frame-accurate video decoding, hardware H.264/HEVC encoding | mac · iOS · And · Win · Lin |
| [`viso-screen-capture`](viso-screen-capture) | A display or a window as a stream of frames | mac · Win · Lin (X11) · Web |
| [`viso-midi`](viso-midi) | MIDI ports: list, open, receive and send | mac · iOS · Win · Lin |
| [`viso-xr-remote`](viso-xr-remote) | Remote rendering to an XR headset | desktop host · Lin / And headset |

### System UI

| Crate | What it does | Platforms |
|---|---|---|
| [`viso-share`](viso-share) | The system share sheet | mac · iOS · And · Win · Lin · Web |
| [`viso-file-picker`](viso-file-picker) | Native open and save dialogs, photo and video pickers | mac · iOS · And · Win · Lin · Web |
| [`viso-local-notification`](viso-local-notification) | Local notifications and their permission | mac · iOS · And · Win · Lin · Web |
| [`viso-home-widget`](viso-home-widget) | Home-screen widgets and Live Activities: what the app's widget shows and when, something under way on the Lock Screen and in the Dynamic Island (WidgetKit, ActivityKit, app widgets) | iOS · And |
| [`viso-auth`](viso-auth) | Biometric checks: Touch ID, Face ID, Windows Hello, BiometricPrompt, fprintd, WebAuthn | mac · iOS · And · Win · Lin · Web |
| [`viso-auth-web`](viso-auth-web) | OAuth and SSO through a system browser session | iOS |
| [`viso-open`](viso-open) | Open a URI in the app that handles it | mac · iOS · And · Win · Lin |
| [`viso-print`](viso-print) | Print a PDF through the OS print dialog | mac · iOS · And · Win · Lin · Web |
| [`viso-pty`](viso-pty) | A pseudo-terminal and the child process on it | mac · And · Win · Lin |

### App lifecycle

| Crate | What it does | Platforms |
|---|---|---|
| [`viso-crash`](viso-crash) | Crash reports: panics, native crashes as minidumps, uncaught Objective-C and Java exceptions, ANRs and hangs, sent at the next launch | mac · iOS · And · Win · Lin |
| [`viso-updater`](viso-updater) | Self-updates for desktop apps from a signed feed | mac · Win · Lin |
| [`viso-hotkey`](viso-hotkey) | Global hotkeys the app hears whatever program has the keyboard | mac · Win · Lin |

### Maps

| Crate | What it does | Platforms |
|---|---|---|
| [`viso-tiles`](viso-tiles) | Map tiles from PMTiles and MBTiles archives, XYZ servers with a disk cache, offline regions | all |
| [`viso-map-nav`](viso-map-nav) | Offline place search, routing, turn-by-turn navigation, elevation | all (pure Rust) |
| [`viso-map-build`](viso-map-build) | A command that builds tiles, a search index and a routing graph from OpenStreetMap | desktop |

`viso-common` holds the types the plugins share (`Reply`, `ServiceError`,
`PermissionState`, `FileLocation`), and `viso-android-env` hands them the
Java VM and the current Activity on Android; Viso's Android backend sets it
up, so you rarely depend on either directly.

## Using a plugin in a Viso app

Add it to the app's `Cargo.toml`:

```toml
[dependencies]
viso-net = { version = "0.2", features = ["json"] }
viso-secure-storage = "0.2"
```

Name why the app asks for what the OS guards, under
`[package.permissions]` in `Viso.toml`; the plugin carries the rest:

```toml
[package.permissions]
camera = "Scans receipts into notes"
location = "Tags a note with where you wrote it"
```

Then expose what your views need as a small native library and call it
from `.vs`:

```rust
use viso::native::{NativeLibrary, native};
use viso_share::ShareSheet;

pub static NATIVES: &[&NativeLibrary] = &[&APP];

static APP: NativeLibrary = NativeLibrary {
    path: "app",
    version: 1,
    functions: &[native!(action "share_link" |_cx, url: String| -> () {
        let _ = ShareSheet::new().set_title("Share").add_url(url).share();
        Ok(())
    })],
    types: &[],
    traits: &[],
    derives: &[],
    widgets: &[],
    session: None,
};
```

The [plugin guide](https://viso.im/ecosystem/extensions) walks through
each plugin with `.vs` examples, and the
[plugin tutorial](https://viso.im/tutorials/plugins) builds a small app on
three of them, step by step.

## Conventions

- **`Reply`**: every asynchronous call returns a one-shot future that needs
  no async runtime; dropping it cancels the request.
- **`ServiceError`**: `Cancelled`, `Denied`, `Disabled`, `TimedOut`,
  `Unsupported`, `Failed(reason)`, the same on every platform.
- **Mocks**: most plugins have a `mock` that answers from a script, for
  headless tests of permission flows and error paths.
- **Threads**: the OS answers on its own thread, and `watch_*` callbacks run
  on a background thread; a call from the UI thread never blocks it.

## Building

The crates build with stable Rust (edition 2024). An Android build compiles
each plugin's Java half with the JDK's `javac` and the SDK's `d8`, so it
needs `ANDROID_HOME` (or `ANDROID_SDK_ROOT`) pointing at an SDK with a
platform and build tools; `viso` sets this up for the apps it builds.

`viso-camera`, `viso-scanner`, `viso-video` and `viso-xr-remote` build on
Viso's own crates (`viso-media`, `viso-image`, `viso-xr`, `viso-render`,
…). In this workspace they come from a [Viso](https://github.com/visoui/viso)
checkout beside it (`../viso`); a published crate depends on their
crates.io versions instead.

## License

Licensed under either of [Apache License, Version 2.0](LICENSE-APACHE) or
[MIT license](LICENSE-MIT) at your option.

Unless you explicitly state otherwise, any contribution intentionally
submitted for inclusion in this work by you, as defined in the Apache-2.0
license, shall be dual licensed as above, without any additional terms or
conditions.
