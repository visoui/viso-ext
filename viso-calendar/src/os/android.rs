//! Android: the calendar provider (`CalendarContract`), through the
//! `dev.viso.calendar.VisoCalendar` Java this crate carries under
//! `android/java`, which Viso's packager compiles into the APK.
//!
//! Each call names an operation and its JSON (see `src/wire.rs`); the Java
//! half does it on a thread of its own and answers through its native,
//! which the VM finds by name in the app's library. Android keeps no
//! reminders of its own.

use std::ffi::{CStr, c_void};
use std::future::Future;
use std::pin::pin;
use std::ptr;
use std::sync::{Arc, OnceLock};
use std::task::{Context, Poll, Wake, Waker};
use std::thread::Thread;
use std::time::SystemTime;

use jni_sys::{
    JNI_OK, JNI_VERSION_1_6, JNIEnv, JavaVM, jclass, jint, jlong, jmethodID, jobject, jsize,
    jstring, jvalue,
};
use serde_json::{Value, json};
use viso_common::{PermissionState, Reply, ServiceError, ServiceResult, reply};

use super::requests::{self, request};
use crate::day::millis;
use crate::{Calendar, Event, Filter, Kind, Reminder, Span, wire};

/// Call a `JNIEnv` function.
macro_rules! env_call {
    ($env:expr, $f:ident $(, $arg:expr)* $(,)?) => {
        ((**$env).v1_6.$f)($env $(, $arg)*)
    };
}

const CLASS: &CStr = c"dev.viso.calendar.VisoCalendar";

// Where the leave stands, as the Java half tells it.
const GRANTED: jint = 0;
const PROMPT: jint = 2;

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
        std::hint::black_box(Java_dev_viso_calendar_VisoCalendar_nativeAnswer as *const ());
        System
    }

    pub(crate) fn permission(&self, kind: Kind) -> PermissionState {
        if kind == Kind::Reminders {
            return PermissionState::Denied;
        }
        let state = with_java(|call| {
            call.int(
                c"permission",
                c"(Landroid/content/Context;)I",
                &[call.activity_or_context()],
            )
        });
        match state {
            Ok(GRANTED) => PermissionState::Granted,
            Ok(PROMPT) => PermissionState::Prompt,
            _ => PermissionState::Denied,
        }
    }

    pub(crate) fn request_permission(&self, kind: Kind) -> Reply<PermissionState> {
        let state = self.permission(kind);
        if state != PermissionState::Prompt {
            return Reply::ready(Ok(state));
        }
        let (id, reply) = request(|v| match v.as_i64() {
            Some(0) => Some(PermissionState::Granted),
            Some(2) => Some(PermissionState::Prompt),
            Some(_) => Some(PermissionState::Denied),
            None => None,
        });
        send(id, |call| {
            let activity = call.activity()?;
            call.void(
                c"request",
                c"(Landroid/app/Activity;J)V",
                &[activity, jvalue { j: id as jlong }],
            )
        });
        reply
    }

    pub(crate) fn calendars(&self, kind: Kind) -> Reply<Vec<Calendar>> {
        if kind == Kind::Reminders {
            return Reply::err(ServiceError::Unsupported);
        }
        ask("calendars", &json!({}), wire::calendars)
    }

    pub(crate) fn events(
        &self,
        from: SystemTime,
        to: SystemTime,
        calendars: Vec<String>,
    ) -> Reply<Vec<Event>> {
        let ask_for = json!({"from": millis(from), "to": millis(to), "calendars": calendars});
        ask("events", &ask_for, wire::events)
    }

    /// A change reads the event first, to leave its rule and alarms as
    /// they are when the change keeps them.
    pub(crate) fn save_event(&self, event: Event, span: Span) -> Reply<Event> {
        let (done, reply) = reply();
        let spawned = std::thread::Builder::new()
            .name("viso-calendar".into())
            .spawn(move || {
                let saved = (|| {
                    let (set_rule, set_alarms) = if event.id.is_empty() {
                        (true, true)
                    } else {
                        let ask_for = json!({
                            "id": event.id,
                            "occurrence": event.occurrence.map(millis),
                        });
                        let before = wait(ask("event", &ask_for, wire::event))?;
                        let same_rule = match (&before.recurrence, &event.recurrence) {
                            (Some(old), Some(new)) => old.same_as(new),
                            (None, None) => true,
                            _ => false,
                        };
                        (!same_rule, before.alarms != event.alarms)
                    };
                    let save = wire::save(&event, span == Span::Future, set_rule, set_alarms);
                    wait(ask_text("save", save, wire::event))
                })();
                done.complete(saved);
            });
        match spawned {
            Ok(_) => reply,
            Err(error) => Reply::err(ServiceError::Failed(error.to_string())),
        }
    }

    pub(crate) fn remove_event(&self, event: Event, span: Span) -> Reply<()> {
        let ask_for = json!({
            "id": event.id,
            "occurrence": event.occurrence.map(millis),
            "future": span == Span::Future,
        });
        ask("remove", &ask_for, |_| Some(()))
    }

    pub(crate) fn reminders(
        &self,
        _filter: Filter,
        _calendars: Vec<String>,
    ) -> Reply<Vec<Reminder>> {
        Reply::err(ServiceError::Unsupported)
    }

    pub(crate) fn save_reminder(&self, _reminder: Reminder) -> Reply<Reminder> {
        Reply::err(ServiceError::Unsupported)
    }

    pub(crate) fn remove_reminder(&self, _reminder: Reminder) -> Reply<()> {
        Reply::err(ServiceError::Unsupported)
    }
}

/// Asks the Java half to do `op` with `json`, its answer read by `read`.
fn ask<T: Send + 'static>(op: &str, json: &Value, read: fn(&Value) -> Option<T>) -> Reply<T> {
    ask_text(op, json.to_string(), read)
}

fn ask_text<T: Send + 'static>(op: &str, json: String, read: fn(&Value) -> Option<T>) -> Reply<T> {
    let (id, reply) = request(read);
    let op = op.to_owned();
    send(id, move |call| {
        call.void(
            c"call",
            c"(Landroid/content/Context;JLjava/lang/String;Ljava/lang/String;)V",
            &[
                call.context(),
                jvalue { j: id as jlong },
                call.string(&op)?,
                call.string(&json)?,
            ],
        )
    });
    reply
}

/// `reply`'s answer, the calling thread parked until it comes.
fn wait<T>(reply: Reply<T>) -> ServiceResult<T> {
    struct Unpark(Thread);
    impl Wake for Unpark {
        fn wake(self: Arc<Self>) {
            self.0.unpark();
        }
    }
    let waker = Waker::from(Arc::new(Unpark(std::thread::current())));
    let mut cx = Context::from_waker(&waker);
    let mut reply = pin!(reply);
    loop {
        if let Poll::Ready(answer) = reply.as_mut().poll(&mut cx) {
            return answer;
        }
        std::thread::park();
    }
}

/// Run `f` against the Java half; the request `id` fails with its error
/// when the call does not reach it.
fn send(id: u64, f: impl FnOnce(&Call) -> ServiceResult<()>) {
    if let Err(error) = with_java(f) {
        requests::fail(id, &error);
    }
}

/// `VisoCalendar.nativeAnswer`: the answer to the request `id`.
#[unsafe(no_mangle)]
pub extern "system" fn Java_dev_viso_calendar_VisoCalendar_nativeAnswer(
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
                "the APK lacks dev.viso.calendar.VisoCalendar: package the app with Viso".into(),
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

    /// The Activity the framework shows now, if there is one.
    fn shown(&self) -> jobject {
        // SAFETY: `env` is this thread's environment, inside the call's
        // local frame, which frees the reference when it is popped.
        unsafe { viso_android_env::raw::activity(self.env.cast()) }.cast()
    }

    /// The Activity the framework shows now; `Unsupported` with none, as
    /// the user can be asked only over one.
    fn activity(&self) -> ServiceResult<jvalue> {
        let activity = self.shown();
        if activity.is_null() {
            return Err(ServiceError::Unsupported);
        }
        Ok(jvalue { l: activity })
    }

    /// The Activity the framework shows now, else the context.
    fn activity_or_context(&self) -> jvalue {
        let activity = self.shown();
        if activity.is_null() {
            self.context()
        } else {
            jvalue { l: activity }
        }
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
                    "the APK's VisoCalendar has no {}",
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

    fn int(&self, name: &CStr, signature: &CStr, args: &[jvalue]) -> ServiceResult<jint> {
        let id = self.method(name, signature)?;
        // SAFETY: as for `void`, of a method answering an int.
        let value = unsafe {
            env_call!(
                self.env,
                CallStaticIntMethodA,
                self.class,
                id,
                args.as_ptr()
            )
        };
        self.checked(value)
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
