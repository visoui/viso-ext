//! The requests waiting for the store's half of the crate to answer, by
//! the id it answers with.

use std::collections::HashMap;
use std::sync::{Mutex, MutexGuard};

use serde_json::Value;
use viso_common::{Reply, ServiceError, reply};

use crate::wire;

/// What answers a request: the kind of answer and its text.
type Answer = Box<dyn FnOnce(i32, &str) + Send>;

static WAITING: Mutex<Option<(u64, HashMap<u64, Answer>)>> = Mutex::new(None);

fn waiting() -> MutexGuard<'static, Option<(u64, HashMap<u64, Answer>)>> {
    WAITING.lock().unwrap_or_else(|e| e.into_inner())
}

/// A request answered with what `read` reads of the store's JSON: its id,
/// to hand the store's half, and its reply.
pub(crate) fn request<T: Send + 'static>(read: fn(&Value) -> Option<T>) -> (u64, Reply<T>) {
    let (completer, reply) = reply();
    let id = keep(Box::new(move |kind, text| {
        completer.complete(wire::answer(kind, text, read));
    }));
    (id, reply)
}

/// A request answered with nothing but whether it succeeded.
pub(crate) fn done() -> (u64, Reply<()>) {
    request(|_| Some(()))
}

fn keep(answer: Answer) -> u64 {
    let mut waiting = waiting();
    let (next, requests) = waiting.get_or_insert_with(|| (0, HashMap::new()));
    *next += 1;
    requests.insert(*next, answer);
    *next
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

/// Fails the request `id`, which never reached the store's half.
pub(crate) fn fail(id: u64, error: &ServiceError) {
    let (kind, text) = match error {
        ServiceError::Unsupported => (wire::UNSUPPORTED, String::new()),
        ServiceError::Cancelled => (wire::CANCELLED, String::new()),
        ServiceError::Denied => (wire::DENIED, String::new()),
        ServiceError::Failed(why) => (-1, why.clone()),
        other => (-1, other.to_string()),
    };
    answer(id, kind, &text);
}
