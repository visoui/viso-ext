//! Web: the page cannot read or set the screen's brightness, so the app's
//! level dims the page under a black layer, and the screen is kept awake by
//! a Screen Wake Lock.
//!
//! The layer is a fixed `<div>` over everything, which takes no input; at
//! `1.0` it is taken away. The browser lets a wake lock go whenever the page
//! is hidden, so one wanted is asked for again each time the page is shown.

use std::cell::{Cell, RefCell};

use js_sys::{Function, Promise, Reflect};
use viso_common::{Reply, ServiceError, ServiceResult, reply};
use wasm_bindgen::closure::Closure;
use wasm_bindgen::{JsCast, JsValue};
use wasm_bindgen_futures::{JsFuture, spawn_local};
use web_sys::HtmlElement;

use crate::watch::{self, Watch};

thread_local! {
    /// The dimming layer, while it is up.
    static LAYER: RefCell<Option<HtmlElement>> = const { RefCell::new(None) };
    /// The app's level, while it has one.
    static LEVEL: Cell<Option<f32>> = const { Cell::new(None) };
    /// Whether the app wants the screen awake.
    static AWAKE: Cell<bool> = const { Cell::new(false) };
    /// The wake lock held, if one is.
    static SENTINEL: RefCell<Option<JsValue>> = const { RefCell::new(None) };
    /// Whether the listener that asks again when the page is shown is in.
    static LISTENING: Cell<bool> = const { Cell::new(false) };
}

fn failed(error: JsValue) -> ServiceError {
    ServiceError::Failed(
        error
            .as_string()
            .or_else(|| js_sys::Error::from(error).message().as_string())
            .unwrap_or_else(|| "the browser refused".into()),
    )
}

pub(crate) fn system() -> Reply<f32> {
    Reply::err(ServiceError::Unsupported)
}

pub(crate) fn set_system(_level: f32) -> Reply<()> {
    Reply::err(ServiceError::Unsupported)
}

pub(crate) fn application() -> Reply<f32> {
    Reply::ready(Ok(LEVEL.with(Cell::get).unwrap_or(1.0)))
}

pub(crate) fn set_application(level: f32) -> Reply<()> {
    if level >= 1.0 {
        return reset_application();
    }
    Reply::ready(dim(level).map(|()| LEVEL.with(|kept| kept.set(Some(level)))))
}

pub(crate) fn reset_application() -> Reply<()> {
    LEVEL.with(|kept| kept.set(None));
    if let Some(layer) = LAYER.with(|layer| layer.borrow_mut().take()) {
        layer.remove();
    }
    Reply::ready(Ok(()))
}

pub(crate) fn watch_system() -> Watch {
    watch::ended(ServiceError::Unsupported)
}

/// Puts the layer up, if it is not, at the opacity that dims to `level`.
fn dim(level: f32) -> ServiceResult<()> {
    let document = web_sys::window()
        .and_then(|window| window.document())
        .ok_or(ServiceError::Unsupported)?;
    let layer = match LAYER.with(|layer| layer.borrow().clone()) {
        Some(layer) => layer,
        None => {
            let layer: HtmlElement = document
                .create_element("div")
                .map_err(failed)?
                .dyn_into()
                .map_err(|_| ServiceError::Unsupported)?;
            let style = layer.style();
            for (name, value) in [
                ("position", "fixed"),
                ("inset", "0"),
                ("background", "#000"),
                ("pointer-events", "none"),
                ("z-index", "2147483647"),
            ] {
                style.set_property(name, value).map_err(failed)?;
            }
            let parent: web_sys::Node = match document.body() {
                Some(body) => body.into(),
                None => document
                    .document_element()
                    .ok_or(ServiceError::Unsupported)?
                    .into(),
            };
            parent.append_child(&layer).map_err(failed)?;
            LAYER.with(|kept| *kept.borrow_mut() = Some(layer.clone()));
            layer
        }
    };
    layer
        .style()
        .set_property("opacity", &(1.0 - level).to_string())
        .map_err(failed)
}

pub(crate) fn keep_awake(on: bool) -> Reply<()> {
    AWAKE.with(|awake| awake.set(on));
    if !on {
        if let Some(sentinel) = SENTINEL.with(|kept| kept.borrow_mut().take()) {
            release(&sentinel);
        }
        return Reply::ready(Ok(()));
    }
    listen();
    if SENTINEL.with(|kept| kept.borrow().is_some()) {
        return Reply::ready(Ok(()));
    }
    let promise = match request() {
        Ok(promise) => promise,
        Err(error) => return Reply::err(error),
    };
    let (completer, reply) = reply();
    spawn_local(async move { completer.complete(held(promise).await) });
    reply
}

/// `navigator.wakeLock.request("screen")`; `Unsupported` in a browser
/// without the Screen Wake Lock API.
fn request() -> ServiceResult<Promise> {
    let navigator = web_sys::window()
        .ok_or(ServiceError::Unsupported)?
        .navigator();
    let lock = Reflect::get(&navigator, &"wakeLock".into()).map_err(failed)?;
    if lock.is_undefined() || lock.is_null() {
        return Err(ServiceError::Unsupported);
    }
    let ask: Function = Reflect::get(&lock, &"request".into())
        .map_err(failed)?
        .dyn_into()
        .map_err(|_| ServiceError::Unsupported)?;
    ask.call1(&lock, &"screen".into())
        .map_err(failed)?
        .dyn_into()
        .map_err(|_| ServiceError::Unsupported)
}

/// The wake lock `promise` resolves to, kept while the app wants it.
async fn held(promise: Promise) -> ServiceResult<()> {
    let sentinel = JsFuture::from(promise).await.map_err(|error| {
        let name = Reflect::get(&error, &"name".into())
            .ok()
            .and_then(|name| name.as_string());
        match name.as_deref() {
            Some("NotAllowedError") => ServiceError::Denied,
            _ => failed(error),
        }
    })?;
    if AWAKE.with(Cell::get) {
        if let Some(old) = SENTINEL.with(|kept| kept.borrow_mut().replace(sentinel)) {
            release(&old);
        }
    } else {
        // Let go while it was asked for.
        release(&sentinel);
    }
    Ok(())
}

fn release(sentinel: &JsValue) {
    if let Ok(release) = Reflect::get(sentinel, &"release".into())
        && let Ok(release) = release.dyn_into::<Function>()
    {
        let _ = release.call0(sentinel);
    }
}

/// Puts in, once, the listener that asks for the wake lock again when the
/// page is shown, the browser having let it go when it was hidden.
fn listen() {
    if LISTENING.with(|listening| listening.replace(true)) {
        return;
    }
    let Some(document) = web_sys::window().and_then(|window| window.document()) else {
        return;
    };
    let shown = document.clone();
    let on_change = Closure::<dyn FnMut()>::new(move || {
        if shown.hidden() {
            SENTINEL.with(|kept| kept.borrow_mut().take());
            return;
        }
        if AWAKE.with(Cell::get)
            && SENTINEL.with(|kept| kept.borrow().is_none())
            && let Ok(promise) = request()
        {
            spawn_local(async move {
                let _ = held(promise).await;
            });
        }
    });
    let _ = document
        .add_event_listener_with_callback("visibilitychange", on_change.as_ref().unchecked_ref());
    // The listener stays for the page's life.
    on_change.forget();
}
