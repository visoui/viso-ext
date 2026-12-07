//! PushKit: the VoIP token the app's server pushes calls to, and the calls
//! it pushes, each under `viso_call` in the push's payload.

use std::sync::{Mutex, MutexGuard};

use dispatch2::DispatchQueue;
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, ProtocolObject};
use objc2::{AllocAnyThread, msg_send};
use objc2_foundation::{
    NSDictionary, NSJSONSerialization, NSJSONWritingOptions, NSNumber, NSSet, NSString,
};
use objc2_push_kit::{
    PKPushCredentials, PKPushPayload, PKPushRegistry, PKPushRegistryDelegate, PKPushTypeVoIP,
};
use viso_common::{Completer, Reply, reply};

use crate::ledger::SYSTEM;
use crate::{CallEvent, CallId, Handle, HandleKind, IncomingCall};

/// The token PushKit gave last, and the replies waiting for one.
struct Token {
    last: Option<String>,
    waiting: Vec<Completer<String>>,
}

static TOKEN: Mutex<Token> = Mutex::new(Token {
    last: None,
    waiting: Vec::new(),
});

fn token_state() -> MutexGuard<'static, Token> {
    TOKEN.lock().unwrap_or_else(|e| e.into_inner())
}

/// The registry of VoIP pushes, answering `delegate` on `queue`.
///
/// # Safety
///
/// The delegate outlives the registry, which holds it weakly.
pub(super) unsafe fn registry(
    delegate: &ProtocolObject<dyn PKPushRegistryDelegate>,
    queue: &DispatchQueue,
) -> Retained<PKPushRegistry> {
    // SAFETY: a registry made on its queue; the push type is a framework
    // constant; the caller keeps the delegate alive.
    unsafe {
        let registry = PKPushRegistry::initWithQueue(PKPushRegistry::alloc(), Some(queue));
        registry.setDelegate(Some(delegate));
        registry.setDesiredPushTypes(Some(&NSSet::from_slice(&[PKPushTypeVoIP])));
        registry
    }
}

/// The token, once PushKit gave one.
pub(super) fn token() -> Reply<String> {
    let mut state = token_state();
    if let Some(last) = &state.last {
        return Reply::ready(Ok(last.clone()));
    }
    let (completer, reply) = reply();
    state.waiting.push(completer);
    reply
}

/// PushKit gave a token: the replies waiting answered, the app told where
/// it changed.
pub(super) fn credentials(credentials: &PKPushCredentials) {
    // SAFETY: a plain read of the credentials PushKit handed over.
    let token = unsafe { credentials.token() }.to_vec();
    let hex = token.iter().fold(String::new(), |mut hex, byte| {
        hex.push_str(&format!("{byte:02x}"));
        hex
    });
    let (waiting, changed) = {
        let mut state = token_state();
        let changed = state.last.as_deref() != Some(hex.as_str());
        state.last = Some(hex.clone());
        (std::mem::take(&mut state.waiting), changed)
    };
    for completer in waiting {
        completer.complete(Ok(hex.clone()));
    }
    if changed {
        SYSTEM.deliver(CallEvent::PushToken(hex));
    }
}

/// The token is no longer valid: the next reply waits for a new one.
pub(super) fn invalidated() {
    token_state().last = None;
}

/// The call a push carries, where it reads as one, and the whole payload
/// as JSON.
pub(super) fn pushed(payload: &PKPushPayload) -> (Option<IncomingCall>, String) {
    // SAFETY: a plain read of the payload PushKit handed over.
    let dictionary = unsafe { payload.dictionaryPayload() };
    (call(&dictionary), json(&dictionary))
}

/// `{"viso_call": {"id", "handle", "kind", "name", "video"}}` as a call:
/// its id and handle are needed, the rest may be left out.
fn call(payload: &NSDictionary) -> Option<IncomingCall> {
    let call = entry(payload, "viso_call")?;
    let call = call.downcast_ref::<NSDictionary>()?;
    let id = CallId::parse(&text(&*entry(call, "id")?)?)?;
    let value = text(&*entry(call, "handle")?)?;
    let kind = entry(call, "kind")
        .and_then(|kind| text(&kind))
        .map_or(HandleKind::Generic, |kind| HandleKind::from_name(&kind));
    let name = entry(call, "name")
        .and_then(|name| text(&name))
        .filter(|name| !name.is_empty());
    let video = entry(call, "video").is_some_and(|video| flag(&video));
    Some(IncomingCall {
        id,
        handle: Handle { kind, value },
        name,
        video,
    })
}

/// The payload as JSON; an object of nothing where it does not write as
/// JSON.
fn json(payload: &NSDictionary) -> String {
    let object: &AnyObject = payload.as_ref();
    // SAFETY: the object is checked to be one JSON writes before it is
    // written, which otherwise raises.
    let data = unsafe {
        if !NSJSONSerialization::isValidJSONObject(object) {
            return "{}".to_owned();
        }
        NSJSONSerialization::dataWithJSONObject_options_error(object, NSJSONWritingOptions::empty())
    };
    data.map_or_else(
        |_| "{}".to_owned(),
        |data| String::from_utf8_lossy(&data.to_vec()).into_owned(),
    )
}

/// The object a dictionary holds under `key`.
fn entry(dictionary: &NSDictionary, key: &str) -> Option<Retained<AnyObject>> {
    let key = NSString::from_str(key);
    // SAFETY: a dictionary's object for a string key, or nil.
    unsafe { msg_send![dictionary, objectForKey: &*key] }
}

/// A string's text.
fn text(object: &AnyObject) -> Option<String> {
    object.downcast_ref::<NSString>().map(NSString::to_string)
}

/// A JSON boolean or number's truth, or a string's `true`.
fn flag(object: &AnyObject) -> bool {
    match (
        object.downcast_ref::<NSNumber>(),
        object.downcast_ref::<NSString>(),
    ) {
        (Some(number), _) => number.boolValue(),
        (None, Some(string)) => matches!(&*string.to_string(), "true" | "1"),
        (None, None) => false,
    }
}

#[cfg(test)]
mod tests {
    use objc2_foundation::{NSData, NSJSONReadingOptions};

    use super::*;

    /// The dictionary JSON `text` reads as, as a push's payload is.
    fn dictionary(text: &str) -> Retained<NSDictionary> {
        let data = NSData::with_bytes(text.as_bytes());
        let object = NSJSONSerialization::JSONObjectWithData_options_error(
            &data,
            NSJSONReadingOptions::empty(),
        )
        .unwrap();
        object.downcast::<NSDictionary>().unwrap()
    }

    #[test]
    fn a_push_carries_its_call_and_its_payload() {
        let payload = dictionary(
            r#"{"viso_call": {"id": "6BA7B810-9DAD-11D1-80B4-00C04FD430C8",
                "handle": "+15550100", "kind": "phone", "name": "Ada", "video": true},
                "room": "r1"}"#,
        );
        let call = call(&payload).unwrap();
        assert_eq!(call.id.as_str(), "6ba7b810-9dad-11d1-80b4-00c04fd430c8");
        assert_eq!(call.handle, Handle::phone("+15550100"));
        assert_eq!(call.name.as_deref(), Some("Ada"));
        assert!(call.video);
        let data = json(&payload);
        assert!(data.contains(r#""room":"r1""#), "{data}");
    }

    #[test]
    fn a_push_without_an_id_or_handle_carries_no_call() {
        let bare = dictionary(r#"{"viso_call": {"id": "6ba7b810-9dad-11d1-80b4-00c04fd430c8"}}"#);
        assert_eq!(call(&bare), None);
        let bad = dictionary(r#"{"viso_call": {"id": "x", "handle": "ada"}}"#);
        assert_eq!(call(&bad), None);
        assert_eq!(call(&dictionary("{}")), None);
        let plain = dictionary(
            r#"{"viso_call": {"id": "6ba7b810-9dad-11d1-80b4-00c04fd430c8", "handle": "ada"}}"#,
        );
        let plain = call(&plain).unwrap();
        assert_eq!(plain.handle, Handle::generic("ada"));
        assert_eq!(plain.name, None);
        assert!(!plain.video);
    }
}
