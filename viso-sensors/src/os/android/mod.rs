//! Android sensor backend.
//!
//! All work goes through a bundled Java helper (`SensorCallback`, compiled to a
//! single dex by `build.rs` and loaded with `InMemoryDexClassLoader` — see
//! [`callback`]). It wraps the framework [`SensorManager`] and registers a
//! [`SensorEventListener`] per stream, forwarding readings to Rust through a
//! native callback.
//!
//! Each `watch_*` registers a [`Handler`] under a fresh stream id and hands the
//! id to Java; cancelling the returned [`Subscription`] unregisters the listener
//! and then the handler. Java never holds a pointer into Rust, so a reading in
//! flight while the subscription drops, or one arriving after, cannot reach
//! freed memory.
//!
//! [`SensorManager`]: https://developer.android.com/reference/android/hardware/SensorManager
//! [`SensorEventListener`]: https://developer.android.com/reference/android/hardware/SensorEventListener

mod callback;

use jni::{Env, JValue, objects::JObject};

use callback::Handler;

use crate::{
    AccelerometerCallback, BarometerCallback, Error, GyroscopeCallback, LightCallback,
    MagnetometerCallback, Result, SensorInterval, Subscription, UserAccelerometerCallback,
};

/// Runs `f` with the JNI env and the Application context, which outlives any
/// one activity, so a stream started and stopped through it does not depend
/// on an activity being shown; env-acquisition failures map to
/// [`Error::AndroidEnvironment`].
fn with_application<T>(f: impl FnOnce(&mut Env<'_>, &JObject<'_>) -> Result<T>) -> Result<T> {
    match viso_android_env::with_application(|env, context| f(env, context)) {
        Ok(inner) => inner,
        Err(_) => Err(Error::AndroidEnvironment),
    }
}

/// Starts a sensor stream for `kind`, returning a subscription that stops it.
///
/// `handler` is registered and its stream id handed to Java; on any failure to
/// start (or if the device lacks the sensor) it is unregistered and an error
/// returned. `sensor_name` names the sensor for the "unavailable" error.
fn watch(
    kind: i32,
    interval: SensorInterval,
    handler: Handler,
    sensor_name: &'static str,
) -> Result<Subscription> {
    let id = callback::register(handler);

    let started = with_application(|env, context| {
        let class = callback::get_sensor_class(env)?;
        let started = env
            .call_static_method(
                class,
                jni::jni_str!("startStream"),
                jni::jni_sig!("(Landroid/content/Context;IIJ)Z"),
                &[
                    JValue::Object(context),
                    JValue::Int(kind),
                    JValue::Int(interval.as_micros() as i32),
                    JValue::Long(id),
                ],
            )?
            .z()?;
        Ok(started)
    });

    match started {
        Ok(true) => {}
        Ok(false) => {
            callback::unregister(id);
            return Err(Error::SensorUnavailable(sensor_name.to_owned()));
        }
        Err(err) => {
            callback::unregister(id);
            return Err(err);
        }
    }

    Ok(Subscription::new(move || {
        let _ = with_application(|env, context| {
            let class = callback::get_sensor_class(env)?;
            env.call_static_method(
                class,
                jni::jni_str!("stopStream"),
                jni::jni_sig!("(Landroid/content/Context;J)V"),
                &[JValue::Object(context), JValue::Long(id)],
            )?;
            Ok(())
        });
        // Even if stopping failed, readings for `id` now find no handler.
        callback::unregister(id);
    }))
}

pub(crate) fn watch_accelerometer(
    interval: SensorInterval,
    on_event: AccelerometerCallback,
) -> Result<Subscription> {
    watch(
        callback::SENSOR_ACCELEROMETER,
        interval,
        Handler::Accelerometer(on_event),
        "Accelerometer",
    )
}

pub(crate) fn watch_user_accelerometer(
    interval: SensorInterval,
    on_event: UserAccelerometerCallback,
) -> Result<Subscription> {
    watch(
        callback::SENSOR_USER_ACCELEROMETER,
        interval,
        Handler::UserAccelerometer(on_event),
        "User Accelerometer",
    )
}

pub(crate) fn watch_gyroscope(
    interval: SensorInterval,
    on_event: GyroscopeCallback,
) -> Result<Subscription> {
    watch(
        callback::SENSOR_GYROSCOPE,
        interval,
        Handler::Gyroscope(on_event),
        "Gyroscope",
    )
}

pub(crate) fn watch_magnetometer(
    interval: SensorInterval,
    on_event: MagnetometerCallback,
) -> Result<Subscription> {
    watch(
        callback::SENSOR_MAGNETOMETER,
        interval,
        Handler::Magnetometer(on_event),
        "Magnetometer",
    )
}

pub(crate) fn watch_barometer(
    interval: SensorInterval,
    on_event: BarometerCallback,
) -> Result<Subscription> {
    watch(
        callback::SENSOR_BAROMETER,
        interval,
        Handler::Barometer(on_event),
        "Barometer",
    )
}

pub(crate) fn watch_light(
    interval: SensorInterval,
    on_event: LightCallback,
) -> Result<Subscription> {
    watch(
        callback::SENSOR_LIGHT,
        interval,
        Handler::Light(on_event),
        "Light",
    )
}
