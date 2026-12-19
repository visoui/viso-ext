# viso-battery

[![crates.io](https://img.shields.io/crates/v/viso-battery.svg)](https://crates.io/crates/viso-battery)
[![docs.rs](https://docs.rs/viso-battery/badge.svg)](https://docs.rs/viso-battery)
[![license](https://img.shields.io/crates/l/viso-battery.svg)](#license)

Rust abstractions for reading battery information — charge level, charging state,
and power-save (battery-saver) mode — plus a subscription for reacting to
charging-state changes.

This mirrors the feature set of Flutter's
[`battery_plus`](https://pub.dev/packages/battery_plus) plugin.

## Platform behavior:

- macOS: reads power sources through IOKit (`IOPSCopyPowerSourcesInfo`) and
  low-power state through `ProcessInfo.isLowPowerModeEnabled`.
  Change events come from an IOKit run-loop notification source.
- Linux: talks to UPower over the system D-Bus (`org.freedesktop.UPower`), using
  its composite `DisplayDevice`. Change events come from UPower's
  `PropertiesChanged` signal.
  - Power-save mode is derived from `power-profiles-daemon`'s `ActiveProfile`
    (`power-saver`) when that daemon is present, and reports `false` otherwise.
- Windows: reads `GetSystemPowerStatus`. Windows exposes no native
  battery-change event, so the watch subscription **polls** in the background
  (every couple of seconds) and fires the callback only when the state changes.
- Android: reads the sticky `ACTION_BATTERY_CHANGED` broadcast for level/state
  and `PowerManager.isPowerSaveMode()` for power-save mode, all over JNI.
  Change events come from a real `BroadcastReceiver` that calls back into Rust.
  - **Minimum API level: 26 (Android 8.0).** The bundled Java helper is loaded
    via `InMemoryDexClassLoader`, which requires API 26, so set `minSdk` to at
    least 26.
- iOS: reads `UIDevice.batteryLevel`/`batteryState` (enabling battery monitoring
  on first use) and `ProcessInfo.isLowPowerModeEnabled`. Change events come from
  the matching `NotificationCenter` notifications.
  - `UIDevice` must be touched on the main thread, so reads hop onto it
    internally; this is transparent to callers.

The state-change callback runs on a background thread (a native OS thread, not an
async task), so it can do blocking work (logging, disk writes, etc.) without
freezing the UI.

## Examples

Reading the current level, state, and power-save mode is synchronous:

```rust
use viso_battery::Battery;

let battery = Battery::new();

let level = battery.level().expect("failed to read battery level");
println!("battery level: {level}%");

let state = battery.state().expect("failed to read battery state");
println!("battery state: {state:?}");

if battery.is_in_power_save_mode().unwrap_or(false) {
    println!("device is in power-save mode");
}
```

`level` returns a percentage in `0..=100`. `state` returns a `BatteryState`:

```rust
pub enum BatteryState {
    Full,
    Charging,
    ConnectedNotCharging,
    Discharging,
    Unknown,
}
```

## Subscribing to changes

`watch_state` invokes your callback on every charging-state change. It runs on a
background thread and may fire many times. It returns a `Subscription` that
cancels the watch when dropped, so you must keep it alive for as long as you want
updates:

```rust
use viso_battery::Battery;

let battery = Battery::new();

let subscription = battery
    .watch_state(|state| {
        // Runs on a background thread.
        println!("battery state changed: {state:?}");
    })
    .expect("failed to start watching battery state");

// ... keep `subscription` alive while you want updates ...

// Dropping it cancels the watch; or cancel explicitly:
subscription.cancel();
```

Because the `Subscription` is `#[must_use]`, dropping it immediately (e.g. not
binding the return value) would cancel the watch right away — bind it to a
variable that lives as long as you need the updates.

## Installation

```toml
[dependencies]
viso-battery = "0.3"
```

## License

Licensed under either of [Apache License, Version 2.0](LICENSE-APACHE) or
[MIT license](LICENSE-MIT) at your option.

Unless you explicitly state otherwise, any contribution intentionally submitted
for inclusion in this crate by you, as defined in the Apache-2.0 license, shall
be dual licensed as above, without any additional terms or conditions.
