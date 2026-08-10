//! Android BLE backend.
//!
//! All work goes through two bundled Java helpers (compiled to a single dex by
//! `build.rs` and loaded with `InMemoryDexClassLoader` — see [`callback`]):
//!
//! * `BleCallback` wraps the framework Bluetooth stack: [`BluetoothLeScanner`] for
//!   scanning and [`BluetoothGatt`] for per-device connect / discover / read /
//!   write / notify / mtu / bond. It uses only public framework APIs, so there's
//!   no third-party dependency and it can be bundled as a plain dex.
//! * `BlePermissionFragment` is a headless `Fragment` that runs the runtime
//!   permission flow (`BLUETOOTH_SCAN` / `BLUETOOTH_CONNECT` on API 31+, else
//!   `ACCESS_FINE_LOCATION`).
//!
//! Blocking one-shot operations park a channel and wait for the matching Java
//! callback; streams keep a boxed handler alive until the [`Subscription`] is
//! cancelled. GATT allows one outstanding operation per connection, so each
//! blocking op runs to completion before the next begins.
//!
//! [`BluetoothLeScanner`]: https://developer.android.com/reference/android/bluetooth/le/BluetoothLeScanner
//! [`BluetoothGatt`]: https://developer.android.com/reference/android/bluetooth/BluetoothGatt

mod advertising;
mod callback;

use std::sync::Mutex;
use std::sync::mpsc::{self, RecvTimeoutError};

use jni::{
    Env, JValue,
    objects::{JObject, JString},
};

use callback::{GattReply, Handler, Permission};

use crate::{
    AdapterState, AdapterStateCallback, Characteristic, CharacteristicCallback,
    CharacteristicProperties, ConnectionStateCallback, Descriptor, DeviceId, Error, Result,
    ScanFilter, ScanResult, ScanResultCallback, Service, Subscription, WriteType,
};

use crate::DEFAULT_TIMEOUT;

/// Runs `f` with the JNI env + current activity, mapping env-acquisition failures
/// to [`Error::AndroidEnvironment`]. Only the permission prompt needs the
/// activity.
fn with_activity<T>(f: impl FnOnce(&mut Env<'_>, &JObject<'_>) -> Result<T>) -> Result<T> {
    match viso_android_env::with_activity(|env, activity| f(env, activity)) {
        Ok(inner) => inner,
        Err(_) => Err(Error::AndroidEnvironment),
    }
}

/// Runs `f` with the JNI env + the Application context, which outlives any
/// one activity: watches, scans and GATT connections made through it stay
/// valid across activity recreation and can be stopped with no activity
/// shown. Env-acquisition failures map to [`Error::AndroidEnvironment`].
fn with_application<T>(f: impl FnOnce(&mut Env<'_>, &JObject<'_>) -> Result<T>) -> Result<T> {
    match viso_android_env::with_application(|env, context| f(env, context)) {
        Ok(inner) => inner,
        Err(_) => Err(Error::AndroidEnvironment),
    }
}

/// A `Send` wrapper so a raw handler pointer can cross into a cancel closure
/// (which may run on any thread).
struct SendPtr(*mut Handler);
// SAFETY: the pointer is an owned boxed `Handler` only dereferenced from the JNI
// callback thread and reclaimed exactly once, in the cancel closure.
unsafe impl Send for SendPtr {}

// ── Support / adapter ─────────────────────────────────────────────────────────

pub(crate) fn is_supported() -> Result<bool> {
    with_application(|env, context| {
        let class = callback::get_ble_class(env)?;
        let supported = env
            .call_static_method(
                class,
                jni::jni_str!("isSupported"),
                jni::jni_sig!("(Landroid/content/Context;)Z"),
                &[JValue::Object(context)],
            )?
            .z()?;
        Ok(supported)
    })
}

pub(crate) fn adapter_state() -> Result<AdapterState> {
    with_application(|env, context| {
        let class = callback::get_ble_class(env)?;
        let code = env
            .call_static_method(
                class,
                jni::jni_str!("adapterState"),
                jni::jni_sig!("(Landroid/content/Context;)I"),
                &[JValue::Object(context)],
            )?
            .i()?;
        Ok(callback::map_adapter_state(code))
    })
}

pub(crate) fn watch_adapter_state(on_change: AdapterStateCallback) -> Result<Subscription> {
    let handler = Handler::AdapterStream(on_change);
    let ptr = Box::into_raw(Box::new(handler));

    let started = with_application(|env, context| {
        let class = callback::get_ble_class(env)?;
        env.call_static_method(
            class,
            jni::jni_str!("startAdapterWatch"),
            jni::jni_sig!("(Landroid/content/Context;J)V"),
            &[JValue::Object(context), JValue::Long(ptr as i64)],
        )?;
        Ok(())
    });

    if let Err(err) = started {
        // SAFETY: Java never began the watch, so reclaim the handler here.
        let _ = unsafe { Box::from_raw(ptr) };
        return Err(err);
    }

    let ptr = SendPtr(ptr);
    Ok(Subscription::new(move || {
        let ptr = ptr;
        let stream = ptr.0 as i64;
        let _ = with_application(|env, context| {
            let class = callback::get_ble_class(env)?;
            env.call_static_method(
                class,
                jni::jni_str!("stopAdapterWatch"),
                jni::jni_sig!("(Landroid/content/Context;J)V"),
                &[JValue::Object(context), JValue::Long(stream)],
            )?;
            Ok(())
        });
        // SAFETY: the watch is stopped; reclaim the boxed handler exactly once.
        let _ = unsafe { Box::from_raw(ptr.0) };
    }))
}

// ── Permission (internal) ─────────────────────────────────────────────────────

/// Requests Bluetooth permission and blocks for the outcome, mapping it to a
/// `Result`. Called before scanning / connecting.
fn ensure_permission() -> Result<()> {
    match request_permission()? {
        Permission::Granted => Ok(()),
        Permission::Denied | Permission::DeniedForever => Err(Error::PermissionDenied),
        Permission::UnableToDetermine => Ok(()),
    }
}

fn request_permission() -> Result<Permission> {
    let (tx, rx) = mpsc::channel::<Permission>();

    let handler = Handler::PermissionOnce(Box::new(move |permission| {
        let _ = tx.send(permission);
    }));
    let ptr = Box::into_raw(Box::new(handler));

    let started = with_activity(|env, activity| {
        let class = callback::get_permission_class(env)?;
        let started = env
            .call_static_method(
                class,
                jni::jni_str!("requestPermission"),
                jni::jni_sig!("(Landroid/app/Activity;J)Z"),
                &[JValue::Object(activity), JValue::Long(ptr as i64)],
            )?
            .z()?;
        Ok(started)
    });

    match started {
        Ok(true) => {}
        Ok(false) => {
            // SAFETY: Java declined to start and never took the pointer.
            let _ = unsafe { Box::from_raw(ptr) };
            return Err(Error::PermissionDenied);
        }
        Err(err) => {
            // SAFETY: as above; Java never claimed the pointer.
            let _ = unsafe { Box::from_raw(ptr) };
            return Err(err);
        }
    }

    // No answer in time is no grant: the prompt may still be up, or the flow
    // was lost. A late answer goes to the dropped receiver and is ignored.
    match rx.recv_timeout(DEFAULT_TIMEOUT) {
        Ok(permission) => Ok(permission),
        Err(RecvTimeoutError::Timeout) => Err(Error::Timeout),
        Err(RecvTimeoutError::Disconnected) => Err(Error::Unknown),
    }
}

// ── Scanning ──────────────────────────────────────────────────────────────────

/// The filter for the current scan.
///
/// Android's scanner delivers every advertisement, so we apply the filter on the
/// Rust side (in the [`Handler::ScanStream`] wrapper installed by
/// [`watch_scan_results`]). `start_scan` records the filter here; the watcher
/// reads it when it subscribes.
static ACTIVE_FILTER: Mutex<Option<ScanFilter>> = Mutex::new(None);

pub(crate) fn start_scan(filter: ScanFilter) -> Result<()> {
    // The filter is applied on the Rust side in `watch_scan_results`; here we just
    // record it, make sure permission is granted, and start the scanner.
    *ACTIVE_FILTER.lock().unwrap() = Some(filter);
    ensure_permission()?;
    with_application(|env, context| {
        let class = callback::get_ble_class(env)?;
        let started = env
            .call_static_method(
                class,
                jni::jni_str!("startScan"),
                jni::jni_sig!("(Landroid/content/Context;J)Z"),
                // The scan stream pointer is registered by `watch_scan_results`; if
                // scanning is started without a watcher, results are simply dropped.
                &[JValue::Object(context), JValue::Long(0)],
            )?
            .z()?;
        if !started {
            return Err(Error::AdapterOff);
        }
        Ok(())
    })
}

pub(crate) fn stop_scan() -> Result<()> {
    with_application(|env, context| {
        let class = callback::get_ble_class(env)?;
        env.call_static_method(
            class,
            jni::jni_str!("stopScan"),
            jni::jni_sig!("(Landroid/content/Context;)V"),
            &[JValue::Object(context)],
        )?;
        Ok(())
    })
}

pub(crate) fn watch_scan_results(mut on_result: ScanResultCallback) -> Result<Subscription> {
    ensure_permission()?;
    // Apply the filter recorded by `start_scan` on the Rust side, since Android's
    // scanner reports every advertisement. No filter set means report everything.
    let filter = ACTIVE_FILTER.lock().unwrap().clone().unwrap_or_default();
    let filtered = move |result: ScanResult| {
        if filter.matches(&result) {
            on_result(result);
        }
    };
    let handler = Handler::ScanStream(Box::new(filtered));
    let ptr = Box::into_raw(Box::new(handler));

    // Register the stream pointer *and* (re)start scanning against it.
    let started = with_application(|env, context| {
        let class = callback::get_ble_class(env)?;
        env.call_static_method(
            class,
            jni::jni_str!("startScan"),
            jni::jni_sig!("(Landroid/content/Context;J)Z"),
            &[JValue::Object(context), JValue::Long(ptr as i64)],
        )?
        .z()
        .map_err(Into::into)
    });

    match started {
        Ok(true) => {}
        Ok(false) => {
            // SAFETY: Java never began the scan, so reclaim the handler here.
            let _ = unsafe { Box::from_raw(ptr) };
            return Err(Error::AdapterOff);
        }
        Err(err) => {
            // SAFETY: as above; Java never claimed the pointer.
            let _ = unsafe { Box::from_raw(ptr) };
            return Err(err);
        }
    }

    let ptr = SendPtr(ptr);
    Ok(Subscription::new(move || {
        let ptr = ptr;
        let _ = with_application(|env, context| {
            let class = callback::get_ble_class(env)?;
            env.call_static_method(
                class,
                jni::jni_str!("stopScan"),
                jni::jni_sig!("(Landroid/content/Context;)V"),
                &[JValue::Object(context)],
            )?;
            Ok(())
        });
        // SAFETY: scanning is stopped; reclaim the boxed handler exactly once.
        let _ = unsafe { Box::from_raw(ptr.0) };
    }))
}

// ── Connected devices / names ─────────────────────────────────────────────────

pub(crate) fn connected_devices() -> Result<Vec<DeviceId>> {
    with_application(|env, context| {
        let class = callback::get_ble_class(env)?;
        let joined = env
            .call_static_method(
                class,
                jni::jni_str!("connectedDevices"),
                jni::jni_sig!("(Landroid/content/Context;)Ljava/lang/String;"),
                &[JValue::Object(context)],
            )?
            .l()?;
        if joined.is_null() {
            return Ok(Vec::new());
        }
        let joined = env.cast_local::<JString>(joined)?.try_to_string(env)?;
        Ok(joined
            .lines()
            .filter(|l| !l.is_empty())
            .map(|l| DeviceId(l.to_owned()))
            .collect())
    })
}

pub(crate) fn platform_name(id: &DeviceId) -> Result<Option<String>> {
    with_application(|env, context| {
        let class = callback::get_ble_class(env)?;
        let address = env.new_string(&id.0)?;
        let name = env
            .call_static_method(
                class,
                jni::jni_str!("platformName"),
                jni::jni_sig!("(Landroid/content/Context;Ljava/lang/String;)Ljava/lang/String;"),
                &[
                    JValue::Object(context),
                    JValue::Object(&JObject::from(address)),
                ],
            )?
            .l()?;
        if name.is_null() {
            return Ok(None);
        }
        let name = env.cast_local::<JString>(name)?;
        Ok(Some(name.try_to_string(env)?))
    })
}

// ── Connect / disconnect ──────────────────────────────────────────────────────

pub(crate) fn connect(id: &DeviceId) -> Result<()> {
    ensure_permission()?;
    let address = id.0.clone();
    run_gatt_op(callback::OP_CONNECT, move |env, context, ptr| {
        let class = callback::get_ble_class(env)?;
        let addr = env.new_string(&address)?;
        env.call_static_method(
            class,
            jni::jni_str!("connect"),
            jni::jni_sig!("(Landroid/content/Context;Ljava/lang/String;J)Z"),
            &[
                JValue::Object(context),
                JValue::Object(&JObject::from(addr)),
                JValue::Long(ptr),
            ],
        )?
        .z()
        .map_err(Into::into)
    })
    .map(|_reply| ())
}

pub(crate) fn disconnect(id: &DeviceId) -> Result<()> {
    with_application(|env, context| {
        let class = callback::get_ble_class(env)?;
        let address = env.new_string(&id.0)?;
        env.call_static_method(
            class,
            jni::jni_str!("disconnect"),
            jni::jni_sig!("(Landroid/content/Context;Ljava/lang/String;)V"),
            &[
                JValue::Object(context),
                JValue::Object(&JObject::from(address)),
            ],
        )?;
        Ok(())
    })
}

pub(crate) fn is_connected(id: &DeviceId) -> Result<bool> {
    with_application(|env, context| {
        let class = callback::get_ble_class(env)?;
        let address = env.new_string(&id.0)?;
        let connected = env
            .call_static_method(
                class,
                jni::jni_str!("isConnected"),
                jni::jni_sig!("(Landroid/content/Context;Ljava/lang/String;)Z"),
                &[
                    JValue::Object(context),
                    JValue::Object(&JObject::from(address)),
                ],
            )?
            .z()?;
        Ok(connected)
    })
}

pub(crate) fn watch_connection_state(
    id: &DeviceId,
    on_change: ConnectionStateCallback,
) -> Result<Subscription> {
    let handler = Handler::ConnectionStream(on_change);
    let ptr = Box::into_raw(Box::new(handler));
    let address = id.0.clone();

    let started = with_application(|env, _context| {
        let class = callback::get_ble_class(env)?;
        let addr = env.new_string(&address)?;
        env.call_static_method(
            class,
            jni::jni_str!("watchConnectionState"),
            jni::jni_sig!("(Ljava/lang/String;J)V"),
            &[
                JValue::Object(&JObject::from(addr)),
                JValue::Long(ptr as i64),
            ],
        )?;
        Ok(())
    });

    if let Err(err) = started {
        // SAFETY: Java never began the watch, so reclaim the handler here.
        let _ = unsafe { Box::from_raw(ptr) };
        return Err(err);
    }

    let ptr = SendPtr(ptr);
    let address = id.0.clone();
    Ok(Subscription::new(move || {
        let ptr = ptr;
        let address = address;
        let _ = with_application(|env, _context| {
            let class = callback::get_ble_class(env)?;
            let addr = env.new_string(&address)?;
            env.call_static_method(
                class,
                jni::jni_str!("unwatchConnectionState"),
                jni::jni_sig!("(Ljava/lang/String;)V"),
                &[JValue::Object(&JObject::from(addr))],
            )?;
            Ok(())
        });
        // SAFETY: the watch is unregistered; reclaim the boxed handler once.
        let _ = unsafe { Box::from_raw(ptr.0) };
    }))
}

// ── One-shot GATT operations ──────────────────────────────────────────────────

pub(crate) fn read_rssi(id: &DeviceId) -> Result<i16> {
    let address = id.0.clone();
    let reply = run_gatt_op(callback::OP_RSSI, move |env, _context, ptr| {
        let class = callback::get_ble_class(env)?;
        let addr = env.new_string(&address)?;
        env.call_static_method(
            class,
            jni::jni_str!("readRssi"),
            jni::jni_sig!("(Ljava/lang/String;J)Z"),
            &[JValue::Object(&JObject::from(addr)), JValue::Long(ptr)],
        )?
        .z()
        .map_err(Into::into)
    })?;
    Ok(reply.int_value as i16)
}

pub(crate) fn request_mtu(id: &DeviceId, mtu: u16) -> Result<u16> {
    let address = id.0.clone();
    let reply = run_gatt_op(callback::OP_MTU, move |env, _context, ptr| {
        let class = callback::get_ble_class(env)?;
        let addr = env.new_string(&address)?;
        env.call_static_method(
            class,
            jni::jni_str!("requestMtu"),
            jni::jni_sig!("(Ljava/lang/String;IJ)Z"),
            &[
                JValue::Object(&JObject::from(addr)),
                JValue::Int(mtu as i32),
                JValue::Long(ptr),
            ],
        )?
        .z()
        .map_err(Into::into)
    })?;
    Ok(reply.int_value as u16)
}

pub(crate) fn discover_services(id: &DeviceId) -> Result<Vec<Service>> {
    let address = id.0.clone();
    run_gatt_op(callback::OP_DISCOVER, move |env, _context, ptr| {
        let class = callback::get_ble_class(env)?;
        let addr = env.new_string(&address)?;
        env.call_static_method(
            class,
            jni::jni_str!("discoverServices"),
            jni::jni_sig!("(Ljava/lang/String;J)Z"),
            &[JValue::Object(&JObject::from(addr)), JValue::Long(ptr)],
        )?
        .z()
        .map_err(Into::into)
    })?;

    // The GATT tree is now cached in Java; fetch its serialized description.
    with_application(|env, _context| {
        let class = callback::get_ble_class(env)?;
        let addr = env.new_string(&id.0)?;
        let desc = env
            .call_static_method(
                class,
                jni::jni_str!("describeServices"),
                jni::jni_sig!("(Ljava/lang/String;)Ljava/lang/String;"),
                &[JValue::Object(&JObject::from(addr))],
            )?
            .l()?;
        if desc.is_null() {
            return Err(Error::NotConnected);
        }
        let desc = env.cast_local::<JString>(desc)?.try_to_string(env)?;
        Ok(parse_services(&desc))
    })
}

pub(crate) fn read_characteristic(
    id: &DeviceId,
    service: uuid::Uuid,
    characteristic: uuid::Uuid,
) -> Result<Vec<u8>> {
    let address = id.0.clone();
    let (svc, ch) = (service.to_string(), characteristic.to_string());
    let reply = run_gatt_op(callback::OP_READ_CHAR, move |env, _context, ptr| {
        let class = callback::get_ble_class(env)?;
        let addr = env.new_string(&address)?;
        let svc = env.new_string(&svc)?;
        let ch = env.new_string(&ch)?;
        env.call_static_method(
            class,
            jni::jni_str!("readCharacteristic"),
            jni::jni_sig!("(Ljava/lang/String;Ljava/lang/String;Ljava/lang/String;J)Z"),
            &[
                JValue::Object(&JObject::from(addr)),
                JValue::Object(&JObject::from(svc)),
                JValue::Object(&JObject::from(ch)),
                JValue::Long(ptr),
            ],
        )?
        .z()
        .map_err(Into::into)
    })?;
    Ok(reply.value.unwrap_or_default())
}

pub(crate) fn write_characteristic(
    id: &DeviceId,
    service: uuid::Uuid,
    characteristic: uuid::Uuid,
    value: &[u8],
    write_type: WriteType,
) -> Result<()> {
    let address = id.0.clone();
    let (svc, ch) = (service.to_string(), characteristic.to_string());
    let value = value.to_vec();
    let with_response = matches!(write_type, WriteType::WithResponse);
    run_gatt_op(callback::OP_WRITE_CHAR, move |env, _context, ptr| {
        let class = callback::get_ble_class(env)?;
        let addr = env.new_string(&address)?;
        let svc = env.new_string(&svc)?;
        let ch = env.new_string(&ch)?;
        let bytes = env.byte_array_from_slice(&value)?;
        env.call_static_method(
            class,
            jni::jni_str!("writeCharacteristic"),
            jni::jni_sig!("(Ljava/lang/String;Ljava/lang/String;Ljava/lang/String;[BZJ)Z"),
            &[
                JValue::Object(&JObject::from(addr)),
                JValue::Object(&JObject::from(svc)),
                JValue::Object(&JObject::from(ch)),
                JValue::Object(&JObject::from(bytes)),
                JValue::Bool(with_response),
                JValue::Long(ptr),
            ],
        )?
        .z()
        .map_err(Into::into)
    })
    .map(|_reply| ())
}

pub(crate) fn set_notify(
    id: &DeviceId,
    service: uuid::Uuid,
    characteristic: uuid::Uuid,
    enable: bool,
) -> Result<()> {
    let address = id.0.clone();
    let (svc, ch) = (service.to_string(), characteristic.to_string());
    run_gatt_op(callback::OP_SET_NOTIFY, move |env, _context, ptr| {
        let class = callback::get_ble_class(env)?;
        let addr = env.new_string(&address)?;
        let svc = env.new_string(&svc)?;
        let ch = env.new_string(&ch)?;
        env.call_static_method(
            class,
            jni::jni_str!("setNotify"),
            jni::jni_sig!("(Ljava/lang/String;Ljava/lang/String;Ljava/lang/String;ZJ)Z"),
            &[
                JValue::Object(&JObject::from(addr)),
                JValue::Object(&JObject::from(svc)),
                JValue::Object(&JObject::from(ch)),
                JValue::Bool(enable),
                JValue::Long(ptr),
            ],
        )?
        .z()
        .map_err(Into::into)
    })
    .map(|_reply| ())
}

pub(crate) fn watch_characteristic(
    id: &DeviceId,
    service: uuid::Uuid,
    characteristic: uuid::Uuid,
    on_value: CharacteristicCallback,
) -> Result<Subscription> {
    let handler = Handler::CharacteristicStream(on_value);
    let ptr = Box::into_raw(Box::new(handler));
    let address = id.0.clone();
    let (svc, ch) = (service.to_string(), characteristic.to_string());

    let started = with_application(|env, _context| {
        let class = callback::get_ble_class(env)?;
        let addr = env.new_string(&address)?;
        let svc = env.new_string(&svc)?;
        let ch = env.new_string(&ch)?;
        env.call_static_method(
            class,
            jni::jni_str!("watchCharacteristic"),
            jni::jni_sig!("(Ljava/lang/String;Ljava/lang/String;Ljava/lang/String;J)V"),
            &[
                JValue::Object(&JObject::from(addr)),
                JValue::Object(&JObject::from(svc)),
                JValue::Object(&JObject::from(ch)),
                JValue::Long(ptr as i64),
            ],
        )?;
        Ok(())
    });

    if let Err(err) = started {
        // SAFETY: Java never began the watch, so reclaim the handler here.
        let _ = unsafe { Box::from_raw(ptr) };
        return Err(err);
    }

    let ptr = SendPtr(ptr);
    let (address, svc, ch) = (
        id.0.clone(),
        service.to_string(),
        characteristic.to_string(),
    );
    Ok(Subscription::new(move || {
        let ptr = ptr;
        let (address, svc, ch) = (address, svc, ch);
        let _ = with_application(|env, _context| {
            let class = callback::get_ble_class(env)?;
            let addr = env.new_string(&address)?;
            let svc = env.new_string(&svc)?;
            let ch = env.new_string(&ch)?;
            env.call_static_method(
                class,
                jni::jni_str!("unwatchCharacteristic"),
                jni::jni_sig!("(Ljava/lang/String;Ljava/lang/String;Ljava/lang/String;)V"),
                &[
                    JValue::Object(&JObject::from(addr)),
                    JValue::Object(&JObject::from(svc)),
                    JValue::Object(&JObject::from(ch)),
                ],
            )?;
            Ok(())
        });
        // SAFETY: the watch is unregistered; reclaim the boxed handler once.
        let _ = unsafe { Box::from_raw(ptr.0) };
    }))
}

pub(crate) fn read_descriptor(
    id: &DeviceId,
    service: uuid::Uuid,
    characteristic: uuid::Uuid,
    descriptor: uuid::Uuid,
) -> Result<Vec<u8>> {
    let address = id.0.clone();
    let (svc, ch, de) = (
        service.to_string(),
        characteristic.to_string(),
        descriptor.to_string(),
    );
    let reply = run_gatt_op(callback::OP_READ_DESC, move |env, _context, ptr| {
        let class = callback::get_ble_class(env)?;
        let addr = env.new_string(&address)?;
        let svc = env.new_string(&svc)?;
        let ch = env.new_string(&ch)?;
        let de = env.new_string(&de)?;
        env.call_static_method(
            class,
            jni::jni_str!("readDescriptor"),
            jni::jni_sig!(
                "(Ljava/lang/String;Ljava/lang/String;Ljava/lang/String;Ljava/lang/String;J)Z"
            ),
            &[
                JValue::Object(&JObject::from(addr)),
                JValue::Object(&JObject::from(svc)),
                JValue::Object(&JObject::from(ch)),
                JValue::Object(&JObject::from(de)),
                JValue::Long(ptr),
            ],
        )?
        .z()
        .map_err(Into::into)
    })?;
    Ok(reply.value.unwrap_or_default())
}

pub(crate) fn write_descriptor(
    id: &DeviceId,
    service: uuid::Uuid,
    characteristic: uuid::Uuid,
    descriptor: uuid::Uuid,
    value: &[u8],
) -> Result<()> {
    let address = id.0.clone();
    let (svc, ch, de) = (
        service.to_string(),
        characteristic.to_string(),
        descriptor.to_string(),
    );
    let value = value.to_vec();
    run_gatt_op(callback::OP_WRITE_DESC, move |env, _context, ptr| {
        let class = callback::get_ble_class(env)?;
        let addr = env.new_string(&address)?;
        let svc = env.new_string(&svc)?;
        let ch = env.new_string(&ch)?;
        let de = env.new_string(&de)?;
        let bytes = env.byte_array_from_slice(&value)?;
        env.call_static_method(
            class,
            jni::jni_str!("writeDescriptor"),
            jni::jni_sig!(
                "(Ljava/lang/String;Ljava/lang/String;Ljava/lang/String;Ljava/lang/String;[BJ)Z"
            ),
            &[
                JValue::Object(&JObject::from(addr)),
                JValue::Object(&JObject::from(svc)),
                JValue::Object(&JObject::from(ch)),
                JValue::Object(&JObject::from(de)),
                JValue::Object(&JObject::from(bytes)),
                JValue::Long(ptr),
            ],
        )?
        .z()
        .map_err(Into::into)
    })
    .map(|_reply| ())
}

// ── Bonding ───────────────────────────────────────────────────────────────────

pub(crate) fn create_bond(id: &DeviceId) -> Result<()> {
    with_application(|env, context| {
        let class = callback::get_ble_class(env)?;
        let addr = env.new_string(&id.0)?;
        let ok = env
            .call_static_method(
                class,
                jni::jni_str!("createBond"),
                jni::jni_sig!("(Landroid/content/Context;Ljava/lang/String;)Z"),
                &[
                    JValue::Object(context),
                    JValue::Object(&JObject::from(addr)),
                ],
            )?
            .z()?;
        if ok { Ok(()) } else { Err(Error::Unknown) }
    })
}

pub(crate) fn remove_bond(id: &DeviceId) -> Result<()> {
    with_application(|env, context| {
        let class = callback::get_ble_class(env)?;
        let addr = env.new_string(&id.0)?;
        let ok = env
            .call_static_method(
                class,
                jni::jni_str!("removeBond"),
                jni::jni_sig!("(Landroid/content/Context;Ljava/lang/String;)Z"),
                &[
                    JValue::Object(context),
                    JValue::Object(&JObject::from(addr)),
                ],
            )?
            .z()?;
        if ok { Ok(()) } else { Err(Error::Unknown) }
    })
}

// ── One-shot GATT op plumbing ──────────────────────────────────────────────────

/// Boxes a one-shot [`Handler::GattOnce`], hands its pointer to `start` (which
/// issues the Java call and returns whether it was accepted), and blocks for the
/// matching `rustGattResult`. Maps a non-success GATT status to an error.
fn run_gatt_op(
    op: i32,
    start: impl FnOnce(&mut Env<'_>, &JObject<'_>, i64) -> Result<bool>,
) -> Result<GattReply> {
    let (tx, rx) = mpsc::channel::<GattReply>();
    let handler = Handler::GattOnce(Box::new(move |reply| {
        let _ = tx.send(reply);
    }));
    let ptr = Box::into_raw(Box::new(handler));

    let started = with_application(|env, context| start(env, context, ptr as i64));

    match started {
        Ok(true) => {}
        Ok(false) => {
            // SAFETY: Java never accepted the op, so it never took the pointer.
            let _ = unsafe { Box::from_raw(ptr) };
            return Err(gatt_start_error(op));
        }
        Err(err) => {
            // SAFETY: as above; Java never claimed the pointer.
            let _ = unsafe { Box::from_raw(ptr) };
            return Err(err);
        }
    }

    match rx.recv_timeout(DEFAULT_TIMEOUT) {
        Ok(reply) => {
            if reply.status == 0 {
                Ok(reply)
            } else {
                Err(Error::Platform(format!("gatt status {}", reply.status)))
            }
        }
        Err(RecvTimeoutError::Timeout) => Err(Error::Timeout),
        Err(RecvTimeoutError::Disconnected) => Err(Error::Unknown),
    }
}

/// The error to report when a GATT op couldn't even be started.
fn gatt_start_error(op: i32) -> Error {
    match op {
        callback::OP_DISCOVER
        | callback::OP_READ_CHAR
        | callback::OP_WRITE_CHAR
        | callback::OP_SET_NOTIFY
        | callback::OP_MTU
        | callback::OP_RSSI
        | callback::OP_CONNECT => Error::NotConnected,
        callback::OP_READ_DESC | callback::OP_WRITE_DESC => Error::CharacteristicNotFound,
        _ => Error::Unknown,
    }
}

// ── Parsing helpers ─────────────────────────────────────────────────────────────

/// Parses the tab-separated GATT description produced by `describeServices`.
fn parse_services(desc: &str) -> Vec<Service> {
    let mut services: Vec<Service> = Vec::new();
    for line in desc.lines() {
        let mut cols = line.split('\t');
        match cols.next() {
            Some("S") => {
                let uuid = cols.next().and_then(|s| uuid::Uuid::parse_str(s).ok());
                let is_primary = cols.next() == Some("true");
                if let Some(uuid) = uuid {
                    services.push(Service {
                        uuid,
                        is_primary,
                        characteristics: Vec::new(),
                    });
                }
            }
            Some("C") => {
                let svc = cols.next().and_then(|s| uuid::Uuid::parse_str(s).ok());
                let ch = cols.next().and_then(|s| uuid::Uuid::parse_str(s).ok());
                let instance_id = cols.next().and_then(|s| s.parse::<i32>().ok()).unwrap_or(0);
                let props = cols.next().and_then(|s| s.parse::<i32>().ok()).unwrap_or(0);
                if let (Some(svc), Some(ch)) = (svc, ch)
                    && let Some(service) = services.iter_mut().find(|s| s.uuid == svc)
                {
                    service.characteristics.push(Characteristic {
                        service_uuid: svc,
                        uuid: ch,
                        instance_id: instance_id as u32,
                        properties: map_properties(props),
                        descriptors: Vec::new(),
                    });
                }
            }
            Some("D") => {
                let svc = cols.next().and_then(|s| uuid::Uuid::parse_str(s).ok());
                let ch = cols.next().and_then(|s| uuid::Uuid::parse_str(s).ok());
                let de = cols.next().and_then(|s| uuid::Uuid::parse_str(s).ok());
                if let (Some(svc), Some(ch), Some(de)) = (svc, ch, de)
                    && let Some(service) = services.iter_mut().find(|s| s.uuid == svc)
                    && let Some(characteristic) =
                        service.characteristics.iter_mut().find(|c| c.uuid == ch)
                {
                    characteristic.descriptors.push(Descriptor {
                        service_uuid: svc,
                        characteristic_uuid: ch,
                        uuid: de,
                    });
                }
            }
            _ => {}
        }
    }
    services
}

/// Maps Android `BluetoothGattCharacteristic` property bits to our flags.
fn map_properties(props: i32) -> CharacteristicProperties {
    // Android's PROPERTY_* bit values.
    const BROADCAST: i32 = 0x01;
    const READ: i32 = 0x02;
    const WRITE_NO_RESPONSE: i32 = 0x04;
    const WRITE: i32 = 0x08;
    const NOTIFY: i32 = 0x10;
    const INDICATE: i32 = 0x20;
    const SIGNED_WRITE: i32 = 0x40;
    const EXTENDED_PROPS: i32 = 0x80;

    let mut out = CharacteristicProperties::empty();
    if props & BROADCAST != 0 {
        out |= CharacteristicProperties::BROADCAST;
    }
    if props & READ != 0 {
        out |= CharacteristicProperties::READ;
    }
    if props & WRITE_NO_RESPONSE != 0 {
        out |= CharacteristicProperties::WRITE_WITHOUT_RESPONSE;
    }
    if props & WRITE != 0 {
        out |= CharacteristicProperties::WRITE;
    }
    if props & NOTIFY != 0 {
        out |= CharacteristicProperties::NOTIFY;
    }
    if props & INDICATE != 0 {
        out |= CharacteristicProperties::INDICATE;
    }
    if props & SIGNED_WRITE != 0 {
        out |= CharacteristicProperties::AUTHENTICATED_SIGNED_WRITES;
    }
    if props & EXTENDED_PROPS != 0 {
        out |= CharacteristicProperties::EXTENDED_PROPERTIES;
    }
    out
}
