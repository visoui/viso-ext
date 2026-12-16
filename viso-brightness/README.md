# viso-brightness

[![crates.io](https://img.shields.io/crates/v/viso-brightness.svg)](https://crates.io/crates/viso-brightness)
[![docs.rs](https://docs.rs/viso-brightness/badge.svg)](https://docs.rs/viso-brightness)
[![license](https://img.shields.io/crates/l/viso-brightness.svg)](#license)

The screen's brightness for Viso apps, on each platform's own API: the
level the system sets, a level of the app's own over it, notice of the
system's changes, and keeping the screen awake.

```rust,no_run
use viso_brightness::Brightness;

async fn show_code() -> viso_brightness::ServiceResult<()> {
    let brightness = Brightness::new();
    println!("the system's level: {}", brightness.system().await?);

    // Full brightness while a code is shown, the system's again after.
    brightness.set_application(1.0).await?;
    brightness.keep_awake(true).await?;
    // …
    brightness.reset_application().await?;
    brightness.keep_awake(false).await?;

    let mut watch = brightness.watch_system();
    while let Some(level) = watch.next().await {
        println!("{level:?}");
    }
    Ok(())
}
```

| Call | Does |
|---|---|
| `system() -> Reply<f32>` | the system's level, `0.0` (darkest) to `1.0` |
| `set_system(level) -> Reply<()>` | sets the system's level, which stays after the app |
| `application() -> Reply<f32>` | the level the app shows at: its own, else the system's |
| `set_application(level) -> Reply<()>` | shows the app at its own level, until reset |
| `reset_application() -> Reply<()>` | lets the system's level show again |
| `watch_system() -> Watch` | the system's level each time it changes, until dropped |
| `keep_awake(on) -> Reply<()>` | keeps the screen from dimming and locking, or lets it |
| `Brightness::mock(&Mock)` | a brightness answering from a scripted mock, for tests |

`Reply<T>` is `viso-common`'s one-shot future, which needs no async runtime:
await it (in a Viso app, `cx.spawn_then`) or poll it with `Reply::try_take`.
A `Watch` holds the newest level, taken through `next().await` or
`try_next()`. Errors are `ServiceError`s: `Unsupported` (no level the
platform reaches), `Denied` (the system's level, without the leave to set
it), `Failed`.

## Platforms

| Platform | System level | App level | Change notice | Kept awake by |
|---|---|---|---|---|
| Android (API 26+) | `Settings.System.SCREEN_BRIGHTNESS`; setting it needs `WRITE_SETTINGS` | the windows' `screenBrightness`, while the app is in front | a `ContentObserver` | `FLAG_KEEP_SCREEN_ON` |
| iOS | `UIScreen.brightness` | set over the level found, taken down while the app is not active | `UIScreenBrightnessDidChangeNotification` | the idle timer |
| macOS | the built-in display, through DisplayServices (private, loaded at run time) | the display's, the level found set back on reset | read once a second | an IOKit assertion |
| Windows | DDC/CI on the primary monitor, else WMI for a built-in panel | as macOS | read once a second | a display power request |
| Linux | `/sys/class/backlight`, set through logind | as macOS | read once a second | the screensaver inhibited, else logind |
| Web | none: `Unsupported` | a black layer over the page dims it | none | a Screen Wake Lock |

On Android, setting the system's level needs the app to declare
`android.permission.WRITE_SETTINGS` in its manifest and the user to allow it
on the system's "Modify system settings" page; without it, `set_system`
answers `Denied`. The app's own level needs nothing.

The desktops have one level per display, so the app's level is the
display's: an app that sets one resets it before it quits. A Mac App Store
app should not use the macOS backend, which reaches a private framework.

To follow the room's light, read it with `viso-sensors`' `watch_light`,
where the platform has the sensor, and set the app's level from it.

## Installation

```toml
[dependencies]
viso-brightness = "0.2"
```

## License

Licensed under either of [Apache License, Version 2.0](LICENSE-APACHE) or
[MIT license](LICENSE-MIT) at your option.

Unless you explicitly state otherwise, any contribution intentionally submitted
for inclusion in this crate by you, as defined in the Apache-2.0 license, shall
be dual licensed as above, without any additional terms or conditions.
