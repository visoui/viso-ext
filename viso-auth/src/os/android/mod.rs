//! Android: `BiometricManager` and `BiometricPrompt` (API 28 and later),
//! through the `dev.viso.auth.VisoBiometric` Java class this crate carries.
//!
//! The class is compiled into a dex at build time and loaded through an
//! `InMemoryDexClassLoader` under the app's class loader. The VM and the
//! Activity the framework shows come through `viso-android-env`, the
//! activity fetched afresh for each call; without them (a process run from
//! a shell, or no activity shown) every call answers
//! [`ServiceError::Unsupported`].

mod jni;

use std::collections::HashMap;
use std::ffi::c_void;
use std::sync::Mutex;
use std::sync::atomic::{AtomicI64, Ordering};

use jni_sys::{JNIEnv, jboolean, jclass, jint, jlong, jstring, jvalue};
use viso_common::{Completer, Reply, ServiceError, ServiceResult, reply};

use crate::{Availability, BiometricState, Biometry, Prompt};
use jni::{Half, Native, with_java};

/// The Java half, compiled by the build script.
const HALF: Half = Half {
    dex: include_bytes!(concat!(env!("OUT_DIR"), "/classes.dex")),
    class: c"dev.viso.auth.VisoBiometric",
    natives,
};

fn natives() -> Vec<Native> {
    vec![Native {
        name: c"nativeDone",
        signature: c"(JILjava/lang/String;)V",
        function: native_done as *mut c_void,
    }]
}

// The outcome of a prompt, as the Java half tells it.
const OK: jint = 0;
const CANCELLED: jint = 1;
const DENIED: jint = 2;
const UNSUPPORTED: jint = 4;

// The availability's fields, as the Java half packs them.
const NOT_ENROLLED: jint = 1;
const DISABLED: jint = 3;
const UNDECLARED: jint = 0xff;
const FINGERPRINT: jint = 1;
const FACE: jint = 2;
const IRIS: jint = 4;
const PASSCODE: jint = 1 << 16;

pub(crate) struct System;

impl System {
    pub(crate) fn new() -> Self {
        Self
    }

    pub(crate) fn availability(&self) -> Reply<Availability> {
        let packed = with_java(&HALF, |call| {
            call.int(
                c"availability",
                c"(Landroid/app/Activity;)I",
                &[call.activity()],
            )
        });
        Reply::ready(match packed {
            Ok(UNDECLARED) => Err(undeclared()),
            Ok(packed) => Ok(unpack(packed)),
            Err(ServiceError::Unsupported) => Ok(Availability::none()),
            Err(error) => Err(error),
        })
    }

    pub(crate) fn authenticate(&self, prompt: &Prompt) -> Reply<()> {
        let (completer, reply) = reply();
        let token = NEXT_TOKEN.fetch_add(1, Ordering::Relaxed);
        park(token, completer);
        let shown = with_java(&HALF, |call| {
            let title = match &prompt.title {
                Some(title) => call.string(title)?,
                None => jvalue {
                    l: std::ptr::null_mut(),
                },
            };
            call.void(
                c"authenticate",
                c"(Landroid/app/Activity;JLjava/lang/String;Ljava/lang/String;Z)V",
                &[
                    call.activity(),
                    jvalue { j: token },
                    title,
                    call.string(&prompt.reason)?,
                    jvalue {
                        z: jboolean::from(prompt.passcode),
                    },
                ],
            )
        });
        if let Err(error) = shown
            && let Some(completer) = take(token)
        {
            completer.complete(Err(error));
        }
        reply
    }

    pub(crate) fn cancel(&self) {
        // Nothing shows without the Java half.
        let _ = with_java(&HALF, |call| {
            call.void(c"cancel", c"(Landroid/app/Activity;)V", &[call.activity()])
        });
    }
}

fn undeclared() -> ServiceError {
    ServiceError::Failed("the manifest does not declare android.permission.USE_BIOMETRIC".into())
}

/// The Java half's packed availability.
fn unpack(packed: jint) -> Availability {
    let biometrics = match packed & 0xff {
        0 => BiometricState::Ready,
        NOT_ENROLLED => BiometricState::NotEnrolled,
        DISABLED => BiometricState::Disabled,
        _ => BiometricState::Unavailable,
    };
    let bits = (packed >> 8) & 0xff;
    let kinds = [
        (FINGERPRINT, Biometry::Fingerprint),
        (FACE, Biometry::Face),
        (IRIS, Biometry::Iris),
    ]
    .into_iter()
    .filter(|(bit, _)| bits & bit != 0)
    .map(|(_, kind)| kind)
    .collect();
    Availability {
        biometrics,
        kinds,
        passcode: packed & PASSCODE != 0,
    }
}

/// A Java status code, with its message, as a result.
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

/// The prompts waiting on the user, by token.
static PENDING: Mutex<Option<HashMap<jlong, Completer<()>>>> = Mutex::new(None);
static NEXT_TOKEN: AtomicI64 = AtomicI64::new(1);

fn park(token: jlong, completer: Completer<()>) {
    let mut pending = PENDING.lock().unwrap_or_else(|e| e.into_inner());
    pending
        .get_or_insert_with(HashMap::new)
        .insert(token, completer);
}

fn take(token: jlong) -> Option<Completer<()>> {
    let mut pending = PENDING.lock().unwrap_or_else(|e| e.into_inner());
    pending.as_mut()?.remove(&token)
}

/// `VisoBiometric.nativeDone`: the answer to the prompt shown with `token`.
extern "system" fn native_done(
    env: *mut JNIEnv,
    _class: jclass,
    token: jlong,
    status: jint,
    message: jstring,
) {
    // SAFETY: `env` is the calling thread's environment and `message` a
    // live string or null.
    let message = unsafe { jni::read_string(env, message) };
    if let Some(completer) = take(token) {
        completer.complete(outcome(status, message));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_packed_availability_unpacks() {
        let packed = NOT_ENROLLED | (FINGERPRINT | FACE) << 8 | PASSCODE;
        assert_eq!(
            unpack(packed),
            Availability {
                biometrics: BiometricState::NotEnrolled,
                kinds: vec![Biometry::Fingerprint, Biometry::Face],
                passcode: true,
            }
        );
    }
}
