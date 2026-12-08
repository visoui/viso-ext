//! The requests waiting for the system's half (Swift or Java) to answer,
//! by the id it answers with.

use std::collections::HashMap;
use std::sync::{Mutex, MutexGuard};

use serde_json::Value;
use viso_common::{Reply, reply};

use crate::wire;

/// What answers a request: the kind of answer and its text.
type Answer = Box<dyn FnOnce(i32, &str) + Send>;

static WAITING: Mutex<Option<(u64, HashMap<u64, Answer>)>> = Mutex::new(None);

fn waiting() -> MutexGuard<'static, Option<(u64, HashMap<u64, Answer>)>> {
    WAITING.lock().unwrap_or_else(|e| e.into_inner())
}

/// A request answered with what `read` reads of the Java half's JSON: its
/// id, to hand the Java half, and its reply.
pub(crate) fn request<T: Send + 'static>(read: fn(&Value) -> Option<T>) -> (u64, Reply<T>) {
    let (completer, reply) = reply();
    let mut waiting = waiting();
    let (next, requests) = waiting.get_or_insert_with(|| (0, HashMap::new()));
    *next += 1;
    requests.insert(
        *next,
        Box::new(move |kind, text| completer.complete(wire::answer(kind, text, read))),
    );
    (*next, reply)
}

/// Answers the request `id`, if it still waits.
pub(crate) fn answer(id: u64, kind: i32, text: &str) {
    let answer = waiting()
        .as_mut()
        .and_then(|(_, requests)| requests.remove(&id));
    if let Some(answer) = answer {
        answer(kind, text);
    }
}

/// Fails the request `id`, which never reached the Java half.
#[cfg(target_os = "android")]
pub(crate) fn fail(id: u64, error: &viso_common::ServiceError) {
    let (kind, text) = match error {
        viso_common::ServiceError::Unsupported => (wire::UNSUPPORTED, String::new()),
        viso_common::ServiceError::Denied => (wire::DENIED, String::new()),
        viso_common::ServiceError::Failed(why) => (wire::FAILED, why.clone()),
        other => (wire::FAILED, other.to_string()),
    };
    answer(id, kind, &text);
}
