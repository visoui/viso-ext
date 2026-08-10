//! The implementation over the state the Viso framework keeps.
//!
//! The framework initializes [ndk-context] once, with the JavaVM and the
//! **Application** context, and never releases it: a raw copy of that context
//! stays valid for the process. The Activity the framework shows changes on
//! recreation, so it is not in [ndk-context]; it is reached through the
//! framework's `viso_android_activity`, which makes a local reference under
//! the framework's lock.
//!
//! [ndk-context]: https://docs.rs/ndk-context/latest/ndk_context/

use std::ffi::c_void;

use crate::{Env, JObject, JavaVM};

unsafe extern "C" {
    /// A local reference of the calling thread to the Activity the
    /// framework shows now; null without one. `env` is the calling thread's
    /// attached `JNIEnv`.
    fn viso_android_activity(env: *mut c_void) -> *mut c_void;
    /// Bumped each time the framework's Activity is replaced or destroyed.
    fn viso_android_activity_generation() -> u64;
}

/// The VM and the Application context, or `None` in a process the framework
/// did not start (where [ndk-context] panics).
fn context() -> Option<ndk_context::AndroidContext> {
    std::panic::catch_unwind(ndk_context::android_context).ok()
}

/// The process's JavaVM.
pub fn vm() -> Option<*mut c_void> {
    let vm = context()?.vm();
    (!vm.is_null()).then_some(vm)
}

/// The Application context: a global reference valid for the process.
pub fn application() -> Option<*mut c_void> {
    let app = context()?.context();
    (!app.is_null()).then_some(app)
}

/// A local reference to the Activity shown now, or null.
///
/// # Safety
///
/// `env` is the calling thread's attached `JNIEnv`. The caller deletes the
/// reference or lets its local frame go.
pub unsafe fn activity(env: *mut c_void) -> *mut c_void {
    // SAFETY: the caller's contract; the framework's symbol only reads its
    // slot under its lock and makes a local reference on `env`.
    unsafe { viso_android_activity(env) }
}

/// How many times the Activity has been replaced or destroyed.
pub fn activity_generation() -> u64 {
    // SAFETY: reads an atomic counter.
    unsafe { viso_android_activity_generation() }
}

pub fn with_activity_inner<F, R>(f: F) -> crate::Result<R>
where
    F: for<'local> FnOnce(&mut Env<'local>, &JObject<'local>) -> R,
{
    let vm = vm().ok_or(crate::Error::NullPtr("JavaVM"))?;
    // SAFETY: the framework's VM, valid for the process.
    let vm = unsafe { JavaVM::from_raw(vm.cast()) };
    vm.attach_current_thread(|env| {
        // SAFETY: `env` is this thread's attached environment.
        let raw = unsafe { activity(env.get_raw().cast()) };
        if raw.is_null() {
            return Err(crate::Error::NullPtr("activity"));
        }
        // SAFETY: `raw` is a local reference made on `env` just now.
        let activity = unsafe { JObject::from_raw(env, raw.cast()) };
        let result = f(env, &activity);
        env.delete_local_ref(activity);
        Ok(result)
    })
}

pub fn with_application_inner<F, R>(f: F) -> crate::Result<R>
where
    F: for<'local> FnOnce(&mut Env<'local>, &JObject<'local>) -> R,
{
    let vm = vm().ok_or(crate::Error::NullPtr("JavaVM"))?;
    let app = application().ok_or(crate::Error::NullPtr("application"))?;
    // SAFETY: the framework's VM, valid for the process.
    let vm = unsafe { JavaVM::from_raw(vm.cast()) };
    vm.attach_current_thread(|env| {
        // SAFETY: `app` is the framework's global reference, never deleted.
        let app = unsafe { JObject::from_raw(env, app.cast()) };
        Ok(f(env, &app))
    })
}
