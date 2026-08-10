//! Android battery backend.
//!
//! Reads go through a bundled `BatteryReceiver` Java helper (compiled to a dex
//! by `build.rs` and loaded with `InMemoryDexClassLoader`): it reads the sticky
//! `ACTION_BATTERY_CHANGED` broadcast for level/state and `PowerManager` for
//! power-save mode.
//!
//! [`watch_state`] registers a real `BroadcastReceiver` that calls back into
//! Rust (`callback::rust_callback`) on every battery change.

mod callback;

use jni::{Env, JValue, objects::JObject, refs::Global};

use crate::{BatteryState, Error, Result, Subscription, WatchCallback};

/// Runs `f` with the JNI env and the Application context, which outlives any
/// one activity, so a receiver registered and unregistered through it does
/// not depend on an activity being shown; env-acquisition failures map to
/// [`Error::AndroidEnvironment`].
fn with_application<T>(f: impl FnOnce(&mut Env<'_>, &JObject<'_>) -> Result<T>) -> Result<T> {
    match viso_android_env::with_application(|env, context| f(env, context)) {
        Ok(inner) => inner,
        Err(_) => Err(Error::AndroidEnvironment),
    }
}

pub(crate) fn level() -> Result<u8> {
    with_application(|env, context| {
        let class = callback::get_receiver_class(env)?;
        let level = env
            .call_static_method(
                class,
                jni::jni_str!("readLevel"),
                jni::jni_sig!("(Landroid/content/Context;)I"),
                &[JValue::Object(context)],
            )?
            .i()?;
        if level < 0 {
            return Err(Error::Unknown);
        }
        Ok(level.clamp(0, 100) as u8)
    })
}

pub(crate) fn state() -> Result<BatteryState> {
    with_application(|env, context| {
        let class = callback::get_receiver_class(env)?;
        let code = env
            .call_static_method(
                class,
                jni::jni_str!("readState"),
                jni::jni_sig!("(Landroid/content/Context;)I"),
                &[JValue::Object(context)],
            )?
            .i()?;
        Ok(callback::map_state(code))
    })
}

pub(crate) fn is_in_power_save_mode() -> Result<bool> {
    with_application(|env, context| {
        let class = callback::get_receiver_class(env)?;
        let on = env
            .call_static_method(
                class,
                jni::jni_str!("isPowerSaveMode"),
                jni::jni_sig!("(Landroid/content/Context;)Z"),
                &[JValue::Object(context)],
            )?
            .z()?;
        Ok(on)
    })
}

pub(crate) fn watch_state(on_change: WatchCallback) -> Result<Subscription> {
    // Leak a persistent pointer to the callback; reclaimed by the cancel closure.
    let callback_ptr = Box::into_raw(Box::new(on_change));

    // Register the Java `BroadcastReceiver`, keeping a global ref to it so we
    // can unregister on cancel.
    let receiver: Result<Global<JObject<'static>>> = with_application(|env, context| {
        let class = callback::get_receiver_class(env)?;
        let receiver = env
            .call_static_method(
                class,
                jni::jni_str!("startWatching"),
                jni::jni_sig!("(Landroid/content/Context;J)Lviso/battery/BatteryReceiver;"),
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
        // Unregister the Java receiver so it stops calling into Rust.
        let _ = with_application(|env, context| {
            let class = callback::get_receiver_class(env)?;
            env.call_static_method(
                class,
                jni::jni_str!("stopWatching"),
                jni::jni_sig!("(Landroid/content/Context;Lviso/battery/BatteryReceiver;)V"),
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
