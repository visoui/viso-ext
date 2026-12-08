//! The handle an app runs its Live Activities through.

use serde_json::json;
use viso_common::{Reply, ServiceError};

use crate::mock::Mock;
use crate::{ActivityState, Dismissal, os, wire};

/// Live Activities: something under way the user follows on the Lock
/// Screen and in the Dynamic Island (iOS 16.2 and later), or in an ongoing
/// notification Android promotes to a status-bar chip (from Android 16
/// QPR1; a plain ongoing notification before it).
///
/// Android shows the notification only with the user's leave to notify,
/// which `viso-local-notification` asks for: without it a start fails with
/// [`ServiceError::Denied`], as it does on iOS when the user turned Live
/// Activities off for the app. Elsewhere a call fails with
/// [`ServiceError::Unsupported`]; [`Activities::mock`] keeps them in memory.
#[derive(Clone)]
pub struct Activities {
    backend: Backend,
}

#[derive(Clone)]
enum Backend {
    System(os::System),
    Mock(Mock),
}

impl Default for Activities {
    fn default() -> Self {
        Self::new()
    }
}

impl std::fmt::Debug for Activities {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let backend = match self.backend {
            Backend::System(_) => "system",
            Backend::Mock(_) => "mock",
        };
        f.debug_struct("Activities")
            .field("backend", &backend)
            .finish()
    }
}

impl Activities {
    /// The system's Live Activities.
    pub fn new() -> Self {
        Self {
            backend: Backend::System(os::System::shared()),
        }
    }

    /// Live Activities a [`Mock`] keeps, for tests.
    pub fn mock(mock: &Mock) -> Self {
        Self {
            backend: Backend::Mock(mock.clone()),
        }
    }

    /// Starts a Live Activity named `name` ("Order 1042"), showing `state`,
    /// and answers its id.
    pub fn start(&self, name: &str, state: &ActivityState) -> Reply<String> {
        match &self.backend {
            Backend::System(system) => system.call(
                "start",
                json!({"name": name, "state": wire::state(state)}),
                wire::text,
            ),
            Backend::Mock(mock) => mock.start(name, state),
        }
    }

    /// Shows `state` in the running activity `id`.
    pub fn update(&self, id: &str, state: &ActivityState) -> Reply<()> {
        match &self.backend {
            Backend::System(system) => system.call(
                "update",
                json!({"id": id, "state": wire::state(state)}),
                wire::unit,
            ),
            Backend::Mock(mock) => mock.update(id, state),
        }
    }

    /// Ends the activity `id`, showing `last` (else what it showed) until
    /// it goes as `dismissal` says.
    pub fn end(&self, id: &str, last: Option<&ActivityState>, dismissal: Dismissal) -> Reply<()> {
        if let Dismissal::At(at) = dismissal
            && at < std::time::SystemTime::UNIX_EPOCH
        {
            return Reply::err(ServiceError::Failed("a dismissal before 1970".into()));
        }
        let (how, at) = wire::dismissal(dismissal);
        match &self.backend {
            Backend::System(system) => system.call(
                "end",
                json!({"id": id, "state": last.map(wire::state), "dismissal": how, "at": at}),
                wire::unit,
            ),
            Backend::Mock(mock) => mock.end(id, last, dismissal),
        }
    }

    /// The ids of the app's activities still running.
    pub fn running(&self) -> Reply<Vec<String>> {
        match &self.backend {
            Backend::System(system) => system.call("running", json!({}), wire::strings),
            Backend::Mock(mock) => mock.running(),
        }
    }
}
