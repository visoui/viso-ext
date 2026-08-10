//! Android: `PrintManager.print` with the `viso.print.Printer` print
//! adapter this crate carries, which hands the system the document as it
//! is. The class is compiled into a dex at build time and loaded through an
//! `InMemoryDexClassLoader`; the activity comes from `viso-android-env`.
//! A job passes a token and parks its answer under it; Java answers through
//! `nativeDone` once the print UI has closed and the job has a state.

use std::collections::HashMap;
use std::ffi::c_void;
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Mutex, OnceLock};

use jni::objects::{JClass, JObject};
use jni::refs::Global;
use jni::sys::{jint, jlong};
use jni::{Env, EnvUnowned, JValue, NativeMethod};
use viso_common::Completer;

use crate::{PrintJob, ServiceError, ServiceResult};

/// The Java half, compiled by the build script.
const DEX: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/classes.dex"));

const CLASS_NAME: &str = "viso.print.Printer";

// A job's outcome, as the Java half reports it.
const OK: jint = 0;
const CANCELLED: jint = 1;
const UNSUPPORTED: jint = 3;

static CLASS: OnceLock<Global<JClass<'static>>> = OnceLock::new();
/// Held while the class loads, so it loads once.
static LOADING: Mutex<()> = Mutex::new(());

/// The answers of the jobs whose print UI is up, by token.
static PENDING: Mutex<Option<HashMap<jlong, Completer<()>>>> = Mutex::new(None);
static NEXT_TOKEN: AtomicI64 = AtomicI64::new(1);

pub(crate) fn is_supported() -> bool {
    viso_android_env::with_activity(|env, activity| {
        let class = printer_class(env)?;
        let supported = env
            .call_static_method(
                class,
                jni::jni_str!("isSupported"),
                jni::jni_sig!("(Landroid/app/Activity;)Z"),
                &[JValue::Object(activity)],
            )
            .and_then(|value| value.z());
        clear_exception(env);
        supported
    })
    .ok()
    .and_then(Result::ok)
    .unwrap_or(false)
}

pub(crate) fn print(job: PrintJob, done: Completer<()>) {
    let token = NEXT_TOKEN.fetch_add(1, Ordering::Relaxed);
    pending(|jobs| jobs.insert(token, done));
    let started =
        viso_android_env::with_activity(|env, activity| start(env, activity, &job, token));
    let failure = match started {
        Ok(Ok(())) => return,
        Ok(Err(e)) => ServiceError::Failed(format!("Java: {e}")),
        Err(_) => ServiceError::Unsupported,
    };
    // Java never saw the token, so it is answered here.
    if let Some(done) = pending(|jobs| jobs.remove(&token)) {
        done.complete(Err(failure));
    }
}

fn start(
    env: &mut Env<'_>,
    activity: &JObject<'_>,
    job: &PrintJob,
    token: jlong,
) -> jni::errors::Result<()> {
    let class = printer_class(env)?;
    let name = env.new_string(job.name())?;
    let pdf = env.byte_array_from_slice(job.pdf())?;
    let called = env
        .call_static_method(
            class,
            jni::jni_str!("print"),
            jni::jni_sig!("(Landroid/app/Activity;Ljava/lang/String;[BJ)V"),
            &[
                JValue::Object(activity),
                JValue::Object(&name),
                JValue::Object(&pdf),
                JValue::Long(token),
            ],
        )
        .and_then(|value| value.v());
    clear_exception(env);
    called
}

/// Run `f` on the pending answers.
fn pending<R>(f: impl FnOnce(&mut HashMap<jlong, Completer<()>>) -> R) -> R {
    let mut jobs = PENDING.lock().unwrap_or_else(|e| e.into_inner());
    f(jobs.get_or_insert_with(HashMap::new))
}

/// Clears a Java exception a failed call left pending, so the thread can
/// call into Java again.
fn clear_exception(env: &Env<'_>) {
    if env.exception_check() {
        env.exception_clear();
    }
}

/// `Printer.nativeDone(long token, int code)`: the print UI closed.
extern "system" fn native_done<'local>(
    _env: EnvUnowned<'local>,
    _class: JClass<'local>,
    token: jlong,
    code: jint,
) {
    let result: ServiceResult<()> = match code {
        OK => Ok(()),
        CANCELLED => Err(ServiceError::Cancelled),
        UNSUPPORTED => Err(ServiceError::Unsupported),
        _ => Err(ServiceError::Failed("the print job failed".into())),
    };
    // A panic must not unwind into the VM.
    let _ = std::panic::catch_unwind(move || {
        if let Some(done) = pending(|jobs| jobs.remove(&token)) {
            done.complete(result);
        }
    });
}

/// The Java class, loaded on first use with its natives registered.
fn printer_class(env: &mut Env<'_>) -> jni::errors::Result<&'static Global<JClass<'static>>> {
    if let Some(class) = CLASS.get() {
        return Ok(class);
    }
    let _loading = LOADING.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(class) = CLASS.get() {
        return Ok(class);
    }
    let loaded = load_class(env);
    clear_exception(env);
    let class = loaded?;
    let methods = [
        // SAFETY: `native_done` takes the environment, the class (the
        // method is static), a `long` and an `int`, as `(JI)V` declares.
        unsafe {
            NativeMethod::from_raw_parts(
                jni::jni_str!("nativeDone"),
                jni::jni_str!("(JI)V"),
                native_done as *mut c_void,
            )
        },
    ];
    // SAFETY: the method is static and its function matches its
    // signature, as above.
    let registered = unsafe { env.register_native_methods(&class, &methods) };
    clear_exception(env);
    registered?;
    let global = env.new_global_ref(class)?;
    Ok(CLASS.get_or_init(|| global))
}

fn load_class<'a>(env: &mut Env<'a>) -> jni::errors::Result<JClass<'a>> {
    // SAFETY: the buffer only needs to outlive the loader's reads, and the
    // dex is a `'static` slice.
    let byte_buffer = unsafe { env.new_direct_byte_buffer(DEX.as_ptr() as *mut u8, DEX.len()) }?;
    let loader = env.new_object(
        jni::jni_str!("dalvik/system/InMemoryDexClassLoader"),
        jni::jni_sig!("(Ljava/nio/ByteBuffer;Ljava/lang/ClassLoader;)V"),
        &[
            JValue::Object(&JObject::from(byte_buffer)),
            JValue::Object(&JObject::null()),
        ],
    )?;
    let name = env.new_string(CLASS_NAME)?;
    let class = env
        .call_method(
            &loader,
            jni::jni_str!("loadClass"),
            jni::jni_sig!("(Ljava/lang/String;)Ljava/lang/Class;"),
            &[JValue::Object(&JObject::from(name))],
        )?
        .l()?;
    env.cast_local::<JClass>(class)
}
