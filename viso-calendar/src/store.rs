//! The handle an app reads and writes the user's calendars through.

use std::time::SystemTime;

use viso_common::{PermissionState, Reply, ServiceError};

use crate::mock::Mock;
use crate::{Calendar, Event, Filter, Kind, Reminder, Span, When, os};

/// The user's calendars and reminders, as the system keeps them: EventKit
/// on Apple's systems, the calendar provider on Android.
///
/// Reading or writing needs the user's leave for each [`Kind`]: ask with
/// [`request_permission`](Self::request_permission), with the reason given
/// in `Viso.toml` (`[package.permissions] calendars`, `reminders`). Without
/// it a call fails with [`ServiceError::Denied`]; where the system keeps
/// no calendars (desktops but macOS, the web) with
/// [`ServiceError::Unsupported`]. Its replies may be awaited anywhere, or
/// taken without an executor through [`Reply::try_take`]; the work is done
/// off the calling thread.
#[derive(Clone)]
pub struct Store {
    backend: Backend,
}

#[derive(Clone)]
enum Backend {
    System(os::System),
    Mock(Mock),
}

impl Default for Store {
    fn default() -> Self {
        Self::new()
    }
}

impl std::fmt::Debug for Store {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let backend = match self.backend {
            Backend::System(_) => "system",
            Backend::Mock(_) => "mock",
        };
        f.debug_struct("Store").field("backend", &backend).finish()
    }
}

impl Store {
    /// The system's calendars. Make one and keep it: the first is slow to
    /// open on Apple's systems.
    pub fn new() -> Self {
        Self {
            backend: Backend::System(os::System::shared()),
        }
    }

    /// A store kept in memory by a [`Mock`], for tests.
    pub fn mock(mock: &Mock) -> Self {
        Self {
            backend: Backend::Mock(mock.clone()),
        }
    }

    /// Where the user's leave for `kind` stands, asking no one. EventKit's
    /// first answer in a process takes a moment: a view that only needs to
    /// know before it reads can ask [`request_permission`](Self::request_permission),
    /// which answers off the calling thread and asks no one once decided.
    pub fn permission(&self, kind: Kind) -> PermissionState {
        match &self.backend {
            Backend::System(system) => system.permission(kind),
            Backend::Mock(mock) => mock.permission(kind),
        }
    }

    /// Asks the user for leave to read and write `kind` while it is
    /// undecided, and answers where it stands then.
    pub fn request_permission(&self, kind: Kind) -> Reply<PermissionState> {
        match &self.backend {
            Backend::System(system) => system.request_permission(kind),
            Backend::Mock(mock) => mock.request_permission(kind),
        }
    }

    /// The user's calendars of `kind`.
    pub fn calendars(&self, kind: Kind) -> Reply<Vec<Calendar>> {
        match &self.backend {
            Backend::System(system) => system.calendars(kind),
            Backend::Mock(mock) => mock.calendars(kind),
        }
    }

    /// The events that take place between `from` and `to`, each occurrence
    /// of a repeating one on its own, by their starts: in `calendars`, or
    /// every calendar when none is named.
    pub fn events<S: AsRef<str>>(
        &self,
        from: SystemTime,
        to: SystemTime,
        calendars: &[S],
    ) -> Reply<Vec<Event>> {
        if to < from {
            return Reply::err(ServiceError::Failed(
                "the range ends before it starts".into(),
            ));
        }
        let calendars: Vec<String> = calendars.iter().map(|c| c.as_ref().to_owned()).collect();
        match &self.backend {
            Backend::System(system) => system.events(from, to, calendars),
            Backend::Mock(mock) => mock.events(from, to, &calendars),
        }
    }

    /// Saves `event`: adds it when its `id` is empty, else changes it, and
    /// for an occurrence of a repeating event those of `span`. Answers it
    /// as saved, its `id` set.
    ///
    /// A change keeps a repeat rule (and alarms) the event had that
    /// [`Recurrence`](crate::Recurrence) cannot say, unless `event`
    /// changes them.
    pub fn save_event(&self, event: &Event, span: Span) -> Reply<Event> {
        if let Err(error) = check(event) {
            return Reply::err(error);
        }
        match &self.backend {
            Backend::System(system) => system.save_event(event.clone(), span),
            Backend::Mock(mock) => mock.save_event(event, span),
        }
    }

    /// Removes `event`, or for an occurrence of a repeating event those of
    /// `span`.
    pub fn remove_event(&self, event: &Event, span: Span) -> Reply<()> {
        if event.id.is_empty() {
            return Reply::err(ServiceError::Failed("the event was never saved".into()));
        }
        match &self.backend {
            Backend::System(system) => system.remove_event(event.clone(), span),
            Backend::Mock(mock) => mock.remove_event(event, span),
        }
    }

    /// The reminders `filter` takes in `calendars` (every list when none
    /// is named). Apple's systems alone keep reminders.
    pub fn reminders<S: AsRef<str>>(
        &self,
        filter: Filter,
        calendars: &[S],
    ) -> Reply<Vec<Reminder>> {
        let calendars: Vec<String> = calendars.iter().map(|c| c.as_ref().to_owned()).collect();
        match &self.backend {
            Backend::System(system) => system.reminders(filter, calendars),
            Backend::Mock(mock) => mock.reminders(filter, &calendars),
        }
    }

    /// Saves `reminder`: adds it when its `id` is empty, else changes it.
    /// Answers it as saved, its `id` set.
    pub fn save_reminder(&self, reminder: &Reminder) -> Reply<Reminder> {
        if reminder.priority > 9 {
            return Reply::err(ServiceError::Failed("a priority runs from 0 to 9".into()));
        }
        match &self.backend {
            Backend::System(system) => system.save_reminder(reminder.clone()),
            Backend::Mock(mock) => mock.save_reminder(reminder),
        }
    }

    pub fn remove_reminder(&self, reminder: &Reminder) -> Reply<()> {
        if reminder.id.is_empty() {
            return Reply::err(ServiceError::Failed("the reminder was never saved".into()));
        }
        match &self.backend {
            Backend::System(system) => system.remove_reminder(reminder.clone()),
            Backend::Mock(mock) => mock.remove_reminder(reminder),
        }
    }
}

/// Whether `event` can be saved: it ends after it starts.
fn check(event: &Event) -> Result<(), ServiceError> {
    let fine = match &event.when {
        When::At { start, end, .. } => end >= start,
        When::Days { first, last } => last >= first,
    };
    if fine {
        Ok(())
    } else {
        Err(ServiceError::Failed(
            "the event ends before it starts".into(),
        ))
    }
}
