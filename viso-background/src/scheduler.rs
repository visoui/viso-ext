//! The handle an app schedules its registered tasks through.

use std::fmt;

use viso_common::{Reply, ServiceError};

use crate::mock::Mock;
use crate::{Request, os, task};

/// Asks the system to run registered tasks while the app is in the
/// background or closed.
///
/// Make one on the thread that runs the UI, or in a task's handler; its
/// replies may be awaited anywhere, or taken without an executor through
/// [`Reply::try_take`].
pub struct Scheduler {
    backend: Backend,
}

enum Backend {
    System(os::System),
    Mock(Mock),
}

impl Scheduler {
    /// The system's scheduler.
    pub fn new() -> Self {
        Self {
            backend: Backend::System(os::System::new()),
        }
    }

    /// A scheduler that runs nothing by itself and records what it was
    /// asked, for tests; [`Mock::run`] starts a task as the system would.
    pub fn mock(mock: &Mock) -> Self {
        Self {
            backend: Backend::Mock(mock.clone()),
        }
    }

    /// Ask the system to run the task `request` names as it says, replacing
    /// what was asked of that task before. The reply answers once the
    /// system took the request: [`ServiceError::Failed`] when no task is
    /// registered under its id or the app does not declare what the system
    /// needs, [`ServiceError::Unsupported`] where there is no scheduler.
    pub fn schedule(&self, request: &Request) -> Reply<()> {
        if !task::is_registered(&request.id) {
            return Reply::err(ServiceError::Failed(format!(
                "no task is registered as `{}`",
                request.id
            )));
        }
        match &self.backend {
            Backend::System(system) => system.schedule(request),
            Backend::Mock(mock) => mock.schedule(request),
        }
    }

    /// Withdraw what was asked of the task `id`; a run under way goes on.
    pub fn cancel(&self, id: &str) {
        match &self.backend {
            Backend::System(system) => system.cancel(id),
            Backend::Mock(mock) => mock.cancel(id),
        }
    }

    /// Withdraw every task the app scheduled.
    pub fn cancel_all(&self) {
        match &self.backend {
            Backend::System(system) => system.cancel_all(),
            Backend::Mock(mock) => mock.cancel_all(),
        }
    }
}

impl Default for Scheduler {
    fn default() -> Self {
        Self::new()
    }
}

impl fmt::Debug for Scheduler {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let backend = match self.backend {
            Backend::System(_) => "system",
            Backend::Mock(_) => "mock",
        };
        f.debug_struct("Scheduler")
            .field("backend", &backend)
            .finish()
    }
}
