//! A platform without a network stack the crate drives yet: every request
//! fails with [`Error::Unsupported`].

use std::sync::Arc;

use crate::{Error, Exchange, Request, Transport};

struct Unsupported;

impl Transport for Unsupported {
    fn start(&self, _request: &Request, exchange: Arc<Exchange>) {
        exchange.fail(Error::Unsupported);
    }
}

pub(crate) fn transport() -> Arc<dyn Transport> {
    Arc::new(Unsupported)
}
