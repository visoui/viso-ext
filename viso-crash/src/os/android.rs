//! Android: a Java exception no one caught, written as it happens, and the
//! native crashes and ANRs the system recorded of earlier runs (Android 11
//! and later), read at the next launch with what each run kept in its
//! trail. Both through `dev.viso.crash.VisoCrash`, the Java this crate
//! carries under `android/java`, which Viso's packager compiles into the
//! APK; its natives are found by name in the app's library.

use std::ffi::{CStr, c_void};
use std::path::{Path, PathBuf};
use std::ptr;
use std::sync::OnceLock;

use jni_sys::{
    JNI_OK, JNI_VERSION_1_6, JNIEnv, JavaVM, jbyteArray, jclass, jint, jlong, jmethodID, jobject,
    jstring, jvalue,
};

use crate::report::{Attachment, CrashKind, Draft, new_id};

/// Call a `JNIEnv` function.
macro_rules! env_call {
    ($env:expr, $f:ident $(, $arg:expr)* $(,)?) => {
        ((**$env).v1_6.$f)($env $(, $arg)*)
    };
}

const CLASS: &CStr = c"dev.viso.crash.VisoCrash";

/// `ApplicationExitInfo`'s reasons.
const REASON_CRASH_NATIVE: jint = 5;
const REASON_ANR: jint = 6;

/// The folder the reports go in.
static DIR: OnceLock<PathBuf> = OnceLock::new();

/// Where the latest end the system told of is noted, so each is read once.
fn seen(dir: &Path) -> PathBuf {
    dir.join(".exits-seen")
}

/// Has the Java half report each Java exception no one caught in `dir`.
pub(crate) fn install(dir: PathBuf) {
    // The natives are found by name: keep them in the app's library.
    std::hint::black_box([
        Java_dev_viso_crash_VisoCrash_nativeException as *const (),
        Java_dev_viso_crash_VisoCrash_nativeExit as *const (),
    ]);
    if DIR.set(dir).is_err() {
        return;
    }
    let _ = with_java(|env, class, _| {
        // SAFETY: a static method of the class, called with no arguments
        // as its descriptor says.
        unsafe {
            let id = static_method(env, class, c"install", c"()V")?;
            env_call!(env, CallStaticVoidMethodA, class, id, ptr::null());
            clear(env).then_some(())
        }
    });
}

/// Writes the reports of the native crashes and ANRs the system recorded
/// since the last time it was asked.
pub(crate) fn collect(dir: &Path) {
    let since: jlong = std::fs::read_to_string(seen(dir))
        .ok()
        .and_then(|t| t.trim().parse().ok())
        .unwrap_or(0);
    let latest = with_java(|env, class, context| {
        if context.is_null() {
            return None;
        }
        // SAFETY: a static method of the class, called with a `Context`
        // and a `long`, as its descriptor says.
        unsafe {
            let id = static_method(env, class, c"exits", c"(Landroid/content/Context;J)J")?;
            let args = [jvalue { l: context }, jvalue { j: since }];
            let latest = env_call!(env, CallStaticLongMethodA, class, id, args.as_ptr());
            clear(env).then_some(latest)
        }
    });
    if let Some(latest) = latest.filter(|&l| l > since) {
        let _ = std::fs::write(seen(dir), latest.to_string());
    }
}

/// `VisoCrash.nativeException`: a Java exception no one caught.
#[unsafe(no_mangle)]
pub extern "system" fn Java_dev_viso_crash_VisoCrash_nativeException(
    env: *mut JNIEnv,
    _class: jclass,
    thread: jstring,
    message: jstring,
    trace: jstring,
) {
    let Some(dir) = DIR.get() else { return };
    // SAFETY: `env` is the calling thread's environment; the strings are
    // live or null.
    let (thread, message, trace) = unsafe {
        (
            read_string(env, thread),
            read_string(env, message),
            read_string(env, trace),
        )
    };
    let draft = Draft {
        kind: Some(CrashKind::Exception),
        message: message.unwrap_or_default(),
        thread,
        backtrace: trace,
        breadcrumbs: crate::breadcrumbs(),
        tags: crate::tags(),
        ..Draft::default()
    };
    let _ = draft.write(dir, &new_id());
    crate::ending::reported(dir);
}

/// `VisoCrash.nativeExit`: an end of an earlier run the system recorded.
#[unsafe(no_mangle)]
pub extern "system" fn Java_dev_viso_crash_VisoCrash_nativeExit(
    env: *mut JNIEnv,
    _class: jclass,
    reason: jint,
    timestamp: jlong,
    pid: jint,
    status: jint,
    description: jstring,
    trace: jbyteArray,
) {
    let Some(dir) = DIR.get() else { return };
    let pid = u32::try_from(pid).unwrap_or(0);
    let at = u64::try_from(timestamp).unwrap_or(0);
    // A panic's or an exception's report told of this end already.
    if reason == REASON_CRASH_NATIVE && crate::ending::was_reported(dir, pid, Some(at)) {
        return;
    }
    // SAFETY: `env` is the calling thread's environment; the string and
    // the array are live or null.
    let (description, trace) = unsafe { (read_string(env, description), read_bytes(env, trace)) };
    let kept = crate::trail::of(dir, pid).unwrap_or_default();
    let mut draft = Draft {
        breadcrumbs: kept.lines,
        tags: kept.tags,
        time: Some(at / 1000),
        version: (!kept.version.is_empty()).then_some(kept.version),
        ..Draft::default()
    };
    if reason == REASON_ANR {
        draft.kind = Some(CrashKind::Hang);
        draft.message = description.unwrap_or_else(|| "the app stopped responding".into());
        if let Some(trace) = trace {
            draft.backtrace = crate::tombstone::anr_main_thread(&String::from_utf8_lossy(&trace));
            draft.attachment = Some(Attachment {
                extension: "anr.txt",
                bytes: trace,
            });
        }
    } else {
        draft.kind = Some(CrashKind::Native);
        draft.message = crate::names::signal(status);
        if let Some(trace) = trace {
            if let Some(tombstone) = crate::tombstone::read(&trace) {
                draft.message = tombstone.message;
                draft.thread = tombstone.thread;
                draft.backtrace = Some(tombstone.backtrace);
            }
            draft.attachment = Some(Attachment {
                extension: "tombstone",
                bytes: trace,
            });
        }
    }
    let _ = draft.write(dir, &new_id());
}

/// Runs `f` with this thread's environment, the Java half's class and the
/// Application context (null without one), inside a local frame: `None`
/// without the framework's VM or without the class in the APK.
fn with_java<R>(f: impl FnOnce(*mut JNIEnv, jclass, jobject) -> Option<R>) -> Option<R> {
    let vm: *mut JavaVM = viso_android_env::raw::vm()?.cast();
    let context: jobject =
        viso_android_env::raw::application().map_or(ptr::null_mut(), |a| a.cast());
    let env = attached(vm)?;
    // SAFETY: `env` is this thread's environment; `context` is null or the
    // framework's global reference to the Application, never deleted; the
    // frame pushed here is popped before returning.
    unsafe {
        if env_call!(env, PushLocalFrame, 16) != JNI_OK {
            clear(env);
            return None;
        }
        let result = class(env, context).and_then(|class| f(env, class, context));
        env_call!(env, PopLocalFrame, ptr::null_mut());
        result
    }
}

/// The Java half's class, loaded through `context`'s class loader: the
/// thread's own may not see the APK's classes.
///
/// # Safety
///
/// `env` is the calling thread's environment, inside a local frame, and
/// `context` null or a live `Context`.
unsafe fn class(env: *mut JNIEnv, context: jobject) -> Option<jclass> {
    if context.is_null() {
        return None;
    }
    // SAFETY: the caller's contract; each method is looked up with its own
    // descriptor and called with arguments of those types.
    unsafe {
        let own = env_call!(env, GetObjectClass, context);
        let get_loader = method(env, own, c"getClassLoader", c"()Ljava/lang/ClassLoader;")?;
        let loader = env_call!(env, CallObjectMethodA, context, get_loader, ptr::null());
        if !clear(env) || loader.is_null() {
            return None;
        }
        let loader_class = env_call!(env, GetObjectClass, loader);
        let load = method(
            env,
            loader_class,
            c"loadClass",
            c"(Ljava/lang/String;)Ljava/lang/Class;",
        )?;
        let name = env_call!(env, NewStringUTF, CLASS.as_ptr());
        let class = env_call!(
            env,
            CallObjectMethodA,
            loader,
            load,
            [jvalue { l: name }].as_ptr()
        );
        (clear(env) && !class.is_null()).then_some(class)
    }
}

/// The method `name` of `class`, or `None` (its exception cleared).
///
/// # Safety
///
/// `env` is the calling thread's environment and `class` a live class.
unsafe fn method(
    env: *mut JNIEnv,
    class: jclass,
    name: &CStr,
    signature: &CStr,
) -> Option<jmethodID> {
    // SAFETY: the caller's contract.
    unsafe {
        let id = env_call!(env, GetMethodID, class, name.as_ptr(), signature.as_ptr());
        (clear(env) && !id.is_null()).then_some(id)
    }
}

/// The static method `name` of `class`, or `None` (its exception cleared).
///
/// # Safety
///
/// As [`method`].
unsafe fn static_method(
    env: *mut JNIEnv,
    class: jclass,
    name: &CStr,
    signature: &CStr,
) -> Option<jmethodID> {
    // SAFETY: the caller's contract.
    unsafe {
        let id = env_call!(
            env,
            GetStaticMethodID,
            class,
            name.as_ptr(),
            signature.as_ptr()
        );
        (clear(env) && !id.is_null()).then_some(id)
    }
}

/// Clears a pending exception; whether there was none.
///
/// # Safety
///
/// `env` is the calling thread's environment.
unsafe fn clear(env: *mut JNIEnv) -> bool {
    // SAFETY: the caller's contract.
    unsafe {
        if env_call!(env, ExceptionCheck) {
            env_call!(env, ExceptionClear);
            return false;
        }
    }
    true
}

/// A Java string's text (null is `None`).
///
/// # Safety
///
/// `env` is the calling thread's environment and `string` a live string or
/// null.
unsafe fn read_string(env: *mut JNIEnv, string: jstring) -> Option<String> {
    if string.is_null() {
        return None;
    }
    // SAFETY: the caller's contract; the region read is the string's
    // length.
    unsafe {
        let len = env_call!(env, GetStringLength, string);
        let mut units = vec![0u16; usize::try_from(len).unwrap_or(0)];
        env_call!(env, GetStringRegion, string, 0, len, units.as_mut_ptr());
        Some(String::from_utf16_lossy(&units))
    }
}

/// A Java byte array's bytes (null is `None`).
///
/// # Safety
///
/// `env` is the calling thread's environment and `array` a live byte
/// array or null.
unsafe fn read_bytes(env: *mut JNIEnv, array: jbyteArray) -> Option<Vec<u8>> {
    if array.is_null() {
        return None;
    }
    // SAFETY: the caller's contract; the region read is the array's
    // length.
    unsafe {
        let len = env_call!(env, GetArrayLength, array);
        let mut bytes = vec![0u8; usize::try_from(len).unwrap_or(0)];
        env_call!(
            env,
            GetByteArrayRegion,
            array,
            0,
            len,
            bytes.as_mut_ptr().cast()
        );
        Some(bytes)
    }
}

/// The calling thread's environment, attaching it to `vm` first if it is
/// not.
fn attached(vm: *mut JavaVM) -> Option<*mut JNIEnv> {
    let mut env: *mut c_void = ptr::null_mut();
    // SAFETY: `vm` is the process's VM; both calls only write the
    // out-pointer. A thread attached here stays attached, as a daemon.
    unsafe {
        if ((**vm).v1_4.GetEnv)(vm, &mut env, JNI_VERSION_1_6) != JNI_OK
            && ((**vm).v1_4.AttachCurrentThreadAsDaemon)(vm, &mut env, ptr::null_mut()) != JNI_OK
        {
            return None;
        }
    }
    Some(env.cast())
}
