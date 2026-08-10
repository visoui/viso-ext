# viso-sensors

[![crates.io](https://img.shields.io/crates/v/viso-sensors.svg)](https://crates.io/crates/viso-sensors)
[![docs.rs](https://docs.rs/viso-sensors/badge.svg)](https://docs.rs/viso-sensors)
[![license](https://img.shields.io/crates/l/viso-sensors.svg)](#license)

Rust abstractions for reading the device's motion sensors — accelerometer,
user-accelerometer (gravity removed), gyroscope, magnetometer, and barometer —
and its ambient light sensor.

This mirrors the feature set of Flutter's
[`sensors_plus`](https://pub.dev/packages/sensors_plus) plugin.

Each sensor is exposed as a `watch_*` function that takes a sampling interval
and a callback, and returns a `Subscription`. Readings flow to the callback
until the subscription is dropped or cancelled.

## Units and conventions

- Accelerometer / user-accelerometer: metres per second squared (m/s²). The
  accelerometer includes gravity; the user accelerometer has gravity removed.
- Gyroscope: radians per second (rad/s).
- Magnetometer: microteslas (µT).
- Barometer: hectopascals (hPa).
- Ambient light: lux.
- Every reading carries a `timestamp`: the number of **microseconds since the
  Unix epoch** at which it was measured.

## Platform behavior

- **Android**: `SensorManager` + `SensorEventListener` over JNI through a small
  bundled Java helper. The six sensor types are `TYPE_ACCELEROMETER`,
  `TYPE_LINEAR_ACCELERATION` (user accelerometer), `TYPE_GYROSCOPE`,
  `TYPE_MAGNETIC_FIELD`, `TYPE_PRESSURE`, and `TYPE_LIGHT`.
  - **Minimum API level: 26 (Android 8.0).** The bundled Java helper is loaded
    via `InMemoryDexClassLoader`, which requires API 26, so set `minSdk` to at
    least 26.
- **iOS**: `CMMotionManager` (accelerometer / device-motion / gyroscope /
  magnetometer) and `CMAltimeter` (barometer) via `objc2`. Readings are
  delivered on an `NSOperationQueue`. Accelerometer and user-accelerometer
  values are scaled by gravity and sign-adjusted to match Android's conventions;
  barometer readings are converted from kPa to hPa. The sampling `interval` is
  ignored for the barometer, which `CMAltimeter` does not let you tune.
- **Ambient light** (`watch_light`): Android's `TYPE_LIGHT`; Windows' WinRT
  `LightSensor`; Linux's `iio-sensor-proxy` (`net.hadess.SensorProxy` on the
  system bus), where a sensor it cannot calibrate reports vendor units rather
  than lux. iOS has no public ambient light API (SensorKit's needs Apple's
  research entitlement), macOS none that is public, and the web's
  `AmbientLightSensor` is behind a browser flag, so it is `Error::Unsupported`
  there. Adjusting the screen to it is `viso-brightness`'s job.
- **Other platforms** (macOS, Linux, Windows, Web, …): the motion sensors are
  unsupported; their `watch_*` functions return `Error::Unsupported`.

A device that lacks a given sensor returns `Error::SensorUnavailable` from that
sensor's `watch_*` function.

## Example

```rust
use viso_sensors::{watch_accelerometer, SensorInterval};

let subscription = watch_accelerometer(SensorInterval::NORMAL, |event| {
    println!("x={} y={} z={}", event.x, event.y, event.z);
})?;

// ... keep `subscription` alive for as long as you want readings ...
drop(subscription); // stops delivery
# Ok::<(), viso_sensors::Error>(())
```

A runnable example that streams every sensor for a few readings lives in
[`examples/sensors.rs`](examples/sensors.rs):

```sh
cargo run -p viso-sensors --example sensors
```

## Installation

```toml
[dependencies]
viso-sensors = "0.1"
```

## License

Licensed under either of [Apache License, Version 2.0](LICENSE-APACHE) or
[MIT license](LICENSE-MIT) at your option.

Unless you explicitly state otherwise, any contribution intentionally submitted
for inclusion in this crate by you, as defined in the Apache-2.0 license, shall
be dual licensed as above, without any additional terms or conditions.
