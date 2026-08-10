use std::sync::OnceLock;

use jni::{
    Env, JValue,
    objects::{JClass, JObject},
    refs::Global,
    strings::JNIStr,
};

use crate::Result;

const SHARE_SHEET_BYTECODE: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/classes.dex"));

/// The fully-qualified class name.
///
/// Only used for reflective loading via `InMemoryDexClassLoader.loadClass(String)`; the
/// argument is a plain Java `String` (`new_string` accepts `AsRef<str>`), so keeping it as
/// a `&str` is sufficient.
const CLASS_NAME: &str = "viso.share.ShareSheet";

// jni 0.22: `GlobalRef` is now a generic alias `Global<T>`; what we cache is a `Class`
// object, and once stored as `Global<JClass>`, a `&Global<JClass>` can be passed directly
// as a `Desc<JClass>` to `call_static_method`.
static SHARE_CLASS: OnceLock<Global<JClass<'static>>> = OnceLock::new();

pub(super) fn get_share_class(env: &mut Env<'_>) -> Result<&'static Global<JClass<'static>>> {
    if let Some(class) = SHARE_CLASS.get() {
        return Ok(class);
    }

    let share_class = load_share_class(env)?;
    let global = env.new_global_ref(share_class)?;

    Ok(SHARE_CLASS.get_or_init(|| global))
}

fn load_share_class<'a>(env: &mut Env<'a>) -> Result<JClass<'a>> {
    const IN_MEMORY_LOADER: &JNIStr = jni::jni_str!("dalvik/system/InMemoryDexClassLoader");

    // SAFETY: the byte buffer only needs to outlive the `loadClass` call below,
    // and `SHARE_SHEET_BYTECODE` is a `'static` slice.
    let byte_buffer = unsafe {
        env.new_direct_byte_buffer(
            SHARE_SHEET_BYTECODE.as_ptr() as *mut u8,
            SHARE_SHEET_BYTECODE.len(),
        )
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

    // jni 0.22: `JObject -> JClass` no longer has a `From` impl. Use `cast_local` (which
    // performs a runtime `IsInstanceOf` check) to safely convert into a `JClass`.
    env.cast_local::<JClass>(class_obj).map_err(Into::into)
}
