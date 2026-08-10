//! Android: HttpURLConnection, through the `dev.viso.net.VisoNet` Java
//! class this crate carries, each request on a Java thread of its own that
//! tells the crate what comes. A chunk's call waits while the app reads
//! slower, which holds the connection back.
//!
//! The class is compiled into a dex at build time and loaded through an
//! `InMemoryDexClassLoader` under the app's class loader; the VM and the
//! Application context, valid for the process, come from the framework
//! through `viso-android-env`. A process without an app, as a command run
//! from a shell, has no network here. Cookies are kept in memory for the process.
//!
//! A WebSocket's protocol is the crate's own, over a connection the Java
//! half opens through the system's TLS.

use std::collections::HashMap;
use std::ffi::{CStr, c_void};
use std::ptr;
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use jni_sys::{
    JNI_OK, JNI_VERSION_1_6, JNIEnv, JNINativeMethod, JavaVM, jboolean, jbyteArray, jclass, jint,
    jlong, jmethodID, jobject, jobjectArray, jsize, jstring, jvalue,
};

use std::io::Read;

use crate::hold::Hold;
use crate::{BodyReader, Channel, Error, Exchange, Headers, Method, Request, Transport};

/// Call a `JNIEnv` function.
macro_rules! env_call {
    ($env:expr, $f:ident $(, $arg:expr)* $(,)?) => {
        ((**$env).v1_6.$f)($env $(, $arg)*)
    };
}

mod socket;

/// The Java half, compiled by the build script.
const DEX: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/classes.dex"));

// How a request ended, as the Java half tells it.
const DONE: jint = 0;
const CANCELLED: jint = 1;
const URL: jint = 2;
const CONNECT: jint = 3;
const TLS: jint = 4;
const TIMEOUT: jint = 5;
const BODY: jint = 7;

/// The VM, the class and its methods, all valid on every thread for as
/// long as the process runs.
struct Java {
    vm: *mut JavaVM,
    class: jclass,
    start: jmethodID,
    cancel: jmethodID,
    socket_open: jmethodID,
    socket_send: jmethodID,
    socket_close: jmethodID,
    cookies: jmethodID,
}

// SAFETY: the VM, the global class reference and the method ids are not
// tied to the thread that made them, and none is deleted.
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
        // kept made global.
        unsafe {
            if env_call!(env, PushLocalFrame, 16) != JNI_OK {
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

/// The class from the dex, under `context`'s class loader, its natives
/// registered.
///
/// # Safety
///
/// `env` is the calling thread's environment, inside a local frame, and
/// `context` a live reference to an Android `Context`.
unsafe fn load(env: *mut JNIEnv, vm: *mut JavaVM, context: jobject) -> Option<Java> {
    // SAFETY: the caller's contract; each method is looked up with its own
    // descriptor and called with arguments of those types. The dex is
    // static, so the direct buffer over it outlives the loader's reads.
    unsafe {
        let context_class = env_call!(env, GetObjectClass, context);
        let get_loader = method(
            env,
            context_class,
            c"getClassLoader",
            c"()Ljava/lang/ClassLoader;",
        )?;
        let parent = env_call!(env, CallObjectMethodA, context, get_loader, ptr::null());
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
        let name = env_call!(env, NewStringUTF, c"dev.viso.net.VisoNet".as_ptr());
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
                name: c"nativeHead".as_ptr().cast_mut(),
                signature: c"(JI[Ljava/lang/String;Ljava/lang/String;)V"
                    .as_ptr()
                    .cast_mut(),
                fnPtr: native_head as *mut c_void,
            },
            JNINativeMethod {
                name: c"nativeData".as_ptr().cast_mut(),
                signature: c"(J[BI)Z".as_ptr().cast_mut(),
                fnPtr: native_data as *mut c_void,
            },
            JNINativeMethod {
                name: c"nativeRead".as_ptr().cast_mut(),
                signature: c"(JJ[B)I".as_ptr().cast_mut(),
                fnPtr: native_read as *mut c_void,
            },
            JNINativeMethod {
                name: c"nativeSent".as_ptr().cast_mut(),
                signature: c"(JJJ)V".as_ptr().cast_mut(),
                fnPtr: native_sent as *mut c_void,
            },
            JNINativeMethod {
                name: c"nativeDone".as_ptr().cast_mut(),
                signature: c"(JILjava/lang/String;)V".as_ptr().cast_mut(),
                fnPtr: native_done as *mut c_void,
            },
            JNINativeMethod {
                name: c"nativeSocketData".as_ptr().cast_mut(),
                signature: c"(J[BI)Z".as_ptr().cast_mut(),
                fnPtr: socket::native_socket_data as *mut c_void,
            },
            JNINativeMethod {
                name: c"nativeSocketSent".as_ptr().cast_mut(),
                signature: c"(J)V".as_ptr().cast_mut(),
                fnPtr: socket::native_socket_sent as *mut c_void,
            },
            JNINativeMethod {
                name: c"nativeSocketDone".as_ptr().cast_mut(),
                signature: c"(JILjava/lang/String;)V".as_ptr().cast_mut(),
                fnPtr: socket::native_socket_done as *mut c_void,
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
            start: fixed(
                c"start",
                c"(JLjava/lang/String;Ljava/lang/String;[Ljava/lang/String;JII)V",
            )?,
            cancel: fixed(c"cancel", c"(J)V")?,
            socket_open: fixed(
                c"socketOpen",
                c"(JLjava/lang/String;IZ[B)Ljava/lang/Object;",
            )?,
            socket_send: fixed(c"socketSend", c"(Ljava/lang/Object;[B)V")?,
            socket_close: fixed(c"socketClose", c"(Ljava/lang/Object;)V")?,
            cookies: fixed(c"cookies", c"(Ljava/lang/String;)Ljava/lang/String;")?,
            class: env_call!(env, NewGlobalRef, class),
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
    Some(env.cast())
}

/// `string` as a Java string, a local reference.
///
/// # Safety
///
/// `env` is the calling thread's environment.
unsafe fn java_string(env: *mut JNIEnv, string: &str) -> jstring {
    // Java's "modified UTF-8" takes no NUL inside; one would end the text.
    let mut bytes: Vec<u8> = string.bytes().filter(|&b| b != 0).collect();
    bytes.push(0);
    // SAFETY: the caller's contract; a NUL-terminated string.
    unsafe { env_call!(env, NewStringUTF, bytes.as_ptr().cast()) }
}

/// A Java string's text.
///
/// # Safety
///
/// `env` is the calling thread's environment and `string` a live string
/// or null.
unsafe fn rust_string(env: *mut JNIEnv, string: jstring) -> String {
    if string.is_null() {
        return String::new();
    }
    // SAFETY: the caller's contract; the characters are released once.
    unsafe {
        let chars = env_call!(env, GetStringUTFChars, string, ptr::null_mut());
        if chars.is_null() {
            return String::new();
        }
        let text = CStr::from_ptr(chars).to_string_lossy().into_owned();
        env_call!(env, ReleaseStringUTFChars, string, chars);
        text
    }
}

/// A request the Java half is running.
struct Running {
    exchange: Arc<Exchange>,
    /// What a chunk's call waits in while the app reads slower.
    hold: Hold,
    /// The body as it is read out, and where.
    body: Mutex<(BodyReader, u64)>,
}

static RUNNING: Mutex<Option<HashMap<i64, Arc<Running>>>> = Mutex::new(None);
static NEXT_KEY: AtomicI64 = AtomicI64::new(1);

fn running(key: i64) -> Option<Arc<Running>> {
    RUNNING
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .as_ref()?
        .get(&key)
        .cloned()
}

/// `VisoNet.nativeHead`: the status line and header fields came.
extern "system" fn native_head(
    env: *mut JNIEnv,
    _class: jclass,
    key: jlong,
    status: jint,
    fields: jobjectArray,
    url: jstring,
) {
    let Some(running) = running(key) else {
        return;
    };
    let mut headers = Headers::new();
    // SAFETY: the Java thread's environment; the array holds names and
    // values in turn, each element's local reference freed after use.
    let url = unsafe {
        let count = env_call!(env, GetArrayLength, fields);
        let mut i = 0;
        while i + 1 < count {
            let name = env_call!(env, GetObjectArrayElement, fields, i);
            let value = env_call!(env, GetObjectArrayElement, fields, i + 1);
            headers.append(rust_string(env, name), rust_string(env, value));
            env_call!(env, DeleteLocalRef, name);
            env_call!(env, DeleteLocalRef, value);
            i += 2;
        }
        rust_string(env, url)
    };
    running
        .exchange
        .respond(status.clamp(0, 999) as u16, headers, url);
}

/// `VisoNet.nativeData`: a chunk of the body came; waits while the app
/// reads slower, and answers whether to go on.
extern "system" fn native_data(
    env: *mut JNIEnv,
    _class: jclass,
    key: jlong,
    data: jbyteArray,
    length: jint,
) -> jboolean {
    let Some(running) = running(key) else {
        return false;
    };
    let length = length.max(0) as usize;
    let mut chunk = vec![0u8; length];
    // SAFETY: the Java thread's environment; `length` bytes of the array
    // are copied into a buffer of that length.
    unsafe {
        env_call!(
            env,
            GetByteArrayRegion,
            data,
            0,
            length as jsize,
            chunk.as_mut_ptr().cast()
        );
    }
    running.exchange.receive(chunk);
    running.hold.wait() && !running.exchange.is_done()
}

/// `VisoNet.nativeRead`: the body from `offset`, into `buffer`; how much,
/// or -1 where it could not be read.
extern "system" fn native_read(
    env: *mut JNIEnv,
    _class: jclass,
    key: jlong,
    offset: jlong,
    buffer: jbyteArray,
) -> jint {
    let Some(running) = running(key) else {
        return -1;
    };
    // SAFETY: the Java thread's environment and a live array.
    let room = unsafe { env_call!(env, GetArrayLength, buffer) }.max(0) as usize;
    let mut chunk = vec![0u8; room];
    let read = {
        let mut body = running.body.lock().unwrap_or_else(|e| e.into_inner());
        let (reader, at) = &mut *body;
        let offset = offset.max(0) as u64;
        let sought = if *at == offset {
            Ok(())
        } else {
            reader.seek(offset)
        };
        let read = sought.and_then(|()| reader.read(&mut chunk));
        if let Ok(n) = read {
            *at = offset + n as u64;
        }
        read
    };
    match read {
        Ok(n) => {
            // SAFETY: `n` bytes, no more than the array holds.
            unsafe {
                env_call!(
                    env,
                    SetByteArrayRegion,
                    buffer,
                    0,
                    n as jsize,
                    chunk.as_ptr().cast()
                );
            }
            n as jint
        }
        Err(_) => -1,
    }
}

/// `VisoNet.nativeSent`: so many bytes of the body went.
extern "system" fn native_sent(
    _env: *mut JNIEnv,
    _class: jclass,
    key: jlong,
    sent: jlong,
    total: jlong,
) {
    if let Some(running) = running(key) {
        let total = u64::try_from(total).ok().filter(|&n| n > 0);
        running.exchange.sent(sent.max(0) as u64, total);
    }
}

/// `VisoNet.nativeDone`: the request ended, as `kind` says.
extern "system" fn native_done(
    env: *mut JNIEnv,
    _class: jclass,
    key: jlong,
    kind: jint,
    said: jstring,
) {
    let running = RUNNING
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .as_mut()
        .and_then(|r| r.remove(&key));
    let Some(running) = running else {
        return;
    };
    // SAFETY: the Java thread's environment; `said` is null or a string.
    let said = unsafe { rust_string(env, said) };
    let exchange = &running.exchange;
    match kind {
        DONE => exchange.finish(),
        CANCELLED => exchange.fail(Error::Cancelled),
        URL => exchange.fail(Error::Url(said)),
        CONNECT => exchange.fail(Error::Connect(said)),
        TLS => exchange.fail(Error::Tls(said)),
        TIMEOUT => exchange.fail(Error::Timeout),
        BODY => exchange.fail(Error::Body(said)),
        _ => exchange.fail(Error::Platform(said)),
    }
}

struct Connection;

impl Transport for Connection {
    fn start(&self, request: &Request, exchange: Arc<Exchange>) {
        let Some((java, env)) = java().and_then(|java| Some((java, attached(java.vm)?))) else {
            return exchange.fail(Error::Unsupported);
        };
        let key = NEXT_KEY.fetch_add(1, Ordering::Relaxed);
        let running = Arc::new(Running {
            exchange: exchange.clone(),
            hold: Hold::default(),
            body: Mutex::new((request.body.reader(), 0)),
        });
        RUNNING
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get_or_insert_with(HashMap::new)
            .insert(key, running.clone());
        exchange.on_flow({
            let running = running.clone();
            move |go| running.hold.flow(go)
        });
        exchange.on_abort({
            let running = running.clone();
            move || {
                running.hold.give_up();
                if let Some(env) = attached(java.vm) {
                    // SAFETY: a call of the static `cancel` with its key.
                    unsafe {
                        env_call!(
                            env,
                            CallStaticVoidMethodA,
                            java.class,
                            java.cancel,
                            [jvalue { j: key }].as_ptr()
                        );
                        clear(env);
                    }
                }
            }
        });
        let quiet = request
            .read_timeout
            .map_or(0, |t| t.as_millis().clamp(1, i32::MAX as u128) as jint);
        // SAFETY: this thread's environment, inside a local frame popped
        // after; the static `start` called with arguments of its types.
        let started = unsafe {
            if env_call!(env, PushLocalFrame, 64) != JNI_OK {
                false
            } else {
                let string_class = env_call!(env, FindClass, c"java/lang/String".as_ptr());
                let fields = env_call!(
                    env,
                    NewObjectArray,
                    (request.headers.len() * 2) as jsize,
                    string_class,
                    ptr::null_mut()
                );
                for (i, (name, value)) in request.headers.iter().enumerate() {
                    let i = (i * 2) as jsize;
                    env_call!(
                        env,
                        SetObjectArrayElement,
                        fields,
                        i,
                        java_string(env, name)
                    );
                    env_call!(
                        env,
                        SetObjectArrayElement,
                        fields,
                        i + 1,
                        java_string(env, value)
                    );
                }
                // A body where one is sent, read from the reader as it goes.
                let sends = !request.body.is_empty()
                    || matches!(request.method, Method::Post | Method::Put | Method::Patch);
                let length = if sends {
                    request.body.len() as jlong
                } else {
                    -1
                };
                let args = [
                    jvalue { j: key },
                    jvalue {
                        l: java_string(env, request.method.as_str()),
                    },
                    jvalue {
                        l: java_string(env, &request.url),
                    },
                    jvalue { l: fields },
                    jvalue { j: length },
                    jvalue {
                        i: request.redirects.min(i32::MAX as u32) as jint,
                    },
                    jvalue { i: quiet },
                ];
                env_call!(
                    env,
                    CallStaticVoidMethodA,
                    java.class,
                    java.start,
                    args.as_ptr()
                );
                let started = clear(env);
                env_call!(env, PopLocalFrame, ptr::null_mut());
                started
            }
        };
        let unstarted = (!started)
            .then(|| {
                RUNNING
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .as_mut()
                    .and_then(|r| r.remove(&key))
            })
            .flatten();
        if let Some(running) = unstarted {
            running
                .exchange
                .fail(Error::Platform("the request could not start".into()));
        }
    }

    fn connect(&self, request: &Request, protocols: &[String], channel: Arc<Channel>) {
        socket::connect(request, protocols, channel);
    }
}

pub(crate) fn transport() -> Arc<dyn Transport> {
    Arc::new(Connection)
}
