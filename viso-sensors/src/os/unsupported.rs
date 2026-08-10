//! Fallback backend for platforms with no sensor support.
//!
//! Every function here defines the platform-agnostic contract that the real
//! backends (android / ios) implement. On these platforms every `watch_*`
//! function reports [`Error::Unsupported`].

#![allow(dead_code)] // Each platform takes from here only what it lacks.

use crate::{
    AccelerometerCallback, BarometerCallback, Error, GyroscopeCallback, LightCallback,
    MagnetometerCallback, Result, SensorInterval, Subscription, UserAccelerometerCallback,
};

pub(crate) fn watch_accelerometer(
    _interval: SensorInterval,
    _on_event: AccelerometerCallback,
) -> Result<Subscription> {
    Err(Error::Unsupported)
}

pub(crate) fn watch_user_accelerometer(
    _interval: SensorInterval,
    _on_event: UserAccelerometerCallback,
) -> Result<Subscription> {
    Err(Error::Unsupported)
}

pub(crate) fn watch_gyroscope(
    _interval: SensorInterval,
    _on_event: GyroscopeCallback,
) -> Result<Subscription> {
    Err(Error::Unsupported)
}

pub(crate) fn watch_magnetometer(
    _interval: SensorInterval,
    _on_event: MagnetometerCallback,
) -> Result<Subscription> {
    Err(Error::Unsupported)
}

pub(crate) fn watch_barometer(
    _interval: SensorInterval,
    _on_event: BarometerCallback,
) -> Result<Subscription> {
    Err(Error::Unsupported)
}

pub(crate) fn watch_light(
    _interval: SensorInterval,
    _on_event: LightCallback,
) -> Result<Subscription> {
    Err(Error::Unsupported)
}
