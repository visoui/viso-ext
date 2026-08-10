//! Abstractions for Rust access to Android state (native Java objects)
//! managed by UI toolkits.
//!
//! # Usage of this crate
//! This crate exists for two kinds of downstream users:
//! 1. The UI toolkit that exposes its key internal states that hold
//!    the current Android activity being displayed and the Java VM / JNI environment.
//!    Either the UI toolkit or the app itself should set these states on startup,
//!    either by using [ndk-context] or by activating a feature for a specific UI toolkit.
//! 2. The platform feature "middleware" crates that need to access the current activity
//!    and JNI environment from Rust code in order to interact with the Android platform.
//!
//! ## Supported UI toolkits
//! * UI toolkits compatible with [ndk-context]: supported by default.
//!
//! ## Usage of this crate for other UI toolkits
//! For any other UI toolkits that support [ndk-context], you don't need to enable any cargo features.
//! However, either your application code or the UI toolkit must manually initialize the Android context
//! owned by [ndk-context], i.e., by invoking [`initialize_android_context()`](https://docs.rs/ndk-context/latest/ndk_context/fn.initialize_android_context.html).
//! Some UI toolkits automatically do this for you, typically via the [ndk-glue] crate.
//!
//! [ndk-context]: https://docs.rs/ndk-context/latest/ndk_context/
//! [ndk-glue]: https://crates.io/crates/ndk-glue

#[path = "ndk_context.rs"]
mod inner;

#[cfg(not(feature = "ndk-context"))]
compile_error!("Must enable the 'ndk-context' feature");

// Re-export all types that downstream users might need to instantiate.
//
// Note: since jni 0.22, `JNIEnv` has been split into `Env` (non-FFI, for regular calls) and
// `EnvUnowned` (FFI-safe, for native callbacks); `jni::JNIEnv` is now merely
// an alias for `EnvUnowned`. `with_activity` is a regular-call scenario, so we expose `Env` publicly.
pub use jni::{
    errors::{Error, JniError, Result},
    objects::JObject,
    Env, JavaVM,
};

/// Re-exports of low-level pointer types from the `jni-sys` crate.
pub mod sys {
    pub use jni::sys::{jobject, JNIEnv};
}

/// Raw access for crates that call JNI through `jni-sys` directly. The
/// pointers are `JavaVM*`, `JNIEnv*` and `jobject`, untyped so that any
/// `jni-sys` version can cast them.
pub mod raw {
    pub use crate::inner::{activity, activity_generation, application, vm};
}

/// Invokes the given closure `f` with the current JNI environment
/// and the Activity shown now, a local reference deleted after `f`.
///
/// `f` must not keep the activity: the system recreates it (on rotation, a
/// configuration change), and [`raw::activity_generation`] moves on when it
/// does. Code that needs only a `Context` uses [`with_application`], whose
/// context lives as long as the process.
///
/// Returns `Err` when the framework did not start the process, no activity
/// is shown, or the current JNI environment cannot be obtained.
pub fn with_activity<F, R>(f: F) -> Result<R>
where
    F: for<'local> FnOnce(&mut Env<'local>, &JObject<'local>) -> R,
{
    inner::with_activity_inner(f)
}

/// Invokes `f` with the current JNI environment and the Application
/// context, which is valid for the process.
pub fn with_application<F, R>(f: F) -> Result<R>
where
    F: for<'local> FnOnce(&mut Env<'local>, &JObject<'local>) -> R,
{
    inner::with_application_inner(f)
}
