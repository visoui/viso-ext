# viso-geolocator

[![crates.io](https://img.shields.io/crates/v/viso-geolocator.svg)](https://crates.io/crates/viso-geolocator)
[![docs.rs](https://docs.rs/viso-geolocator/badge.svg)](https://docs.rs/viso-geolocator)
[![license](https://img.shields.io/crates/l/viso-geolocator.svg)](#license)

The device's location for Viso apps, on each platform's own service: one
fix, a watch that follows the device, the last fix the system kept, and the
user's leave.

```rust,no_run
use viso_geolocator::{Geolocator, LocationAccuracy, LocationSettings, PermissionState};

async fn follow() -> viso_geolocator::ServiceResult<()> {
    let geolocator = Geolocator::new();
    if geolocator.request_permission().await? != PermissionState::Granted {
        return Ok(());
    }
    let here = geolocator.current_position(LocationAccuracy::High).await?;
    println!("{}, {} within {} m", here.latitude, here.longitude, here.accuracy);

    let mut watch = geolocator.watch_position(LocationSettings {
        accuracy: LocationAccuracy::BestForNavigation,
        distance_filter: 10.0,
    });
    while let Some(report) = watch.next().await {
        println!("{report:?}");
    }
    Ok(())
}
```

| Call | Answers |
|---|---|
| `permission() -> Reply<PermissionState>` | where the permission stands, asking no one |
| `request_permission() -> Reply<PermissionState>` | asks the user if undecided, then where it stands |
| `service_enabled() -> Reply<bool>` | whether the location services are on |
| `current_position(accuracy) -> Reply<Position>` | one fresh fix, within `POSITION_TIMEOUT` (30 s) |
| `last_known_position() -> Reply<Option<Position>>` | the fix the system kept, if any |
| `watch_position(settings) -> Watch` | each fix, through an accuracy and a distance filter, until dropped |
| `open_app_settings()`, `open_location_settings()` | the system's settings, where a refusal or the switch is turned around |
| `Geolocator::mock(&Mock)` | a geolocator answering from a scripted mock, for tests |

`Reply<T>` and `PermissionState` are `viso-common`'s: a reply is a one-shot
future that needs no async runtime (await it, or poll it with
`Reply::try_take`), and every crate that needs the user's leave answers with
the same `Granted`, `Denied` or `Prompt`. A `Watch` is taken the same way,
through `next().await` or `try_next()`. Nothing waits on the calling thread:
the system answers from its own.

Errors are `ServiceError`s: `Unsupported` (no location service here),
`Denied` (no leave; a watch reports it and ends), `Disabled` (the location
services are off; a watch reports it and goes on), `TimedOut`, `Failed`.
Reading needs the permission granted: a position asked for without it
answers `Denied`, asking no one, except in a browser, which asks itself.

## Platforms

| Platform | Location through | Permission |
|---|---|---|
| macOS, iOS | `CLLocationManager`, on a thread of the crate's | when in use, asked |
| Android (API 26+) | `LocationManager`, no Play services | `ACCESS_FINE_LOCATION` + `ACCESS_COARSE_LOCATION`, asked through Viso's activity |
| Windows | `Windows.Devices.Geolocation.Geolocator` | the location privacy setting (`AppCapability`), asked where Windows prompts |
| Linux | GeoClue2 on the system bus | GeoClue's agent decides; granted where GeoClue runs |
| Web | `navigator.geolocation` | the Permissions API; the browser asks |

- **Apple.** The bundle names why the app locates
  (`NSLocationWhenInUseUsageDescription`, and `NSLocationUsageDescription` on
  macOS); in a Viso app that is `location` under `[package.permissions]` in
  `Viso.toml`. Without one the system shows no prompt, so a request answers
  `Unsupported`.
- **Android.** The manifest declares both permissions (`location` under
  `[package.permissions]`). The user may grant only the approximate
  location, which counts as granted. After one refusal the system may ask
  once more, so `permission()` can answer `Prompt` again until the second.
  Without Viso's activity (none shown, or another framework's activity) the
  calls answer `Unsupported`.
- **Windows, Linux, web** keep no fix to read: `last_known_position()`
  answers `None` there.
- **Linux** in a Flatpak sandbox reaches no system bus; the location portal
  is not used.

## Installation

```toml
[dependencies]
viso-geolocator = "0.1"
```

## License

Licensed under either of [Apache License, Version 2.0](LICENSE-APACHE) or
[MIT license](LICENSE-MIT) at your option.

Unless you explicitly state otherwise, any contribution intentionally submitted
for inclusion in this crate by you, as defined in the Apache-2.0 license, shall
be dual licensed as above, without any additional terms or conditions.
