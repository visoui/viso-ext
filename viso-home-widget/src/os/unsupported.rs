//! Systems without home-screen widgets: every call is unsupported.

use serde_json::Value;
use viso_common::{Reply, ServiceError};

#[derive(Clone)]
pub(crate) struct System;

impl System {
    pub(crate) fn shared() -> Self {
        System
    }

    pub(crate) fn call<T: Send + 'static>(
        &self,
        _op: &str,
        _json: Value,
        _read: fn(&Value) -> Option<T>,
    ) -> Reply<T> {
        Reply::err(ServiceError::Unsupported)
    }
}
