//! The web: `fetch`, the body read from the response's stream a chunk at a
//! time, the next asked for only while the app keeps up, so a body it reads
//! slower holds the download back as the browser's stream does.
//!
//! The browser keeps what it keeps: it follows redirects itself, as far as
//! it allows, so a request allowed none fails at one, which the page cannot
//! see; it sends the page's own cookies, answers across origins as CORS
//! lets it, shows only the headers it exposes, and tells an upload's
//! progress only at its end. A page has no files to name, so a body of one
//! is not sent.
//!
//! A WebSocket is the browser's own.

mod socket;

use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::task::{Poll, Waker};

use js_sys::{Array, Object, Promise, Reflect, Uint8Array};
use wasm_bindgen::JsCast;
use wasm_bindgen::prelude::*;
use wasm_bindgen_futures::{JsFuture, spawn_local};

use crate::{Channel, Error, Exchange, Headers, Request, Transport};

#[wasm_bindgen]
extern "C" {
    #[wasm_bindgen(js_name = fetch)]
    fn fetch(url: &str, init: &Object) -> Promise;

    type AbortController;
    #[wasm_bindgen(constructor)]
    fn new() -> AbortController;
    #[wasm_bindgen(method, getter)]
    fn signal(this: &AbortController) -> JsValue;
    #[wasm_bindgen(method)]
    fn abort(this: &AbortController);

    type Response;
    #[wasm_bindgen(method, getter)]
    fn status(this: &Response) -> u16;
    #[wasm_bindgen(method, getter)]
    fn url(this: &Response) -> String;
    #[wasm_bindgen(method, getter = type)]
    fn kind(this: &Response) -> String;
    #[wasm_bindgen(method, getter)]
    fn headers(this: &Response) -> JsValue;
    #[wasm_bindgen(method, getter)]
    fn body(this: &Response) -> Option<ReadableStream>;

    type ReadableStream;
    #[wasm_bindgen(method, js_name = getReader)]
    fn reader(this: &ReadableStream) -> Reader;

    type Reader;
    #[wasm_bindgen(method)]
    fn read(this: &Reader) -> Promise;
}

thread_local! {
    /// Each running request's controller, by key: the page's objects stay
    /// on its thread, and what stops a request names it by its key alone.
    static CONTROLLERS: RefCell<HashMap<u64, AbortController>> = RefCell::default();
}

/// Stops the request under `key`, where it still runs.
fn stop(key: u64) {
    if let Some(controller) = CONTROLLERS.with_borrow_mut(|c| c.remove(&key)) {
        controller.abort();
    }
}

/// Whether the reader goes on: held while the app reads slower, opened for
/// good once the request is given up.
#[derive(Default)]
struct Gate {
    held: bool,
    given_up: bool,
    waker: Option<Waker>,
}

fn gate(gate: &Mutex<Gate>) -> MutexGuard<'_, Gate> {
    gate.lock().unwrap_or_else(|e| e.into_inner())
}

/// Opens `gate` (`true`) or holds it (`false`), waking a reader waiting.
fn flow(at: &Mutex<Gate>, go: bool, given_up: bool) {
    let waker = {
        let mut gate = gate(at);
        gate.held = !go;
        gate.given_up |= given_up;
        if go { gate.waker.take() } else { None }
    };
    if let Some(waker) = waker {
        waker.wake();
    }
}

/// Waits while `gate` holds the reading back.
async fn let_through(at: &Mutex<Gate>) {
    std::future::poll_fn(|cx| {
        let mut gate = gate(at);
        if gate.held && !gate.given_up {
            gate.waker = Some(cx.waker().clone());
            Poll::Pending
        } else {
            Poll::Ready(())
        }
    })
    .await
}

/// Sets `key` of `object` to `value`.
fn set(object: &Object, key: &str, value: &JsValue) {
    // An object of the page's own takes any key.
    let _ = Reflect::set(object, &JsValue::from_str(key), value);
}

/// What a rejected `fetch` or read means.
fn failure(error: JsValue) -> Error {
    let field = |name: &str| {
        Reflect::get(&error, &JsValue::from_str(name))
            .ok()
            .and_then(|v| v.as_string())
            .unwrap_or_default()
    };
    let offline = Reflect::get(&js_sys::global(), &JsValue::from_str("navigator"))
        .and_then(|navigator| Reflect::get(&navigator, &JsValue::from_str("onLine")))
        .is_ok_and(|online| online == JsValue::FALSE);
    match field("name").as_str() {
        "AbortError" => Error::Cancelled,
        _ if offline => Error::Offline,
        // A network error, or an answer CORS keeps from the page.
        "TypeError" => Error::Connect(field("message")),
        _ => Error::Platform(
            error
                .as_string()
                .unwrap_or_else(|| format!("{} {}", field("name"), field("message"))),
        ),
    }
}

/// Sends the request `init` describes and hands its response over.
async fn run(
    url: &str,
    init: &Object,
    exchange: &Exchange,
    at: &Mutex<Gate>,
    total: u64,
) -> Result<(), Error> {
    let response: Response = JsFuture::from(fetch(url, init))
        .await
        .map_err(failure)?
        .unchecked_into();
    if response.kind() == "opaqueredirect" {
        return Err(Error::Platform(
            "a redirect, where the request allowed none; the page cannot see where".into(),
        ));
    }
    if total > 0 {
        exchange.sent(total, Some(total));
    }
    let mut headers = Headers::new();
    if let Ok(Some(fields)) = js_sys::try_iter(&response.headers()) {
        for field in fields.flatten() {
            let field: Array = field.unchecked_into();
            if let (Some(name), Some(value)) = (field.get(0).as_string(), field.get(1).as_string())
            {
                headers.append(name, value);
            }
        }
    }
    exchange.respond(response.status(), headers, response.url());
    let Some(body) = response.body() else {
        return Ok(());
    };
    let reader = body.reader();
    loop {
        let_through(at).await;
        if exchange.is_done() {
            return Ok(());
        }
        let read = JsFuture::from(reader.read()).await.map_err(failure)?;
        let done = Reflect::get(&read, &JsValue::from_str("done")).map_or(true, |d| d.is_truthy());
        if done {
            return Ok(());
        }
        let chunk: Uint8Array = Reflect::get(&read, &JsValue::from_str("value"))
            .map_err(failure)?
            .unchecked_into();
        exchange.receive(chunk.to_vec());
    }
}

struct Fetch;

impl Transport for Fetch {
    fn start(&self, request: &Request, exchange: Arc<Exchange>) {
        static NEXT_KEY: AtomicU64 = AtomicU64::new(1);
        let key = NEXT_KEY.fetch_add(1, Ordering::Relaxed);
        let init = Object::new();
        set(&init, "method", &JsValue::from_str(request.method.as_str()));
        let headers: Array = request
            .headers
            .iter()
            .map(|(name, value)| Array::of2(&JsValue::from_str(name), &JsValue::from_str(value)))
            .collect();
        set(&init, "headers", &headers);
        if request.body.has_file() {
            return exchange.fail(Error::Unsupported);
        }
        if !request.body.is_empty() {
            // Parts of bytes alone, joined.
            match request.body.to_vec() {
                Ok(bytes) => set(&init, "body", &Uint8Array::from(&bytes[..])),
                Err(error) => return exchange.fail(Error::Body(error.to_string())),
            }
        }
        let redirect = if request.redirects == 0 {
            "manual"
        } else {
            "follow"
        };
        set(&init, "redirect", &JsValue::from_str(redirect));
        let controller = AbortController::new();
        set(&init, "signal", &controller.signal());
        CONTROLLERS.with_borrow_mut(|c| c.insert(key, controller));
        let at = Arc::new(Mutex::new(Gate::default()));
        exchange.on_flow({
            let at = at.clone();
            move |go| flow(&at, go, false)
        });
        exchange.on_abort({
            let at = at.clone();
            move || {
                stop(key);
                flow(&at, true, true);
            }
        });
        let url = request.url.clone();
        let total = request.body.len();
        spawn_local(async move {
            let result = run(&url, &init, &exchange, &at, total).await;
            CONTROLLERS.with_borrow_mut(|c| c.remove(&key));
            match result {
                Ok(()) => exchange.finish(),
                Err(error) => exchange.fail(error),
            }
        });
    }

    fn connect(&self, request: &Request, protocols: &[String], channel: Arc<Channel>) {
        socket::connect(request, protocols, channel);
    }
}

pub(crate) fn transport() -> Arc<dyn Transport> {
    Arc::new(Fetch)
}
