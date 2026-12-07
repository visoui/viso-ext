//! Android: Camera2, driven through the `dev.viso.camera.VisoCamera` Java
//! class this crate carries, capturing into an image reader of the
//! framework's ([`viso_media::ImageReader`]), whose hardware buffers the GPU
//! samples where they lie, turned upright as the sensor lies in the device
//! and the display is turned.
//!
//! The class is compiled into a dex at build time and loaded through an
//! `InMemoryDexClassLoader` under the app's class loader, which finds the
//! framework's activity it asks the user's leave through. The VM and the
//! Application context come from the framework through `viso-android-env`,
//! and each call that needs the Activity takes the one shown then. What the
//! Java side reports arrives on the camera's thread and is posted to the
//! capture's channel.

use std::collections::HashMap;
use std::ffi::{CStr, c_void};
use std::ptr;
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::mpsc::Sender;
use std::sync::{Mutex, OnceLock};

use jni_sys::{
    JNI_OK, JNI_VERSION_1_6, JNIEnv, JNINativeMethod, JavaVM, jclass, jint, jlong, jmethodID,
    jobject, jvalue,
};

/// Call a `JNIEnv` function.
macro_rules! env_call {
    ($env:expr, $f:ident $(, $arg:expr)* $(,)?) => {
        ((**$env).v1_6.$f)($env $(, $arg)*)
    };
}

use viso_common::{Completer, PermissionState, Reply, ServiceError, ServiceResult, reply};

mod buffer;
mod capture;

pub(crate) use capture::{cameras, open};

/// The Java half, compiled by the build script.
const DEX: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/classes.dex"));

/// One report, as the Java side sent it.
struct Report {
    kind: jint,
    a: jint,
}

/// The VM, the camera class and its methods, and the application context,
/// all valid on every thread for as long as the process runs.
struct Java {
    vm: *mut JavaVM,
    context: jobject,
    class: jclass,
    new: jmethodID,
    start: jmethodID,
    stop: jmethodID,
    close: jmethodID,
    list: jmethodID,
    modes: jmethodID,
    state: jmethodID,
    request: jmethodID,
}

// SAFETY: the VM, global references and method ids are not tied to the
// thread that made them, and none is deleted.
unsafe impl Send for Java {}
// SAFETY: as above; the values are never written after they are set.
unsafe impl Sync for Java {}

static JAVA: OnceLock<Java> = OnceLock::new();

/// The Java half, loaded on first use; `None` without an app, such as a
/// command run from a shell, or where it would not load.
fn java() -> Option<&'static Java> {
    if let Some(java) = JAVA.get() {
        return Some(java);
    }
    let vm: *mut JavaVM = viso_android_env::raw::vm()?.cast();
    let app: jobject = viso_android_env::raw::application()?.cast();
    let env = attached(vm)?;
    // SAFETY: this thread's environment; `app` is the framework's global
    // reference to the Application context, never deleted; every local
    // reference made here is freed by the frame popped before returning,
    // those kept made global.
    let java = unsafe {
        if env_call!(env, PushLocalFrame, 16) != JNI_OK {
            return None;
        }
        let java = load(env, vm, app);
        clear(env);
        env_call!(env, PopLocalFrame, ptr::null_mut());
        java?
    };
    let _ = JAVA.set(java);
    JAVA.get()
}

/// A local reference to the activity the framework shows now, which it keeps
/// current across recreation; null without one. The caller deletes it, or
/// lets its local frame go.
///
/// # Safety
///
/// `env` is the calling thread's environment.
unsafe fn current_activity(env: *mut JNIEnv) -> jobject {
    // SAFETY: the caller's contract; the reference is a new local one of
    // this thread, which keeps that activity reachable even if the framework
    // moves on to a recreated one meanwhile.
    unsafe { viso_android_env::raw::activity(env.cast()) }.cast()
}

/// The camera class from the dex, under `app`'s class loader, its natives
/// registered.
///
/// # Safety
///
/// `env` is the calling thread's environment, inside a local frame, and
/// `app` a global reference to the Application context, valid for the
/// process.
unsafe fn load(env: *mut JNIEnv, vm: *mut JavaVM, app: jobject) -> Option<Java> {
    // SAFETY: the caller's contract; each method is looked up with its own
    // descriptor and called with arguments of those types. The dex is
    // static, so the direct buffer over it outlives the loader's reads.
    unsafe {
        let app_class = env_call!(env, GetObjectClass, app);
        let get_loader = method(
            env,
            app_class,
            c"getClassLoader",
            c"()Ljava/lang/ClassLoader;",
        )?;
        let parent = env_call!(env, CallObjectMethodA, app, get_loader, ptr::null());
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
        let name = env_call!(env, NewStringUTF, c"dev.viso.camera.VisoCamera".as_ptr());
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
        let natives = [
            JNINativeMethod {
                name: c"nativeEvent".as_ptr().cast_mut(),
                signature: c"(JIIIIJ)V".as_ptr().cast_mut(),
                fnPtr: native_event as *mut c_void,
            },
            JNINativeMethod {
                name: c"nativePermission".as_ptr().cast_mut(),
                signature: c"(JII)V".as_ptr().cast_mut(),
                fnPtr: native_permission as *mut c_void,
            },
        ];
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
        Some(Java {
            vm,
            new: method(
                env,
                class,
                c"<init>",
                c"(JLandroid/content/Context;Ljava/lang/String;Landroid/view/Surface;I)V",
            )?,
            start: method(env, class, c"start", c"(Landroid/app/Activity;)V")?,
            stop: method(env, class, c"stop", c"()V")?,
            close: method(env, class, c"close", c"()V")?,
            list: fixed(c"list", c"(Landroid/content/Context;)[Ljava/lang/String;")?,
            modes: fixed(c"modes", c"(Landroid/content/Context;Ljava/lang/String;)[I")?,
            state: fixed(c"state", c"(Landroid/app/Activity;)I")?,
            request: fixed(c"request", c"(Landroid/app/Activity;J)V")?,
            class: env_call!(env, NewGlobalRef, class),
            context: app,
        })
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

/// The text of the pending exception, cleared.
///
/// # Safety
///
/// `env` is the calling thread's environment with an exception pending.
unsafe fn take_exception(env: *mut JNIEnv) -> String {
    // SAFETY: the caller's contract; `toString` is called on the exception
    // with its exception cleared first, and its result read and freed.
    unsafe {
        let thrown = env_call!(env, ExceptionOccurred);
        env_call!(env, ExceptionClear);
        if thrown.is_null() {
            return "the camera failed".to_owned();
        }
        let class = env_call!(env, GetObjectClass, thrown);
        let text = method(env, class, c"toString", c"()Ljava/lang/String;")
            .map(|to_string| env_call!(env, CallObjectMethodA, thrown, to_string, ptr::null()))
            .filter(|s| clear(env) && !s.is_null())
            .map(|s| {
                let chars = env_call!(env, GetStringUTFChars, s, ptr::null_mut());
                let text = CStr::from_ptr(chars).to_string_lossy().into_owned();
                env_call!(env, ReleaseStringUTFChars, s, chars);
                env_call!(env, DeleteLocalRef, s);
                text
            });
        env_call!(env, DeleteLocalRef, class);
        env_call!(env, DeleteLocalRef, thrown);
        text.unwrap_or_else(|| "the camera failed".to_owned())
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

/// The calling thread's environment.
fn env(java: &Java) -> Option<*mut JNIEnv> {
    attached(java.vm)
}

/// Calls the void `method` of `object`.
fn call(java: &Java, object: jobject, method: jmethodID, args: &[jvalue]) {
    let Some(env) = env(java) else {
        return;
    };
    // SAFETY: callers name a method of the object's class and hand the
    // arguments its descriptor names.
    unsafe {
        env_call!(env, CallVoidMethodA, object, method, args.as_ptr());
        clear(env);
    }
}

/// A Java string from `text`, as a local reference.
///
/// # Safety
///
/// `env` is the calling thread's environment.
unsafe fn new_string(env: *mut JNIEnv, text: &str) -> jobject {
    let units: Vec<u16> = text.encode_utf16().collect();
    // SAFETY: the caller's contract; `NewString` copies `units`.
    unsafe { env_call!(env, NewString, units.as_ptr(), units.len() as jint) }
}

/// `VisoCamera.nativeEvent`: a report, posted to the capture it is for.
///
/// `mailbox` is the capture's `Sender`, which outlives every call: the Java
/// side calls only until its `close` returns, before the sender is freed.
extern "system" fn native_event(
    _env: *mut JNIEnv,
    _class: jclass,
    mailbox: jlong,
    kind: jint,
    a: jint,
    _b: jint,
    _c: jint,
    _d: jlong,
) {
    // SAFETY: see above; the sender is only read, and a `Sender` may be
    // used from any thread.
    let sender = unsafe { &*(mailbox as *const Sender<Report>) };
    let _ = sender.send(Report { kind, a });
}

// Permission states and request outcomes, as the Java side tells them.
const GRANTED: jint = 0;
const PROMPT: jint = 2;
const ANSWERED: jint = 0;
const INTERRUPTED: jint = 1;

/// A Java permission state.
fn permission_state(state: jint) -> PermissionState {
    match state {
        GRANTED => PermissionState::Granted,
        PROMPT => PermissionState::Prompt,
        _ => PermissionState::Denied,
    }
}

/// The class, this thread's environment and a local reference to the current
/// activity, which the caller deletes; or `Unsupported` in a process without
/// an app.
fn with_activity() -> ServiceResult<(&'static Java, *mut JNIEnv, jobject)> {
    let java = java().ok_or(ServiceError::Unsupported)?;
    let env = env(java).ok_or(ServiceError::Unsupported)?;
    // SAFETY: this thread's environment; the caller deletes the reference.
    let activity = unsafe { current_activity(env) };
    if activity.is_null() {
        return Err(ServiceError::Unsupported);
    }
    Ok((java, env, activity))
}

pub(crate) fn permission() -> Reply<PermissionState> {
    Reply::ready(with_activity().and_then(|(java, env, activity)| {
        // SAFETY: a call of the static `state` with the local reference to
        // the current activity `with_activity` made, deleted after the call.
        unsafe {
            let state = env_call!(
                env,
                CallStaticIntMethodA,
                java.class,
                java.state,
                [jvalue { l: activity }].as_ptr()
            );
            let read = clear(env);
            env_call!(env, DeleteLocalRef, activity);
            if !read {
                return Err(ServiceError::Failed(
                    "the camera's leave could not be read".into(),
                ));
            }
            Ok(permission_state(state))
        }
    }))
}

pub(crate) fn request_permission() -> Reply<PermissionState> {
    let (java, env, activity) = match with_activity() {
        Ok(found) => found,
        Err(error) => return Reply::err(error),
    };
    let (completer, reply) = reply();
    let token = NEXT_TOKEN.fetch_add(1, Ordering::Relaxed);
    park(token, completer);
    // SAFETY: a call of the static `request` with the local reference to the
    // current activity `with_activity` made, deleted after the call, and the
    // request's token.
    let asked = unsafe {
        env_call!(
            env,
            CallStaticVoidMethodA,
            java.class,
            java.request,
            [jvalue { l: activity }, jvalue { j: token }].as_ptr()
        );
        let asked = clear(env);
        env_call!(env, DeleteLocalRef, activity);
        asked
    };
    if !asked && let Some(completer) = take(token) {
        completer.complete(Err(ServiceError::Failed(
            "the camera's leave could not be asked".into(),
        )));
    }
    reply
}

/// The permission requests waiting on the user, by token.
static PENDING: Mutex<Option<HashMap<jlong, Completer<PermissionState>>>> = Mutex::new(None);
static NEXT_TOKEN: AtomicI64 = AtomicI64::new(1);

fn park(token: jlong, completer: Completer<PermissionState>) {
    let mut pending = PENDING.lock().unwrap_or_else(|e| e.into_inner());
    pending
        .get_or_insert_with(HashMap::new)
        .insert(token, completer);
}

fn take(token: jlong) -> Option<Completer<PermissionState>> {
    let mut pending = PENDING.lock().unwrap_or_else(|e| e.into_inner());
    pending.as_mut()?.remove(&token)
}

/// `VisoCamera.nativePermission`: the answer to the request made with
/// `token`.
extern "system" fn native_permission(
    _env: *mut JNIEnv,
    _class: jclass,
    token: jlong,
    outcome: jint,
    state: jint,
) {
    let Some(completer) = take(token) else {
        return;
    };
    completer.complete(match outcome {
        ANSWERED => Ok(permission_state(state)),
        INTERRUPTED => Err(ServiceError::Cancelled),
        _ => Err(ServiceError::Unsupported),
    });
}
