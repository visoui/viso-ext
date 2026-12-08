//! Where the system keeps no calendars the app may reach: every call
//! answers unsupported.

use std::time::SystemTime;

use viso_common::{PermissionState, Reply, ServiceError};

use crate::{Calendar, Event, Filter, Kind, Reminder, Span};

#[derive(Clone)]
pub(crate) struct System;

impl System {
    pub(crate) fn shared() -> Self {
        System
    }

    /// No one is asked, and no calendar is reached.
    pub(crate) fn permission(&self, _kind: Kind) -> PermissionState {
        PermissionState::Denied
    }

    pub(crate) fn request_permission(&self, _kind: Kind) -> Reply<PermissionState> {
        Reply::ready(Ok(PermissionState::Denied))
    }

    pub(crate) fn calendars(&self, _kind: Kind) -> Reply<Vec<Calendar>> {
        Reply::err(ServiceError::Unsupported)
    }

    pub(crate) fn events(
        &self,
        _from: SystemTime,
        _to: SystemTime,
        _calendars: Vec<String>,
    ) -> Reply<Vec<Event>> {
        Reply::err(ServiceError::Unsupported)
    }

    pub(crate) fn save_event(&self, _event: Event, _span: Span) -> Reply<Event> {
        Reply::err(ServiceError::Unsupported)
    }

    pub(crate) fn remove_event(&self, _event: Event, _span: Span) -> Reply<()> {
        Reply::err(ServiceError::Unsupported)
    }

    pub(crate) fn reminders(
        &self,
        _filter: Filter,
        _calendars: Vec<String>,
    ) -> Reply<Vec<Reminder>> {
        Reply::err(ServiceError::Unsupported)
    }

    pub(crate) fn save_reminder(&self, _reminder: Reminder) -> Reply<Reminder> {
        Reply::err(ServiceError::Unsupported)
    }

    pub(crate) fn remove_reminder(&self, _reminder: Reminder) -> Reply<()> {
        Reply::err(ServiceError::Unsupported)
    }
}
