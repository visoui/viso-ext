//! Android: app widgets and ongoing notifications, through the
//! `dev.viso.homewidget.VisoHomeWidget` Java this crate carries under
//! `android/java` (with its resources under `android/res`), which Viso's
//! packager builds into the APK.
//!
//! Each call names an operation and its JSON (see `src/wire.rs`); the Java
//! half does it on a thread of its own and answers through its native,
//! which the VM finds by name in the app's library.

use std::ffi::{CStr, c_void};
use std::ptr;
use std::sync::OnceLock;

use jni_sys::{
    JNI_OK, JNI_VERSION_1_6, JNIEnv, JavaVM, jclass, jint, jlong, jmethodID, jobject, jsize,
    jstring, jvalue,
};
use serde_json::Value;
use viso_common::{Reply, ServiceError, ServiceResult};

use super::requests::{self, request};

/// Call a `JNIEnv` function.
macro_rules! env_call {
    ($env:expr, $f:ident $(, $arg:expr)* $(,)?) => {
        ((**$env).v1_6.$f)($env $(, $arg)*)
    };
}

const CLASS: &CStr = c"dev.viso.homewidget.VisoHomeWidget";

/// The VM and the Java half's class, once a call found them.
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

#[derive(Clone)]
pub(crate) struct System;

impl System {
    pub(crate) fn shared() -> Self {
        // The native is found by name: keep it in the app's library.
        std::hint::black_box(Java_dev_viso_homewidget_VisoHomeWidget_nativeAnswer as *const ());
        System
    }

    /// Asks the Java half to do `op` with `json`, its answer read by `read`.
    pub(crate) fn call<T: Send + 'static>(
        &self,
        op: &str,
        json: Value,
        read: fn(&Value) -> Option<T>,
    ) -> Reply<T> {
        let (id, reply) = request(read);
        let json = json.to_string();
        send(id, move |call| {
            call.void(
                c"call",
                c"(Landroid/content/Context;JLjava/lang/String;Ljava/lang/String;)V",
                &[
                    call.context(),
                    jvalue { j: id as jlong },
                    call.string(op)?,
                    call.string(&json)?,
                ],
            )
        });
        reply
    }
}

/// Run `f` against the Java half; the request `id` fails with its error
/// when the call does not reach it.
fn send(id: u64, f: impl FnOnce(&Call) -> ServiceResult<()>) {
    if let Err(error) = with_java(f) {
        requests::fail(id, &error);
    }
}

/// `VisoHomeWidget.nativeAnswer`: the answer to the request `id`.
#[unsafe(no_mangle)]
pub extern "system" fn Java_dev_viso_homewidget_VisoHomeWidget_nativeAnswer(
    env: *mut JNIEnv,
    _class: jclass,
    id: jlong,
    kind: jint,
    text: jstring,
) {
    // SAFETY: `env` is the calling thread's environment and `text` a live
    // string or null.
    let text = unsafe { read_string(env, text) }.unwrap_or_default();
    requests::answer(id as u64, kind, &text);
}

/// One call's access to Java: the thread's environment, the class, and a
/// context (the Application), or null.
struct Call {
    env: *mut JNIEnv,
    class: jclass,
    context: jobject,
}

/// Run `f` against the Java half's class inside a local frame;
/// `Unsupported` without the framework's context, `Failed` when the APK
/// lacks the class.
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

/// The Java half's class: kept, or loaded through `context`'s class loader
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
                "the APK lacks dev.viso.homewidget.VisoHomeWidget: package the app with Viso"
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
                    "the APK's VisoHomeWidget has no {}",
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
        }
        self.checked(())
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
