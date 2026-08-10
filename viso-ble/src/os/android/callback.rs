//! Loading the bundled `BleCallback` / `BlePermissionFragment` classes and the
//! native callbacks they invoke.
//!
//! Both Java classes are compiled into a single `classes.dex` by `build.rs`. We
//! load each class once from that dex, register its native methods, and cache the
//! resulting `Class` object.
//!
//! The Java side hands every callback a `long` pointer to a boxed [`Handler`]. A
//! one-shot handler ([`Handler::GattOnce`] / [`Handler::PermissionOnce`]) is
//! reclaimed the first time it fires; a stream handler is only borrowed on each
//! fire and reclaimed by the owning [`Subscription`]'s cancel closure.

use std::sync::OnceLock;

use jni::{
    Env, JValue, NativeMethod, native_method,
    objects::{JByteArray, JClass, JObject, JString},
    refs::Global,
    strings::JNIStr,
    sys::{jboolean, jint, jlong},
};

use crate::{AdapterState, ConnectionState, Result, ScanResult};

/// The dex produced from the two `.java` files by `build.rs`.
const BLE_BYTECODE: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/classes.dex"));

const BLE_CALLBACK_CLASS: &str = "viso.bluetooth.BleCallback";
const PERMISSION_FRAGMENT_CLASS: &str = "viso.bluetooth.BlePermissionFragment";

// ── Permission codes ────────────────────────────────────────────────────────
// Must match the constants in `BlePermissionFragment.java`.
const PERMISSION_DENIED: i32 = 0;
const PERMISSION_DENIED_FOREVER: i32 = 1;
const PERMISSION_GRANTED: i32 = 2;
const PERMISSION_UNABLE_TO_DETERMINE: i32 = 3;

/// The resolved Bluetooth runtime-permission state (Android-internal).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Permission {
    Denied,
    DeniedForever,
    Granted,
    UnableToDetermine,
}

/// Maps a Java-side permission code to our [`Permission`].
pub(super) fn map_permission(code: i32) -> Permission {
    match code {
        PERMISSION_DENIED => Permission::Denied,
        PERMISSION_DENIED_FOREVER => Permission::DeniedForever,
        PERMISSION_GRANTED => Permission::Granted,
        PERMISSION_UNABLE_TO_DETERMINE => Permission::UnableToDetermine,
        _ => Permission::UnableToDetermine,
    }
}

// ── Op codes ──────────────────────────────────────────────────────────────────
// Must match the OP_* constants in `BleCallback.java`.
pub(super) const OP_DISCOVER: i32 = 0;
pub(super) const OP_READ_CHAR: i32 = 1;
pub(super) const OP_WRITE_CHAR: i32 = 2;
pub(super) const OP_SET_NOTIFY: i32 = 3;
pub(super) const OP_READ_DESC: i32 = 4;
pub(super) const OP_WRITE_DESC: i32 = 5;
pub(super) const OP_MTU: i32 = 6;
pub(super) const OP_RSSI: i32 = 7;
pub(super) const OP_CONNECT: i32 = 8;

// ── Adapter-state codes ─────────────────────────────────────────────────────
// Must match the ADAPTER_* constants in `BleCallback.java`.
const ADAPTER_UNKNOWN: i32 = 0;
const ADAPTER_UNAVAILABLE: i32 = 1;
const ADAPTER_UNAUTHORIZED: i32 = 2;
const ADAPTER_POWERED_OFF: i32 = 3;
const ADAPTER_POWERED_ON: i32 = 4;

/// Maps a Java-side adapter-state code to our [`AdapterState`].
pub(super) fn map_adapter_state(code: i32) -> AdapterState {
    match code {
        ADAPTER_UNKNOWN => AdapterState::Unknown,
        ADAPTER_UNAVAILABLE => AdapterState::Unavailable,
        ADAPTER_UNAUTHORIZED => AdapterState::Unauthorized,
        ADAPTER_POWERED_OFF => AdapterState::PoweredOff,
        ADAPTER_POWERED_ON => AdapterState::PoweredOn,
        _ => AdapterState::Unknown,
    }
}

/// The GATT status value for a successful operation (matches `BluetoothGatt`).
const GATT_SUCCESS: i32 = 0;

/// The outcome of a one-shot GATT operation, handed to a [`Handler::GattOnce`].
///
/// The op code and target service/characteristic are known to the issuing call,
/// so they aren't repeated here — only the results are.
pub(super) struct GattReply {
    pub(super) status: i32,
    pub(super) value: Option<Vec<u8>>,
    pub(super) int_value: i32,
}

/// A boxed handler behind the `long` pointer the Java side calls back with.
///
/// One-shot variants are reclaimed by their native method on first fire; stream
/// variants are only borrowed and reclaimed by the subscription's cancel closure.
pub(super) enum Handler {
    /// A single GATT-op completion (connect / read / write / mtu / rssi / …).
    GattOnce(Box<dyn FnOnce(GattReply) + Send>),
    /// A single permission-flow outcome.
    PermissionOnce(Box<dyn FnOnce(Permission) + Send>),
    /// Repeated scan advertisements.
    ScanStream(Box<dyn FnMut(ScanResult) + Send>),
    /// Repeated connection-state changes for one device.
    ConnectionStream(Box<dyn FnMut(ConnectionState) + Send>),
    /// Repeated characteristic notifications; payload carried as `Result` so a
    /// GATT error status can surface to the subscriber.
    CharacteristicStream(Box<dyn FnMut(Result<Vec<u8>>) + Send>),
    /// Repeated adapter-state changes.
    AdapterStream(Box<dyn FnMut(AdapterState) + Send>),
}

// ── Native: permission result ─────────────────────────────────────────────────

// jni's `native_method!` expands to `AtomicBool::fetch_update`, deprecated
// in favor of `try_update`.
#[allow(deprecated)]
const RUST_PERMISSION_CALLBACK: NativeMethod = native_method! {
    fn rust_permission_callback(callback_ptr: jlong, permission: jint) -> (),
};

fn rust_permission_callback<'local>(
    _env: &mut Env<'local>,
    _this: JObject<'local>,
    callback_ptr: jlong,
    permission: jint,
) -> Result<()> {
    let ptr = callback_ptr as *mut Handler;
    if ptr.is_null() {
        return Ok(());
    }
    // SAFETY: the pointer came from `Box::into_raw` in `request_permission`; Java
    // invokes this at most once, so reclaiming it here is sound.
    let handler = *unsafe { Box::from_raw(ptr) };
    if let Handler::PermissionOnce(callback) = handler {
        callback(map_permission(permission));
    }
    Ok(())
}

// ── Native: one-shot GATT result ──────────────────────────────────────────────

// jni's `native_method!` expands to `AtomicBool::fetch_update`, deprecated
// in favor of `try_update`.
#[allow(deprecated)]
const RUST_GATT_RESULT: NativeMethod = native_method! {
    fn rust_gatt_result(
        op_ptr: jlong,
        op: jint,
        status: jint,
        service: JString,
        characteristic: JString,
        value: [jbyte],
        int_value: jint,
    ) -> (),
};

// Arity is fixed by the matching Java `native` declaration.
#[allow(clippy::too_many_arguments)]
fn rust_gatt_result<'local>(
    env: &mut Env<'local>,
    _this: JObject<'local>,
    op_ptr: jlong,
    _op: jint,
    status: jint,
    _service: JString<'local>,
    _characteristic: JString<'local>,
    value: JByteArray<'local>,
    int_value: jint,
) -> Result<()> {
    let ptr = op_ptr as *mut Handler;
    if ptr.is_null() {
        return Ok(());
    }
    let reply = GattReply {
        status,
        value: read_bytes(env, &value),
        int_value,
    };
    // SAFETY: the pointer came from `Box::into_raw` in the issuing op; Java fires a
    // one-shot GATT result at most once, so reclaiming it here is sound.
    let handler = *unsafe { Box::from_raw(ptr) };
    if let Handler::GattOnce(callback) = handler {
        callback(reply);
    }
    Ok(())
}

// ── Native: scan result (stream) ──────────────────────────────────────────────

// jni's `native_method!` expands to `AtomicBool::fetch_update`, deprecated
// in favor of `try_update`.
#[allow(deprecated)]
const RUST_SCAN_RESULT: NativeMethod = native_method! {
    fn rust_scan_result(
        stream_ptr: jlong,
        address: JString,
        name: JString,
        rssi: jint,
        connectable: jboolean,
        scan_record: [jbyte],
    ) -> (),
};

// Arity is fixed by the matching Java `native` declaration.
#[allow(clippy::too_many_arguments)]
fn rust_scan_result<'local>(
    env: &mut Env<'local>,
    _this: JObject<'local>,
    stream_ptr: jlong,
    address: JString<'local>,
    name: JString<'local>,
    rssi: jint,
    connectable: jboolean,
    scan_record: JByteArray<'local>,
) -> Result<()> {
    let ptr = stream_ptr as *mut Handler;
    if ptr.is_null() {
        return Ok(());
    }
    let address = read_string(env, &address).unwrap_or_default();
    let adv_name = read_string(env, &name);
    let record = read_bytes(env, &scan_record).unwrap_or_default();

    let mut result = ScanResult {
        device_id: crate::DeviceId(address),
        platform_name: adv_name.clone(),
        adv_name,
        rssi: rssi as i16,
        connectable,
        ..Default::default()
    };
    super::advertising::parse_into(&record, &mut result);

    // SAFETY: `ptr` points at a `Handler::ScanStream` boxed in `watch_scan_results`
    // and kept alive until its subscription is cancelled; we only borrow it.
    if let Handler::ScanStream(callback) = unsafe { &mut *ptr } {
        callback(result);
    }
    Ok(())
}

// ── Native: connection state (stream) ─────────────────────────────────────────

// jni's `native_method!` expands to `AtomicBool::fetch_update`, deprecated
// in favor of `try_update`.
#[allow(deprecated)]
const RUST_CONNECTION_STATE: NativeMethod = native_method! {
    fn rust_connection_state(stream_ptr: jlong, state: jint, status: jint) -> (),
};

fn rust_connection_state<'local>(
    _env: &mut Env<'local>,
    _this: JObject<'local>,
    stream_ptr: jlong,
    state: jint,
    status: jint,
) -> Result<()> {
    let ptr = stream_ptr as *mut Handler;
    if ptr.is_null() {
        return Ok(());
    }
    let connection_state = if state == 1 {
        ConnectionState::Connected
    } else {
        let reason = (status != GATT_SUCCESS).then(|| format!("gatt status {status}"));
        ConnectionState::Disconnected(reason)
    };
    // SAFETY: `ptr` points at a `Handler::ConnectionStream` kept alive until cancel.
    if let Handler::ConnectionStream(callback) = unsafe { &mut *ptr } {
        callback(connection_state);
    }
    Ok(())
}

// ── Native: characteristic notification (stream) ──────────────────────────────

// jni's `native_method!` expands to `AtomicBool::fetch_update`, deprecated
// in favor of `try_update`.
#[allow(deprecated)]
const RUST_CHARACTERISTIC_CHANGED: NativeMethod = native_method! {
    fn rust_characteristic_changed(
        stream_ptr: jlong,
        service: JString,
        characteristic: JString,
        value: [jbyte],
    ) -> (),
};

fn rust_characteristic_changed<'local>(
    env: &mut Env<'local>,
    _this: JObject<'local>,
    stream_ptr: jlong,
    _service: JString<'local>,
    _characteristic: JString<'local>,
    value: JByteArray<'local>,
) -> Result<()> {
    let ptr = stream_ptr as *mut Handler;
    if ptr.is_null() {
        return Ok(());
    }
    let bytes = read_bytes(env, &value).unwrap_or_default();
    // SAFETY: `ptr` points at a `Handler::CharacteristicStream` kept alive until
    // its subscription is cancelled; we only borrow it.
    if let Handler::CharacteristicStream(callback) = unsafe { &mut *ptr } {
        callback(Ok(bytes));
    }
    Ok(())
}

// ── Native: adapter state (stream) ────────────────────────────────────────────

// jni's `native_method!` expands to `AtomicBool::fetch_update`, deprecated
// in favor of `try_update`.
#[allow(deprecated)]
const RUST_ADAPTER_STATE: NativeMethod = native_method! {
    fn rust_adapter_state(stream_ptr: jlong, state: jint) -> (),
};

fn rust_adapter_state<'local>(
    _env: &mut Env<'local>,
    _this: JObject<'local>,
    stream_ptr: jlong,
    state: jint,
) -> Result<()> {
    let ptr = stream_ptr as *mut Handler;
    if ptr.is_null() {
        return Ok(());
    }
    // SAFETY: `ptr` points at a `Handler::AdapterStream` kept alive until cancel.
    if let Handler::AdapterStream(callback) = unsafe { &mut *ptr } {
        callback(map_adapter_state(state));
    }
    Ok(())
}

// ── Small JNI helpers ─────────────────────────────────────────────────────────

/// Reads a Java `String` into an owned `String`, treating null as `None`.
fn read_string(env: &mut Env<'_>, s: &JString<'_>) -> Option<String> {
    if s.is_null() {
        return None;
    }
    s.try_to_string(env).ok()
}

/// Reads a Java `byte[]` into an owned `Vec<u8>`, treating null as `None`.
fn read_bytes(env: &mut Env<'_>, array: &JByteArray<'_>) -> Option<Vec<u8>> {
    if array.is_null() {
        return None;
    }
    let signed = env.convert_byte_array(array).ok()?;
    Some(signed)
}

// ── Class loading + registration ──────────────────────────────────────────────

static BLE_CALLBACK: OnceLock<Global<JClass<'static>>> = OnceLock::new();
static PERMISSION_FRAGMENT: OnceLock<Global<JClass<'static>>> = OnceLock::new();

/// Returns the (cached) `BleCallback` class, loading + registering once.
pub(super) fn get_ble_class(env: &mut Env<'_>) -> Result<&'static Global<JClass<'static>>> {
    if let Some(class) = BLE_CALLBACK.get() {
        return Ok(class);
    }
    let class = load_class(env, BLE_CALLBACK_CLASS)?;
    // SAFETY: each `NativeMethod` is generated from its Rust signature by
    // `native_method!`, matching the `native` declaration in `BleCallback.java`.
    unsafe {
        env.register_native_methods(
            &class,
            &[
                RUST_GATT_RESULT,
                RUST_SCAN_RESULT,
                RUST_CONNECTION_STATE,
                RUST_CHARACTERISTIC_CHANGED,
                RUST_ADAPTER_STATE,
            ],
        )
    }?;
    let global = env.new_global_ref(class)?;
    Ok(BLE_CALLBACK.get_or_init(|| global))
}

/// Returns the (cached) `BlePermissionFragment` class, loading + registering once.
pub(super) fn get_permission_class(env: &mut Env<'_>) -> Result<&'static Global<JClass<'static>>> {
    if let Some(class) = PERMISSION_FRAGMENT.get() {
        return Ok(class);
    }
    let class = load_class(env, PERMISSION_FRAGMENT_CLASS)?;
    // SAFETY: `RUST_PERMISSION_CALLBACK` is generated from the Rust signature by
    // `native_method!`, matching the `native` declaration in the Java class.
    unsafe { env.register_native_methods(&class, &[RUST_PERMISSION_CALLBACK]) }?;
    let global = env.new_global_ref(class)?;
    Ok(PERMISSION_FRAGMENT.get_or_init(|| global))
}

fn load_class<'a>(env: &mut Env<'a>, class_name: &str) -> Result<JClass<'a>> {
    const IN_MEMORY_LOADER: &JNIStr = jni::jni_str!("dalvik/system/InMemoryDexClassLoader");

    // SAFETY: the byte buffer only needs to outlive the `loadClass` call below, and
    // `BLE_BYTECODE` is a `'static` slice.
    let byte_buffer = unsafe {
        env.new_direct_byte_buffer(BLE_BYTECODE.as_ptr() as *mut u8, BLE_BYTECODE.len())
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
