//! A platform without notifications, or a Linux build without the session
//! bus (`desktop` off): nothing is shown. The BSDs and Linux never gate
//! notifications, so the permission stands granted there; elsewhere it is
//! unsupported too.

use viso_common::{Reply, ServiceError};

use crate::{Notification, PermissionState};

pub(crate) struct System;

impl System {
    pub(crate) fn new(_app: &str) -> Self {
        Self
    }

    pub(crate) fn notify(&self, _notification: Notification) -> Reply<()> {
        Reply::err(ServiceError::Unsupported)
    }

    pub(crate) fn withdraw(&self, _id: &str) {}

    pub(crate) fn permission(&self) -> Reply<PermissionState> {
        permission()
    }

    pub(crate) fn request_permission(&self) -> Reply<PermissionState> {
        permission()
    }
}

#[cfg(any(
    target_os = "linux",
    target_os = "freebsd",
    target_os = "openbsd",
    target_os = "netbsd",
    target_os = "dragonfly"
))]
fn permission() -> Reply<PermissionState> {
    super::ungated()
}

#[cfg(not(any(
    target_os = "linux",
    target_os = "freebsd",
    target_os = "openbsd",
    target_os = "netbsd",
    target_os = "dragonfly"
)))]
fn permission() -> Reply<PermissionState> {
    Reply::err(ServiceError::Unsupported)
}
