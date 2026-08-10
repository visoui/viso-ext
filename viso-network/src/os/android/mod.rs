//! Android backend.
//!
//! Reads go through a bundled `NetworkInfoReader` Java helper (compiled to a
//! dex by `build.rs` and loaded with `InMemoryDexClassLoader`): each getter is
//! a static method that takes the host `Activity` and returns the requested
//! value as a Java `String` (or `null` when unavailable).
//!
//! This is a straight port of the reference plugin's Kotlin `NetworkInfo`
//! class: SSID/BSSID come from `WifiManager.connectionInfo`; IP/IPv6/subnet/
//! broadcast come from `NetworkInterface`; the gateway comes from
//! `LinkProperties.dhcpServerAddress` (API 31+) or `WifiManager.dhcpInfo`.
//!
//! **Minimum API level: 26 (Android 8.0)** — the bundled dex targets API 26.
//! Reading the SSID/BSSID at runtime additionally requires the app to hold the
//! location permission; without it the OS redacts the value and these getters
//! yield `Ok(None)`.

use std::sync::OnceLock;

use jni::{
    Env, JValue,
    objects::{JClass, JObject, JString},
    refs::Global,
    strings::JNIStr,
};

use crate::{Error, Result};

/// The dex produced from `NetworkInfoReader.java` by `build.rs`.
const READER_BYTECODE: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/classes.dex"));

/// The fully-qualified class name, matching `package viso.network;`.
const CLASS_NAME: &str = "viso.network.NetworkInfoReader";

pub(crate) fn wifi_name() -> Result<Option<String>> {
    call_string_getter(jni::jni_str!("getWifiName"))
}

pub(crate) fn wifi_bssid() -> Result<Option<String>> {
    call_string_getter(jni::jni_str!("getWifiBSSID"))
}

pub(crate) fn wifi_ip() -> Result<Option<String>> {
    call_string_getter(jni::jni_str!("getWifiIPAddress"))
}

pub(crate) fn wifi_ipv6() -> Result<Option<String>> {
    call_string_getter(jni::jni_str!("getIpV6"))
}

pub(crate) fn wifi_submask() -> Result<Option<String>> {
    call_string_getter(jni::jni_str!("getWifiSubnetMask"))
}

pub(crate) fn wifi_gateway_ip() -> Result<Option<String>> {
    call_string_getter(jni::jni_str!("getGatewayIPAddress"))
}

pub(crate) fn wifi_broadcast() -> Result<Option<String>> {
    call_string_getter(jni::jni_str!("getBroadcastIP"))
}

/// Runs `f` with the JNI env + current activity, mapping env-acquisition
/// failures to [`Error::AndroidEnvironment`].
fn with_activity<T>(f: impl FnOnce(&mut Env<'_>, &JObject<'_>) -> Result<T>) -> Result<T> {
    match viso_android_env::with_activity(|env, activity| f(env, activity)) {
        Ok(inner) => inner,
        Err(_) => Err(Error::AndroidEnvironment),
    }
}

/// Invokes a `static String <name>(Activity)` method of `NetworkInfoReader`,
/// returning `Ok(None)` when it yields Java `null`.
fn call_string_getter(name: &JNIStr) -> Result<Option<String>> {
    with_activity(|env, activity| {
        let class = get_reader_class(env)?;
        let value = env
            .call_static_method(
                class,
                name,
                jni::jni_sig!("(Landroid/app/Activity;)Ljava/lang/String;"),
                &[JValue::Object(activity)],
            )?
            .l()?;
        if value.is_null() {
            return Ok(None);
        }
        // `value` is the `String` returned by the getter; read it as UTF-8.
        let jstring = env.cast_local::<JString>(value)?;
        let text = jstring.try_to_string(env)?;
        Ok(if text.is_empty() { None } else { Some(text) })
    })
}

// The cached `NetworkInfoReader` class. Loaded from the bundled dex once and
// reused for every getter (loading is comparatively expensive).
static READER_CLASS: OnceLock<Global<JClass<'static>>> = OnceLock::new();

/// Returns the (cached) `NetworkInfoReader` class, loading it once.
fn get_reader_class(env: &mut Env<'_>) -> Result<&'static Global<JClass<'static>>> {
    if let Some(class) = READER_CLASS.get() {
        return Ok(class);
    }
    let class = load_reader_class(env)?;
    let global = env.new_global_ref(class)?;
    Ok(READER_CLASS.get_or_init(|| global))
}

/// Loads `NetworkInfoReader` from the bundled dex via `InMemoryDexClassLoader`.
fn load_reader_class<'a>(env: &mut Env<'a>) -> Result<JClass<'a>> {
    const IN_MEMORY_LOADER: &JNIStr = jni::jni_str!("dalvik/system/InMemoryDexClassLoader");

    // SAFETY: the byte buffer only needs to outlive the `loadClass` call below,
    // and `READER_BYTECODE` is a `'static` slice.
    let byte_buffer = unsafe {
        env.new_direct_byte_buffer(READER_BYTECODE.as_ptr() as *mut u8, READER_BYTECODE.len())
    }?;

    let dex_class_loader = env.new_object(
        IN_MEMORY_LOADER,
        jni::jni_sig!("(Ljava/nio/ByteBuffer;Ljava/lang/ClassLoader;)V"),
        &[
            JValue::Object(&JObject::from(byte_buffer)),
            JValue::Object(&JObject::null()),
        ],
    )?;

    let class_name = env.new_string(CLASS_NAME)?;
    let class_obj = env
        .call_method(
            &dex_class_loader,
            jni::jni_str!("loadClass"),
            jni::jni_sig!("(Ljava/lang/String;)Ljava/lang/Class;"),
            &[JValue::Object(&JObject::from(class_name))],
        )?
        .l()?;

    // `loadClass` always returns a `java.lang.Class`; `cast_local` adds a
    // runtime `IsInstanceOf` check before converting to `JClass`.
    env.cast_local::<JClass>(class_obj).map_err(Into::into)
}
