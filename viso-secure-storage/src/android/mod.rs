//! Android: values sealed by an AES-GCM key the Android keystore holds,
//! through the `dev.viso.securestorage.VisoSecureStorage` Java class this
//! crate carries. The sealed values live in the app's private preferences,
//! one file per app id, each bound to its key name.
//!
//! The class is compiled into a dex at build time and loaded through an
//! `InMemoryDexClassLoader` under the app's class loader (API 26 and up);
//! the VM and the Application context, valid for the process, come from
//! the framework through `viso-android-env`. A process without an app has
//! no store. Each call passes
//! a token and parks the reply's completer under it; Java answers through
//! a native callback from its worker thread.

use std::collections::HashMap;
use std::ffi::{CStr, c_void};
use std::ptr;
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Mutex, OnceLock};

use jni_sys::{
    JNI_OK, JNI_VERSION_1_6, JNIEnv, JNINativeMethod, JavaVM, jbyteArray, jclass, jint, jlong,
    jmethodID, jobject, jsize, jstring, jvalue,
};
use viso_common::Completer;

use crate::{Reply, ServiceError, ServiceResult, Store};

/// Call a `JNIEnv` function.
macro_rules! env_call {
    ($env:expr, $f:ident $(, $arg:expr)* $(,)?) => {
        ((**$env).v1_6.$f)($env $(, $arg)*)
    };
}

/// The Java half, compiled by the build script.
const DEX: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/classes.dex"));

const CLASS: &CStr = c"dev.viso.securestorage.VisoSecureStorage";

/// How a request ended, as the Java half tells it.
const OK: jint = 0;

pub(crate) struct Keystore {
    app_id: String,
}

impl Keystore {
    pub(crate) fn new(app_id: &str) -> Self {
        Self {
            app_id: app_id.to_owned(),
        }
    }
}

impl Store for Keystore {
    fn get(&self, key: &str) -> Reply<Option<Vec<u8>>> {
        ask(Pending::Bytes, |java, call| {
            call.void(java.get, &[call.string(&self.app_id)?, call.string(key)?])
        })
    }

    fn set(&self, key: &str, value: &[u8]) -> Reply<()> {
        ask(Pending::Done, |java, call| {
            call.void(
                java.set,
                &[
                    call.string(&self.app_id)?,
                    call.string(key)?,
                    call.bytes(value)?,
                ],
            )
        })
    }

    fn remove(&self, key: &str) -> Reply<()> {
        ask(Pending::Done, |java, call| {
            call.void(
                java.remove,
                &[call.string(&self.app_id)?, call.string(key)?],
            )
        })
    }
}

/// The VM, the application context, the class and its methods, all valid on
/// every thread for as long as the process runs.
struct Java {
    vm: *mut JavaVM,
    context: jobject,
    class: jclass,
    get: jmethodID,
    set: jmethodID,
    remove: jmethodID,
}

// SAFETY: the VM, the global references to the class and the application
// context, and the method ids are not tied to the thread that made them,
// and none is deleted.
unsafe impl Send for Java {}
// SAFETY: as above; the values are never written after they are set.
unsafe impl Sync for Java {}

/// The Java half, loaded on first use; `None` without an app, or where it
/// would not load.
fn java() -> Option<&'static Java> {
    static JAVA: OnceLock<Option<Java>> = OnceLock::new();
    JAVA.get_or_init(|| {
        let vm: *mut JavaVM = viso_android_env::raw::vm()?.cast();
        let app: jobject = viso_android_env::raw::application()?.cast();
        let env = attached(vm)?;
        // SAFETY: this thread's environment; every local reference made
        // here is freed by the frame popped before returning, the class
        // kept made global; `app` is the framework's global reference,
        // never deleted.
        unsafe {
            if env_call!(env, PushLocalFrame, 16) != JNI_OK {
                clear(env);
                return None;
            }
            let java = load(env, vm, app);
            clear(env);
            env_call!(env, PopLocalFrame, ptr::null_mut());
            java
        }
    })
    .as_ref()
}

/// The class from the dex, under `app`'s class loader, its natives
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
        if !clear(env) || loader.is_null() {
            return None;
        }
        let load_class = method(
            env,
            loader_class,
            c"loadClass",
            c"(Ljava/lang/String;)Ljava/lang/Class;",
        )?;
        let name = env_call!(env, NewStringUTF, CLASS.as_ptr());
        if !clear(env) || name.is_null() {
            return None;
        }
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
                name: c"nativeBytes".as_ptr().cast_mut(),
                signature: c"(JILjava/lang/String;[B)V".as_ptr().cast_mut(),
                fnPtr: native_bytes as *mut c_void,
            },
            JNINativeMethod {
                name: c"nativeDone".as_ptr().cast_mut(),
                signature: c"(JILjava/lang/String;)V".as_ptr().cast_mut(),
                fnPtr: native_done as *mut c_void,
            },
        ];
        if env_call!(
            env,
            RegisterNatives,
            class,
            natives.as_ptr(),
            natives.len() as jint
        ) != JNI_OK
            || !clear(env)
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
        let get = fixed(
            c"get",
            c"(Landroid/content/Context;JLjava/lang/String;Ljava/lang/String;)V",
        )?;
        let set = fixed(
            c"set",
            c"(Landroid/content/Context;JLjava/lang/String;Ljava/lang/String;[B)V",
        )?;
        let remove = fixed(
            c"remove",
            c"(Landroid/content/Context;JLjava/lang/String;Ljava/lang/String;)V",
        )?;
        let class = env_call!(env, NewGlobalRef, class);
        (!class.is_null()).then_some(Java {
            vm,
            context: app,
            class,
            get,
            set,
            remove,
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
    (!env.is_null()).then_some(env.cast())
}

/// One call's access to Java: the calling thread's environment, inside a
/// local frame that frees the references the call makes.
struct Call<'a> {
    env: *mut JNIEnv,
    java: &'a Java,
    token: jlong,
}

impl Call<'_> {
    /// `text` as a Java string, a local reference.
    fn string(&self, text: &str) -> ServiceResult<jvalue> {
        let units: Vec<u16> = text.encode_utf16().collect();
        let len = jsize::try_from(units.len()).map_err(|_| too_large())?;
        // SAFETY: `env` is this thread's environment; `NewString` copies
        // `units`.
        let string = unsafe { env_call!(self.env, NewString, units.as_ptr(), len) };
        self.made(string)
    }

    /// `bytes` as a Java `byte[]`, a local reference.
    fn bytes(&self, bytes: &[u8]) -> ServiceResult<jvalue> {
        let len = jsize::try_from(bytes.len()).map_err(|_| too_large())?;
        // SAFETY: `env` is this thread's environment; the region written is
        // the new array's whole length.
        unsafe {
            let array = env_call!(self.env, NewByteArray, len);
            if !array.is_null() {
                env_call!(
                    self.env,
                    SetByteArrayRegion,
                    array,
                    0,
                    len,
                    bytes.as_ptr().cast()
                );
            }
            self.made(array)
        }
    }

    fn made(&self, object: jobject) -> ServiceResult<jvalue> {
        // SAFETY: `env` is this thread's environment.
        if object.is_null() || !unsafe { clear(self.env) } {
            return Err(ServiceError::Failed("Java ran out of memory".into()));
        }
        Ok(jvalue { l: object })
    }

    /// Call the `void` method `id` with the context, the token, then `args`,
    /// which must match its descriptor.
    fn void(&self, id: jmethodID, args: &[jvalue]) -> ServiceResult<()> {
        let mut all = vec![
            jvalue {
                l: self.java.context,
            },
            jvalue { j: self.token },
        ];
        all.extend_from_slice(args);
        // SAFETY: `id` is a static method of the class; every caller passes
        // the arguments its descriptor declares after the context and the
        // token.
        unsafe {
            env_call!(
                self.env,
                CallStaticVoidMethodA,
                self.java.class,
                id,
                all.as_ptr()
            );
            if clear(self.env) {
                Ok(())
            } else {
                Err(ServiceError::Failed("the Java call threw".into()))
            }
        }
    }
}

fn too_large() -> ServiceError {
    ServiceError::Failed("too large to pass to Java".into())
}

/// A reply Java answers later, by token.
enum Pending {
    Done(Completer<()>),
    Bytes(Completer<Option<Vec<u8>>>),
}

impl Pending {
    fn fail(self, error: ServiceError) {
        match self {
            Self::Done(c) => c.complete(Err(error)),
            Self::Bytes(c) => c.complete(Err(error)),
        }
    }
}

static PENDING: Mutex<Option<HashMap<jlong, Pending>>> = Mutex::new(None);
static NEXT_TOKEN: AtomicI64 = AtomicI64::new(1);

fn park(token: jlong, pending: Pending) {
    let mut map = PENDING.lock().unwrap_or_else(|e| e.into_inner());
    map.get_or_insert_with(HashMap::new).insert(token, pending);
}

fn take(token: jlong) -> Option<Pending> {
    let mut map = PENDING.lock().unwrap_or_else(|e| e.into_inner());
    map.as_mut()?.remove(&token)
}

/// Start an asynchronous call: `start` hands the token to Java, which
/// answers the returned reply through the callback matching `wrap`.
fn ask<T>(
    wrap: fn(Completer<T>) -> Pending,
    start: impl FnOnce(&Java, &Call<'_>) -> ServiceResult<()>,
) -> Reply<T> {
    let Some(java) = java() else {
        return Reply::err(ServiceError::Unsupported);
    };
    let Some(env) = attached(java.vm) else {
        return Reply::err(ServiceError::Unsupported);
    };
    let (completer, reply) = viso_common::reply();
    let token = NEXT_TOKEN.fetch_add(1, Ordering::Relaxed);
    park(token, wrap(completer));
    // SAFETY: `env` is this thread's environment; the frame pushed here is
    // popped before returning, freeing the call's local references.
    let started = unsafe {
        if env_call!(env, PushLocalFrame, 8) == JNI_OK {
            let started = start(java, &Call { env, java, token });
            env_call!(env, PopLocalFrame, ptr::null_mut());
            started
        } else {
            clear(env);
            Err(ServiceError::Failed("Java ran out of memory".into()))
        }
    };
    if let Err(error) = started
        && let Some(pending) = take(token)
    {
        pending.fail(error);
    }
    reply
}

/// A Java status code as a result.
fn outcome(status: jint, message: Option<String>) -> ServiceResult<()> {
    if status == OK {
        Ok(())
    } else {
        Err(ServiceError::Failed(
            message.unwrap_or_else(|| "the keystore reported an error".into()),
        ))
    }
}

/// A Rust string from a Java one (null is `None`).
///
/// # Safety
///
/// `env` is the calling thread's environment and `string` a live string
/// reference or null.
unsafe fn read_string(env: *mut JNIEnv, string: jstring) -> Option<String> {
    if string.is_null() {
        return None;
    }
    // SAFETY: the caller's contract; the region read stays within the
    // string's length.
    unsafe {
        let len = env_call!(env, GetStringLength, string);
        let mut units = vec![0u16; usize::try_from(len).unwrap_or(0)];
        env_call!(env, GetStringRegion, string, 0, len, units.as_mut_ptr());
        Some(String::from_utf16_lossy(&units))
    }
}

/// The bytes of a Java `byte[]` (null is `None`).
///
/// # Safety
///
/// `env` is the calling thread's environment and `array` a live byte
/// array or null.
unsafe fn read_bytes(env: *mut JNIEnv, array: jbyteArray) -> Option<Vec<u8>> {
    if array.is_null() {
        return None;
    }
    // SAFETY: the caller's contract; the region read is the array's length.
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

// The callbacks, each run on the Java worker thread with a valid `env`.

extern "system" fn native_bytes(
    env: *mut JNIEnv,
    _class: jclass,
    token: jlong,
    status: jint,
    message: jstring,
    value: jbyteArray,
) {
    let Some(Pending::Bytes(completer)) = take(token) else {
        return;
    };
    // SAFETY: the arguments are the live references Java passed.
    let result =
        unsafe { outcome(status, read_string(env, message)).map(|()| read_bytes(env, value)) };
    completer.complete(result);
}

extern "system" fn native_done(
    env: *mut JNIEnv,
    _class: jclass,
    token: jlong,
    status: jint,
    message: jstring,
) {
    let Some(Pending::Done(completer)) = take(token) else {
        return;
    };
    // SAFETY: `message` is a live string or null.
    let result = outcome(status, unsafe { read_string(env, message) });
    completer.complete(result);
}
