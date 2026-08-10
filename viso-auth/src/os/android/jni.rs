//! The JNI the crate needs: its Java class, loaded once from the embedded
//! dex under the app's class loader, and calls of its static methods
//! inside a local frame, each with the Activity the framework shows then.

use std::ffi::{CStr, c_void};
use std::ptr;
use std::sync::OnceLock;

use jni_sys::{
    JNI_OK, JNI_VERSION_1_6, JNIEnv, JNINativeMethod, JavaVM, jclass, jint, jlong, jmethodID,
    jobject, jsize, jstring, jvalue,
};
use viso_common::{ServiceError, ServiceResult};

/// Call a `JNIEnv` function.
macro_rules! env_call {
    ($env:expr, $f:ident $(, $arg:expr)* $(,)?) => {
        ((**$env).v1_6.$f)($env $(, $arg)*)
    };
}

/// A native method the class declares: its name, descriptor and function.
pub(super) struct Native {
    pub(super) name: &'static CStr,
    pub(super) signature: &'static CStr,
    pub(super) function: *mut c_void,
}

/// The Java half: its dex, the class's binary name, and its natives.
pub(super) struct Half {
    pub(super) dex: &'static [u8],
    pub(super) class: &'static CStr,
    pub(super) natives: fn() -> Vec<Native>,
}

/// The loaded class, a global reference valid on every thread for as long
/// as the process runs.
struct Loaded {
    class: jclass,
    /// `android.app.Activity`, which the methods take.
    activity_class: jclass,
}

// SAFETY: global class references are not tied to the thread that made
// them, and neither is ever deleted.
unsafe impl Send for Loaded {}
// SAFETY: as above; the values are never written after they are set.
unsafe impl Sync for Loaded {}

static LOADED: OnceLock<Loaded> = OnceLock::new();

/// One call's access to Java: the thread's environment, the activity and
/// the class, valid for the call.
pub(super) struct Call<'a> {
    env: *mut JNIEnv,
    activity: jobject,
    loaded: &'a Loaded,
}

/// Run `f` against `half`'s class and the Activity the framework shows now,
/// inside a local frame that frees every local reference it makes;
/// `Unsupported` without an activity (a process run from a shell, or no
/// activity shown) or where the class would not load.
pub(super) fn with_java<R>(
    half: &Half,
    f: impl FnOnce(&Call<'_>) -> ServiceResult<R>,
) -> ServiceResult<R> {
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
            match loaded(env, activity, half) {
                // A host whose context is not an activity shows no prompt.
                Some(loaded) if env_call!(env, IsInstanceOf, activity, loaded.activity_class) => {
                    f(&Call {
                        env,
                        activity,
                        loaded,
                    })
                }
                _ => Err(ServiceError::Unsupported),
            }
        };
        env_call!(env, PopLocalFrame, ptr::null_mut());
        result
    }
}

/// The class, loaded on first use; only a load that worked is kept.
///
/// # Safety
///
/// `env` is the calling thread's environment, inside a local frame, and
/// `activity` a live reference to the app's activity.
unsafe fn loaded(env: *mut JNIEnv, activity: jobject, half: &Half) -> Option<&'static Loaded> {
    if let Some(loaded) = LOADED.get() {
        return Some(loaded);
    }
    // SAFETY: the caller's contract.
    let loaded = unsafe { load(env, activity, half) };
    // SAFETY: as above.
    unsafe { clear(env) };
    let _ = LOADED.set(loaded?);
    LOADED.get()
}

/// The class from the dex, under `activity`'s class loader, its natives
/// registered.
///
/// # Safety
///
/// As for [`loaded`].
unsafe fn load(env: *mut JNIEnv, activity: jobject, half: &Half) -> Option<Loaded> {
    // SAFETY: the caller's contract; each method is looked up with its own
    // descriptor and called with arguments of those types. The dex is
    // static, so the direct buffer over it outlives the loader's reads.
    unsafe {
        let own_class = env_call!(env, GetObjectClass, activity);
        let get_loader = method(
            env,
            own_class,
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
            half.dex.as_ptr().cast_mut().cast(),
            half.dex.len() as jlong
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
        let name = env_call!(env, NewStringUTF, half.class.as_ptr());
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
        let natives: Vec<JNINativeMethod> = (half.natives)()
            .iter()
            .map(|native| JNINativeMethod {
                name: native.name.as_ptr().cast_mut(),
                signature: native.signature.as_ptr().cast_mut(),
                fnPtr: native.function,
            })
            .collect();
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
        let activity_class = env_call!(env, FindClass, c"android/app/Activity".as_ptr());
        if !clear(env) || activity_class.is_null() {
            return None;
        }
        let loaded = Loaded {
            class: env_call!(env, NewGlobalRef, class),
            activity_class: env_call!(env, NewGlobalRef, activity_class),
        };
        (!loaded.class.is_null() && !loaded.activity_class.is_null()).then_some(loaded)
    }
}

impl Call<'_> {
    /// The activity, the first argument of every method.
    pub(super) fn activity(&self) -> jvalue {
        jvalue { l: self.activity }
    }

    /// `text` as a Java string, a local reference.
    pub(super) fn string(&self, text: &str) -> ServiceResult<jvalue> {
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

    /// The static method `name` of the class, with `signature`.
    fn method(&self, name: &CStr, signature: &CStr) -> ServiceResult<jmethodID> {
        // SAFETY: `env` is this thread's environment and the class a live
        // global reference.
        unsafe {
            let id = env_call!(
                self.env,
                GetStaticMethodID,
                self.loaded.class,
                name.as_ptr(),
                signature.as_ptr()
            );
            if id.is_null() || env_call!(self.env, ExceptionCheck) {
                return Err(thrown(self.env));
            }
            Ok(id)
        }
    }

    /// Call the `void` static method `name`, `args` matching `signature`.
    pub(super) fn void(&self, name: &CStr, signature: &CStr, args: &[jvalue]) -> ServiceResult<()> {
        let id = self.method(name, signature)?;
        // SAFETY: `id` is a static method of the class; every caller passes
        // the arguments its descriptor declares.
        unsafe {
            env_call!(
                self.env,
                CallStaticVoidMethodA,
                self.loaded.class,
                id,
                args.as_ptr()
            );
            self.checked(())
        }
    }

    /// Call the `int` static method `name`, `args` matching `signature`.
    pub(super) fn int(
        &self,
        name: &CStr,
        signature: &CStr,
        args: &[jvalue],
    ) -> ServiceResult<jint> {
        let id = self.method(name, signature)?;
        // SAFETY: as in `void`.
        unsafe {
            let value = env_call!(
                self.env,
                CallStaticIntMethodA,
                self.loaded.class,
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
