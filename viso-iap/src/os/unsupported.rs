//! A platform with no store for the app: Windows, whose Microsoft Store
//! sells only to a packaged app with an identity registered in the Partner
//! Center, Linux, the BSDs, the web, watchOS and visionOS.

use viso_common::{Reply, ServiceError};

use crate::{Options, Outcome, Product, Status, Transaction};

pub(crate) struct System;

impl System {
    pub(crate) fn new() -> Self {
        Self
    }

    pub(crate) fn products(&self, _ids: Vec<String>) -> Reply<Vec<Product>> {
        Reply::err(ServiceError::Unsupported)
    }

    pub(crate) fn purchase(&self, _product: String, _options: Options) -> Reply<Outcome> {
        Reply::err(ServiceError::Unsupported)
    }

    pub(crate) fn finish(&self, _transaction: &Transaction, _consume: bool) -> Reply<()> {
        Reply::err(ServiceError::Unsupported)
    }

    pub(crate) fn listen(&self) {}

    pub(crate) fn entitlements(&self) -> Reply<Vec<Transaction>> {
        Reply::err(ServiceError::Unsupported)
    }

    pub(crate) fn restore(&self) -> Reply<Vec<Transaction>> {
        Reply::err(ServiceError::Unsupported)
    }

    pub(crate) fn subscriptions(&self, _ids: Vec<String>) -> Reply<Vec<Status>> {
        Reply::err(ServiceError::Unsupported)
    }
}
