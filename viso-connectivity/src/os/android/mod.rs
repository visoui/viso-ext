//! Android connectivity backend.
//!
//! Reads go through a bundled `ConnectivityReceiver` Java helper (compiled to a
//! dex by `build.rs` and loaded with `InMemoryDexClassLoader`): it reads the
//! active network's `NetworkCapabilities` transports and encodes them as a
//! bitmask.
//!
//! [`watch`] registers a `registerDefaultNetworkCallback` callback that calls
//! back into Rust (`callback::rust_callback`) on every default-network change.
//!
//! **Minimum API level: 26 (Android 8.0)** — `registerDefaultNetworkCallback`
//! requires API 24, and the bundled dex targets API 26.

mod callback;

use jni::{Env, JValue, objects::JObject, refs::Global};

use crate::{ConnectivityType, Error, Result, Subscription, WatchCallback};

/// Runs `f` with the JNI env and the Application context, which outlives any
/// one activity, so a watch registered and unregistered through it does not
/// depend on an activity being shown; env-acquisition failures map to
/// [`Error::AndroidEnvironment`].
fn with_application<T>(f: impl FnOnce(&mut Env<'_>, &JObject<'_>) -> Result<T>) -> Result<T> {
    match viso_android_env::with_application(|env, context| f(env, context)) {
        Ok(inner) => inner,
        Err(_) => Err(Error::AndroidEnvironment),
    }
}

pub(crate) fn check() -> Result<Vec<ConnectivityType>> {
    with_application(|env, context| {
        let class = callback::get_receiver_class(env)?;
        let mask = env
            .call_static_method(
                class,
                jni::jni_str!("readTypes"),
                jni::jni_sig!("(Landroid/content/Context;)I"),
                &[JValue::Object(context)],
            )?
            .i()?;
        Ok(callback::types_from_mask(mask))
    })
}

pub(crate) fn watch(on_change: WatchCallback) -> Result<Subscription> {
    // Leak a persistent pointer to the callback; reclaimed by the cancel closure.
    let callback_ptr = Box::into_raw(Box::new(on_change));

    // Register the Java `NetworkCallback`, keeping a global ref to the receiver
    // so we can unregister on cancel.
    let receiver: Result<Global<JObject<'static>>> = with_application(|env, context| {
        let class = callback::get_receiver_class(env)?;
        let receiver = env
            .call_static_method(
                class,
                jni::jni_str!("startWatching"),
                jni::jni_sig!(
                    "(Landroid/content/Context;J)Lviso/connectivity/ConnectivityReceiver;"
                ),
                &[JValue::Object(context), JValue::Long(callback_ptr as i64)],
            )?
            .l()?;
        Ok(env.new_global_ref(receiver)?)
    });

    let receiver = match receiver {
        Ok(receiver) => receiver,
        Err(err) => {
            // Java never took the pointer, so reclaim it here.
            // SAFETY: `callback_ptr` came from `Box::into_raw` just above.
            let _ = unsafe { Box::from_raw(callback_ptr) };
            return Err(err);
        }
    };

    // A `Send` pointer wrapper so the raw callback pointer can cross into the
    // cancel closure (which may run on any thread).
    struct SendPtr(*mut WatchCallback);
    // SAFETY: the pointer is an owned boxed `WatchCallback` that is only
    // dereferenced from the JNI callback thread and reclaimed once here.
    unsafe impl Send for SendPtr {}
    let callback_ptr = SendPtr(callback_ptr);

    Ok(Subscription::new(move || {
        let callback_ptr = callback_ptr;
        let receiver = receiver;
        // Unregister the Java callback so it stops calling into Rust.
        let _ = with_application(|env, context| {
            let class = callback::get_receiver_class(env)?;
            env.call_static_method(
                class,
                jni::jni_str!("stopWatching"),
                jni::jni_sig!(
                    "(Landroid/content/Context;Lviso/connectivity/ConnectivityReceiver;)V"
                ),
                &[JValue::Object(context), JValue::Object(receiver.as_obj())],
            )?;
            Ok(())
        });
        // Now that Java can no longer call us, reclaim the boxed callback.
        // SAFETY: `stopWatching` (best-effort) has run and cleared the Java-side
        // pointer; this box is reclaimed exactly once.
        let _ = unsafe { Box::from_raw(callback_ptr.0) };
    }))
}
