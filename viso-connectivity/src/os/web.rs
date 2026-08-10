//! The web: `navigator.onLine`, the kind of link from the Network Information
//! API where the browser has it (`navigator.connection.type`, Chromium), and
//! the window's `online` / `offline` events with the connection's `change`.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;

use wasm_bindgen::JsCast;
use wasm_bindgen::prelude::Closure;

use crate::{ConnectivityType, Error, Result, Subscription, WatchCallback};

pub(crate) fn check() -> Result<Vec<ConnectivityType>> {
    let window = web_sys::window().ok_or(Error::Unsupported)?;
    Ok(types(&window))
}

fn types(window: &web_sys::Window) -> Vec<ConnectivityType> {
    let navigator = window.navigator();
    if !navigator.on_line() {
        return vec![ConnectivityType::None];
    }
    let kind = connection(&navigator)
        .and_then(|c| js_sys::Reflect::get(&c, &"type".into()).ok())
        .and_then(|t| t.as_string());
    vec![match kind.as_deref() {
        Some("wifi") | Some("wimax") => ConnectivityType::Wifi,
        Some("ethernet") => ConnectivityType::Ethernet,
        Some("cellular") => ConnectivityType::Mobile,
        Some("bluetooth") => ConnectivityType::Bluetooth,
        Some("none") => ConnectivityType::None,
        _ => ConnectivityType::Other,
    }]
}

/// `navigator.connection`, where the browser has it.
fn connection(navigator: &web_sys::Navigator) -> Option<web_sys::EventTarget> {
    let c = js_sys::Reflect::get(navigator, &"connection".into()).ok()?;
    if c.is_undefined() || c.is_null() {
        return None;
    }
    c.dyn_into().ok()
}

/// A live watch: the listener and the targets it is added to.
struct Listening {
    listener: Closure<dyn FnMut()>,
    targets: Vec<(web_sys::EventTarget, &'static str)>,
}

thread_local! {
    static WATCHES: RefCell<HashMap<u64, Listening>> = RefCell::new(HashMap::new());
    static NEXT: Cell<u64> = const { Cell::new(0) };
}

pub(crate) fn watch(mut on_change: WatchCallback) -> Result<Subscription> {
    let window = web_sys::window().ok_or(Error::Unsupported)?;
    let mut last = types(&window);
    let at = window.clone();
    let listener = Closure::<dyn FnMut()>::new(move || {
        let now = types(&at);
        if now != last {
            last = now.clone();
            on_change(now);
        }
    });
    let mut targets: Vec<(web_sys::EventTarget, &'static str)> = vec![
        (window.clone().into(), "online"),
        (window.clone().into(), "offline"),
    ];
    if let Some(c) = connection(&window.navigator()) {
        targets.push((c, "change"));
    }
    for (target, event) in &targets {
        target
            .add_event_listener_with_callback(event, listener.as_ref().unchecked_ref())
            .map_err(|_| Error::Unsupported)?;
    }
    let id = NEXT.with(|n| {
        let id = n.get();
        n.set(id + 1);
        id
    });
    WATCHES.with(|w| w.borrow_mut().insert(id, Listening { listener, targets }));
    Ok(Subscription::new(move || {
        let Some(watch) = WATCHES.with(|w| w.borrow_mut().remove(&id)) else {
            return;
        };
        for (target, event) in &watch.targets {
            let _ = target.remove_event_listener_with_callback(
                event,
                watch.listener.as_ref().unchecked_ref(),
            );
        }
    }))
}
