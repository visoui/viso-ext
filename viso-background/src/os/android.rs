//! Android: `JobScheduler`, through the `dev.viso.background.VisoJobService`
//! job service this crate carries as Java under `android/java`, which
//! Viso's packager compiles into the APK and the app's manifest declares.
//!
//! The service calls in through its natives, which the VM finds by name in
//! the app's library: it loads the library itself when the system starts
//! it for a job with the app closed, and the tasks registered as the
//! library loaded (`tasks!`) are there to run. Each run's handler gets a
//! thread of its own. Scheduling reaches the service's class through the
//! Application context the framework gives `viso-android-env`, or through
//! the class a job ran from.

use std::collections::HashMap;
use std::ffi::{CStr, c_void};
use std::ptr;
use std::sync::{Mutex, MutexGuard, OnceLock};

use jni_sys::{
    JNI_FALSE, JNI_OK, JNI_TRUE, JNI_VERSION_1_6, JNIEnv, JavaVM, jboolean, jclass, jint, jlong,
    jmethodID, jobject, jsize, jstring, jvalue,
};
use viso_common::{Reply, ServiceError, ServiceResult};

use crate::task::Expiry;
use crate::{Network, Request, Task, task};

/// Call a `JNIEnv` function.
macro_rules! env_call {
    ($env:expr, $f:ident $(, $arg:expr)* $(,)?) => {
        ((**$env).v1_6.$f)($env $(, $arg)*)
    };
}

const CLASS: &CStr = c"dev.viso.background.VisoJobService";

// The outcome of a schedule, as the Java half tells it.
const OK: jint = 0;
const UNDECLARED: jint = 5;

/// The VM and the service's class, once a job ran or a call found them.
struct Java {
    vm: *mut JavaVM,
    class: jclass,
}

// SAFETY: the VM and a global class reference are valid on every thread
// for as long as the process runs; neither is ever released.
unsafe impl Send for Java {}
// SAFETY: as above; never written after it is set.
unsafe impl Sync for Java {}

static JAVA: OnceLock<Java> = OnceLock::new();

/// The runs under way, by job id: how to tell each it was stopped.
static RUNNING: Mutex<Option<HashMap<jint, Expiry>>> = Mutex::new(None);

fn running() -> MutexGuard<'static, Option<HashMap<jint, Expiry>>> {
    RUNNING.lock().unwrap_or_else(|e| e.into_inner())
}

pub(crate) struct System;

impl System {
    pub(crate) fn new() -> Self {
        Self
    }

    pub(crate) fn schedule(&self, request: &Request) -> Reply<()> {
        let millis = |d: std::time::Duration| jlong::try_from(d.as_millis()).unwrap_or(jlong::MAX);
        let network = match request.network {
            Network::None => 0,
            Network::Any => 1,
            Network::Unmetered => 2,
        };
        let status = with_java(|call| {
            let id = call.string(&request.id)?;
            call.int(
                c"schedule",
                c"(Landroid/content/Context;Ljava/lang/String;JJIZ)I",
                &[
                    call.context(),
                    id,
                    jvalue {
                        j: millis(request.delay),
                    },
                    jvalue {
                        j: request.interval.map_or(0, millis),
                    },
                    jvalue { i: network },
                    jvalue {
                        z: jboolean::from(request.charging),
                    },
                ],
            )
        });
        Reply::ready(match status {
            Ok(OK) => Ok(()),
            Ok(UNDECLARED) => Err(ServiceError::Failed(
                "the manifest must declare the service dev.viso.background.VisoJobService with \
                 android.permission.BIND_JOB_SERVICE, and android.permission.ACCESS_NETWORK_STATE \
                 for a network condition"
                    .into(),
            )),
            Ok(_) => Err(ServiceError::Failed("JobScheduler refused the job".into())),
            Err(error) => Err(error),
        })
    }

    pub(crate) fn cancel(&self, id: &str) {
        // Nothing was scheduled without the Java half.
        let _ = with_java(|call| {
            let id = call.string(id)?;
            call.void(
                c"cancel",
                c"(Landroid/content/Context;Ljava/lang/String;)V",
                &[call.context(), id],
            )
        });
    }

    pub(crate) fn cancel_all(&self) {
        let _ = with_java(|call| {
            call.void(
                c"cancelAll",
                c"(Landroid/content/Context;)V",
                &[call.context()],
            )
        });
    }
}

pub(crate) fn registered(_id: &str) {
    // The natives are found by name: keep them in the app's library.
    std::hint::black_box([
        Java_dev_viso_background_VisoJobService_nativeRun as *const (),
        Java_dev_viso_background_VisoJobService_nativeStop as *const (),
    ]);
}

/// `VisoJobService.nativeRun`: start the task `id` for `job`, on a thread
/// of its own; false when no handler is registered for it.
#[unsafe(no_mangle)]
pub extern "system" fn Java_dev_viso_background_VisoJobService_nativeRun(
    env: *mut JNIEnv,
    class: jclass,
    id: jstring,
    job: jint,
) -> jboolean {
    keep(env, class);
    // SAFETY: `env` is the calling thread's environment and `id` a live
    // string.
    let Some(id) = (unsafe { read_string(env, id) }) else {
        return JNI_FALSE;
    };
    if !task::is_registered(&id) {
        return JNI_FALSE;
    }
    let (run, expiry) = Task::new(&id, move |success| finish(job, success));
    running()
        .get_or_insert_with(HashMap::new)
        .insert(job, expiry);
    let spawned = std::thread::Builder::new()
        .name("viso-background".into())
        .spawn(move || {
            task::run(run);
        });
    if spawned.is_err() {
        running().as_mut().and_then(|r| r.remove(&job));
        return JNI_FALSE;
    }
    JNI_TRUE
}

/// `VisoJobService.nativeStop`: the system stopped `job` early.
#[unsafe(no_mangle)]
pub extern "system" fn Java_dev_viso_background_VisoJobService_nativeStop(
    _env: *mut JNIEnv,
    _class: jclass,
    job: jint,
) {
    let expiry = running().as_mut().and_then(|r| r.remove(&job));
    if let Some(expiry) = expiry {
        expiry.expire();
    }
}

/// Keep the VM and the service's class, for the calls that finish jobs and
/// schedule from a run with no activity.
fn keep(env: *mut JNIEnv, class: jclass) {
    if JAVA.get().is_some() {
        return;
    }
    let mut vm: *mut JavaVM = ptr::null_mut();
    // SAFETY: `env` is the calling thread's environment and `class` the
    // live class the native was called on; the global reference is kept
    // for the process.
    unsafe {
        if env_call!(env, GetJavaVM, &mut vm) != JNI_OK || vm.is_null() {
            return;
        }
        let class = env_call!(env, NewGlobalRef, class);
        if !class.is_null() {
            let _ = JAVA.set(Java { vm, class });
        }
    }
}

/// The run of `job` ended.
fn finish(job: jint, success: bool) {
    running().as_mut().and_then(|r| r.remove(&job));
    let _ = with_java(|call| {
        call.void(
            c"finish",
            c"(IZ)V",
            &[
                jvalue { i: job },
                jvalue {
                    z: jboolean::from(success),
                },
            ],
        )
    });
}

/// One call's access to Java: the thread's environment, the class, and a
/// context (the Application), or null.
struct Call {
    env: *mut JNIEnv,
    class: jclass,
    context: jobject,
}

/// Run `f` against the service's class inside a local frame;
/// `Unsupported` with neither the framework's context nor a job run so
/// far, `Failed` when the APK lacks the class.
fn with_java<R>(f: impl FnOnce(&Call) -> ServiceResult<R>) -> ServiceResult<R> {
    let app: jobject = viso_android_env::raw::application().map_or(ptr::null_mut(), |a| a.cast());
    let vm: *mut JavaVM = match (JAVA.get(), viso_android_env::raw::vm()) {
        (Some(java), _) => java.vm,
        (None, Some(vm)) => vm.cast(),
        (None, None) => return Err(ServiceError::Unsupported),
    };
    let env = attached(vm).ok_or(ServiceError::Unsupported)?;
    // SAFETY: `env` is this thread's environment; `app` is null or the
    // framework's global reference to the Application context, never
    // deleted; the frame pushed here is popped before returning.
    unsafe {
        if env_call!(env, PushLocalFrame, 16) != JNI_OK {
            clear(env);
            return Err(ServiceError::Failed("out of Java memory".into()));
        }
        let result = match class(env, app) {
            Ok(class) => f(&Call {
                env,
                class,
                context: app,
            }),
            Err(error) => Err(error),
        };
        env_call!(env, PopLocalFrame, ptr::null_mut());
        result
    }
}

/// The service's class: kept, or loaded through `context`'s class loader
/// and kept.
///
/// # Safety
///
/// `env` is the calling thread's environment, inside a local frame, and
/// `context` null or a live `Context`.
unsafe fn class(env: *mut JNIEnv, context: jobject) -> ServiceResult<jclass> {
    if let Some(java) = JAVA.get() {
        return Ok(java.class);
    }
    if context.is_null() {
        return Err(ServiceError::Unsupported);
    }
    // SAFETY: the caller's contract; each method is looked up with its own
    // descriptor and called with arguments of those types.
    unsafe {
        let own = env_call!(env, GetObjectClass, context);
        let get_loader = method(env, own, c"getClassLoader", c"()Ljava/lang/ClassLoader;")
            .ok_or(ServiceError::Unsupported)?;
        let loader = env_call!(env, CallObjectMethodA, context, get_loader, ptr::null());
        if !clear(env) || loader.is_null() {
            return Err(ServiceError::Unsupported);
        }
        let loader_class = env_call!(env, GetObjectClass, loader);
        let load = method(
            env,
            loader_class,
            c"loadClass",
            c"(Ljava/lang/String;)Ljava/lang/Class;",
        )
        .ok_or(ServiceError::Unsupported)?;
        let name = env_call!(env, NewStringUTF, CLASS.as_ptr());
        let class = env_call!(
            env,
            CallObjectMethodA,
            loader,
            load,
            [jvalue { l: name }].as_ptr()
        );
        if !clear(env) || class.is_null() {
            return Err(ServiceError::Failed(
                "the APK lacks dev.viso.background.VisoJobService: package the app with Viso"
                    .into(),
            ));
        }
        let mut vm: *mut JavaVM = ptr::null_mut();
        if env_call!(env, GetJavaVM, &mut vm) != JNI_OK {
            return Err(ServiceError::Unsupported);
        }
        let global = env_call!(env, NewGlobalRef, class);
        if global.is_null() {
            return Err(ServiceError::Failed("out of Java memory".into()));
        }
        if JAVA.set(Java { vm, class: global }).is_err() {
            // Another thread kept one first.
            env_call!(env, DeleteGlobalRef, global);
        }
        Ok(JAVA.get().map_or(global, |java| java.class))
    }
}

impl Call {
    fn context(&self) -> jvalue {
        jvalue { l: self.context }
    }

    fn string(&self, text: &str) -> ServiceResult<jvalue> {
        let units: Vec<u16> = text.encode_utf16().collect();
        let len = jsize::try_from(units.len())
            .map_err(|_| ServiceError::Failed("too long to pass to Java".into()))?;
        // SAFETY: `env` is this thread's environment; `NewString` copies
        // `units`.
        let string = unsafe { env_call!(self.env, NewString, units.as_ptr(), len) };
        // SAFETY: as above.
        if string.is_null() || !unsafe { clear(self.env) } {
            return Err(ServiceError::Failed("out of Java memory".into()));
        }
        Ok(jvalue { l: string })
    }

    fn method(&self, name: &CStr, signature: &CStr) -> ServiceResult<jmethodID> {
        // SAFETY: `env` is this thread's environment and the class a live
        // global reference.
        unsafe {
            let id = env_call!(
                self.env,
                GetStaticMethodID,
                self.class,
                name.as_ptr(),
                signature.as_ptr()
            );
            if !clear(self.env) || id.is_null() {
                return Err(ServiceError::Failed(format!(
                    "the APK's VisoJobService has no {}",
                    name.to_string_lossy()
                )));
            }
            Ok(id)
        }
    }

    fn void(&self, name: &CStr, signature: &CStr, args: &[jvalue]) -> ServiceResult<()> {
        let id = self.method(name, signature)?;
        // SAFETY: `id` is a static method of the class, called with the
        // arguments its descriptor declares.
        unsafe {
            env_call!(
                self.env,
                CallStaticVoidMethodA,
                self.class,
                id,
                args.as_ptr()
            );
            self.checked(())
        }
    }

    fn int(&self, name: &CStr, signature: &CStr, args: &[jvalue]) -> ServiceResult<jint> {
        let id = self.method(name, signature)?;
        // SAFETY: as in `void`.
        unsafe {
            let value = env_call!(
                self.env,
                CallStaticIntMethodA,
                self.class,
                id,
                args.as_ptr()
            );
            self.checked(value)
        }
    }

    fn checked<T>(&self, value: T) -> ServiceResult<T> {
        // SAFETY: `env` is this thread's environment.
        if unsafe { clear(self.env) } {
            Ok(value)
        } else {
            Err(ServiceError::Failed("the Java call threw".into()))
        }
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
