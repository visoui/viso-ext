//! Platforms without a print system the crate reaches.

use viso_common::Completer;

use crate::{PrintJob, ServiceError};

pub(crate) fn is_supported() -> bool {
    false
}

pub(crate) fn print(_job: PrintJob, done: Completer<()>) {
    done.complete(Err(ServiceError::Unsupported));
}
