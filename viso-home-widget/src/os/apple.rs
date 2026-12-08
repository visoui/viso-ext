//! iOS: WidgetKit and ActivityKit, through the crate's Swift
//! (`apple/App.swift`), which `build.rs` compiles into the app; the widget
//! itself is the `VisoWidget` extension the app carries.
//!
//! Each call names an operation and its JSON (see `src/wire.rs`); the Swift
//! answers through `viso_home_widget_answer`, from whichever thread the
//! system finishes on.

use std::ffi::{CStr, CString, c_char};

use serde_json::Value;
use viso_common::{Reply, ServiceError};

use super::requests::{self, request};

unsafe extern "C" {
    fn viso_home_widget_call(request: u64, op: *const c_char, json: *const c_char);
}

#[derive(Clone)]
pub(crate) struct System;

impl System {
    pub(crate) fn shared() -> Self {
        System
    }

    pub(crate) fn call<T: Send + 'static>(
        &self,
        op: &str,
        json: Value,
        read: fn(&Value) -> Option<T>,
    ) -> Reply<T> {
        // JSON escapes every NUL, and an operation is a name.
        let (Ok(op), Ok(json)) = (CString::new(op), CString::new(json.to_string())) else {
            return Reply::err(ServiceError::Failed("a NUL in the call".into()));
        };
        let (id, reply) = request(read);
        // SAFETY: both strings are NUL-terminated and outlive the call,
        // which copies what it keeps.
        unsafe { viso_home_widget_call(id, op.as_ptr(), json.as_ptr()) };
        reply
    }
}

/// The Swift's answer to the request `request`: a kind and its text.
///
/// # Safety
///
/// `text` is a NUL-terminated string, read before the call returns.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn viso_home_widget_answer(request: u64, kind: i32, text: *const c_char) {
    let text = if text.is_null() {
        String::new()
    } else {
        // SAFETY: the caller's contract.
        unsafe { CStr::from_ptr(text) }
            .to_string_lossy()
            .into_owned()
    };
    requests::answer(request, kind, &text);
}
