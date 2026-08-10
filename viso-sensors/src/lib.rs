//! Multi-platform abstractions for reading the device's motion sensors.
//!
//! This mirrors the feature set of Flutter's
//! [`sensors_plus`](https://pub.dev/packages/sensors_plus) plugin: streams of
//! accelerometer, user-accelerometer (gravity removed), gyroscope, magnetometer
//! and barometer readings, plus the ambient light level ([`watch_light`]).
//!
//! Each sensor is exposed as a `watch_*` function that takes a callback and
//! returns a [`Subscription`]. Readings are delivered to the callback until the
//! subscription is dropped (or [`Subscription::cancel`]led):
//!
//! ```rust,no_run
//! use viso_sensors::{watch_accelerometer, SensorInterval};
//!
//! let subscription = watch_accelerometer(SensorInterval::NORMAL, |event| {
//!     println!("x={} y={} z={}", event.x, event.y, event.z);
//! })?;
//!
//! // ... keep `subscription` alive for as long as you want readings ...
//! drop(subscription); // stops delivery
//! # Ok::<(), viso_sensors::Error>(())
//! ```
//!
//! Here's how each platform is implemented, in case you're curious:
//!
//! * **Android**: `SensorManager` + `SensorEventListener` over JNI through a
//!   small bundled Java helper. The six sensor types are `TYPE_ACCELEROMETER`,
//!   `TYPE_LINEAR_ACCELERATION` (user accelerometer), `TYPE_GYROSCOPE`,
//!   `TYPE_MAGNETIC_FIELD`, `TYPE_PRESSURE` and `TYPE_LIGHT`. **Minimum API level: 26
//!   (Android 8.0)**.
//! * **iOS**: `CMMotionManager` (accelerometer / device-motion / gyroscope /
//!   magnetometer) and `CMAltimeter` (barometer) via `objc2`. Values are scaled
//!   and sign-adjusted to match Android's conventions.
//! * **Ambient light** ([`watch_light`]): Android's `TYPE_LIGHT`, Windows'
//!   WinRT `LightSensor`, and on Linux the `iio-sensor-proxy` service on the
//!   system bus. iOS has no public ambient light API, and macOS and the web
//!   none an app can use either, so it is [`Error::Unsupported`] there.
//! * **Other platforms** (macOS, Linux, Windows, …): the motion sensors are
//!   unsupported; their `watch_*` functions return [`Error::Unsupported`].
//!
//! ## Units and conventions
//!
//! * Accelerometer / user-accelerometer: metres per second squared (m/s²). The
//!   accelerometer includes gravity; the user accelerometer has gravity removed.
//! * Gyroscope: radians per second (rad/s).
//! * Magnetometer: microteslas (µT).
//! * Barometer: hectopascals (hPa).
//! * Ambient light: lux.
//! * Every reading carries a `timestamp`: the number of **microseconds since
//!   the Unix epoch** at which it was measured.

mod error;
mod os;

pub use error::{Error, Result};

/// Preset sampling periods, mirroring Flutter's `SensorInterval`.
///
/// A sampling period is a hint to the platform for how often it should deliver
/// readings; the actual rate may differ. The value is expressed in
/// microseconds. Use one of the presets or construct your own with
/// [`SensorInterval::from_micros`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct SensorInterval(pub(crate) u32);

impl SensorInterval {
    /// The default sampling period, 200 ms.
    pub const NORMAL: SensorInterval = SensorInterval(200_000);
    /// A rate suitable for driving a UI, ~66.7 ms.
    pub const UI: SensorInterval = SensorInterval(66_667);
    /// A rate suitable for games, 20 ms.
    pub const GAME: SensorInterval = SensorInterval(20_000);
    /// The fastest rate the platform can deliver (0 µs).
    pub const FASTEST: SensorInterval = SensorInterval(0);

    /// Builds a sampling period from a microsecond count.
    pub const fn from_micros(micros: u32) -> SensorInterval {
        SensorInterval(micros)
    }

    /// The sampling period in microseconds.
    pub const fn as_micros(self) -> u32 {
        self.0
    }
}

impl Default for SensorInterval {
    fn default() -> Self {
        SensorInterval::NORMAL
    }
}

/// A reading from the device accelerometer, in m/s², **including** gravity.
///
/// Mirrors Flutter's `AccelerometerEvent`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct AccelerometerEvent {
    /// Acceleration along the x axis, in m/s².
    pub x: f64,
    /// Acceleration along the y axis, in m/s².
    pub y: f64,
    /// Acceleration along the z axis, in m/s².
    pub z: f64,
    /// Microseconds since the Unix epoch at which the reading was measured.
    pub timestamp: i64,
}

/// A reading from the device accelerometer, in m/s², with gravity **removed**.
///
/// Mirrors Flutter's `UserAccelerometerEvent`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct UserAccelerometerEvent {
    /// User acceleration along the x axis, in m/s².
    pub x: f64,
    /// User acceleration along the y axis, in m/s².
    pub y: f64,
    /// User acceleration along the z axis, in m/s².
    pub z: f64,
    /// Microseconds since the Unix epoch at which the reading was measured.
    pub timestamp: i64,
}

/// A reading from the device gyroscope, in rad/s.
///
/// Mirrors Flutter's `GyroscopeEvent`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GyroscopeEvent {
    /// Rotation rate around the x axis, in rad/s.
    pub x: f64,
    /// Rotation rate around the y axis, in rad/s.
    pub y: f64,
    /// Rotation rate around the z axis, in rad/s.
    pub z: f64,
    /// Microseconds since the Unix epoch at which the reading was measured.
    pub timestamp: i64,
}

/// A reading from the device magnetometer, in microteslas (µT).
///
/// Mirrors Flutter's `MagnetometerEvent`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MagnetometerEvent {
    /// Magnetic field along the x axis, in µT.
    pub x: f64,
    /// Magnetic field along the y axis, in µT.
    pub y: f64,
    /// Magnetic field along the z axis, in µT.
    pub z: f64,
    /// Microseconds since the Unix epoch at which the reading was measured.
    pub timestamp: i64,
}

/// A reading from the device barometer, in hectopascals (hPa).
///
/// Mirrors Flutter's `BarometerEvent`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct BarometerEvent {
    /// Atmospheric pressure, in hPa.
    pub pressure: f64,
    /// Microseconds since the Unix epoch at which the reading was measured.
    pub timestamp: i64,
}

/// A reading from the ambient light sensor, in lux.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LightEvent {
    /// The illuminance around the device, in lux.
    ///
    /// On Linux a sensor `iio-sensor-proxy` cannot calibrate reports its raw
    /// level in vendor units instead, which still rises and falls with the
    /// light but is not lux.
    pub lux: f64,
    /// Microseconds since the Unix epoch at which the reading was measured.
    pub timestamp: i64,
}

pub(crate) type AccelerometerCallback = Box<dyn FnMut(AccelerometerEvent) + Send + 'static>;
pub(crate) type UserAccelerometerCallback = Box<dyn FnMut(UserAccelerometerEvent) + Send + 'static>;
pub(crate) type GyroscopeCallback = Box<dyn FnMut(GyroscopeEvent) + Send + 'static>;
pub(crate) type MagnetometerCallback = Box<dyn FnMut(MagnetometerEvent) + Send + 'static>;
pub(crate) type BarometerCallback = Box<dyn FnMut(BarometerEvent) + Send + 'static>;
pub(crate) type LightCallback = Box<dyn FnMut(LightEvent) + Send + 'static>;

/// Starts streaming accelerometer readings (in m/s², **including** gravity).
///
/// `on_event` is invoked for every reading until the returned [`Subscription`]
/// is dropped or cancelled. Returns [`Error::Unsupported`] on platforms without
/// sensor support, or [`Error::SensorUnavailable`] if the device has no
/// accelerometer.
pub fn watch_accelerometer(
    interval: SensorInterval,
    on_event: impl FnMut(AccelerometerEvent) + Send + 'static,
) -> Result<Subscription> {
    os::watch_accelerometer(interval, Box::new(on_event))
}

/// Starts streaming user-accelerometer readings (in m/s², with gravity
/// **removed**).
///
/// `on_event` is invoked for every reading until the returned [`Subscription`]
/// is dropped or cancelled. Returns [`Error::Unsupported`] on platforms without
/// sensor support, or [`Error::SensorUnavailable`] if the device can't provide
/// linear acceleration.
pub fn watch_user_accelerometer(
    interval: SensorInterval,
    on_event: impl FnMut(UserAccelerometerEvent) + Send + 'static,
) -> Result<Subscription> {
    os::watch_user_accelerometer(interval, Box::new(on_event))
}

/// Starts streaming gyroscope readings (in rad/s).
///
/// `on_event` is invoked for every reading until the returned [`Subscription`]
/// is dropped or cancelled. Returns [`Error::Unsupported`] on platforms without
/// sensor support, or [`Error::SensorUnavailable`] if the device has no
/// gyroscope.
pub fn watch_gyroscope(
    interval: SensorInterval,
    on_event: impl FnMut(GyroscopeEvent) + Send + 'static,
) -> Result<Subscription> {
    os::watch_gyroscope(interval, Box::new(on_event))
}

/// Starts streaming magnetometer readings (in µT).
///
/// `on_event` is invoked for every reading until the returned [`Subscription`]
/// is dropped or cancelled. Returns [`Error::Unsupported`] on platforms without
/// sensor support, or [`Error::SensorUnavailable`] if the device has no
/// magnetometer.
pub fn watch_magnetometer(
    interval: SensorInterval,
    on_event: impl FnMut(MagnetometerEvent) + Send + 'static,
) -> Result<Subscription> {
    os::watch_magnetometer(interval, Box::new(on_event))
}

/// Starts streaming barometer readings (in hPa).
///
/// `on_event` is invoked for every reading until the returned [`Subscription`]
/// is dropped or cancelled. Returns [`Error::Unsupported`] on platforms without
/// sensor support, or [`Error::SensorUnavailable`] if the device has no
/// barometer.
///
/// Note: the sampling `interval` is honoured on Android but ignored on iOS,
/// where `CMAltimeter` does not expose a way to set it.
pub fn watch_barometer(
    interval: SensorInterval,
    on_event: impl FnMut(BarometerEvent) + Send + 'static,
) -> Result<Subscription> {
    os::watch_barometer(interval, Box::new(on_event))
}

/// Starts streaming the ambient light level (in lux).
///
/// `on_event` is invoked for every reading until the returned [`Subscription`]
/// is dropped or cancelled; the first reading reports the current level. It
/// runs on a background thread. Returns [`Error::Unsupported`] on iOS, macOS
/// and the web, which give apps no ambient light reading, or
/// [`Error::SensorUnavailable`] if the device has no light sensor.
///
/// The sensors deliver readings as the light changes; `interval` is the
/// shortest gap between two readings the platform is asked for.
pub fn watch_light(
    interval: SensorInterval,
    on_event: impl FnMut(LightEvent) + Send + 'static,
) -> Result<Subscription> {
    os::watch_light(interval, Box::new(on_event))
}

/// A handle that keeps a sensor stream alive.
///
/// Readings keep flowing to the callback for as long as this value is held.
/// Dropping it (or calling [`cancel`](Subscription::cancel)) stops the stream
/// and releases the platform resources behind it.
#[must_use = "the subscription is cancelled as soon as it is dropped; hold onto it to keep receiving readings"]
pub struct Subscription {
    cancel: Option<Box<dyn FnOnce() + Send>>,
}

impl Subscription {
    /// Builds a subscription whose `cancel` closure runs exactly once, when the
    /// subscription is dropped or explicitly cancelled.
    ///
    /// Only the real backends construct subscriptions, so on unsupported
    /// platforms this is never called.
    #[cfg_attr(
        not(any(
            target_os = "android",
            target_os = "ios",
            target_os = "windows",
            target_os = "linux"
        )),
        allow(dead_code)
    )]
    pub(crate) fn new(cancel: impl FnOnce() + Send + 'static) -> Self {
        Subscription {
            cancel: Some(Box::new(cancel)),
        }
    }

    /// Cancels the subscription now, stopping the stream, instead of waiting for
    /// the value to be dropped.
    pub fn cancel(mut self) {
        if let Some(cancel) = self.cancel.take() {
            cancel();
        }
    }
}

impl Drop for Subscription {
    fn drop(&mut self) {
        if let Some(cancel) = self.cancel.take() {
            cancel();
        }
    }
}

impl std::fmt::Debug for Subscription {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Subscription").finish_non_exhaustive()
    }
}
