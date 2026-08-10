//! Targets without a location service: every call answers unsupported.

use std::time::Duration;

use viso_common::{PermissionState, Reply, ServiceError, ServiceResult};

use super::Settings;
use crate::watch::Sink;
use crate::{LocationAccuracy, LocationSettings, Position};

pub(crate) fn permission() -> Reply<PermissionState> {
    Reply::err(ServiceError::Unsupported)
}

pub(crate) fn request_permission() -> Reply<PermissionState> {
    Reply::err(ServiceError::Unsupported)
}

pub(crate) fn service_enabled() -> Reply<bool> {
    Reply::err(ServiceError::Unsupported)
}

pub(crate) fn current_position(_accuracy: LocationAccuracy, _timeout: Duration) -> Reply<Position> {
    Reply::err(ServiceError::Unsupported)
}

pub(crate) fn last_known_position() -> Reply<Option<Position>> {
    Reply::err(ServiceError::Unsupported)
}

pub(crate) fn watch(_settings: LocationSettings, sink: Sink) -> impl FnOnce() + Send + 'static {
    sink.end(ServiceError::Unsupported);
    || {}
}

pub(crate) fn open_settings(_settings: Settings) -> ServiceResult<()> {
    Err(ServiceError::Unsupported)
}
