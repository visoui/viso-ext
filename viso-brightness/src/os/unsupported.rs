//! A platform without a screen this crate reaches: every call answers
//! `Unsupported`.

use viso_common::{Reply, ServiceError};

use crate::watch::{self, Watch};

pub(crate) fn system() -> Reply<f32> {
    Reply::err(ServiceError::Unsupported)
}

pub(crate) fn set_system(_level: f32) -> Reply<()> {
    Reply::err(ServiceError::Unsupported)
}

pub(crate) fn application() -> Reply<f32> {
    Reply::err(ServiceError::Unsupported)
}

pub(crate) fn set_application(_level: f32) -> Reply<()> {
    Reply::err(ServiceError::Unsupported)
}

pub(crate) fn reset_application() -> Reply<()> {
    Reply::err(ServiceError::Unsupported)
}

pub(crate) fn watch_system() -> Watch {
    watch::ended(ServiceError::Unsupported)
}

pub(crate) fn keep_awake(_on: bool) -> Reply<()> {
    Reply::err(ServiceError::Unsupported)
}
