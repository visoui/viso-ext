//! Android: Telecom, through the `dev.viso.call` Java this crate carries
//! under `android/java`, which Viso's packager compiles into the APK beside
//! the services its manifest declares.
//!
//! The app's calls are self-managed calls of its own phone account: a call
//! coming in rings with a full-screen call notification (Answer and
//! Decline, the app's ringtone or the system's), and a foreground service
//! keeps the app, its microphone and camera going while one is under way.
//! Answering from the notification opens the app's launch activity, over
//! the lock screen while there are calls.
//!
//! A call may come by an FCM data message carrying `viso_call`, which
//! `viso-push`'s receiver hands to the Java: it rings through Telecom
//! before the app is up, and what happens to it then is kept, across the
//! process too, until [`System::new`] attaches and hears it, in order,
//! after [`CallEvent::Pushed`]. A call pushed so rings a minute at most
//! while the app is not up to end it, and is then missed
//! ([`CallEvent::Missed`]).
//!
//! The Java posts each request to its main thread and answers through its
//! natives, which the VM finds by name in the app's library. A process the
//! framework did not start has no Telecom to reach: there the app shows its
//! calls itself, as where the system has no call integration.

use std::collections::BTreeMap;
use std::ffi::CStr;
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Mutex, MutexGuard};

use jni_sys::{JNIEnv, jboolean, jclass, jint, jlong, jstring, jvalue};
use viso_common::{Reply, ServiceError, ServiceResult};

use super::{Action, Done, Update, local};
use crate::ledger::SYSTEM;
use crate::{CallEvent, CallId, Config, EndReason, Handle, HandleKind, IncomingCall, OutgoingCall};

mod java;

use java::{read_string, with_java};

// The events the Java tells, by kind.
const ANSWERED: jint = 1;
const ENDED: jint = 2;
const STARTED: jint = 3;
const MUTED: jint = 4;
const HELD: jint = 5;
const DIGITS: jint = 6;
const AUDIO_STARTED: jint = 7;
const AUDIO_STOPPED: jint = 8;
const MISSED: jint = 10;

const REPORT: &CStr = c"(Ljava/lang/String;Ljava/lang/String;ILjava/lang/String;ZJ)V";

/// The requests waiting for the Java's answer, by id.
static WAITING: Mutex<BTreeMap<jlong, Done<()>>> = Mutex::new(BTreeMap::new());
/// The last request's id; 0, which the Java reads as none, is never one.
static LAST: AtomicI64 = AtomicI64::new(0);

fn waiting() -> MutexGuard<'static, BTreeMap<jlong, Done<()>>> {
    WAITING.lock().unwrap_or_else(|e| e.into_inner())
}

/// Keeps `done` under a new id.
fn wait(done: Done<()>) -> jlong {
    let id = LAST.fetch_add(1, Ordering::Relaxed) + 1;
    waiting().insert(id, done);
    id
}

fn take(id: jlong) -> Option<Done<()>> {
    waiting().remove(&id)
}

/// Has the Java answer `done` once `send`, given the request's id, asked
/// it; fails it at once where the asking failed.
fn ask(done: Done<()>, send: impl FnOnce(&java::Call, jlong) -> ServiceResult<()>) {
    let id = wait(done);
    if let Err(error) = with_java(|call| send(call, id))
        && let Some(done) = take(id)
    {
        done(Err(error));
    }
}

fn kind(kind: HandleKind) -> jint {
    match kind {
        HandleKind::Generic => 0,
        HandleKind::Phone => 1,
        HandleKind::Email => 2,
    }
}

fn handle_kind(kind: jint) -> HandleKind {
    match kind {
        1 => HandleKind::Phone,
        2 => HandleKind::Email,
        _ => HandleKind::Generic,
    }
}

fn reason(reason: EndReason) -> jint {
    match reason {
        EndReason::RemoteEnded => 0,
        EndReason::Unanswered => 1,
        EndReason::Failed => 2,
        EndReason::AnsweredElsewhere => 3,
        EndReason::DeclinedElsewhere => 4,
    }
}

/// The system's calls, through Telecom; the app's own screen in a process
/// the framework did not start.
pub(crate) struct System {
    local: Option<local::System>,
}

impl System {
    pub(crate) fn new(config: &Config) -> System {
        // The natives are found by name: keep them in the app's library.
        std::hint::black_box([
            Java_dev_viso_call_VisoCall_nativeEvent as *const (),
            Java_dev_viso_call_VisoCall_nativePushed as *const (),
            Java_dev_viso_call_VisoCall_nativeDial as *const (),
            Java_dev_viso_call_VisoCall_nativeDone as *const (),
        ]);
        // Where the APK lacks the Java, each request says so.
        let attached = with_java(|call| {
            let args = [
                call.context()?,
                call.string(&config.name)?,
                jvalue {
                    z: jboolean::from(config.video),
                },
                jvalue {
                    z: jboolean::from(config.recents),
                },
                call.optional(config.ringtone.as_deref())?,
                call.bytes(config.icon.as_deref())?,
            ];
            call.void(
                c"attach",
                c"(Landroid/content/Context;Ljava/lang/String;ZZLjava/lang/String;[B)V",
                &args,
            )
        });
        System {
            local: matches!(attached, Err(ServiceError::Unsupported))
                .then(|| local::System::new(config)),
        }
    }

    pub(crate) fn report_incoming(&self, call: &IncomingCall, done: Done<()>) {
        if let Some(local) = &self.local {
            return local.report_incoming(call, done);
        }
        ask(done, |java, request| {
            let args = [
                java.string(call.id.as_str())?,
                java.string(&call.handle.value)?,
                jvalue {
                    i: kind(call.handle.kind),
                },
                java.optional(call.name.as_deref())?,
                jvalue {
                    z: jboolean::from(call.video),
                },
                jvalue { j: request },
            ];
            java.void(c"report", REPORT, &args)
        });
    }

    pub(crate) fn start_outgoing(&self, call: &OutgoingCall, done: Done<()>) {
        if let Some(local) = &self.local {
            return local.start_outgoing(call, done);
        }
        ask(done, |java, request| {
            let args = [
                java.string(call.id.as_str())?,
                java.string(&call.handle.value)?,
                jvalue {
                    i: kind(call.handle.kind),
                },
                java.optional(call.name.as_deref())?,
                jvalue {
                    z: jboolean::from(call.video),
                },
                jvalue { j: request },
            ];
            java.void(c"place", REPORT, &args)
        });
    }

    pub(crate) fn act(&self, id: &CallId, action: Action, done: Done<()>) {
        if let Some(local) = &self.local {
            return local.act(id, action, done);
        }
        let (what, flag) = match action {
            Action::Answer => (0, false),
            Action::HangUp => (1, false),
            Action::Mute(muted) => (2, muted),
            Action::Hold(held) => (3, held),
        };
        ask(done, |java, request| {
            let args = [
                java.string(id.as_str())?,
                jvalue { i: what },
                jvalue {
                    z: jboolean::from(flag),
                },
                jvalue { j: request },
            ];
            java.void(c"act", c"(Ljava/lang/String;IZJ)V", &args)
        });
    }

    pub(crate) fn update(&self, id: &CallId, update: Update) {
        if let Some(local) = &self.local {
            return local.update(id, update);
        }
        let (what, why) = match update {
            Update::Connecting => (0, 0),
            Update::Connected => (1, 0),
            Update::Ended(why) => (2, reason(why)),
        };
        let _ = with_java(|java| {
            let args = [
                java.string(id.as_str())?,
                jvalue { i: what },
                jvalue { i: why },
            ];
            java.void(c"update", c"(Ljava/lang/String;II)V", &args)
        });
    }

    pub(crate) fn push_token(&self) -> Reply<String> {
        if let Some(local) = &self.local {
            return local.push_token();
        }
        // Calls come by the app's FCM messages, to `viso-push`'s token.
        Reply::err(ServiceError::Unsupported)
    }

    pub(crate) fn screen_off_at_ear(&self, on: bool) {
        if let Some(local) = &self.local {
            return local.screen_off_at_ear(on);
        }
        let _ = with_java(|java| {
            java.void(
                c"screenOffAtEar",
                c"(Z)V",
                &[jvalue {
                    z: jboolean::from(on),
                }],
            )
        });
    }
}

/// The call id the Java gives, where it is one.
///
/// # Safety
///
/// `env` is the calling thread's environment and `id` a live string or
/// null.
unsafe fn call_id(env: *mut JNIEnv, id: jstring) -> Option<CallId> {
    // SAFETY: the caller's contract.
    unsafe { read_string(env, id) }.and_then(|id| CallId::parse(&id))
}

/// Runs a native's body, keeping a panic from unwinding into the VM,
/// which would abort the process.
fn guarded(f: impl FnOnce()) {
    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(f));
}

/// `VisoCall.nativeEvent`: what the system or the user did to the call
/// `id`.
#[unsafe(no_mangle)]
pub extern "system" fn Java_dev_viso_call_VisoCall_nativeEvent(
    env: *mut JNIEnv,
    _class: jclass,
    kind: jint,
    id: jstring,
    text: jstring,
    flag: jboolean,
) {
    guarded(|| {
        // SAFETY: `env` is the calling thread's environment; the strings are
        // live or null.
        let (id, text) = unsafe { (call_id(env, id), read_string(env, text)) };
        let event = match (kind, id) {
            (AUDIO_STARTED, _) => CallEvent::AudioStarted,
            (AUDIO_STOPPED, _) => CallEvent::AudioStopped,
            (ANSWERED, Some(id)) => CallEvent::Answered(id),
            (ENDED, Some(id)) => CallEvent::Ended(id),
            (MISSED, Some(id)) => CallEvent::Missed(id),
            (STARTED, Some(id)) => CallEvent::Started(id),
            (MUTED, Some(id)) => CallEvent::Muted(id, flag),
            (HELD, Some(id)) => CallEvent::Held(id, flag),
            (DIGITS, Some(id)) => CallEvent::Digits(id, text.unwrap_or_default()),
            _ => return,
        };
        SYSTEM.deliver(event);
    });
}

/// `VisoCall.nativePushed`: a call came by a push, and rings.
#[unsafe(no_mangle)]
pub extern "system" fn Java_dev_viso_call_VisoCall_nativePushed(
    env: *mut JNIEnv,
    _class: jclass,
    id: jstring,
    handle: jstring,
    kind: jint,
    name: jstring,
    video: jboolean,
    data: jstring,
) {
    guarded(|| {
        // SAFETY: `env` is the calling thread's environment; the strings are
        // live or null.
        let (id, handle, name, data) = unsafe {
            (
                call_id(env, id),
                read_string(env, handle),
                read_string(env, name),
                read_string(env, data),
            )
        };
        let Some(id) = id else { return };
        let handle = Handle {
            kind: handle_kind(kind),
            value: handle.unwrap_or_default(),
        };
        let mut call = IncomingCall::new(id, handle).video(video);
        call.name = name;
        SYSTEM.deliver(CallEvent::Pushed {
            call,
            data: data.unwrap_or_else(|| "{}".into()),
        });
    });
}

/// `VisoCall.nativeDial`: the user asked the system to call `handle`.
#[unsafe(no_mangle)]
pub extern "system" fn Java_dev_viso_call_VisoCall_nativeDial(
    env: *mut JNIEnv,
    _class: jclass,
    handle: jstring,
    kind: jint,
    video: jboolean,
) {
    guarded(|| {
        // SAFETY: `env` is the calling thread's environment; the string is
        // live or null.
        let Some(value) = (unsafe { read_string(env, handle) }) else {
            return;
        };
        SYSTEM.deliver(CallEvent::Dial {
            handle: Handle {
                kind: handle_kind(kind),
                value,
            },
            video,
        });
    });
}

/// `VisoCall.nativeDone`: the answer to the request `id`, failed where
/// `error` says why.
#[unsafe(no_mangle)]
pub extern "system" fn Java_dev_viso_call_VisoCall_nativeDone(
    env: *mut JNIEnv,
    _class: jclass,
    id: jlong,
    error: jstring,
) {
    guarded(|| {
        // SAFETY: `env` is the calling thread's environment; the string is
        // live or null.
        let error = unsafe { read_string(env, error) };
        if let Some(done) = take(id) {
            done(error.map_or(Ok(()), |error| Err(ServiceError::Failed(error))));
        }
    });
}
