//! The Web: the browser's Notification API and its permission.
//!
//! Browsers show the permission prompt only while the page has transient
//! user activation, so a request belongs in the handler of the click or
//! key that asked for it. Browsers that show notifications only from a
//! service worker (Chrome on Android) answer
//! [`ServiceError::Unsupported`].

use std::cell::RefCell;
use std::collections::HashMap;

use viso_common::{Reply, ServiceError, ServiceResult, reply};
use wasm_bindgen::{JsCast, JsValue};
use wasm_bindgen_futures::{JsFuture, spawn_local};
use web_sys::{DomException, NotificationOptions, NotificationPermission};

use crate::{Notification, PermissionState};

#[derive(Default)]
pub(crate) struct System {
    /// The notifications on screen, one per id, kept to withdraw them.
    shown: RefCell<HashMap<String, web_sys::Notification>>,
}

impl System {
    pub(crate) fn new(_app: &str) -> Self {
        Self::default()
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
        match web_sys::Notification::new_with_options(&notification.title, &options) {
            Ok(shown) => {
                self.shown.borrow_mut().insert(notification.id, shown);
                Reply::ready(Ok(()))
            }
            Err(error) if error.is_instance_of::<js_sys::TypeError>() => {
                Reply::err(ServiceError::Unsupported)
            }
            Err(error) => Reply::err(failure(error)),
        }
    }

    pub(crate) fn withdraw(&self, id: &str) {
        if let Some(shown) = self.shown.borrow_mut().remove(id) {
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
