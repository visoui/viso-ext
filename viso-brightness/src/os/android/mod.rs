//! Android: the system's level in `Settings.System`, the app's own on its
//! windows' `screenBrightness`, and `FLAG_KEEP_SCREEN_ON`, through the
//! `dev.viso.brightness.VisoBrightness` Java class this crate carries.
//!
//! The class is compiled into a dex at build time and loaded through an
//! `InMemoryDexClassLoader` under the app's class loader. The VM and the
//! Activity the framework shows come through `viso-android-env`, the
//! activity fetched afresh for each call; without them (a process run from
//! a shell, or no activity shown) every call answers
//! [`ServiceError::Unsupported`]. A watch's levels come to [`native_level`]
//! from the main thread, by the token it was made with.

use std::collections::HashMap;
use std::ffi::{CStr, c_void};
use std::ptr;
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Mutex, OnceLock};

use jni_sys::{
    JNI_OK, JNI_VERSION_1_6, JNIEnv, JNINativeMethod, JavaVM, jclass, jfloat, jint, jlong,
    jmethodID, jobject, jstring, jvalue,
};
use viso_common::{Reply, ServiceError, ServiceResult};

use crate::watch::{self, Sink, Watch};

/// Call a `JNIEnv` function.
macro_rules! env_call {
    ($env:expr, $f:ident $(, $arg:expr)* $(,)?) => {
        ((**$env).v1_6.$f)($env $(, $arg)*)
    };
}

/// The Java half, compiled by the build script.
const DEX: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/classes.dex"));

// The outcome of a call, as the Java half tells it.
const OK: jint = 0;
const DENIED: jint = 2;

/// A level the Java half read, negative where it could not.
fn level(level: jfloat) -> ServiceResult<f32> {
    if level < 0.0 {
        Err(ServiceError::Unsupported)
    } else {
        Ok(level)
    }
}

pub(crate) fn system() -> Reply<f32> {
    Reply::ready(with_java(|call| {
        level(call.float(call.java.system, &[call.activity()])?)
    }))
}

pub(crate) fn set_system(level: f32) -> Reply<()> {
    Reply::ready(with_java(|call| {
        match call.int(
            call.java.set_system,
            &[call.activity(), jvalue { f: level }],
        )? {
            OK => Ok(()),
            DENIED => Err(ServiceError::Denied),
            _ => Err(ServiceError::Unsupported),
        }
    }))
}

pub(crate) fn application() -> Reply<f32> {
    Reply::ready(with_java(|call| {
        level(call.float(call.java.application, &[call.activity()])?)
    }))
}

pub(crate) fn set_application(level: f32) -> Reply<()> {
    Reply::ready(with_java(|call| {
        call.void(
            call.java.set_application,
            &[call.activity(), jvalue { f: level }],
        )
    }))
}

pub(crate) fn reset_application() -> Reply<()> {
    set_application(-1.0)
}

pub(crate) fn keep_awake(on: bool) -> Reply<()> {
    Reply::ready(with_java(|call| {
        call.void(call.java.keep_awake, &[call.activity(), jvalue { z: on }])
    }))
}

/// A watch's Java object, a global reference stopped and freed once.
struct Watcher(jobject);

// SAFETY: a global reference, usable from any thread.
unsafe impl Send for Watcher {}

pub(crate) fn watch_system() -> Watch {
    let (sink, watch) = watch::watch();
    let token = park(sink);
    let started = with_java(|call| {
        let watcher = call.object(call.java.watch, &[call.activity(), jvalue { j: token }])?;
        // SAFETY: a live local reference, kept past the call's frame.
        let global = unsafe { env_call!(call.env, NewGlobalRef, watcher) };
        Ok(Watcher(global))
    });
    match started {
        Ok(watcher) => watch.on_drop(move || stop(token, watcher)),
        Err(error) => {
            if let Some(sink) = take(token) {
                sink.end(error);
            }
            watch
        }
    }
}

fn stop(token: jlong, watcher: Watcher) {
    take(token);
    let Watcher(watcher) = watcher;
    if watcher.is_null() {
        return;
    }
    let _ = with_java(|call| {
        // SAFETY: the watcher's own `stop`, then its global reference freed,
        // once.
        unsafe {
            env_call!(
                call.env,
                CallVoidMethodA,
                watcher,
                call.java.stop,
                ptr::null()
            );
            clear(call.env);
            env_call!(call.env, DeleteGlobalRef, watcher);
        }
        Ok(())
    });
}

static WATCHES: Mutex<Option<HashMap<jlong, Sink>>> = Mutex::new(None);
static NEXT_TOKEN: AtomicI64 = AtomicI64::new(1);

/// Keep `sink` under a new token, which the Java half is asked with.
fn park(sink: Sink) -> jlong {
    let token = NEXT_TOKEN.fetch_add(1, Ordering::Relaxed);
    let mut map = WATCHES.lock().unwrap_or_else(|e| e.into_inner());
    map.get_or_insert_with(HashMap::new).insert(token, sink);
    token
}

fn take(token: jlong) -> Option<Sink> {
    let mut map = WATCHES.lock().unwrap_or_else(|e| e.into_inner());
    map.as_mut()?.remove(&token)
}

/// `VisoBrightness.nativeLevel`: the system's level, for the watch made
/// with `token`.
extern "system" fn native_level(_env: *mut JNIEnv, _class: jclass, token: jlong, level: jfloat) {
    let sink = {
        let map = WATCHES.lock().unwrap_or_else(|e| e.into_inner());
        map.as_ref().and_then(|map| map.get(&token).cloned())
    };
    if let Some(sink) = sink {
        sink.level(level);
    }
}

/// The class and its methods, valid on every thread for as long as the
/// process runs.
struct Java {
    class: jclass,
    /// `android.app.Activity`, which every method takes.
    activity_class: jclass,
    system: jmethodID,
    set_system: jmethodID,
    application: jmethodID,
    set_application: jmethodID,
    keep_awake: jmethodID,
    watch: jmethodID,
    stop: jmethodID,
}

// SAFETY: the global class references and the method ids are not tied to
// the thread that made them, and none is deleted.
unsafe impl Send for Java {}
// SAFETY: as above; the values are never written after they are set.
unsafe impl Sync for Java {}

static JAVA: OnceLock<Java> = OnceLock::new();

/// One call's access to Java: the thread's environment, the activity and
/// the class, valid for the call.
struct Call<'a> {
    env: *mut JNIEnv,
    activity: jobject,
    java: &'a Java,
}

/// Run `f` against Java and the Activity the framework shows now, inside a
/// local frame that frees every local reference it makes; `Unsupported`
/// without an activity or where the class would not load.
fn with_java<R>(f: impl FnOnce(&Call<'_>) -> ServiceResult<R>) -> ServiceResult<R> {
    let vm: *mut JavaVM = viso_android_env::raw::vm()
        .ok_or(ServiceError::Unsupported)?
        .cast();
    let env = attached(vm).ok_or(ServiceError::Unsupported)?;
    // SAFETY: `env` is this thread's environment; the activity is a local
    // reference made inside the frame pushed here, which is popped (freeing
    // it) before returning.
    unsafe {
        if env_call!(env, PushLocalFrame, 16) != JNI_OK {
            clear(env);
            return Err(ServiceError::Failed("out of Java memory".into()));
        }
        let activity: jobject = viso_android_env::raw::activity(env.cast()).cast();
        let result = if activity.is_null() {
            Err(ServiceError::Unsupported)
        } else {
            match java(env, activity) {
                // The window's level needs an activity, not any context.
                Some(java) if env_call!(env, IsInstanceOf, activity, java.activity_class) => {
                    f(&Call {
                        env,
                        activity,
                        java,
                    })
                }
                _ => Err(ServiceError::Unsupported),
            }
        };
        env_call!(env, PopLocalFrame, ptr::null_mut());
        result
    }
}

/// The Java half, loaded on first use; only a load that worked is kept.
///
/// # Safety
///
/// `env` is the calling thread's environment, inside a local frame, and
/// `activity` a live reference to the app's activity.
unsafe fn java(env: *mut JNIEnv, activity: jobject) -> Option<&'static Java> {
    if let Some(java) = JAVA.get() {
        return Some(java);
    }
    // SAFETY: the caller's contract.
    let java = unsafe { load(env, activity) };
    // SAFETY: as above.
    unsafe { clear(env) };
    let _ = JAVA.set(java?);
    JAVA.get()
}

/// The class from the dex, under `activity`'s class loader, its native
/// registered.
///
/// # Safety
///
/// As for [`java`].
unsafe fn load(env: *mut JNIEnv, activity: jobject) -> Option<Java> {
    // SAFETY: the caller's contract; each method is looked up with its own
    // descriptor and called with arguments of those types. The dex is
    // static, so the direct buffer over it outlives the loader's reads.
    unsafe {
        let activity_class = env_call!(env, GetObjectClass, activity);
        let get_loader = method(
            env,
            activity_class,
            c"getClassLoader",
            c"()Ljava/lang/ClassLoader;",
        )?;
        let parent = env_call!(env, CallObjectMethodA, activity, get_loader, ptr::null());
        if !clear(env) || parent.is_null() {
            return None;
        }
        let bytes = env_call!(
            env,
            NewDirectByteBuffer,
            DEX.as_ptr().cast_mut().cast(),
            DEX.len() as jlong
        );
        let loader_class = env_call!(
            env,
            FindClass,
            c"dalvik/system/InMemoryDexClassLoader".as_ptr()
        );
        if !clear(env) || bytes.is_null() || loader_class.is_null() {
            return None;
        }
        let made = method(
            env,
            loader_class,
            c"<init>",
            c"(Ljava/nio/ByteBuffer;Ljava/lang/ClassLoader;)V",
        )?;
        let loader = env_call!(
            env,
            NewObjectA,
            loader_class,
            made,
            [jvalue { l: bytes }, jvalue { l: parent }].as_ptr()
        );
        let load_class = method(
            env,
            loader_class,
            c"loadClass",
            c"(Ljava/lang/String;)Ljava/lang/Class;",
        )?;
        if !clear(env) || loader.is_null() {
            return None;
        }
        let name = env_call!(
            env,
            NewStringUTF,
            c"dev.viso.brightness.VisoBrightness".as_ptr()
        );
        let class = env_call!(
            env,
            CallObjectMethodA,
            loader,
            load_class,
            [jvalue { l: name }].as_ptr()
        );
        if !clear(env) || class.is_null() {
            return None;
        }
        let natives = [JNINativeMethod {
            name: c"nativeLevel".as_ptr().cast_mut(),
            signature: c"(JF)V".as_ptr().cast_mut(),
            fnPtr: native_level as *mut c_void,
        }];
        if env_call!(
            env,
            RegisterNatives,
            class,
            natives.as_ptr(),
            natives.len() as jint
        ) != JNI_OK
        {
            return None;
        }
        let fixed = |name: &CStr, signature: &CStr| {
            let id = env_call!(
                env,
                GetStaticMethodID,
                class,
                name.as_ptr(),
                signature.as_ptr()
            );
            (clear(env) && !id.is_null()).then_some(id)
        };
        let activity_class = env_call!(env, FindClass, c"android/app/Activity".as_ptr());
        if !clear(env) || activity_class.is_null() {
            return None;
        }
        let java = Java {
            system: fixed(c"system", c"(Landroid/app/Activity;)F")?,
            set_system: fixed(c"setSystem", c"(Landroid/app/Activity;F)I")?,
            application: fixed(c"application", c"(Landroid/app/Activity;)F")?,
            set_application: fixed(c"setApplication", c"(Landroid/app/Activity;F)V")?,
            keep_awake: fixed(c"keepAwake", c"(Landroid/app/Activity;Z)V")?,
            watch: fixed(
                c"watch",
                c"(Landroid/app/Activity;J)Ldev/viso/brightness/VisoBrightness;",
            )?,
            stop: method(env, class, c"stop", c"()V")?,
            class: env_call!(env, NewGlobalRef, class),
            activity_class: env_call!(env, NewGlobalRef, activity_class),
        };
        (!java.class.is_null() && !java.activity_class.is_null()).then_some(java)
    }
}

impl Call<'_> {
    /// The activity, the first argument of every static method.
    fn activity(&self) -> jvalue {
        jvalue { l: self.activity }
    }

    /// Call the `void` static method `id` with `args`, which match its
    /// descriptor.
    fn void(&self, id: jmethodID, args: &[jvalue]) -> ServiceResult<()> {
        // SAFETY: `id` is a static method of the class; every caller passes
        // the arguments its descriptor declares.
        unsafe {
            env_call!(
                self.env,
                CallStaticVoidMethodA,
                self.java.class,
                id,
                args.as_ptr()
            );
            self.checked(())
        }
    }

    /// Call the `int` static method `id` with `args`, as for `void`.
    fn int(&self, id: jmethodID, args: &[jvalue]) -> ServiceResult<jint> {
        // SAFETY: as in `void`.
        unsafe {
            let value = env_call!(
                self.env,
                CallStaticIntMethodA,
                self.java.class,
                id,
                args.as_ptr()
            );
            self.checked(value)
        }
    }

    /// Call the `float` static method `id` with `args`, as for `void`.
    fn float(&self, id: jmethodID, args: &[jvalue]) -> ServiceResult<jfloat> {
        // SAFETY: as in `void`.
        unsafe {
            let value = env_call!(
                self.env,
                CallStaticFloatMethodA,
                self.java.class,
                id,
                args.as_ptr()
            );
            self.checked(value)
        }
    }

    /// Call the static method `id`, which returns an object, with `args`,
    /// as for `void`; the object is a local reference of the call's frame.
    fn object(&self, id: jmethodID, args: &[jvalue]) -> ServiceResult<jobject> {
        // SAFETY: as in `void`.
        unsafe {
            let value = env_call!(
                self.env,
                CallStaticObjectMethodA,
                self.java.class,
                id,
                args.as_ptr()
            );
            self.checked(value)
        }
    }

    fn checked<T>(&self, value: T) -> ServiceResult<T> {
        // SAFETY: `env` is this thread's environment.
        unsafe {
            if env_call!(self.env, ExceptionCheck) {
                return Err(thrown(self.env));
            }
        }
        Ok(value)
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

/// The pending exception, cleared, as a failure carrying its description.
///
/// # Safety
///
/// `env` is the calling thread's environment.
unsafe fn thrown(env: *mut JNIEnv) -> ServiceError {
    const UNKNOWN: &str = "the Java call failed";
    // SAFETY: the caller's contract; `toString` is `Object`'s, looked up on
    // the thrown object's class after the exception is cleared.
    unsafe {
        let thrown = env_call!(env, ExceptionOccurred);
        env_call!(env, ExceptionClear);
        if thrown.is_null() {
            return ServiceError::Failed(UNKNOWN.into());
        }
        let class = env_call!(env, GetObjectClass, thrown);
        let text = method(env, class, c"toString", c"()Ljava/lang/String;").and_then(|id| {
            let text = env_call!(env, CallObjectMethodA, thrown, id, ptr::null());
            if clear(env) {
                read_string(env, text)
            } else {
                None
            }
        });
        ServiceError::Failed(text.unwrap_or_else(|| UNKNOWN.into()))
    }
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
