//! Android: the storage access framework's document pickers and the
//! system Photo Picker, through the `dev.viso.file_picker.FilePicker` Java
//! class this crate carries.
//!
//! The class is compiled into a dex at build time and loaded through an
//! `InMemoryDexClassLoader` under the app's class loader; the VM, the
//! Application context and the Activity the framework shows come through
//! `viso-android-env`, the activity fetched afresh for each request.
//! Without them every dialog is unsupported. A request passes a token, and
//! parks its answer under it; Java answers through `nativeFiles` or
//! `nativeSaved`, from whichever thread finished the work.
//!
//! In the framework's own activity (`dev.viso.VisoActivity`) the picker's
//! result arrives through the activity's result receivers; any other
//! activity gets a headless fragment to receive it, which the system cannot
//! re-create after the process dies.
//!
//! Picked files keep their `content://` URI, and a saved document answers
//! with its own. The pickers take no title.

use std::collections::HashMap;
use std::ffi::{CStr, c_void};
use std::ptr;
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Mutex, OnceLock};

use jni_sys::{
    JNI_OK, JNI_VERSION_1_6, JNIEnv, JNINativeMethod, JavaVM, jbyteArray, jclass, jint, jlong,
    jmethodID, jobject, jobjectArray, jsize, jstring, jvalue,
};

use crate::{
    Done, FileDialog, FileLocation, MediaKind, PickedFile, ServiceError, ServiceResult,
    StartLocation,
};

/// Call a `JNIEnv` function.
macro_rules! env_call {
    ($env:expr, $f:ident $(, $arg:expr)* $(,)?) => {
        ((**$env).v1_6.$f)($env $(, $arg)*)
    };
}

/// The Java half, compiled by the build script.
const DEX: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/classes.dex"));

const CLASS: &CStr = c"dev.viso.file_picker.FilePicker";

// A request's outcome, as the Java half reports it.
const OK: jint = 0;
const CANCELLED: jint = 1;
const DENIED: jint = 2;
const UNSUPPORTED: jint = 4;

pub(crate) fn open(dialog: FileDialog, multiple: bool, done: Done<Vec<PickedFile>>) {
    let accept = dialog.accept();
    let extensions: Option<Vec<&str>> = accept.as_ref().map(|a| a.extensions.clone());
    let mime_type = accept.as_ref().and_then(|a| a.mime_type);
    let folder = dialog.start_location.map(folder_name);
    ask(Pending::Files(done), |call| {
        let args = [
            call.activity(),
            call.token(),
            match &extensions {
                Some(extensions) => call.strings(extensions)?,
                None => call.null(),
            },
            call.optional_string(mime_type)?,
            jvalue { z: multiple },
            call.optional_string(folder)?,
        ];
        call.void(call.java.open, &args)
    });
}

pub(crate) fn pick_media(_dialog: FileDialog, kind: MediaKind, done: Done<Vec<PickedFile>>) {
    // The order `FilePicker.pickMedia` reads.
    let kind = match kind {
        MediaKind::Image => 1,
        MediaKind::Video => 2,
        MediaKind::ImageOrVideo => 3,
    };
    ask(Pending::Files(done), |call| {
        let args = [call.activity(), call.token(), jvalue { i: kind }];
        call.void(call.java.pick_media, &args)
    });
}

pub(crate) fn save(dialog: FileDialog, contents: Vec<u8>, done: Done<Option<FileLocation>>) {
    let name = dialog.suggested_name().unwrap_or("Untitled");
    let folder = dialog.start_location.map(folder_name);
    ask(Pending::Saved(done), |call| {
        let args = [
            call.activity(),
            call.token(),
            call.string(name)?,
            call.optional_string(dialog.mime_type.as_deref())?,
            call.optional_string(folder)?,
            call.bytes(&contents)?,
        ];
        call.void(call.java.save, &args)
    });
}

/// The primary-storage folder of `location`; Android has no desktop, so
/// that one opens wherever the picker likes.
fn folder_name(location: StartLocation) -> &'static str {
    match location {
        StartLocation::Documents => "Documents",
        StartLocation::Downloads => "Download",
        StartLocation::Pictures => "Pictures",
        StartLocation::Music => "Music",
        StartLocation::Videos => "Movies",
        StartLocation::Desktop => "",
    }
}

/// The class and its methods, valid on every thread for as long as the
/// process runs.
struct Java {
    class: jclass,
    open: jmethodID,
    pick_media: jmethodID,
    save: jmethodID,
}

// SAFETY: the global class reference and the method ids are not tied to
// the thread that made them, and none is deleted.
unsafe impl Send for Java {}
// SAFETY: as above; the values are never written after they are set.
unsafe impl Sync for Java {}

static JAVA: OnceLock<Java> = OnceLock::new();
/// Held while the class loads, so it loads once.
static LOADING: Mutex<()> = Mutex::new(());

/// The Java half, loaded on first use with the app's class loader.
fn java(env: *mut JNIEnv) -> Option<&'static Java> {
    if let Some(java) = JAVA.get() {
        return Some(java);
    }
    let _loading = LOADING.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(java) = JAVA.get() {
        return Some(java);
    }
    let app: jobject = viso_android_env::raw::application()?.cast();
    // SAFETY: this thread's environment and the framework's global
    // reference to the Application context, never deleted; the local
    // references made while loading are freed by the frame.
    let loaded = unsafe {
        if env_call!(env, PushLocalFrame, 16) != JNI_OK {
            clear(env);
            return None;
        }
        let loaded = load(env, app);
        clear(env);
        env_call!(env, PopLocalFrame, ptr::null_mut());
        loaded?
    };
    Some(JAVA.get_or_init(|| loaded))
}

/// The class from the dex, under `context`'s class loader, its natives
/// registered.
///
/// # Safety
///
/// `env` is the calling thread's environment, inside a local frame, and
/// `context` a live reference to an Android `Context`.
unsafe fn load(env: *mut JNIEnv, context: jobject) -> Option<Java> {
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
                name: c"nativeFiles".as_ptr().cast_mut(),
                signature: c"(JILjava/lang/String;[Ljava/lang/String;[Ljava/lang/String;[[B)V"
                    .as_ptr()
                    .cast_mut(),
                fnPtr: native_files as *mut c_void,
            },
            JNINativeMethod {
                name: c"nativeSaved".as_ptr().cast_mut(),
                signature: c"(JILjava/lang/String;Ljava/lang/String;)V"
                    .as_ptr()
                    .cast_mut(),
                fnPtr: native_saved as *mut c_void,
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
        let open = fixed(
            c"open",
            c"(Landroid/app/Activity;J[Ljava/lang/String;Ljava/lang/String;ZLjava/lang/String;)V",
        )?;
        let pick_media = fixed(c"pickMedia", c"(Landroid/app/Activity;JI)V")?;
        let save = fixed(
            c"save",
            c"(Landroid/app/Activity;JLjava/lang/String;Ljava/lang/String;Ljava/lang/String;[B)V",
        )?;
        let class = env_call!(env, NewGlobalRef, class);
        (!class.is_null()).then_some(Java {
            class,
            open,
            pick_media,
            save,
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
/// not. A thread attached here stays attached, as a daemon.
fn attached(vm: *mut JavaVM) -> Option<*mut JNIEnv> {
    let mut env: *mut c_void = ptr::null_mut();
    // SAFETY: `vm` is the process's VM; both calls only write the
    // out-pointer.
    unsafe {
        if ((**vm).v1_4.GetEnv)(vm, &mut env, JNI_VERSION_1_6) != JNI_OK
            && ((**vm).v1_4.AttachCurrentThreadAsDaemon)(vm, &mut env, ptr::null_mut()) != JNI_OK
        {
            return None;
        }
    }
    Some(env.cast())
}

/// An answer Java gives later, by token.
enum Pending {
    Files(Done<Vec<PickedFile>>),
    Saved(Done<Option<FileLocation>>),
}

impl Pending {
    fn fail(self, error: ServiceError) {
        match self {
            Self::Files(done) => done(Err(error)),
            Self::Saved(done) => done(Err(error)),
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

/// One request's access to Java: the thread's environment, the activity
/// and the request's token, inside a local frame.
struct Call<'a> {
    env: *mut JNIEnv,
    activity: jobject,
    token: jlong,
    java: &'a Java,
}

/// Start a request: park `pending` under a fresh token and have `call`
/// pass it to Java, which answers it later. Whatever fails before Java has
/// it answers now.
fn ask(pending: Pending, call: impl FnOnce(&Call<'_>) -> ServiceResult<()>) {
    let token = NEXT_TOKEN.fetch_add(1, Ordering::Relaxed);
    park(token, pending);
    let started = (|| {
        let vm: *mut JavaVM = viso_android_env::raw::vm()
            .ok_or(ServiceError::Unsupported)?
            .cast();
        let env = attached(vm).ok_or(ServiceError::Unsupported)?;
        let java = java(env).ok_or(ServiceError::Unsupported)?;
        // SAFETY: this thread's environment; the frame frees every local
        // reference the call makes, the activity's among them, and is
        // popped before returning.
        unsafe {
            if env_call!(env, PushLocalFrame, 16) != JNI_OK {
                return Err(pending_exception(env));
            }
            // The pickers start from the Activity shown now; without one
            // there is nothing to start them from.
            let activity: jobject = viso_android_env::raw::activity(env.cast()).cast();
            let activity_class = env_call!(env, FindClass, c"android/app/Activity".as_ptr());
            if !clear(env)
                || activity.is_null()
                || activity_class.is_null()
                || !env_call!(env, IsInstanceOf, activity, activity_class)
            {
                env_call!(env, PopLocalFrame, ptr::null_mut());
                return Err(ServiceError::Unsupported);
            }
            let started = call(&Call {
                env,
                activity,
                token,
                java,
            });
            env_call!(env, PopLocalFrame, ptr::null_mut());
            started
        }
    })();
    if let Err(error) = started
        && let Some(pending) = take(token)
    {
        pending.fail(error);
    }
}

impl Call<'_> {
    fn activity(&self) -> jvalue {
        jvalue { l: self.activity }
    }

    fn token(&self) -> jvalue {
        jvalue { j: self.token }
    }

    fn null(&self) -> jvalue {
        jvalue { l: ptr::null_mut() }
    }

    fn string(&self, text: &str) -> ServiceResult<jvalue> {
        let units: Vec<u16> = text.encode_utf16().collect();
        let len = jsize::try_from(units.len()).map_err(|_| too_large())?;
        // SAFETY: this thread's environment; `NewString` copies `units`.
        let string = unsafe { env_call!(self.env, NewString, units.as_ptr(), len) };
        self.made(string)
    }

    fn optional_string(&self, text: Option<&str>) -> ServiceResult<jvalue> {
        match text.filter(|t| !t.is_empty()) {
            Some(text) => self.string(text),
            None => Ok(self.null()),
        }
    }

    fn strings(&self, list: &[&str]) -> ServiceResult<jvalue> {
        let len = jsize::try_from(list.len()).map_err(|_| too_large())?;
        // SAFETY: this thread's environment; `String` resolves from any
        // class loader, and each element is set within the array's length
        // before its local reference is deleted.
        unsafe {
            let string_class = env_call!(self.env, FindClass, c"java/lang/String".as_ptr());
            if string_class.is_null() {
                return Err(pending_exception(self.env));
            }
            let array = env_call!(self.env, NewObjectArray, len, string_class, ptr::null_mut());
            if array.is_null() {
                return Err(pending_exception(self.env));
            }
            for (i, text) in (0..len).zip(list) {
                let element = self.string(text)?;
                env_call!(self.env, SetObjectArrayElement, array, i, element.l);
                env_call!(self.env, DeleteLocalRef, element.l);
            }
            self.made(array)
        }
    }

    fn bytes(&self, bytes: &[u8]) -> ServiceResult<jvalue> {
        let len = jsize::try_from(bytes.len()).map_err(|_| too_large())?;
        // SAFETY: this thread's environment; the region written is the new
        // array's whole length.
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
        if object.is_null() {
            // SAFETY: this thread's environment.
            return Err(unsafe { pending_exception(self.env) });
        }
        Ok(jvalue { l: object })
    }

    /// Call the static `void` method `id` with `args`, which match its
    /// descriptor.
    fn void(&self, id: jmethodID, args: &[jvalue]) -> ServiceResult<()> {
        // SAFETY: `id` is a static method of the class, and every caller
        // passes the arguments its descriptor declares.
        unsafe {
            env_call!(
                self.env,
                CallStaticVoidMethodA,
                self.java.class,
                id,
                args.as_ptr()
            );
            if env_call!(self.env, ExceptionCheck) {
                return Err(pending_exception(self.env));
            }
        }
        Ok(())
    }
}

fn too_large() -> ServiceError {
    ServiceError::Failed("too large to pass to Java".into())
}

/// The pending exception, cleared, as a failure carrying its description.
///
/// # Safety
///
/// `env` is the calling thread's environment.
unsafe fn pending_exception(env: *mut JNIEnv) -> ServiceError {
    // SAFETY: the caller's contract; `toString` is `Object`'s, looked up on
    // the thrown object's class, and the exception is cleared before any
    // further call.
    unsafe {
        let thrown = env_call!(env, ExceptionOccurred);
        env_call!(env, ExceptionClear);
        if thrown.is_null() {
            return ServiceError::Failed("the Java call failed".into());
        }
        let thrown_class = env_call!(env, GetObjectClass, thrown);
        let text =
            method(env, thrown_class, c"toString", c"()Ljava/lang/String;").and_then(|to_string| {
                let text = env_call!(env, CallObjectMethodA, thrown, to_string, ptr::null());
                if clear(env) {
                    read_string(env, text)
                } else {
                    None
                }
            });
        env_call!(env, DeleteLocalRef, thrown);
        ServiceError::Failed(text.unwrap_or_else(|| "the Java call failed".into()))
    }
}

/// A Java status as a result.
fn outcome(status: jint, message: Option<String>) -> ServiceResult<()> {
    match status {
        OK => Ok(()),
        CANCELLED => Err(ServiceError::Cancelled),
        DENIED => Err(ServiceError::Denied),
        UNSUPPORTED => Err(ServiceError::Unsupported),
        _ => Err(ServiceError::Failed(
            message.unwrap_or_else(|| "the system reported an error".into()),
        )),
    }
}

/// A Rust string from a Java one (null is `None`).
///
/// # Safety
///
/// `env` is the calling thread's environment and `s` a live string
/// reference or null.
unsafe fn read_string(env: *mut JNIEnv, s: jstring) -> Option<String> {
    if s.is_null() {
        return None;
    }
    // SAFETY: the caller's contract; the region read stays within the
    // string's length.
    unsafe {
        let len = env_call!(env, GetStringLength, s);
        let mut units = vec![0u16; usize::try_from(len).unwrap_or(0)];
        env_call!(env, GetStringRegion, s, 0, len, units.as_mut_ptr());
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

/// The picked files, element by element.
///
/// # Safety
///
/// `env` is the calling thread's environment; `locations` and `names` are
/// `String[]`s and `contents` a `byte[][]`, each live or null.
unsafe fn read_files(
    env: *mut JNIEnv,
    locations: jobjectArray,
    names: jobjectArray,
    contents: jobjectArray,
) -> Vec<PickedFile> {
    if locations.is_null() || names.is_null() || contents.is_null() {
        return Vec::new();
    }
    // SAFETY: the caller's contract; each element is read within all three
    // arrays' length and its local reference deleted after.
    unsafe {
        let len = env_call!(env, GetArrayLength, locations)
            .min(env_call!(env, GetArrayLength, names))
            .min(env_call!(env, GetArrayLength, contents));
        (0..len)
            .map(|i| {
                let location = env_call!(env, GetObjectArrayElement, locations, i);
                let name = env_call!(env, GetObjectArrayElement, names, i);
                let bytes = env_call!(env, GetObjectArrayElement, contents, i);
                let file = PickedFile {
                    name: read_string(env, name).unwrap_or_default(),
                    location: read_string(env, location).map(FileLocation::Uri),
                    contents: read_bytes(env, bytes).unwrap_or_default(),
                };
                env_call!(env, DeleteLocalRef, location);
                env_call!(env, DeleteLocalRef, name);
                env_call!(env, DeleteLocalRef, bytes);
                file
            })
            .collect()
    }
}

/// `FilePicker.nativeFiles`: a pick ended, with the files when it is `OK`.
// The arity is the Java declaration's.
#[allow(clippy::too_many_arguments)]
extern "system" fn native_files(
    env: *mut JNIEnv,
    _class: jclass,
    token: jlong,
    status: jint,
    message: jstring,
    locations: jobjectArray,
    names: jobjectArray,
    contents: jobjectArray,
) {
    let Some(pending) = take(token) else {
        return;
    };
    // SAFETY: the Java thread's environment and the live references Java
    // passed.
    let result = unsafe {
        outcome(status, read_string(env, message))
            .map(|()| read_files(env, locations, names, contents))
    };
    match pending {
        Pending::Files(done) => done(result),
        Pending::Saved(done) => done(Err(ServiceError::Failed("a mismatched answer".into()))),
    }
}

/// `FilePicker.nativeSaved`: a save ended, with where it went when `OK`.
extern "system" fn native_saved(
    env: *mut JNIEnv,
    _class: jclass,
    token: jlong,
    status: jint,
    message: jstring,
    location: jstring,
) {
    let Some(pending) = take(token) else {
        return;
    };
    // SAFETY: the Java thread's environment and the live references Java
    // passed.
    let result = unsafe {
        outcome(status, read_string(env, message))
            .map(|()| read_string(env, location).map(FileLocation::Uri))
    };
    match pending {
        Pending::Saved(done) => done(result),
        Pending::Files(done) => done(Err(ServiceError::Failed("a mismatched answer".into()))),
    }
}
