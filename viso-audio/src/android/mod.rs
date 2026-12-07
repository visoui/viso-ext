//! Android: AAudio streams ([`aaudio`]), and the devices, the microphone
//! permission, the audio focus ([`session`]) and the call's routes
//! ([`route`]) through the `dev.viso.audio.VisoAudio` Java class this crate
//! carries.
//!
//! The class is compiled into a dex at build time and loaded through an
//! `InMemoryDexClassLoader` under the app's class loader, which finds the
//! framework's activity it asks the user's leave through. The VM and the
//! Application context come from the framework through `viso-android-env`,
//! and each permission call takes the Activity the framework shows then. A
//! device is named by its AAudio id; the default is where the system routes
//! media: the headset or Bluetooth device last plugged in, else the phone's
//! own.

use std::collections::HashMap;
use std::ffi::{CStr, c_void};
use std::ptr;
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::mpsc::{self, Sender};
use std::sync::{Mutex, OnceLock};

use jni_sys::{
    JNI_OK, JNI_VERSION_1_6, JNIEnv, JNINativeMethod, JavaVM, jboolean, jclass, jint, jlong,
    jmethodID, jobject, jvalue,
};

use viso_common::Reply;

use crate::{Device, DeviceId, Direction, Error, PermissionState, Result, Subscription};

/// Call a `JNIEnv` function.
macro_rules! env_call {
    ($env:expr, $f:ident $(, $arg:expr)* $(,)?) => {
        ((**$env).v1_6.$f)($env $(, $arg)*)
    };
}

mod aaudio;
mod decode;
mod encode;
pub(crate) mod route;
mod session;

pub(crate) use aaudio::Stream;
pub(crate) use decode::decoder;
pub(crate) use encode::encoder;
pub(crate) use session::{apply_session, resume_session};

/// The rates its AAC encoder takes, where not all of AAC's.
pub(crate) const AAC_RATES: Option<&[u32]> = None;

/// The Java half, compiled by the build script.
const DEX: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/classes.dex"));

/// The VM, the class and its methods, and the application context, all
/// valid on every thread for as long as the process runs.
struct Java {
    vm: *mut JavaVM,
    context: jobject,
    class: jclass,
    new: jmethodID,
    close: jmethodID,
    devices: jmethodID,
    state: jmethodID,
    ask: jmethodID,
    focus: jmethodID,
    abandon: jmethodID,
    routes: jmethodID,
    route: jmethodID,
    set_route: jmethodID,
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

/// The audio class from the dex, under `app`'s class loader, its natives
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
        let name = env_call!(env, NewStringUTF, c"dev.viso.audio.VisoAudio".as_ptr());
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
                name: c"nativeChanged".as_ptr().cast_mut(),
                signature: c"(J)V".as_ptr().cast_mut(),
                fnPtr: native_changed as *mut c_void,
            },
            JNINativeMethod {
                name: c"nativeAnswered".as_ptr().cast_mut(),
                signature: c"(JZ)V".as_ptr().cast_mut(),
                fnPtr: native_answered as *mut c_void,
            },
            JNINativeMethod {
                name: c"nativeFocus".as_ptr().cast_mut(),
                signature: c"(JI)V".as_ptr().cast_mut(),
                fnPtr: session::native_focus as *mut c_void,
            },
        ];
        if env_call!(env, RegisterNatives, class, natives.as_ptr(), 3) != JNI_OK {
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
            new: method(env, class, c"<init>", c"(Landroid/content/Context;JZ)V")?,
            close: method(env, class, c"close", c"()V")?,
            devices: fixed(
                c"devices",
                c"(Landroid/content/Context;Z)[Ljava/lang/String;",
            )?,
            state: fixed(c"state", c"(Landroid/app/Activity;)I")?,
            ask: fixed(c"ask", c"(Landroid/app/Activity;J)V")?,
            focus: fixed(c"focus", c"(Landroid/content/Context;IIIZJ)I")?,
            abandon: fixed(c"abandon", c"(Landroid/content/Context;)V")?,
            routes: fixed(c"routes", c"(Landroid/content/Context;)[Ljava/lang/String;")?,
            route: fixed(c"route", c"(Landroid/content/Context;)Ljava/lang/String;")?,
            set_route: fixed(c"setRoute", c"(Landroid/content/Context;I)Z")?,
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

/// One line the Java side lists a device in.
struct Listed {
    id: i32,
    kind: i32,
    channels: u16,
    sample_rate: u32,
    product: String,
}

fn parse(line: &str) -> Option<Listed> {
    let mut fields = line.splitn(5, '\t');
    Some(Listed {
        id: fields.next()?.parse().ok()?,
        kind: fields.next()?.parse().ok()?,
        channels: fields.next()?.parse().ok()?,
        sample_rate: fields.next()?.parse().ok()?,
        product: fields.next().unwrap_or("").to_owned(),
    })
}

// `AudioDeviceInfo` types.
const BUILTIN_EARPIECE: i32 = 1;
const BUILTIN_SPEAKER: i32 = 2;
const WIRED_HEADSET: i32 = 3;
const WIRED_HEADPHONES: i32 = 4;
const BLUETOOTH_SCO: i32 = 7;
const BLUETOOTH_A2DP: i32 = 8;
const USB_DEVICE: i32 = 11;
const BUILTIN_MIC: i32 = 15;
const USB_HEADSET: i32 = 22;
const HEARING_AID: i32 = 23;
const BLE_HEADSET: i32 = 26;
const BLE_SPEAKER: i32 = 27;

/// What a type of device is called, and whether it is one people choose:
/// telephony, the speaker-safe path, the remote submix, echo references,
/// tuners, buses and broadcasts are the system's.
fn kind_name(kind: i32) -> Option<&'static str> {
    Some(match kind {
        BUILTIN_EARPIECE => "Earpiece",
        BUILTIN_SPEAKER => "Speaker",
        WIRED_HEADSET => "Wired headset",
        WIRED_HEADPHONES => "Wired headphones",
        5 => "Line out",
        6 => "Digital line",
        BLUETOOTH_SCO => "Bluetooth headset",
        BLUETOOTH_A2DP => "Bluetooth",
        9 | 10 | 29 => "HDMI",
        USB_DEVICE => "USB audio",
        12 => "USB accessory",
        13 | 31 => "Dock",
        BUILTIN_MIC => "Microphone",
        19 => "Aux line",
        USB_HEADSET => "USB headset",
        HEARING_AID => "Hearing aid",
        BLE_HEADSET => "Bluetooth LE headset",
        BLE_SPEAKER => "Bluetooth LE speaker",
        _ => return None,
    })
}

/// How strongly the system routes media to a type of device: what was
/// plugged in comes before what is built in.
fn rank(kind: i32, direction: Direction) -> u8 {
    match (direction, kind) {
        (Direction::Output, BLE_HEADSET | BLE_SPEAKER | BLUETOOTH_A2DP | HEARING_AID) => 4,
        (Direction::Output, USB_HEADSET | WIRED_HEADSET | WIRED_HEADPHONES) => 5,
        (Direction::Output, USB_DEVICE) => 3,
        (Direction::Output, BUILTIN_SPEAKER) => 1,
        (Direction::Input, USB_HEADSET | WIRED_HEADSET) => 5,
        (Direction::Input, USB_DEVICE | BLE_HEADSET) => 3,
        (Direction::Input, BUILTIN_MIC) => 1,
        _ => 0,
    }
}

/// The devices one direction lists, the default marked.
fn listed(lines: &[String], direction: Direction) -> Vec<Device> {
    let devices: Vec<(Listed, &str)> = lines
        .iter()
        .filter_map(|line| parse(line))
        .filter_map(|listed| kind_name(listed.kind).map(|name| (listed, name)))
        .collect();
    let best = devices
        .iter()
        .map(|(l, _)| rank(l.kind, direction))
        .max()
        .filter(|&best| best > 0);
    let mut defaulted = false;
    devices
        .into_iter()
        .map(|(l, name)| {
            let is_default = !defaulted && Some(rank(l.kind, direction)) == best;
            defaulted |= is_default;
            let builtin = matches!(l.kind, BUILTIN_EARPIECE | BUILTIN_SPEAKER | BUILTIN_MIC);
            Device {
                id: DeviceId(l.id.to_string()),
                name: if builtin || l.product.is_empty() {
                    name.to_owned()
                } else {
                    format!("{name} ({})", l.product)
                },
                direction,
                is_default,
                channels: l.channels.max(1),
                sample_rate: if l.sample_rate > 0 {
                    l.sample_rate
                } else {
                    48_000
                },
            }
        })
        .collect()
}

pub(crate) fn devices() -> Vec<Device> {
    let Some(java) = java() else {
        return Vec::new();
    };
    let Some(env) = attached(java.vm) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for direction in [Direction::Output, Direction::Input] {
        // SAFETY: this thread's environment, inside a local frame popped
        // after; a call of the static `devices`, its strings copied out.
        let lines = unsafe {
            if env_call!(env, PushLocalFrame, 64) != JNI_OK {
                return out;
            }
            let args = [
                jvalue { l: java.context },
                jvalue {
                    z: jboolean::from(direction == Direction::Input),
                },
            ];
            let array = env_call!(
                env,
                CallStaticObjectMethodA,
                java.class,
                java.devices,
                args.as_ptr()
            );
            let mut lines = Vec::new();
            if clear(env) && !array.is_null() {
                for i in 0..env_call!(env, GetArrayLength, array) {
                    let line = env_call!(env, GetObjectArrayElement, array, i);
                    if line.is_null() {
                        continue;
                    }
                    let chars = env_call!(env, GetStringUTFChars, line, ptr::null_mut());
                    if !chars.is_null() {
                        lines.push(CStr::from_ptr(chars).to_string_lossy().into_owned());
                        env_call!(env, ReleaseStringUTFChars, line, chars);
                    }
                    env_call!(env, DeleteLocalRef, line);
                }
            }
            clear(env);
            env_call!(env, PopLocalFrame, ptr::null_mut());
            lines
        };
        out.extend(listed(&lines, direction));
    }
    out
}

/// What is told of a request: whether the user allowed it.
type Answer = Box<dyn FnOnce(bool) + Send>;

/// What the Java side tells, by key: a watch's notices, a request's answer.
static WATCHES: Mutex<Option<HashMap<i64, Sender<()>>>> = Mutex::new(None);
static ANSWERS: Mutex<Option<HashMap<i64, Answer>>> = Mutex::new(None);
static NEXT_KEY: AtomicI64 = AtomicI64::new(1);

/// `VisoAudio.nativeChanged`: a watch's devices changed.
extern "system" fn native_changed(_env: *mut JNIEnv, _class: jclass, key: jlong) {
    if let Some(watch) = WATCHES
        .lock()
        .ok()
        .and_then(|w| w.as_ref()?.get(&key).cloned())
    {
        let _ = watch.send(());
    }
}

/// `VisoAudio.nativeAnswered`: the user answered a request.
extern "system" fn native_answered(
    _env: *mut JNIEnv,
    _class: jclass,
    key: jlong,
    granted: jboolean,
) {
    let done = ANSWERS
        .lock()
        .ok()
        .and_then(|mut a| a.as_mut()?.remove(&key));
    if let Some(done) = done {
        // Told off the activity's thread, which the answer must not hold.
        let _ = std::thread::Builder::new()
            .name("viso-audio answer".into())
            .spawn(move || done(granted));
    }
}

/// A watch's Java object, a global reference closed and freed once.
struct Watcher(jobject);

// SAFETY: a global reference, usable from any thread.
unsafe impl Send for Watcher {}

pub(crate) fn watch_devices(on_change: Box<dyn FnMut() + Send>) -> Result<Subscription> {
    watch(on_change, false)
}

/// Calls `on_change` as the devices come and go, and with `routes` as the
/// route a call takes changes.
fn watch(mut on_change: Box<dyn FnMut() + Send>, routes: bool) -> Result<Subscription> {
    let java = java().ok_or(Error::Unsupported)?;
    let env = attached(java.vm).ok_or(Error::Unsupported)?;
    let key = NEXT_KEY.fetch_add(1, Ordering::Relaxed);
    let (sender, notices) = mpsc::channel();
    WATCHES
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get_or_insert_with(HashMap::new)
        .insert(key, sender);
    // SAFETY: this thread's environment; the watcher made is kept as a
    // global reference, its local one freed.
    let watcher = unsafe {
        let local = env_call!(
            env,
            NewObjectA,
            java.class,
            java.new,
            [
                jvalue { l: java.context },
                jvalue { j: key },
                jvalue {
                    z: jboolean::from(routes),
                },
            ]
            .as_ptr()
        );
        let global = if clear(env) && !local.is_null() {
            env_call!(env, NewGlobalRef, local)
        } else {
            ptr::null_mut()
        };
        if !local.is_null() {
            env_call!(env, DeleteLocalRef, local);
        }
        global
    };
    if watcher.is_null() {
        if let Some(watches) = WATCHES.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
            watches.remove(&key);
        }
        return Err(Error::Platform(if routes {
            "watching the routes failed".into()
        } else {
            "watching the devices failed".into()
        }));
    }
    // Registering tells of the devices there already: that first notice is
    // not a change.
    std::thread::Builder::new()
        .name("viso-audio watch".into())
        .spawn(move || {
            let mut first = true;
            while notices.recv().is_ok() {
                while notices.try_recv().is_ok() {}
                if !std::mem::take(&mut first) {
                    on_change();
                }
            }
        })
        .map_err(|e| Error::Platform(e.to_string()))?;
    let watcher = Watcher(watcher);
    Ok(Subscription::new(move || {
        let watcher = watcher;
        if let Some(env) = attached(java.vm) {
            // SAFETY: the watcher's global reference, closed and deleted
            // once.
            unsafe {
                env_call!(env, CallVoidMethodA, watcher.0, java.close, ptr::null());
                clear(env);
                env_call!(env, DeleteGlobalRef, watcher.0);
            }
        }
        if let Some(watches) = WATCHES.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
            watches.remove(&key);
        }
    }))
}

/// Asks for the audio focus for sound of `usage` and `content`, held as
/// `gain`, its changes told under `key`; a call's mode and route with
/// `call`. The request's result; `None` without the Java half, where there
/// is no focus to ask for.
fn request_focus(usage: i32, content: i32, gain: i32, call: bool, key: i64) -> Option<i32> {
    let java = java()?;
    let env = attached(java.vm)?;
    let args = [
        jvalue { l: java.context },
        jvalue { i: usage },
        jvalue { i: content },
        jvalue { i: gain },
        jvalue {
            z: jboolean::from(call),
        },
        jvalue { j: key },
    ];
    // SAFETY: a call of the static `focus` with arguments of its types.
    unsafe {
        let result: jint = env_call!(
            env,
            CallStaticIntMethodA,
            java.class,
            java.focus,
            args.as_ptr()
        );
        clear(env).then_some(result)
    }
}

/// Gives the audio focus up, and a call's mode and route.
fn abandon_focus() {
    let Some((java, env)) = java().and_then(|java| Some((java, attached(java.vm)?))) else {
        return;
    };
    // SAFETY: a call of the static `abandon` with its context argument.
    unsafe {
        env_call!(
            env,
            CallStaticVoidMethodA,
            java.class,
            java.abandon,
            [jvalue { l: java.context }].as_ptr()
        );
        clear(env);
    }
}

/// Where the leave to record stands. Android does not tell a refusal the
/// system asks again after from not having asked, so the Java half keeps
/// whether it asked. A process without an app has no one to ask: AAudio
/// decides as the stream opens.
pub(crate) fn microphone_access() -> PermissionState {
    let Some(java) = java() else {
        return PermissionState::Granted;
    };
    let Some(env) = attached(java.vm) else {
        return PermissionState::Granted;
    };
    // SAFETY: this thread's environment; a call of the static `state` with a
    // local reference to the current activity, deleted after the call.
    let state = unsafe {
        let activity = current_activity(env);
        if activity.is_null() {
            return PermissionState::Granted;
        }
        let state = env_call!(
            env,
            CallStaticIntMethodA,
            java.class,
            java.state,
            [jvalue { l: activity }].as_ptr()
        );
        let state = clear(env).then_some(state);
        env_call!(env, DeleteLocalRef, activity);
        state
    };
    match state {
        Some(GRANTED) => PermissionState::Granted,
        Some(PROMPT) => PermissionState::Prompt,
        Some(_) => PermissionState::Denied,
        // A host activity that would not answer: let the stream decide.
        None => PermissionState::Granted,
    }
}

// Permission states, as the Java half tells them.
const GRANTED: jint = 0;
const PROMPT: jint = 2;

pub(crate) fn permission() -> Reply<PermissionState> {
    Reply::ready(Ok(microphone_access()))
}

pub(crate) fn request_permission() -> Reply<PermissionState> {
    crate::asked(microphone_access(), request_microphone)
}

pub(crate) fn request_microphone(done: Box<dyn FnOnce(bool) + Send>) {
    match microphone_access() {
        PermissionState::Granted => return done(true),
        PermissionState::Denied => return done(false),
        PermissionState::Prompt => {}
    }
    let Some((java, env)) = java().and_then(|java| Some((java, attached(java.vm)?))) else {
        return done(false);
    };
    // SAFETY: this thread's environment; the reference is deleted after the
    // call below.
    let activity = unsafe { current_activity(env) };
    if activity.is_null() {
        return done(false);
    }
    let key = NEXT_KEY.fetch_add(1, Ordering::Relaxed);
    ANSWERS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get_or_insert_with(HashMap::new)
        .insert(key, done);
    // SAFETY: a call of the static `ask` with the local reference to the
    // current activity made above, deleted once the call returns.
    let asked = unsafe {
        env_call!(
            env,
            CallStaticVoidMethodA,
            java.class,
            java.ask,
            [jvalue { l: activity }, jvalue { j: key }].as_ptr()
        );
        let asked = clear(env);
        env_call!(env, DeleteLocalRef, activity);
        asked
    };
    if !asked {
        let done = ANSWERS
            .lock()
            .ok()
            .and_then(|mut a| a.as_mut()?.remove(&key));
        if let Some(done) = done {
            done(false);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_plugged_in_device_is_the_default_before_the_phones_own() {
        let lines: Vec<String> = [
            "2\t2\t2\t48000\tPixel",
            "3\t1\t1\t48000\tPixel",
            "9\t8\t2\t0\tBuds",
            "5\t18\t1\t8000\ttelephony",
        ]
        .iter()
        .map(|l| l.to_string())
        .collect();
        let outputs = listed(&lines, Direction::Output);
        assert_eq!(outputs.len(), 3, "telephony is the system's");
        let default: Vec<_> = outputs.iter().filter(|d| d.is_default).collect();
        assert_eq!(default.len(), 1);
        assert_eq!(default[0].name, "Bluetooth (Buds)");
        assert_eq!(
            default[0].sample_rate, 48_000,
            "any rate reads as the usual"
        );
        let speaker_only = listed(&lines[..2], Direction::Output);
        assert!(speaker_only[0].is_default && speaker_only[0].name == "Speaker");
        assert!(!speaker_only[1].is_default, "the earpiece is for calls");
    }
}
