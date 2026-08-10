//! Loading the bundled `SensorCallback` class and the native callback it
//! invokes.
//!
//! The Java class is compiled into a single `classes.dex` by `build.rs`. We load
//! it once from that dex, register its native method, and cache the resulting
//! `Class` object.
//!
//! The Java side tags every reading with a `long` stream id. Each id names a
//! [`Handler`] in a registry: a reading takes a shared hold on its handler for
//! as long as it runs, so the owning [`Subscription`]'s cancel closure can drop
//! the registry's hold from any thread without freeing a handler still in use,
//! and readings that arrive after it are ignored.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};

use jni::{
    Env, JValue, NativeMethod, native_method,
    objects::{JClass, JDoubleArray, JObject},
    refs::Global,
    strings::JNIStr,
    sys::jlong,
};

use crate::{
    AccelerometerCallback, AccelerometerEvent, BarometerCallback, BarometerEvent,
    GyroscopeCallback, GyroscopeEvent, LightCallback, LightEvent, MagnetometerCallback,
    MagnetometerEvent, Result, UserAccelerometerCallback, UserAccelerometerEvent,
};

/// The dex produced from `SensorCallback.java` by `build.rs`.
const SENSOR_BYTECODE: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/classes.dex"));

const SENSOR_CALLBACK_CLASS: &str = "viso.sensors.SensorCallback";

// ── Sensor kinds ──────────────────────────────────────────────────────────────
// Must match the SENSOR_* constants in `SensorCallback.java`.
pub(super) const SENSOR_ACCELEROMETER: i32 = 0;
pub(super) const SENSOR_USER_ACCELEROMETER: i32 = 1;
pub(super) const SENSOR_GYROSCOPE: i32 = 2;
pub(super) const SENSOR_MAGNETOMETER: i32 = 3;
pub(super) const SENSOR_BAROMETER: i32 = 4;
pub(super) const SENSOR_LIGHT: i32 = 5;

/// A stream's handler, registered under the `long` id the Java side calls back
/// with.
pub(super) enum Handler {
    Accelerometer(AccelerometerCallback),
    UserAccelerometer(UserAccelerometerCallback),
    Gyroscope(GyroscopeCallback),
    Magnetometer(MagnetometerCallback),
    Barometer(BarometerCallback),
    Light(LightCallback),
}

// ── Stream registry ───────────────────────────────────────────────────────────

/// The live streams' handlers, by stream id.
static STREAMS: Mutex<BTreeMap<i64, Arc<Mutex<Handler>>>> = Mutex::new(BTreeMap::new());

/// The next stream id; ids are never reused.
static NEXT_STREAM: AtomicI64 = AtomicI64::new(1);

fn streams() -> MutexGuard<'static, BTreeMap<i64, Arc<Mutex<Handler>>>> {
    STREAMS.lock().unwrap_or_else(|e| e.into_inner())
}

/// Registers `handler`, returning the id its readings arrive under.
pub(super) fn register(handler: Handler) -> i64 {
    let id = NEXT_STREAM.fetch_add(1, Ordering::Relaxed);
    streams().insert(id, Arc::new(Mutex::new(handler)));
    id
}

/// Removes the handler registered under `id`. A reading running it keeps it
/// alive until that reading returns; later readings find nothing.
pub(super) fn unregister(id: i64) {
    // The registry's lock is released before the handler drops, since dropping
    // it may cancel other subscriptions.
    let handler = streams().remove(&id);
    drop(handler);
}

// ── Native: sensor reading (stream) ────────────────────────────────────────────

// jni's `native_method!` expands to `AtomicBool::fetch_update`, deprecated
// in favor of `try_update`.
#[allow(deprecated)]
const RUST_SENSOR_EVENT: NativeMethod = native_method! {
    fn rust_sensor_event(stream_id: jlong, values: [jdouble], timestamp_micro: jlong) -> (),
};

fn rust_sensor_event<'local>(
    env: &mut Env<'local>,
    _this: JObject<'local>,
    stream_id: jlong,
    values: JDoubleArray<'local>,
    timestamp_micro: jlong,
) -> Result<()> {
    // The lookup's registry lock is released at the end of this statement, so
    // the callback below runs without it.
    let Some(handler) = streams().get(&stream_id).cloned() else {
        return Ok(());
    };
    let values = read_doubles(env, &values);
    // Vector sensors report x/y/z; the barometer and the light sensor a single
    // value. Missing axes default to 0 rather than dropping the reading.
    let x = values.first().copied().unwrap_or(0.0);
    let y = values.get(1).copied().unwrap_or(0.0);
    let z = values.get(2).copied().unwrap_or(0.0);
    let timestamp = timestamp_micro;

    // Declared after `handler`, so the guard drops before this reading's hold.
    let mut guard = handler.lock().unwrap_or_else(|e| e.into_inner());
    match &mut *guard {
        Handler::Accelerometer(cb) => cb(AccelerometerEvent { x, y, z, timestamp }),
        Handler::UserAccelerometer(cb) => cb(UserAccelerometerEvent { x, y, z, timestamp }),
        Handler::Gyroscope(cb) => cb(GyroscopeEvent { x, y, z, timestamp }),
        Handler::Magnetometer(cb) => cb(MagnetometerEvent { x, y, z, timestamp }),
        Handler::Barometer(cb) => cb(BarometerEvent {
            pressure: x,
            timestamp,
        }),
        Handler::Light(cb) => cb(LightEvent { lux: x, timestamp }),
    }
    Ok(())
}

/// Reads a Java `double[]` into an owned `Vec<f64>`, treating null as empty.
fn read_doubles(env: &mut Env<'_>, array: &JDoubleArray<'_>) -> Vec<f64> {
    if array.is_null() {
        return Vec::new();
    }
    let len = match array.len(env) {
        Ok(len) => len,
        Err(_) => return Vec::new(),
    };
    let mut buf = vec![0.0f64; len];
    if array.get_region(env, 0, &mut buf).is_err() {
        return Vec::new();
    }
    buf
}

// ── Class loading + registration ──────────────────────────────────────────────

static SENSOR_CALLBACK: OnceLock<Global<JClass<'static>>> = OnceLock::new();

/// Returns the (cached) `SensorCallback` class, loading + registering once.
pub(super) fn get_sensor_class(env: &mut Env<'_>) -> Result<&'static Global<JClass<'static>>> {
    if let Some(class) = SENSOR_CALLBACK.get() {
        return Ok(class);
    }
    let class = load_class(env, SENSOR_CALLBACK_CLASS)?;
    // SAFETY: `RUST_SENSOR_EVENT` is generated from its Rust signature by
    // `native_method!`, matching the `native` declaration in `SensorCallback.java`.
    unsafe { env.register_native_methods(&class, &[RUST_SENSOR_EVENT]) }?;
    let global = env.new_global_ref(class)?;
    Ok(SENSOR_CALLBACK.get_or_init(|| global))
}

fn load_class<'a>(env: &mut Env<'a>, class_name: &str) -> Result<JClass<'a>> {
    const IN_MEMORY_LOADER: &JNIStr = jni::jni_str!("dalvik/system/InMemoryDexClassLoader");

    // SAFETY: the byte buffer only needs to outlive the `loadClass` call below, and
    // `SENSOR_BYTECODE` is a `'static` slice.
    let byte_buffer = unsafe {
        env.new_direct_byte_buffer(SENSOR_BYTECODE.as_ptr() as *mut u8, SENSOR_BYTECODE.len())
    }?;

    let dex_class_loader = env.new_object(
        IN_MEMORY_LOADER,
        jni::jni_sig!("(Ljava/nio/ByteBuffer;Ljava/lang/ClassLoader;)V"),
        &[
            JValue::Object(&JObject::from(byte_buffer)),
            JValue::Object(&JObject::null()),
        ],
    )?;

    let class_name = env.new_string(class_name)?;
    let class_obj = env
        .call_method(
            &dex_class_loader,
            jni::jni_str!("loadClass"),
            jni::jni_sig!("(Ljava/lang/String;)Ljava/lang/Class;"),
            &[JValue::Object(&JObject::from(class_name))],
        )?
        .l()?;

    env.cast_local::<JClass>(class_obj).map_err(Into::into)
}
