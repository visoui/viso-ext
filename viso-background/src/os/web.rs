//! The web: Background Sync for one-off tasks and Periodic Background Sync
//! for repeating ones, on the page's service worker registration.
//!
//! Each task is a sync tagged `viso-background:<id>`. When the browser
//! fires one, the worker (running [`crate::SERVICE_WORKER`]) asks the
//! app's open pages to run it, one at a time over a message port; the page
//! that has the task runs its handler and answers whether it succeeded. A
//! page listens once it makes a `Scheduler`, and then tells the worker,
//! which hands it the syncs that fired before. A one-off sync
//! cannot be withdrawn from the browser, so cancelling one marks it in
//! `localStorage` and the page skips it when it fires.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;

use js_sys::{Array, Function, Object, Promise, Reflect};
use viso_common::{Reply, ServiceError, ServiceResult, reply};
use wasm_bindgen::closure::Closure;
use wasm_bindgen::{JsCast, JsValue};
use wasm_bindgen_futures::{JsFuture, spawn_local};
use web_sys::{MessageEvent, MessagePort, ServiceWorkerContainer, ServiceWorkerRegistration};

use crate::{Request, Task, task};

/// The tag of every sync the crate registers.
const PREFIX: &str = "viso-background:";
/// The mark of a cancelled one-off, under the task's id.
const CANCELLED: &str = "viso-background.cancelled.";

thread_local! {
    /// Whether the page listens to its service worker.
    static LISTENING: Cell<bool> = const { Cell::new(false) };
    /// The ports of the runs under way, to answer the worker through.
    static PORTS: RefCell<HashMap<u64, MessagePort>> = RefCell::new(HashMap::new());
    static NEXT: Cell<u64> = const { Cell::new(0) };
}

pub(crate) struct System;

impl System {
    pub(crate) fn new() -> Self {
        listen();
        Self
    }

    pub(crate) fn schedule(&self, request: &Request) -> Reply<()> {
        let Some(container) = container() else {
            return Reply::err(ServiceError::Unsupported);
        };
        let tag = format!("{PREFIX}{}", request.id);
        let interval = request.interval;
        if interval.is_none() {
            // A cancel from now on applies to this request.
            mark(&request.id, false);
        }
        let (completer, reply) = reply();
        spawn_local(async move {
            let result = async {
                let registration = registration(&container).await?;
                if let Some(interval) = interval {
                    let periodic =
                        manager(&registration, "periodicSync").ok_or(ServiceError::Unsupported)?;
                    let options = Object::new();
                    set(
                        &options,
                        "minInterval",
                        &(interval.as_millis() as f64).into(),
                    );
                    call(&periodic, "register", &[tag.into(), options.into()]).await?;
                } else {
                    let sync = manager(&registration, "sync").ok_or(ServiceError::Unsupported)?;
                    // A one-off replaces the periodic sync of the same task.
                    if let Some(periodic) = manager(&registration, "periodicSync") {
                        let _ = call(&periodic, "unregister", &[tag.clone().into()]).await;
                    }
                    call(&sync, "register", &[tag.into()]).await?;
                }
                Ok(())
            }
            .await;
            completer.complete(result);
        });
        reply
    }

    pub(crate) fn cancel(&self, id: &str) {
        mark(id, true);
        let Some(container) = container() else {
            return;
        };
        let tag = format!("{PREFIX}{id}");
        spawn_local(async move {
            let Ok(registration) = registration(&container).await else {
                return;
            };
            if let Some(periodic) = manager(&registration, "periodicSync") {
                let _ = call(&periodic, "unregister", &[tag.into()]).await;
            }
        });
    }

    pub(crate) fn cancel_all(&self) {
        let Some(container) = container() else {
            return;
        };
        spawn_local(async move {
            let Ok(registration) = registration(&container).await else {
                return;
            };
            if let Some(sync) = manager(&registration, "sync") {
                for tag in tags(&sync).await {
                    mark(&tag, true);
                }
            }
            if let Some(periodic) = manager(&registration, "periodicSync") {
                for tag in tags(&periodic).await {
                    let _ = call(&periodic, "unregister", &[format!("{PREFIX}{tag}").into()]).await;
                }
            }
        });
    }
}

pub(crate) fn registered(_id: &str) {
    // `tasks!` registers while the module starts, when calling into the
    // page is not yet safe: the page listens once a `Scheduler` exists.
}

/// Listen for the worker's requests to run a task, once per page.
fn listen() {
    if LISTENING.get() {
        return;
    }
    let Some(container) = container() else {
        return;
    };
    LISTENING.set(true);
    let listener = Closure::<dyn Fn(MessageEvent)>::new(answer);
    let _ =
        container.add_event_listener_with_callback("message", listener.as_ref().unchecked_ref());
    // The page listens for as long as it lives.
    listener.forget();
    // Deliver the messages queued before the page listened.
    if let Some(start) = Reflect::get(&container, &"startMessages".into())
        .ok()
        .and_then(|f| f.dyn_into::<Function>().ok())
    {
        let _ = start.call0(&container);
    }
    // Tell the worker, which hands this page the syncs still waiting.
    if let Ok(ready) = container.ready() {
        spawn_local(async move {
            let Ok(registration) = JsFuture::from(ready).await else {
                return;
            };
            let registration: ServiceWorkerRegistration = registration.unchecked_into();
            if let Some(worker) = registration.active() {
                let message = Object::new();
                set(&message, "visoBackgroundReady", &JsValue::TRUE);
                let _ = worker.post_message(&message);
            }
        });
    }
}

/// Run the task the worker asks for and answer through its port: true or
/// false as the task completes, null when this page has no such task.
fn answer(event: MessageEvent) {
    let data = event.data();
    let Some(id) = Reflect::get(&data, &"visoBackground".into())
        .ok()
        .and_then(|id| id.as_string())
    else {
        return;
    };
    let Some(port) = event.ports().get(0).dyn_into::<MessagePort>().ok() else {
        return;
    };
    let periodic = Reflect::get(&data, &"periodic".into()).is_ok_and(|p| p.is_truthy());
    if !periodic && is_marked(&id) {
        // Cancelled: the sync is done with.
        mark(&id, false);
        let _ = port.post_message(&JsValue::TRUE);
        return;
    }
    if !task::is_registered(&id) {
        let _ = port.post_message(&JsValue::NULL);
        return;
    }
    let key = NEXT.replace(NEXT.get() + 1);
    PORTS.with_borrow_mut(|ports| ports.insert(key, port));
    let (run, _expiry) = Task::new(&id, move |success| {
        // On the page's thread; a task completed on another has no port.
        if let Some(port) = PORTS.with_borrow_mut(|ports| ports.remove(&key)) {
            let _ = port.post_message(&JsValue::from_bool(success));
        }
    });
    task::run(run);
}

fn container() -> Option<ServiceWorkerContainer> {
    let navigator = web_sys::window()?.navigator();
    // Absent outside a secure context.
    Reflect::get(&navigator, &"serviceWorker".into())
        .ok()
        .filter(|c| !c.is_undefined())?;
    Some(navigator.service_worker())
}

/// The page's service worker registration, once its worker is active: one
/// the page registered as it loaded may still be installing.
async fn registration(
    container: &ServiceWorkerContainer,
) -> ServiceResult<ServiceWorkerRegistration> {
    let found = JsFuture::from(container.get_registration())
        .await
        .map_err(failure)?;
    let found: ServiceWorkerRegistration = found.dyn_into().map_err(|_| {
        ServiceError::Failed(
            "the page has no service worker: register one that includes \
             viso_background::SERVICE_WORKER (a Viso web bundle does)"
                .into(),
        )
    })?;
    if found.active().is_some() {
        return Ok(found);
    }
    let ready = container.ready().map_err(failure)?;
    let active = JsFuture::from(ready).await.map_err(failure)?;
    Ok(active.unchecked_into())
}

/// The registration's `sync` or `periodicSync` manager, where the browser
/// has it.
fn manager(registration: &ServiceWorkerRegistration, name: &str) -> Option<JsValue> {
    Reflect::get(registration, &name.into())
        .ok()
        .filter(|m| m.is_object())
}

/// Call a manager's method returning a promise, and await it.
async fn call(target: &JsValue, method: &str, args: &[JsValue]) -> ServiceResult<JsValue> {
    let function: Function = Reflect::get(target, &method.into())
        .ok()
        .and_then(|f| f.dyn_into().ok())
        .ok_or(ServiceError::Unsupported)?;
    let args: Array = args.iter().collect();
    let promise: Promise = function
        .apply(target, &args)
        .map_err(failure)?
        .dyn_into()
        .map_err(|_| ServiceError::Unsupported)?;
    JsFuture::from(promise).await.map_err(failure)
}

/// The ids of a manager's pending syncs that are the crate's.
async fn tags(manager: &JsValue) -> Vec<String> {
    let Ok(tags) = call(manager, "getTags", &[]).await else {
        return Vec::new();
    };
    Array::from(&tags)
        .iter()
        .filter_map(|tag| tag.as_string())
        .filter_map(|tag| tag.strip_prefix(PREFIX).map(str::to_owned))
        .collect()
}

fn set(object: &Object, key: &str, value: &JsValue) {
    let _ = Reflect::set(object, &key.into(), value);
}

/// A browser error as a service error.
fn failure(error: JsValue) -> ServiceError {
    let name = Reflect::get(&error, &"name".into())
        .ok()
        .and_then(|n| n.as_string())
        .unwrap_or_default();
    match name.as_str() {
        // No permission for periodic syncs, or background sync turned off.
        "NotAllowedError" => ServiceError::Denied,
        "NotSupportedError" | "SecurityError" => ServiceError::Unsupported,
        _ => ServiceError::Failed(
            Reflect::get(&error, &"message".into())
                .ok()
                .and_then(|m| m.as_string())
                .filter(|m| !m.is_empty())
                .unwrap_or_else(|| format!("{error:?}")),
        ),
    }
}

fn storage() -> Option<web_sys::Storage> {
    web_sys::window()?.local_storage().ok().flatten()
}

/// Mark the one-off sync of `id` cancelled, or clear the mark.
fn mark(id: &str, cancelled: bool) {
    let Some(storage) = storage() else {
        return;
    };
    let key = format!("{CANCELLED}{id}");
    let _ = if cancelled {
        storage.set_item(&key, "1")
    } else {
        storage.remove_item(&key)
    };
}

fn is_marked(id: &str) -> bool {
    storage()
        .and_then(|s| s.get_item(&format!("{CANCELLED}{id}")).ok().flatten())
        .is_some()
}
