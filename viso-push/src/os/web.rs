//! The web: the Push API, on the page's service worker registration.
//!
//! Registering subscribes the registration's push manager with the
//! server's VAPID key (keeping a subscription made with the same key), and
//! answers the subscription as JSON. Pushes come to the worker, which runs
//! [`crate::SERVICE_WORKER`]: it posts each to the visible pages, or shows
//! its notification and, once opened, posts it to a page of the app. Each
//! page listens from its first `Push` on, and tells the worker so, which
//! hands it a message opened before the page could listen. An opened
//! message's link of the app's origin is where the page goes.

use std::cell::Cell;

use js_sys::{Function, JSON, Object, Reflect, Uint8Array};
use viso_common::{Reply, ServiceError, ServiceResult, reply};
use wasm_bindgen::closure::Closure;
use wasm_bindgen::{JsCast, JsValue};
use wasm_bindgen_futures::{JsFuture, spawn_local};
use web_sys::{
    MessageEvent, PushManager, PushSubscription, ServiceWorkerContainer, ServiceWorkerRegistration,
};

use crate::feed::SYSTEM;
use crate::{Config, Message};

thread_local! {
    /// Whether the page listens to its service worker.
    static LISTENING: Cell<bool> = const { Cell::new(false) };
}

pub(crate) struct System;

impl System {
    pub(crate) fn new() -> Self {
        listen();
        Self
    }

    pub(crate) fn register(&self, config: &Config) -> Reply<String> {
        let Some(key) = config.vapid_key.clone() else {
            return Reply::err(ServiceError::Failed(
                "Web Push needs the server's VAPID public key: give it with `Config::vapid_key`"
                    .into(),
            ));
        };
        let Some(bytes) = decode(&key) else {
            return Reply::err(ServiceError::Failed(
                "the VAPID public key is not base64url".into(),
            ));
        };
        let Some(container) = container() else {
            return Reply::err(ServiceError::Unsupported);
        };
        let (completer, reply) = reply();
        spawn_local(async move {
            completer.complete(subscribe(&container, &key, &bytes).await);
        });
        reply
    }

    pub(crate) fn unregister(&self) -> Reply<()> {
        let Some(container) = container() else {
            return Reply::err(ServiceError::Unsupported);
        };
        let (completer, reply) = reply();
        spawn_local(async move {
            let result = async {
                let manager = manager(&registration(&container).await?)?;
                if let Some(subscription) = current(&manager).await? {
                    let promise = subscription.unsubscribe().map_err(failure)?;
                    JsFuture::from(promise).await.map_err(failure)?;
                }
                Ok(())
            }
            .await;
            completer.complete(result);
        });
        reply
    }

    pub(crate) fn listen(&self) {
        listen();
    }
}

async fn subscribe(
    container: &ServiceWorkerContainer,
    key: &str,
    bytes: &[u8],
) -> ServiceResult<String> {
    let manager = manager(&registration(container).await?)?;
    if let Some(subscription) = current(&manager).await? {
        let same = subscription
            .options()
            .application_server_key()
            .ok()
            .flatten()
            .is_some_and(|k| Uint8Array::new(&k).to_vec() == bytes);
        if same {
            return json(&subscription);
        }
        // Made with another key: the browser keeps one subscription.
        let promise = subscription.unsubscribe().map_err(failure)?;
        JsFuture::from(promise).await.map_err(failure)?;
    }
    let options = Object::new();
    let _ = Reflect::set(&options, &"userVisibleOnly".into(), &JsValue::TRUE);
    let _ = Reflect::set(&options, &"applicationServerKey".into(), &key.into());
    let subscribe: Function = Reflect::get(&manager, &"subscribe".into())
        .ok()
        .and_then(|f| f.dyn_into().ok())
        .ok_or(ServiceError::Unsupported)?;
    let promise = subscribe
        .call1(&manager, &options)
        .map_err(failure)?
        .dyn_into::<js_sys::Promise>()
        .map_err(|_| ServiceError::Unsupported)?;
    let subscription: PushSubscription = JsFuture::from(promise)
        .await
        .map_err(failure)?
        .unchecked_into();
    json(&subscription)
}

/// A subscription as the JSON a server pushes to.
fn json(subscription: &PushSubscription) -> ServiceResult<String> {
    JSON::stringify(subscription)
        .ok()
        .and_then(|text| text.as_string())
        .ok_or_else(|| ServiceError::Failed("the subscription has no JSON".into()))
}

async fn current(manager: &PushManager) -> ServiceResult<Option<PushSubscription>> {
    let promise = manager.get_subscription().map_err(failure)?;
    let found = JsFuture::from(promise).await.map_err(failure)?;
    Ok(found.dyn_into().ok())
}

fn manager(registration: &ServiceWorkerRegistration) -> ServiceResult<PushManager> {
    Reflect::get(registration, &"pushManager".into())
        .ok()
        .filter(|m| m.is_object())
        .map(JsCast::unchecked_into)
        .ok_or(ServiceError::Unsupported)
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
             viso_push::SERVICE_WORKER (a Viso web bundle does)"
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

/// Listen for the messages the worker posts, once per page, and tell it.
fn listen() {
    if LISTENING.get() {
        return;
    }
    let Some(container) = container() else {
        return;
    };
    LISTENING.set(true);
    let listener = Closure::<dyn Fn(MessageEvent)>::new(received);
    let _ =
        container.add_event_listener_with_callback("message", listener.as_ref().unchecked_ref());
    // The page listens for as long as it lives.
    listener.forget();
    if let Some(start) = Reflect::get(&container, &"startMessages".into())
        .ok()
        .and_then(|f| f.dyn_into::<Function>().ok())
    {
        let _ = start.call0(&container);
    }
    if let Ok(ready) = container.ready() {
        spawn_local(async move {
            let Ok(registration) = JsFuture::from(ready).await else {
                return;
            };
            let registration: ServiceWorkerRegistration = registration.unchecked_into();
            if let Some(worker) = registration.active() {
                let message = Object::new();
                let _ = Reflect::set(&message, &"visoPushReady".into(), &JsValue::TRUE);
                let _ = worker.post_message(&message);
            }
        });
    }
}

/// A message the worker posted: `{ visoPush: { data, title, body, opened } }`.
fn received(event: MessageEvent) {
    let Some(push) = Reflect::get(&event.data(), &"visoPush".into())
        .ok()
        .filter(|p| p.is_object())
    else {
        return;
    };
    let field = |name: &str| {
        Reflect::get(&push, &name.into())
            .ok()
            .and_then(|v| v.as_string())
    };
    let mut message =
        Message::new().opened(Reflect::get(&push, &"opened".into()).is_ok_and(|o| o.is_truthy()));
    if let Some(data) = Reflect::get(&push, &"data".into())
        .ok()
        .and_then(|d| d.dyn_into::<Object>().ok())
    {
        for pair in Object::entries(&data).iter() {
            let pair = js_sys::Array::from(&pair);
            if let (Some(key), Some(value)) = (pair.get(0).as_string(), pair.get(1).as_string()) {
                message.insert(key, value);
            }
        }
    }
    message.set_title(field("title"));
    message.set_body(field("body"));
    let link = message
        .link()
        .filter(|_| message.is_opened())
        .map(str::to_owned);
    SYSTEM.deliver(message);
    if let Some(link) = link {
        follow(&link);
    }
}

/// Go to `link`, the link of a message the user opened, when it is a page
/// of the app's own origin other than this one: one that differs only in
/// its fragment reaches the app as a link it opens, any other loads.
fn follow(link: &str) {
    let Some(window) = web_sys::window() else {
        return;
    };
    let location = window.location();
    let (Ok(here), Ok(origin)) = (location.href(), location.origin()) else {
        return;
    };
    let Ok(url) = web_sys::Url::new_with_base(link, &here) else {
        return;
    };
    if url.origin() == origin && url.href() != here {
        let _ = location.assign(&url.href());
    }
}

/// A browser error as a service error.
fn failure(error: JsValue) -> ServiceError {
    let name = Reflect::get(&error, &"name".into())
        .ok()
        .and_then(|n| n.as_string())
        .unwrap_or_default();
    match name.as_str() {
        // Notifications refused.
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

/// The bytes of base64url text, padded or not.
fn decode(text: &str) -> Option<Vec<u8>> {
    let mut bytes = Vec::with_capacity(text.len() * 3 / 4);
    let (mut bits, mut count) = (0u32, 0u32);
    for c in text.trim_end_matches('=').bytes() {
        let value = match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'-' | b'+' => 62,
            b'_' | b'/' => 63,
            _ => return None,
        };
        bits = (bits << 6) | u32::from(value);
        count += 6;
        if count >= 8 {
            count -= 8;
            bytes.push((bits >> count) as u8);
            bits &= (1 << count) - 1;
        }
    }
    Some(bytes)
}
