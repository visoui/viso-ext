//! Calls into the crate's Java, `dev.viso.call.VisoCall`, which the app's
//! APK carries: found through the class loader of the Application context
//! the framework gives `viso-android-env`, as the threads the app calls
//! from know only the system's classes.

use std::ffi::{CStr, c_void};
use std::ptr;
use std::sync::OnceLock;

use jni_sys::{
    JNI_OK, JNI_VERSION_1_6, JNIEnv, JavaVM, jbyte, jclass, jmethodID, jobject, jsize, jstring,
    jvalue,
};
use viso_common::{ServiceError, ServiceResult};

/// Call a `JNIEnv` function.
macro_rules! env_call {
    ($env:expr, $f:ident $(, $arg:expr)* $(,)?) => {
        ((**$env).v1_6.$f)($env $(, $arg)*)
    };
}

const CLASS: &CStr = c"dev.viso.call.VisoCall";

/// The VM and the class, once a call found them.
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

/// One call's access to Java: the thread's environment, the class, and the
/// Application context (null where the framework gave none).
pub(super) struct Call {
    env: *mut JNIEnv,
    class: jclass,
    context: jobject,
}

/// Runs `f` against the class inside a local frame: `Unsupported` without
/// the framework's context, `Failed` where the APK lacks the class.
pub(super) fn with_java<R>(f: impl FnOnce(&Call) -> ServiceResult<R>) -> ServiceResult<R> {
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

/// The class: kept, or loaded through `context`'s class loader and kept.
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
                "the APK lacks dev.viso.call.VisoCall: package the app with Viso".into(),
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
    pub(super) fn context(&self) -> ServiceResult<jvalue> {
        if self.context.is_null() {
            return Err(ServiceError::Unsupported);
        }
        Ok(jvalue { l: self.context })
    }

    pub(super) fn string(&self, text: &str) -> ServiceResult<jvalue> {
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

    /// A string, or null for `None`.
    pub(super) fn optional(&self, text: Option<&str>) -> ServiceResult<jvalue> {
        match text {
            Some(text) => self.string(text),
            None => Ok(jvalue { l: ptr::null_mut() }),
        }
    }

    /// A `byte[]` of `bytes`, or null for `None`.
    pub(super) fn bytes(&self, bytes: Option<&[u8]>) -> ServiceResult<jvalue> {
        let Some(bytes) = bytes else {
            return Ok(jvalue { l: ptr::null_mut() });
        };
        let len = jsize::try_from(bytes.len())
            .map_err(|_| ServiceError::Failed("too long to pass to Java".into()))?;
        // SAFETY: `env` is this thread's environment; the array made is
        // `len` long and `SetByteArrayRegion` copies that many bytes in.
        unsafe {
            let array = env_call!(self.env, NewByteArray, len);
            if array.is_null() || !clear(self.env) {
                return Err(ServiceError::Failed("out of Java memory".into()));
            }
            env_call!(
                self.env,
                SetByteArrayRegion,
                array,
                0,
                len,
                bytes.as_ptr().cast::<jbyte>()
            );
            Ok(jvalue { l: array })
        }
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
                    "the APK's VisoCall has no {}",
                    name.to_string_lossy()
                )));
            }
            Ok(id)
        }
    }

    /// Calls the static `void` method `name`, of `signature`, with `args`.
    pub(super) fn void(&self, name: &CStr, signature: &CStr, args: &[jvalue]) -> ServiceResult<()> {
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
            if clear(self.env) {
                Ok(())
            } else {
                Err(ServiceError::Failed(format!(
                    "VisoCall.{} threw",
                    name.to_string_lossy()
                )))
            }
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
pub(super) unsafe fn read_string(env: *mut JNIEnv, string: jstring) -> Option<String> {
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
