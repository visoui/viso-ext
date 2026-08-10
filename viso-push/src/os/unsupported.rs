//! A platform with no push service for the app: Windows, whose WNS needs a
//! packaged app (MSIX) with an identity registered in the Partner Center,
//! Linux and the BSDs.

use viso_common::{Reply, ServiceError};

use crate::Config;

pub(crate) struct System;

impl System {
    pub(crate) fn new() -> Self {
        Self
    }

    pub(crate) fn register(&self, _config: &Config) -> Reply<String> {
        Reply::err(ServiceError::Unsupported)
    }

    pub(crate) fn unregister(&self) -> Reply<()> {
        Reply::err(ServiceError::Unsupported)
    }

    pub(crate) fn listen(&self) {}
}
