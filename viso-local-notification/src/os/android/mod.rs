//! Android: `NotificationManager` and the `POST_NOTIFICATIONS` permission,
//! through the `dev.viso.notification.VisoNotification` Java class this
//! crate carries.
//!
//! The class is compiled into a dex at build time and loaded through an
//! `InMemoryDexClassLoader` under the app's class loader, which finds the
//! framework's activity a permission request is answered through. The VM
//! and the Activity the framework shows come through `viso-android-env`,
//! the activity fetched afresh for each call; without them (a process run
//! from a shell, or no activity shown) every call answers
//! [`ServiceError::Unsupported`].
//!
//! Notifications go to one channel the crate creates, "Notifications" at
//! the default importance. Before API 33 there is no runtime permission:
//! it stands granted unless the user turned the app's notifications off.

use std::collections::HashMap;
use std::ffi::{CStr, c_void};
use std::ptr;
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Mutex, OnceLock};

use jni_sys::{
    JNI_OK, JNI_VERSION_1_6, JNIEnv, JNINativeMethod, JavaVM, jclass, jint, jlong, jmethodID,
    jobject, jsize, jstring, jvalue,
};
use viso_common::{Completer, Reply, ServiceError, ServiceResult, reply};

use crate::{Notification, PermissionState};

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
const CANCELLED: jint = 1;
const DENIED: jint = 2;
const UNSUPPORTED: jint = 4;

// Permission states, as the Java half tells them.
const GRANTED: jint = 0;
const PROMPT: jint = 2;

pub(crate) struct System;

impl System {
    pub(crate) fn new(_app: &str) -> Self {
        Self
    }

    pub(crate) fn notify(&self, notification: Notification) -> Reply<()> {
        Reply::ready(with_java(|call| {
            let args = [
                call.activity(),
                call.string(&notification.id)?,
                call.string(&notification.title)?,
                call.string(&notification.body)?,
            ];
            outcome(call.int(call.java.notify, &args)?)
        }))
    }

    pub(crate) fn withdraw(&self, id: &str) {
        // Nothing was shown without the Java half.
        let _ = with_java(|call| {
            let args = [call.activity(), call.string(id)?];
            call.void(call.java.withdraw, &args)
        });
    }

    pub(crate) fn permission(&self) -> Reply<PermissionState> {
        Reply::ready(with_java(|call| {
            Ok(state(call.int(call.java.permission, &[call.activity()])?))
        }))
    }

    pub(crate) fn request_permission(&self) -> Reply<PermissionState> {
        let (completer, reply) = reply();
        let token = NEXT_TOKEN.fetch_add(1, Ordering::Relaxed);
        park(token, completer);
        let asked =
            with_java(|call| call.void(call.java.request, &[call.activity(), jvalue { j: token }]));
        if let Err(error) = asked
            && let Some(completer) = take(token)
        {
            completer.complete(Err(error));
        }
        reply
    }
}

/// A Java status code as a result.
fn outcome(status: jint) -> ServiceResult<()> {
    match status {
        OK => Ok(()),
        CANCELLED => Err(ServiceError::Cancelled),
        DENIED => Err(ServiceError::Denied),
        UNSUPPORTED => Err(ServiceError::Unsupported),
        _ => Err(ServiceError::Failed("the system reported an error".into())),
    }
}

/// A Java permission state.
fn state(state: jint) -> PermissionState {
    match state {
        GRANTED => PermissionState::Granted,
        PROMPT => PermissionState::Prompt,
        _ => PermissionState::Denied,
    }
}

/// The class and its methods, valid on every thread for as long as the
/// process runs.
struct Java {
    class: jclass,
    /// `android.app.Activity`, which every method takes.
    activity_class: jclass,
    notify: jmethodID,
    withdraw: jmethodID,
    permission: jmethodID,
    request: jmethodID,
}

// SAFETY: the global class reference and the method ids are not
// tied to the thread that made them, and none is deleted.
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
                // A host whose context is not an activity has nothing to show
                // notifications from.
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
            c"dev.viso.notification.VisoNotification".as_ptr()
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
            name: c"nativeState".as_ptr().cast_mut(),
            signature: c"(JII)V".as_ptr().cast_mut(),
            fnPtr: native_state as *mut c_void,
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
            notify: fixed(
                c"notify",
                c"(Landroid/app/Activity;Ljava/lang/String;Ljava/lang/String;Ljava/lang/String;)I",
            )?,
            withdraw: fixed(c"withdraw", c"(Landroid/app/Activity;Ljava/lang/String;)V")?,
            permission: fixed(c"permission", c"(Landroid/app/Activity;)I")?,
            request: fixed(c"request", c"(Landroid/app/Activity;J)V")?,
            class: env_call!(env, NewGlobalRef, class),
            activity_class: env_call!(env, NewGlobalRef, activity_class),
        };
        (!java.class.is_null() && !java.activity_class.is_null()).then_some(java)
    }
}

impl Call<'_> {
    /// The activity, the first argument of every method.
    fn activity(&self) -> jvalue {
        jvalue { l: self.activity }
    }

    /// `text` as a Java string, a local reference.
    fn string(&self, text: &str) -> ServiceResult<jvalue> {
        let units: Vec<u16> = text.encode_utf16().collect();
        let len = jsize::try_from(units.len())
            .map_err(|_| ServiceError::Failed("too long to pass to Java".into()))?;
        // SAFETY: `env` is this thread's environment; `NewString` copies
        // `units`.
        let string = unsafe { env_call!(self.env, NewString, units.as_ptr(), len) };
        if string.is_null() {
            // SAFETY: as above.
            return Err(unsafe { thrown(self.env) });
        }
        Ok(jvalue { l: string })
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

    /// Call the `int` static method `id` with `args`, which match its
    /// descriptor.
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

/// `VisoNotification.nativeState`: the answer to the request made with
/// `token`.
extern "system" fn native_state(
    _env: *mut JNIEnv,
    _class: jclass,
    token: jlong,
    status: jint,
    permission: jint,
) {
    if let Some(completer) = take(token) {
        completer.complete(outcome(status).map(|()| state(permission)));
    }
}
