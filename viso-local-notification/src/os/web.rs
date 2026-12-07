//! The Web: the browser's Notification API and its permission.
//!
//! Browsers show the permission prompt only while the page has transient
//! user activation, so a request belongs in the handler of the click or
//! key that asked for it. Browsers that show notifications only from a
//! service worker (Chrome on Android) answer
//! [`ServiceError::Unsupported`].
//!
//! The page's notifications have no buttons (only a service worker's
//! have): their actions are not shown. A click opens the notification,
//! which closes it, the browser bringing the page forward; a close the
//! user or the browser makes is a dismissal. One the app withdrew or
//! replaced tells nothing more.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use viso_common::{Reply, ServiceError, ServiceResult, reply};
use wasm_bindgen::closure::Closure;
use wasm_bindgen::{JsCast, JsValue};
use wasm_bindgen_futures::{JsFuture, spawn_local};
use web_sys::{DomException, Event, NotificationOptions, NotificationPermission};

use crate::feed::SYSTEM;
use crate::{Notification, PermissionState, Response};

/// The notifications on screen, one per id, kept to withdraw them.
type Shown = Rc<RefCell<HashMap<String, web_sys::Notification>>>;

pub(crate) struct System {
    shown: Shown,
    /// The handlers of every notification shown, which live as long as the
    /// notifier.
    clicked: Closure<dyn FnMut(Event)>,
    closed: Closure<dyn FnMut(Event)>,
}

impl System {
    pub(crate) fn new(_app: &str) -> Self {
        let shown = Shown::default();
        let on_click = shown.clone();
        let clicked = Closure::<dyn FnMut(Event)>::new(move |event: Event| {
            if let Some((id, notification)) = take(&on_click, &event) {
                // Opening takes it away, as elsewhere, and brings the page
                // forward.
                notification.close();
                if let Some(window) = web_sys::window() {
                    let _ = window.focus();
                }
                SYSTEM.deliver(Response::Opened { id });
            }
        });
        let on_close = shown.clone();
        let closed = Closure::<dyn FnMut(Event)>::new(move |event: Event| {
            if let Some((id, _)) = take(&on_close, &event) {
                SYSTEM.deliver(Response::Dismissed { id });
            }
        });
        Self {
            shown,
            clicked,
            closed,
        }
    }

    pub(crate) fn notify(&self, notification: Notification) -> Reply<()> {
        if !available() {
            return Reply::err(ServiceError::Unsupported);
        }
        if web_sys::Notification::permission() != NotificationPermission::Granted {
            return Reply::err(ServiceError::Denied);
        }
        let options = NotificationOptions::new();
        options.set_body(&notification.body);
        // The browser replaces a notification of the same tag.
        options.set_tag(&notification.id);
        if notification.urgent {
            options.set_require_interaction(true);
        }
        match web_sys::Notification::new_with_options(&notification.title, &options) {
            Ok(shown) => {
                shown.set_onclick(Some(self.clicked.as_ref().unchecked_ref()));
                shown.set_onclose(Some(self.closed.as_ref().unchecked_ref()));
                let replaced = self.shown.borrow_mut().insert(notification.id, shown);
                if let Some(replaced) = replaced {
                    unhandled(&replaced);
                }
                Reply::ready(Ok(()))
            }
            Err(error) if error.is_instance_of::<js_sys::TypeError>() => {
                Reply::err(ServiceError::Unsupported)
            }
            Err(error) => Reply::err(failure(error)),
        }
    }

    pub(crate) fn withdraw(&self, id: &str) {
        let shown = self.shown.borrow_mut().remove(id);
        if let Some(shown) = shown {
            unhandled(&shown);
            shown.close();
        }
    }

    pub(crate) fn permission(&self) -> Reply<PermissionState> {
        Reply::ready(state())
    }

    pub(crate) fn request_permission(&self) -> Reply<PermissionState> {
        match state() {
            Ok(PermissionState::Prompt) => {}
            settled => return Reply::ready(settled),
        }
        let promise = match web_sys::Notification::request_permission() {
            Ok(promise) => promise,
            Err(error) => return Reply::err(failure(error)),
        };
        let (completer, reply) = reply();
        spawn_local(async move {
            let result = JsFuture::from(promise).await.map_err(failure);
            completer.complete(result.map(|answer| match answer.as_string().as_deref() {
                Some("granted") => PermissionState::Granted,
                Some("denied") => PermissionState::Denied,
                // Dismissed: still undecided.
                _ => PermissionState::Prompt,
            }));
        });
        reply
    }
}

impl Drop for System {
    fn drop(&mut self) {
        // The handlers go with the notifier: nothing may call them after.
        for shown in self.shown.borrow().values() {
            unhandled(shown);
        }
    }
}

/// The notification an event came from, taken off the screen's list with
/// its handlers, if it is the one shown under its id.
fn take(shown: &Shown, event: &Event) -> Option<(String, web_sys::Notification)> {
    let notification: web_sys::Notification = event.target()?.dyn_into().ok()?;
    let id = notification.tag()?;
    let mut shown = shown.borrow_mut();
    let current = shown.get(&id)?;
    if AsRef::<JsValue>::as_ref(current) != AsRef::<JsValue>::as_ref(&notification) {
        return None;
    }
    shown.remove(&id);
    unhandled(&notification);
    Some((id, notification))
}

/// Leave the notification without the notifier's handlers.
fn unhandled(notification: &web_sys::Notification) {
    notification.set_onclick(None);
    notification.set_onclose(None);
}

/// Whether the page has the Notification API at all.
fn available() -> bool {
    js_sys::Reflect::has(&js_sys::global(), &JsValue::from_str("Notification")).unwrap_or(false)
}

fn state() -> ServiceResult<PermissionState> {
    if !available() {
        return Err(ServiceError::Unsupported);
    }
    Ok(match web_sys::Notification::permission() {
        NotificationPermission::Granted => PermissionState::Granted,
        NotificationPermission::Denied => PermissionState::Denied,
        _ => PermissionState::Prompt,
    })
}

/// The service error a rejected browser call stands for.
fn failure(error: JsValue) -> ServiceError {
    if let Some(exception) = error.dyn_ref::<DomException>() {
        return match exception.name().as_str() {
            "AbortError" => ServiceError::Cancelled,
            "NotAllowedError" | "SecurityError" => ServiceError::Denied,
            "NotSupportedError" => ServiceError::Unsupported,
            _ => ServiceError::Failed(exception.message()),
        };
    }
    if let Some(error) = error.dyn_ref::<js_sys::Error>() {
        return ServiceError::Failed(error.message().into());
    }
    ServiceError::Failed(error.as_string().unwrap_or_else(|| format!("{error:?}")))
}
