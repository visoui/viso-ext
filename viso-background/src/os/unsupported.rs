//! A platform without a background scheduler for the app: Windows, whose
//! background tasks need a packaged app with the task declared in its
//! manifest, Linux and the BSDs.

use viso_common::{Reply, ServiceError};

use crate::Request;

pub(crate) struct System;

impl System {
    pub(crate) fn new() -> Self {
        Self
    }

    pub(crate) fn schedule(&self, _request: &Request) -> Reply<()> {
        Reply::err(ServiceError::Unsupported)
    }

    pub(crate) fn cancel(&self, _id: &str) {}

    pub(crate) fn cancel_all(&self) {}
}

pub(crate) fn registered(_id: &str) {}
