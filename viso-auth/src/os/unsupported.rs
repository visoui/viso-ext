//! A platform without biometrics, or a Linux build without the system bus
//! (`desktop` off): nothing can verify the user.

use viso_common::{Reply, ServiceError};

use crate::{Availability, Prompt};

pub(crate) struct System;

impl System {
    pub(crate) fn new() -> Self {
        Self
    }

    pub(crate) fn availability(&self) -> Reply<Availability> {
        Reply::ready(Ok(Availability::none()))
    }

    pub(crate) fn authenticate(&self, _prompt: &Prompt) -> Reply<()> {
        Reply::err(ServiceError::Unsupported)
    }

    pub(crate) fn cancel(&self) {}
}
