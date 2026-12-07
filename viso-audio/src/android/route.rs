//! The call's routes: on API 31 and later the devices the audio manager
//! offers for communication, the one chosen made its communication device;
//! before, the phone's earpiece and speaker, a headset plugged in (which
//! takes the earpiece's place) and a Bluetooth headset, chosen by turning
//! the speakerphone and the headset's audio link on and off. The route
//! chosen holds for the call's streams, the automatic choice (a headset,
//! else the speaker) giving way to it until it goes.
//!
//! A route is named by its `AudioDeviceInfo` id. The audio session is the
//! app's own, so there is none to hand to the system.

use std::ffi::CStr;
use std::ptr;

use jni_sys::{JNI_OK, JNIEnv, jboolean, jint, jobject, jvalue};

use super::{
    BLE_HEADSET, BLUETOOTH_SCO, BUILTIN_EARPIECE, BUILTIN_SPEAKER, USB_HEADSET, WIRED_HEADPHONES,
    WIRED_HEADSET, attached, clear, java, kind_name,
};
use crate::route::{Route, RouteKind};
use crate::{Error, Result, Subscription};

fn kind(kind: i32) -> RouteKind {
    match kind {
        BUILTIN_EARPIECE => RouteKind::Earpiece,
        BUILTIN_SPEAKER => RouteKind::Speaker,
        WIRED_HEADSET | WIRED_HEADPHONES | USB_HEADSET => RouteKind::Wired,
        BLUETOOTH_SCO | BLE_HEADSET => RouteKind::Bluetooth,
        _ => RouteKind::Other,
    }
}

/// The route a line of the Java's names: the device's id, its type and its
/// product name, tab-separated.
fn parse(line: &str) -> Option<Route> {
    let mut fields = line.splitn(3, '\t');
    let id: i32 = fields.next()?.parse().ok()?;
    let kind_of: i32 = fields.next()?.parse().ok()?;
    let product = fields.next().unwrap_or("").trim();
    let name = match kind_of {
        // The phone's own: its product name is the phone's.
        BUILTIN_EARPIECE => "Phone".to_owned(),
        BUILTIN_SPEAKER => "Speaker".to_owned(),
        _ if !product.is_empty() => product.to_owned(),
        _ => kind_name(kind_of).unwrap_or("Audio device").to_owned(),
    };
    Some(Route {
        id: id.to_string(),
        kind: kind(kind_of),
        name,
    })
}

/// The text of a Java string, its local reference freed.
///
/// # Safety
///
/// `env` is the calling thread's environment and `string` a live local
/// string reference or null.
unsafe fn take_string(env: *mut JNIEnv, string: jobject) -> Option<String> {
    if string.is_null() {
        return None;
    }
    // SAFETY: the caller's contract; the characters are released before the
    // reference is freed.
    unsafe {
        let chars = env_call!(env, GetStringUTFChars, string, ptr::null_mut());
        let text = (!chars.is_null()).then(|| {
            let text = CStr::from_ptr(chars).to_string_lossy().into_owned();
            env_call!(env, ReleaseStringUTFChars, string, chars);
            text
        });
        env_call!(env, DeleteLocalRef, string);
        text
    }
}

pub(crate) fn routes() -> Vec<Route> {
    let Some((java, env)) = java().and_then(|java| Some((java, attached(java.vm)?))) else {
        return Vec::new();
    };
    // SAFETY: this thread's environment, inside a local frame popped after;
    // a call of the static `routes` with its context argument, its strings
    // copied out.
    let lines = unsafe {
        if env_call!(env, PushLocalFrame, 32) != JNI_OK {
            clear(env);
            return Vec::new();
        }
        let array = env_call!(
            env,
            CallStaticObjectMethodA,
            java.class,
            java.routes,
            [jvalue { l: java.context }].as_ptr()
        );
        let mut lines = Vec::new();
        if clear(env) && !array.is_null() {
            for i in 0..env_call!(env, GetArrayLength, array) {
                let line = env_call!(env, GetObjectArrayElement, array, i);
                lines.extend(take_string(env, line));
            }
        }
        clear(env);
        env_call!(env, PopLocalFrame, ptr::null_mut());
        lines
    };
    lines.iter().filter_map(|line| parse(line)).collect()
}

pub(crate) fn route() -> Option<Route> {
    let java = java()?;
    let env = attached(java.vm)?;
    // SAFETY: this thread's environment; a call of the static `route` with
    // its context argument, the string it returns copied out and freed.
    let line = unsafe {
        let line = env_call!(
            env,
            CallStaticObjectMethodA,
            java.class,
            java.route,
            [jvalue { l: java.context }].as_ptr()
        );
        if !clear(env) {
            return None;
        }
        take_string(env, line)
    }?;
    parse(&line)
}

pub(crate) fn set_route(route: &Route) -> Result<()> {
    let id: jint = route.id.parse().map_err(|_| Error::NoDevice)?;
    let java = java().ok_or(Error::Unsupported)?;
    let env = attached(java.vm).ok_or(Error::Unsupported)?;
    // SAFETY: this thread's environment; a call of the static `setRoute`
    // with arguments of its types.
    let taken: Option<jboolean> = unsafe {
        let taken = env_call!(
            env,
            CallStaticBooleanMethodA,
            java.class,
            java.set_route,
            [jvalue { l: java.context }, jvalue { i: id }].as_ptr()
        );
        clear(env).then_some(taken)
    };
    match taken {
        Some(true) => Ok(()),
        // Not among the routes offered now: it went.
        Some(false) if !routes().iter().any(|r| r.id == route.id) => Err(Error::NoDevice),
        _ => Err(Error::Platform(
            "the system would not route the call there".into(),
        )),
    }
}

pub(crate) fn watch_routes(on_change: Box<dyn FnMut() + Send>) -> Result<Subscription> {
    super::watch(on_change, true)
}

pub(crate) fn hand_session_to_system(_handed: bool) {}

pub(crate) fn system_session_active(_active: bool) {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_route_is_named_by_its_kind_or_product() {
        let earpiece = parse("3\t1\tPixel 9").unwrap();
        assert_eq!(
            (earpiece.id.as_str(), earpiece.kind, earpiece.name.as_str()),
            ("3", RouteKind::Earpiece, "Phone")
        );
        let buds = parse("12\t7\tBuds Pro").unwrap();
        assert_eq!(
            (buds.kind, buds.name.as_str()),
            (RouteKind::Bluetooth, "Buds Pro")
        );
        let usb = parse("14\t22\t").unwrap();
        assert_eq!(
            (usb.kind, usb.name.as_str()),
            (RouteKind::Wired, "USB headset")
        );
        assert_eq!(parse("15\t23\tAid").unwrap().kind, RouteKind::Other);
        assert_eq!(parse("x\t1\t"), None);
    }
}
