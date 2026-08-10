//! Android: the framework's `LocationManager` and the location runtime
//! permissions, through the `dev.viso.location.VisoLocation` Java class this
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
//! The Java side takes its fixes on a thread of its own and tells each, by
//! the token it was asked with, to [`native_position`]; a request's answer
//! comes to [`native_state`] from the activity's thread. No call here waits
//! on either.

use std::collections::HashMap;
use std::ffi::{CStr, c_void};
use std::ptr;
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, SystemTime};

use jni_sys::{
    JNI_OK, JNI_VERSION_1_6, JNIEnv, JNINativeMethod, JavaVM, jboolean, jclass, jdoubleArray, jint,
    jlong, jmethodID, jobject, jsize, jstring, jvalue,
};
use viso_common::{Completer, PermissionState, Reply, ServiceError, ServiceResult, reply};

use super::Settings;
use crate::watch::Sink;
use crate::{LocationAccuracy, LocationSettings, Position};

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
const DISABLED: jint = 5;
const TIMED_OUT: jint = 6;

// Permission states, as the Java half tells them.
const GRANTED: jint = 0;
const PROMPT: jint = 2;

/// The fields of a fix, as the Java half fills them.
const FIELDS: usize = 9;

/// A Java status code as an error; `OK` is none.
fn failure(status: jint) -> Option<ServiceError> {
    match status {
        OK => None,
        CANCELLED => Some(ServiceError::Cancelled),
        DENIED => Some(ServiceError::Denied),
        UNSUPPORTED => Some(ServiceError::Unsupported),
        DISABLED => Some(ServiceError::Disabled),
        TIMED_OUT => Some(ServiceError::TimedOut),
        _ => Some(ServiceError::Failed(
            "the location could not be read".into(),
        )),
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

/// The accuracy as the Java half takes it.
fn accuracy(accuracy: LocationAccuracy) -> jint {
    match accuracy {
        LocationAccuracy::Lowest => 0,
        LocationAccuracy::Low => 1,
        LocationAccuracy::Medium => 2,
        LocationAccuracy::High => 3,
        LocationAccuracy::Best => 4,
        LocationAccuracy::BestForNavigation => 5,
    }
}

pub(crate) fn permission() -> Reply<PermissionState> {
    Reply::ready(with_java(|call| {
        Ok(state(call.int(call.java.permission, &[call.activity()])?))
    }))
}

pub(crate) fn request_permission() -> Reply<PermissionState> {
    let (completer, reply) = reply();
    let token = park(Pending::State(completer));
    let asked =
        with_java(|call| call.void(call.java.request, &[call.activity(), jvalue { j: token }]));
    if let Err(error) = asked {
        fail(token, error);
    }
    reply
}

pub(crate) fn service_enabled() -> Reply<bool> {
    Reply::ready(with_java(|call| {
        call.boolean(call.java.enabled, &[call.activity()])
    }))
}

pub(crate) fn current_position(
    accuracy_wanted: LocationAccuracy,
    timeout: Duration,
) -> Reply<Position> {
    let (completer, reply) = reply();
    let token = park(Pending::Position(completer));
    let millis = jlong::try_from(timeout.as_millis()).unwrap_or(jlong::MAX);
    let asked = with_java(|call| {
        let args = [
            call.activity(),
            jvalue { j: token },
            jvalue {
                i: accuracy(accuracy_wanted),
            },
            jvalue { j: millis },
        ];
        call.void(call.java.current, &args)
    });
    if let Err(error) = asked {
        fail(token, error);
    }
    reply
}

pub(crate) fn last_known_position() -> Reply<Option<Position>> {
    Reply::ready(with_java(|call| {
        // SAFETY: arrays made in the call's frame, read back with their own
        // lengths after the call filled them.
        unsafe {
            let fields = env_call!(call.env, NewDoubleArray, FIELDS as jsize);
            let time = env_call!(call.env, NewLongArray, 1);
            let mocked = env_call!(call.env, NewBooleanArray, 1);
            if fields.is_null() || time.is_null() || mocked.is_null() {
                return Err(thrown(call.env));
            }
            let args = [
                call.activity(),
                jvalue { l: fields },
                jvalue { l: time },
                jvalue { l: mocked },
            ];
            if !call.boolean(call.java.last, &args)? {
                return Ok(None);
            }
            let mut millis: jlong = 0;
            env_call!(call.env, GetLongArrayRegion, time, 0, 1, &mut millis);
            let mut fake: jboolean = false;
            env_call!(call.env, GetBooleanArrayRegion, mocked, 0, 1, &mut fake);
            Ok(read_position(call.env, fields, millis, fake))
        }
    }))
}

/// A watch's Java object, a global reference stopped and freed once.
struct Watcher(jobject);

// SAFETY: a global reference, usable from any thread.
unsafe impl Send for Watcher {}

pub(crate) fn watch(settings: LocationSettings, sink: Sink) -> impl FnOnce() + Send + 'static {
    let token = park(Pending::Watch(sink));
    let distance = settings.distance_filter.max(0.0) as f32;
    let started = with_java(|call| {
        let args = [
            call.activity(),
            jvalue { j: token },
            jvalue {
                i: accuracy(settings.accuracy),
            },
            jvalue { f: distance },
        ];
        let watcher = call.object(call.java.watch, &args)?;
        // SAFETY: a live local reference, kept past the call's frame.
        let global = unsafe { env_call!(call.env, NewGlobalRef, watcher) };
        Ok(Watcher(global))
    });
    let watcher = match started {
        Ok(watcher) => Some(watcher),
        Err(error) => {
            if let Some(Pending::Watch(sink)) = take(token) {
                sink.end(error);
            }
            None
        }
    };
    move || {
        take(token);
        let Some(Watcher(watcher)) = watcher else {
            return;
        };
        let _ = with_java(|call| {
            // SAFETY: the watcher's own `stop`, then its global reference
            // freed, once.
            unsafe {
                if !watcher.is_null() {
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
            }
            Ok(())
        });
    }
}

pub(crate) fn open_settings(settings: Settings) -> ServiceResult<()> {
    with_java(|call| {
        let app = jvalue {
            z: settings == Settings::App,
        };
        if call.boolean(call.java.settings, &[call.activity(), app])? {
            Ok(())
        } else {
            Err(ServiceError::Failed("the settings did not open".into()))
        }
    })
}

/// A fix the Java half filled into `fields`.
///
/// # Safety
///
/// `env` is the calling thread's environment and `fields` a live array of
/// [`FIELDS`] doubles.
unsafe fn read_position(
    env: *mut JNIEnv,
    fields: jdoubleArray,
    millis: jlong,
    mocked: jboolean,
) -> Option<Position> {
    let mut values = [f64::NAN; FIELDS];
    // SAFETY: the caller's contract; the region read is the array's length.
    unsafe {
        env_call!(
            env,
            GetDoubleArrayRegion,
            fields,
            0,
            FIELDS as jsize,
            values.as_mut_ptr()
        );
        if !clear(env) {
            return None;
        }
    }
    let known = |value: f64| (!value.is_nan()).then_some(value);
    let mut position = Position::new(values[0], values[1]);
    position.accuracy = known(values[2]).unwrap_or(0.0);
    position.altitude = known(values[3]);
    position.altitude_accuracy = known(values[4]);
    position.heading = known(values[5]);
    position.heading_accuracy = known(values[6]);
    position.speed = known(values[7]);
    position.speed_accuracy = known(values[8]);
    if let Ok(millis) = u64::try_from(millis)
        && millis > 0
    {
        position.timestamp = SystemTime::UNIX_EPOCH + Duration::from_millis(millis);
    }
    position.is_mocked = mocked;
    Some(position)
}

/// What waits on the Java half, by token.
enum Pending {
    State(Completer<PermissionState>),
    Position(Completer<Position>),
    Watch(Sink),
}

static PENDING: Mutex<Option<HashMap<jlong, Pending>>> = Mutex::new(None);
static NEXT_TOKEN: AtomicI64 = AtomicI64::new(1);

/// Keep `pending` under a new token, which the Java half is asked with.
fn park(pending: Pending) -> jlong {
    let token = NEXT_TOKEN.fetch_add(1, Ordering::Relaxed);
    let mut map = PENDING.lock().unwrap_or_else(|e| e.into_inner());
    map.get_or_insert_with(HashMap::new).insert(token, pending);
    token
}

fn take(token: jlong) -> Option<Pending> {
    let mut map = PENDING.lock().unwrap_or_else(|e| e.into_inner());
    map.as_mut()?.remove(&token)
}

/// A watch's sink, left in place.
fn sink(token: jlong) -> Option<Sink> {
    let map = PENDING.lock().unwrap_or_else(|e| e.into_inner());
    match map.as_ref()?.get(&token)? {
        Pending::Watch(sink) => Some(sink.clone()),
        _ => None,
    }
}

/// Answer what waits under `token` with `error`, where the Java half was
/// never reached.
fn fail(token: jlong, error: ServiceError) {
    match take(token) {
        Some(Pending::State(completer)) => completer.complete(Err(error)),
        Some(Pending::Position(completer)) => completer.complete(Err(error)),
        Some(Pending::Watch(sink)) => sink.end(error),
        None => {}
    }
}

/// `VisoLocation.nativeState`: the answer to the request made with
/// `token`.
extern "system" fn native_state(
    _env: *mut JNIEnv,
    _class: jclass,
    token: jlong,
    status: jint,
    permission: jint,
) {
    if let Some(Pending::State(completer)) = take(token) {
        completer.complete(match failure(status) {
            None => Ok(state(permission)),
            Some(error) => Err(error),
        });
    }
}

/// `VisoLocation.nativePosition`: a fix, or why there is none, for the
/// call made with `token`.
extern "system" fn native_position(
    env: *mut JNIEnv,
    _class: jclass,
    token: jlong,
    status: jint,
    fields: jdoubleArray,
    millis: jlong,
    mocked: jboolean,
) {
    let fix = || {
        if fields.is_null() {
            return None;
        }
        // SAFETY: the calling thread's environment and the array the Java
        // half passed, alive for the call.
        unsafe { read_position(env, fields, millis, mocked) }
    };
    if let Some(sink) = sink(token) {
        match failure(status) {
            None => {
                if let Some(position) = fix() {
                    sink.position(position);
                }
            }
            Some(ServiceError::Disabled) => sink.error(ServiceError::Disabled),
            Some(error @ (ServiceError::Failed(_) | ServiceError::TimedOut)) => sink.error(error),
            Some(error) => {
                take(token);
                sink.end(error);
            }
        }
        return;
    }
    if let Some(Pending::Position(completer)) = take(token) {
        completer.complete(match failure(status) {
            None => fix().ok_or_else(|| ServiceError::Failed("no fix came".into())),
            Some(error) => Err(error),
        });
    }
}

/// The class and its methods, valid on every thread for as long as the
/// process runs.
struct Java {
    class: jclass,
    /// `android.app.Activity`, which every method takes.
    activity_class: jclass,
    permission: jmethodID,
    request: jmethodID,
    enabled: jmethodID,
    current: jmethodID,
    last: jmethodID,
    watch: jmethodID,
    stop: jmethodID,
    settings: jmethodID,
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
                // A host whose context is not an activity has nothing to ask
                // the permission through.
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

/// The class from the dex, under `activity`'s class loader, its natives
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
            c"dev.viso.location.VisoLocation".as_ptr()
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
        let natives = [
            JNINativeMethod {
                name: c"nativeState".as_ptr().cast_mut(),
                signature: c"(JII)V".as_ptr().cast_mut(),
                fnPtr: native_state as *mut c_void,
            },
            JNINativeMethod {
                name: c"nativePosition".as_ptr().cast_mut(),
                signature: c"(JI[DJZ)V".as_ptr().cast_mut(),
                fnPtr: native_position as *mut c_void,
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
        let activity_class = env_call!(env, FindClass, c"android/app/Activity".as_ptr());
        if !clear(env) || activity_class.is_null() {
            return None;
        }
        let java = Java {
            permission: fixed(c"permission", c"(Landroid/app/Activity;)I")?,
            request: fixed(c"request", c"(Landroid/app/Activity;J)V")?,
            enabled: fixed(c"enabled", c"(Landroid/app/Activity;)Z")?,
            current: fixed(c"current", c"(Landroid/app/Activity;JIJ)V")?,
            last: fixed(c"last", c"(Landroid/app/Activity;[D[J[Z)Z")?,
            watch: fixed(
                c"watch",
                c"(Landroid/app/Activity;JIF)Ldev/viso/location/VisoLocation;",
            )?,
            stop: method(env, class, c"stop", c"()V")?,
            settings: fixed(c"settings", c"(Landroid/app/Activity;Z)Z")?,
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

    /// Call the `boolean` static method `id` with `args`, as for `void`.
    fn boolean(&self, id: jmethodID, args: &[jvalue]) -> ServiceResult<bool> {
        // SAFETY: as in `void`.
        unsafe {
            let value = env_call!(
                self.env,
                CallStaticBooleanMethodA,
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
