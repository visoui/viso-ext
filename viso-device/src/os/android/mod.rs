//! Android backend.
//!
//! Reads go through a bundled `DeviceInfoReader` Java helper (compiled to a dex
//! by `build.rs` and loaded with `InMemoryDexClassLoader`): a single static
//! method, `readAll(Activity)`, gathers every field from `android.os.Build` /
//! `ActivityManager` / `StatFs` / `Settings.Global` and returns them as a
//! newline-delimited string, which we split back into an [`AndroidDeviceInfo`].
//!
//! **Minimum API level: 26 (Android 8.0)** — the bundled dex targets API 26.

use std::sync::OnceLock;

use jni::{
    Env, JValue,
    objects::{JClass, JObject, JString},
    refs::Global,
    strings::JNIStr,
};

use crate::{AndroidBuildVersion, AndroidDeviceInfo, DeviceInfo, Error, Result};

/// The dex produced from `DeviceInfoReader.java` by `build.rs`.
const READER_BYTECODE: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/classes.dex"));

/// The fully-qualified class name, matching `package viso.device;`.
const CLASS_NAME: &str = "viso.device.DeviceInfoReader";

/// The separator the Java helper uses between elements of a list-valued field.
const LIST_SEP: char = '\u{1f}';

pub(crate) fn device_info() -> Result<DeviceInfo> {
    let raw = read_all()?;
    Ok(DeviceInfo::Android(parse(&raw)))
}

/// Calls `DeviceInfoReader.readAll(Activity)` and returns its raw string.
fn read_all() -> Result<String> {
    with_activity(|env, activity| {
        let class = get_reader_class(env)?;
        let value = env
            .call_static_method(
                class,
                jni::jni_str!("readAll"),
                jni::jni_sig!("(Landroid/app/Activity;)Ljava/lang/String;"),
                &[JValue::Object(activity)],
            )?
            .l()?;
        if value.is_null() {
            return Ok(String::new());
        }
        let jstring = env.cast_local::<JString>(value)?;
        jstring.try_to_string(env).map_err(Into::into)
    })
}

/// Splits the newline-delimited payload from `readAll` into an
/// [`AndroidDeviceInfo`]. The field order matches `DeviceInfoReader.readAll`.
fn parse(raw: &str) -> AndroidDeviceInfo {
    // Collect every line; the payload has one field per line in a fixed order.
    let fields: Vec<&str> = raw.split('\n').collect();
    let field = |i: usize| fields.get(i).copied().unwrap_or("");

    AndroidDeviceInfo {
        version: AndroidBuildVersion {
            base_os: non_empty(field(0)),
            codename: field(1).to_string(),
            incremental: field(2).to_string(),
            preview_sdk_int: field(3).parse().ok(),
            release: field(4).to_string(),
            sdk_int: field(5).parse().unwrap_or_default(),
            security_patch: non_empty(field(6)),
        },
        board: field(7).to_string(),
        bootloader: field(8).to_string(),
        brand: field(9).to_string(),
        device: field(10).to_string(),
        display: field(11).to_string(),
        fingerprint: field(12).to_string(),
        hardware: field(13).to_string(),
        host: field(14).to_string(),
        id: field(15).to_string(),
        manufacturer: field(16).to_string(),
        model: field(17).to_string(),
        product: field(18).to_string(),
        name: field(19).to_string(),
        supported_32_bit_abis: split_list(field(20)),
        supported_64_bit_abis: split_list(field(21)),
        supported_abis: split_list(field(22)),
        tags: field(23).to_string(),
        r#type: field(24).to_string(),
        is_physical_device: field(25) == "true",
        free_disk_size: field(26).parse().unwrap_or_default(),
        total_disk_size: field(27).parse().unwrap_or_default(),
        system_features: split_list(field(28)),
        is_low_ram_device: field(29) == "true",
        physical_ram_size: field(30).parse().unwrap_or_default(),
        available_ram_size: field(31).parse().unwrap_or_default(),
    }
}

/// Returns `Some(s)` for a non-empty string, `None` otherwise (the Java helper
/// emits an empty line for values it couldn't read).
fn non_empty(s: &str) -> Option<String> {
    if s.is_empty() {
        None
    } else {
        Some(s.to_string())
    }
}

/// Splits a list-valued field on the unit separator, dropping empty entries.
fn split_list(s: &str) -> Vec<String> {
    if s.is_empty() {
        return Vec::new();
    }
    s.split(LIST_SEP)
        .filter(|e| !e.is_empty())
        .map(str::to_string)
        .collect()
}

/// Runs `f` with the JNI env + current activity, mapping env-acquisition
/// failures to [`Error::AndroidEnvironment`].
fn with_activity<T>(f: impl FnOnce(&mut Env<'_>, &JObject<'_>) -> Result<T>) -> Result<T> {
    match viso_android_env::with_activity(|env, activity| f(env, activity)) {
        Ok(inner) => inner,
        Err(_) => Err(Error::AndroidEnvironment),
    }
}

// The cached `DeviceInfoReader` class. Loaded from the bundled dex once and
// reused (loading is comparatively expensive).
static READER_CLASS: OnceLock<Global<JClass<'static>>> = OnceLock::new();

/// Returns the (cached) `DeviceInfoReader` class, loading it once.
fn get_reader_class(env: &mut Env<'_>) -> Result<&'static Global<JClass<'static>>> {
    if let Some(class) = READER_CLASS.get() {
        return Ok(class);
    }
    let class = load_reader_class(env)?;
    let global = env.new_global_ref(class)?;
    Ok(READER_CLASS.get_or_init(|| global))
}

/// Loads `DeviceInfoReader` from the bundled dex via `InMemoryDexClassLoader`.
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_a_full_payload() {
        // 32 fields in the order emitted by `DeviceInfoReader.readAll`.
        let sep = '\u{1f}';
        let raw = format!(
            "\n\
             REL\n\
             eng.build\n\
             0\n\
             14\n\
             34\n\
             2024-01-05\n\
             boardname\n\
             unknown\n\
             google\n\
             devname\n\
             UP1A\n\
             google/pixel\n\
             hwname\n\
             buildhost\n\
             UP1A.231005\n\
             Google\n\
             Pixel 8\n\
             pixelprod\n\
             My Phone\n\
             \n\
             arm64-v8a{sep}armeabi-v7a\n\
             arm64-v8a{sep}armeabi-v7a\n\
             release-keys\n\
             user\n\
             true\n\
             1000\n\
             2000\n\
             android.hardware.wifi{sep}android.hardware.bluetooth\n\
             false\n\
             8000\n\
             4000\n",
        );

        let info = parse(&raw);
        assert_eq!(info.version.base_os, None); // empty line → None
        assert_eq!(info.version.codename, "REL");
        assert_eq!(info.version.sdk_int, 34);
        assert_eq!(info.version.security_patch.as_deref(), Some("2024-01-05"));
        assert_eq!(info.model, "Pixel 8");
        assert_eq!(info.name, "My Phone");
        assert_eq!(info.supported_32_bit_abis, Vec::<String>::new()); // empty line → empty
        assert_eq!(
            info.supported_64_bit_abis,
            vec!["arm64-v8a".to_string(), "armeabi-v7a".to_string()]
        );
        assert!(info.is_physical_device);
        assert!(!info.is_low_ram_device);
        assert_eq!(info.free_disk_size, 1000);
        assert_eq!(info.total_disk_size, 2000);
        assert_eq!(info.physical_ram_size, 8000);
        assert_eq!(info.available_ram_size, 4000);
        assert_eq!(
            info.system_features,
            vec![
                "android.hardware.wifi".to_string(),
                "android.hardware.bluetooth".to_string()
            ]
        );
    }

    #[test]
    fn parse_tolerates_truncated_payload() {
        // A short payload must not panic; missing fields take their defaults.
        let info = parse("\nREL\n");
        assert_eq!(info.version.codename, "REL");
        assert_eq!(info.version.sdk_int, 0);
        assert_eq!(info.model, "");
        assert!(!info.is_physical_device);
    }
}
