//! No screen capture here.

use crate::{
    Capture, CaptureOptions, CaptureSource, OnFrame, PermissionState, Reply, ServiceError,
    ServiceResult,
};

pub(crate) fn sources() -> Reply<Vec<CaptureSource>> {
    Reply::err(ServiceError::Unsupported)
}

pub(crate) fn start(_: &CaptureSource, _: CaptureOptions, _: OnFrame) -> ServiceResult<Capture> {
    Err(ServiceError::Unsupported)
}

pub(crate) fn permission() -> PermissionState {
    PermissionState::Denied
}

pub(crate) fn request_permission() -> Reply<PermissionState> {
    Reply::err(ServiceError::Unsupported)
}
