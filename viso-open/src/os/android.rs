use jni::strings::JNIString;
use jni::{Env, JValue, objects::JObject};

use crate::{Error, Result};

pub(crate) struct Uri<'a, 'b> {
    inner: &'a str,
    action: &'b str,
}

impl<'a, 'b> Uri<'a, 'b> {
    pub(crate) fn new(inner: &'a str) -> Self {
        Self {
            inner,
            action: "ACTION_VIEW",
        }
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.inner.is_empty()
    }

    pub(crate) fn action(self, action: &'b str) -> Self {
        Self { action, ..self }
    }

    pub fn open<F>(self, on_completion: F) -> Result<()>
    where
        F: Fn(bool) + 'static,
    {
        let action = self.action;
        let uri = self.inner;
        let res = viso_android_env::with_activity(|env, current_activity| {
            let outcome = open_intent(env, current_activity, action, uri);
            // Clear any pending exceptions to avoid misinterpreting stale/wrong exceptions.
            // jni 0.22: `exception_check` returns `bool` directly, and `exception_clear` returns `()`.
            if env.exception_check() {
                env.exception_clear();
            }
            outcome
        });

        match res {
            Ok(Ok(opened)) => {
                on_completion(opened);
                if opened {
                    Ok(())
                } else {
                    Err(Error::NoHandler)
                }
            }
            Ok(Err(e)) => {
                #[cfg(feature = "log")]
                log::error!("viso-open: failed to start activity: {e:?}");
                Err(e)
            }
            Err(_e) => {
                #[cfg(feature = "log")]
                log::error!(
                    "Couldn't get current activity or JVM/JNI. Did you set up `viso_android_env` correctly?"
                );
                Err(Error::AndroidEnvironment)
            }
        }
    }
}

/// Builds and launches an `ACTION_VIEW` intent for the given `uri`.
///
/// This catches an `ActivityNotFoundException` and returns it as a no handler error.
///
/// * Returns `Ok(true)` if successfully launched and handled
/// * Returns `Ok(false)` if nothing was able to handle the URI
/// * Returns an `Err` otherwise
fn open_intent(
    env: &mut Env<'_>,
    current_activity: &JObject<'_>,
    action: &str,
    uri: &str,
) -> Result<bool> {
    // jni 0.22: `get_static_field` requires the field name to be `AsRef<JNIStr>` and the field
    // signature to be `AsRef<FieldSignature>`. `action` (e.g. "ACTION_VIEW") is a runtime string, so
    // wrap it with `JNIString::from` (which implements `AsRef<JNIStr>`); the field signature is
    // generated at compile time as a `FieldSignature` via `jni_sig!`; the class name literal uses
    // `jni_str!` (`&JNIStr` satisfies `Desc<JClass>`).
    let action = env
        .get_static_field(
            jni::jni_str!("android/content/Intent"),
            JNIString::from(action),
            jni::jni_sig!("Ljava/lang/String;"),
        )?
        .l()?;

    let string = env.new_string(uri).map_err(|_| Error::MalformedUri)?;
    let uri = env
        .call_static_method(
            jni::jni_str!("android/net/Uri"),
            jni::jni_str!("parse"),
            jni::jni_sig!("(Ljava/lang/String;)Landroid/net/Uri;"),
            &[JValue::Object(&string)],
        )?
        .l()?;

    let intent = env.new_object(
        jni::jni_str!("android/content/Intent"),
        jni::jni_sig!("(Ljava/lang/String;Landroid/net/Uri;)V"),
        &[JValue::Object(&action), JValue::Object(&uri)],
    )?;

    // jni 0.22: the `Error::JavaException` variant still exists and is used to normalize an
    // `ActivityNotFoundException` into `Ok(false)` (no handler).
    match env.call_method(
        current_activity,
        jni::jni_str!("startActivity"),
        jni::jni_sig!("(Landroid/content/Intent;)V"),
        &[JValue::Object(&intent)],
    ) {
        Ok(_) => Ok(true),
        Err(jni::errors::Error::JavaException) => Ok(false),
        Err(other) => Err(Error::Java(other)),
    }
}
