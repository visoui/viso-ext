//! iOS sensor backend.
//!
//! Built on `CoreMotion`: [`CMMotionManager`] drives the accelerometer,
//! device-motion (user acceleration), gyroscope and magnetometer streams, and
//! [`CMAltimeter`] drives the barometer. Each stream delivers to an
//! [`NSOperationQueue`] we supply via a `block2` handler, so — unlike
//! CoreBluetooth — no dedicated run-loop thread is needed.
//!
//! Each `watch_*` owns its own manager (or altimeter), keeping it alive inside
//! the returned [`Subscription`]; dropping the subscription stops the updates
//! and releases the manager.
//!
//! Accelerometer and user-accelerometer readings are multiplied by gravity and
//! sign-flipped to match Android's conventions; barometer readings are scaled
//! from kPa to hPa.
//!
//! [`CMMotionManager`]: https://developer.apple.com/documentation/coremotion/cmmotionmanager
//! [`CMAltimeter`]: https://developer.apple.com/documentation/coremotion/cmaltimeter

use std::sync::{Arc, Mutex, OnceLock};

use block2::{DynBlock, RcBlock};
use objc2::rc::Retained;
use objc2_core_motion::{
    CMAccelerometerData, CMAltimeter, CMAltitudeData, CMDeviceMotion, CMGyroData,
    CMMagnetometerData, CMMotionManager,
};
use objc2_foundation::{NSDate, NSError, NSOperationQueue, NSProcessInfo};

use crate::{
    AccelerometerCallback, AccelerometerEvent, BarometerCallback, BarometerEvent, Error,
    GyroscopeCallback, GyroscopeEvent, MagnetometerCallback, MagnetometerEvent, Result,
    SensorInterval, Subscription, UserAccelerometerCallback, UserAccelerometerEvent,
};

/// Standard gravity, used to convert CoreMotion's g-units to m/s².
const GRAVITY: f64 = 9.81;

/// Microseconds since the Unix epoch that correspond to device boot (t = 0 for
/// CoreMotion's monotonic event timestamps).
///
/// Computed once: `now (since 1970) - system uptime`. Reused for every reading,
/// mirroring the Flutter plugin.
fn timestamp_micro_at_boot() -> f64 {
    static AT_BOOT: OnceLock<f64> = OnceLock::new();
    *AT_BOOT.get_or_init(|| {
        let now = NSDate::now().timeIntervalSince1970();
        let uptime = NSProcessInfo::processInfo().systemUptime();
        (now - uptime) * 1_000_000.0
    })
}

/// Converts a CoreMotion event timestamp (seconds since boot) to microseconds
/// since the Unix epoch.
fn to_epoch_micros(event_timestamp: f64) -> i64 {
    (timestamp_micro_at_boot() + event_timestamp * 1_000_000.0) as i64
}

/// Converts a sampling period (µs) to the `NSTimeInterval` (seconds) CoreMotion
/// expects.
fn interval_secs(interval: SensorInterval) -> f64 {
    f64::from(interval.as_micros()) * 0.000_001
}

/// The raw block pointer CoreMotion's `startXxxUpdatesToQueue_withHandler`
/// methods expect (e.g. `CMAccelerometerHandler`). CoreMotion `Block_copy`s the
/// block on entry, so our local `RcBlock` can drop after the call returns.
fn handler_ptr<F: ?Sized>(handler: &RcBlock<F>) -> *mut DynBlock<F> {
    let block: &DynBlock<F> = handler;
    (block as *const DynBlock<F>).cast_mut()
}

/// A `Send` wrapper around a `!Send` CoreMotion object paired with the closure
/// that stops its stream.
///
/// `objc2` marks `CMMotionManager` / `CMAltimeter` `!Send`; we only touch the
/// object from the thread that created it (in `watch_*`) and from the cancel
/// closure, and CoreMotion's `stopXxxUpdates` is itself thread-safe. The wrapper
/// exists solely to satisfy the `Send` bound on [`Subscription::new`].
struct SendManager<T> {
    manager: Retained<T>,
    stop: fn(&T),
}

// SAFETY: `manager` is a reference-counted CoreMotion object; the only work done
// through the wrapper is the `stop` call in the cancel closure, and `stopXxx`
// updates are safe to invoke from any thread.
unsafe impl<T> Send for SendManager<T> {}

impl<T: 'static> SendManager<T> {
    /// Wraps `manager` in a [`Subscription`] whose cancel closure runs `stop`
    /// once and then drops the manager.
    fn into_subscription(manager: Retained<T>, stop: fn(&T)) -> Subscription {
        let guard = SendManager { manager, stop };
        Subscription::new(move || {
            let guard = guard;
            (guard.stop)(&guard.manager);
        })
    }
}

/// Builds a fresh `CMMotionManager` for a single stream.
fn new_manager() -> Retained<CMMotionManager> {
    // SAFETY: `new` has no preconditions.
    unsafe { CMMotionManager::new() }
}

pub(crate) fn watch_accelerometer(
    interval: SensorInterval,
    on_event: AccelerometerCallback,
) -> Result<Subscription> {
    let manager = new_manager();
    let queue = NSOperationQueue::new();

    // CoreMotion blocks are `Fn`; the callback needs interior mutability.
    let on_event = Arc::new(Mutex::new(on_event));
    let handler = RcBlock::new(
        move |data: *mut CMAccelerometerData, _error: *mut NSError| {
            // SAFETY: CoreMotion hands us a valid data pointer whenever `error` is
            // null; a null data pointer is skipped.
            let Some(data) = (unsafe { data.as_ref() }) else {
                return;
            };
            let acceleration = unsafe { data.acceleration() };
            let timestamp = to_epoch_micros(unsafe { data.timestamp() });
            // Multiply by gravity and flip signs to align with Android.
            if let Ok(mut on_event) = on_event.lock() {
                on_event(AccelerometerEvent {
                    x: -acceleration.x * GRAVITY,
                    y: -acceleration.y * GRAVITY,
                    z: -acceleration.z * GRAVITY,
                    timestamp,
                });
            }
        },
    );

    // SAFETY: `manager` outlives the updates (held by the subscription); the
    // handler is copied by CoreMotion and owns `on_event` for that lifetime.
    unsafe {
        manager.setAccelerometerUpdateInterval(interval_secs(interval));
        manager.startAccelerometerUpdatesToQueue_withHandler(&queue, handler_ptr(&handler));
    }

    Ok(SendManager::into_subscription(manager, |manager| {
        // SAFETY: stops the updates started above, exactly once.
        unsafe { manager.stopAccelerometerUpdates() };
    }))
}

pub(crate) fn watch_user_accelerometer(
    interval: SensorInterval,
    on_event: UserAccelerometerCallback,
) -> Result<Subscription> {
    let manager = new_manager();
    let queue = NSOperationQueue::new();

    let on_event = Arc::new(Mutex::new(on_event));
    let handler = RcBlock::new(move |data: *mut CMDeviceMotion, _error: *mut NSError| {
        // SAFETY: as above.
        let Some(data) = (unsafe { data.as_ref() }) else {
            return;
        };
        let acceleration = unsafe { data.userAcceleration() };
        let timestamp = to_epoch_micros(unsafe { data.timestamp() });
        if let Ok(mut on_event) = on_event.lock() {
            on_event(UserAccelerometerEvent {
                x: -acceleration.x * GRAVITY,
                y: -acceleration.y * GRAVITY,
                z: -acceleration.z * GRAVITY,
                timestamp,
            });
        }
    });

    // SAFETY: as in `watch_accelerometer`.
    unsafe {
        manager.setDeviceMotionUpdateInterval(interval_secs(interval));
        manager.startDeviceMotionUpdatesToQueue_withHandler(&queue, handler_ptr(&handler));
    }

    Ok(SendManager::into_subscription(manager, |manager| {
        // SAFETY: stops the updates started above, exactly once.
        unsafe { manager.stopDeviceMotionUpdates() };
    }))
}

pub(crate) fn watch_gyroscope(
    interval: SensorInterval,
    on_event: GyroscopeCallback,
) -> Result<Subscription> {
    let manager = new_manager();
    let queue = NSOperationQueue::new();

    let on_event = Arc::new(Mutex::new(on_event));
    let handler = RcBlock::new(move |data: *mut CMGyroData, _error: *mut NSError| {
        // SAFETY: as above.
        let Some(data) = (unsafe { data.as_ref() }) else {
            return;
        };
        let rate = unsafe { data.rotationRate() };
        let timestamp = to_epoch_micros(unsafe { data.timestamp() });
        if let Ok(mut on_event) = on_event.lock() {
            on_event(GyroscopeEvent {
                x: rate.x,
                y: rate.y,
                z: rate.z,
                timestamp,
            });
        }
    });

    // SAFETY: as in `watch_accelerometer`.
    unsafe {
        manager.setGyroUpdateInterval(interval_secs(interval));
        manager.startGyroUpdatesToQueue_withHandler(&queue, handler_ptr(&handler));
    }

    Ok(SendManager::into_subscription(manager, |manager| {
        // SAFETY: stops the updates started above, exactly once.
        unsafe { manager.stopGyroUpdates() };
    }))
}

pub(crate) fn watch_magnetometer(
    interval: SensorInterval,
    on_event: MagnetometerCallback,
) -> Result<Subscription> {
    let manager = new_manager();
    let queue = NSOperationQueue::new();

    let on_event = Arc::new(Mutex::new(on_event));
    let handler = RcBlock::new(move |data: *mut CMMagnetometerData, _error: *mut NSError| {
        // SAFETY: as above.
        let Some(data) = (unsafe { data.as_ref() }) else {
            return;
        };
        let field = unsafe { data.magneticField() };
        let timestamp = to_epoch_micros(unsafe { data.timestamp() });
        if let Ok(mut on_event) = on_event.lock() {
            on_event(MagnetometerEvent {
                x: field.x,
                y: field.y,
                z: field.z,
                timestamp,
            });
        }
    });

    // SAFETY: as in `watch_accelerometer`.
    unsafe {
        manager.setMagnetometerUpdateInterval(interval_secs(interval));
        manager.startMagnetometerUpdatesToQueue_withHandler(&queue, handler_ptr(&handler));
    }

    Ok(SendManager::into_subscription(manager, |manager| {
        // SAFETY: stops the updates started above, exactly once.
        unsafe { manager.stopMagnetometerUpdates() };
    }))
}

pub(crate) fn watch_barometer(
    _interval: SensorInterval,
    on_event: BarometerCallback,
) -> Result<Subscription> {
    // SAFETY: readonly class method with no preconditions.
    if !unsafe { CMAltimeter::isRelativeAltitudeAvailable() } {
        return Err(Error::SensorUnavailable("Barometer".to_owned()));
    }

    // SAFETY: `new` has no preconditions.
    let altimeter = unsafe { CMAltimeter::new() };
    let queue = NSOperationQueue::new();

    let on_event = Arc::new(Mutex::new(on_event));
    let handler = RcBlock::new(move |data: *mut CMAltitudeData, _error: *mut NSError| {
        // SAFETY: as above.
        let Some(data) = (unsafe { data.as_ref() }) else {
            return;
        };
        // `pressure` is reported in kPa; convert to hPa.
        let pressure = unsafe { data.pressure() }.doubleValue() * 10.0;
        let timestamp = to_epoch_micros(unsafe { data.timestamp() });
        if let Ok(mut on_event) = on_event.lock() {
            on_event(BarometerEvent {
                pressure,
                timestamp,
            });
        }
    });

    // SAFETY: `altimeter` outlives the updates (held by the subscription); the
    // handler is copied by CoreMotion and owns `on_event` for that lifetime.
    unsafe {
        altimeter.startRelativeAltitudeUpdatesToQueue_withHandler(&queue, handler_ptr(&handler));
    }

    Ok(SendManager::into_subscription(altimeter, |altimeter| {
        // SAFETY: stops the updates started above, exactly once.
        unsafe { altimeter.stopRelativeAltitudeUpdates() };
    }))
}
