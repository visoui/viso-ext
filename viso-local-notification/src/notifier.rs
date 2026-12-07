//! The handle an app shows its notifications through.

use std::fmt;

use viso_common::Reply;

use crate::feed::{Responses, SYSTEM};
use crate::mock::Mock;
use crate::os;
use crate::{Notification, PermissionState};

/// Shows, replaces and withdraws the app's notifications, and asks the
/// user's leave to.
///
/// One notifier serves the whole app; make it once, on the thread that
/// runs the UI, and keep it: the notifications it showed are withdrawn by
/// the ids it remembers. Its replies may be awaited anywhere, or taken
/// without an executor through [`Reply::try_take`].
pub struct Notifier {
    backend: Backend,
}

enum Backend {
    System(os::System),
    Mock(Mock),
}

impl Notifier {
    /// The system's notifications for the app called `app`. The name is
    /// what the desktop shows the notifications under on Linux, and the
    /// tray icon's tooltip on Windows; elsewhere the system names the app
    /// itself.
    pub fn new(app: &str) -> Self {
        Self {
            backend: Backend::System(os::System::new(app)),
        }
    }

    /// A notifier that shows nothing and answers from `mock`'s script, for
    /// testing what an app does without a desktop.
    pub fn mock(mock: &Mock) -> Self {
        Self {
            backend: Backend::Mock(mock.clone()),
        }
    }

    /// Show `notification`, replacing the one shown with its id. The reply
    /// answers once the system took it: [`ServiceError::Denied`] without
    /// the user's leave where the system asks for it,
    /// [`ServiceError::Unsupported`] where there is no notification
    /// service.
    ///
    /// [`ServiceError::Denied`]: viso_common::ServiceError::Denied
    /// [`ServiceError::Unsupported`]: viso_common::ServiceError::Unsupported
    pub fn notify(&self, notification: Notification) -> Reply<()> {
        match &self.backend {
            Backend::System(system) => system.notify(notification),
            Backend::Mock(mock) => mock.notify(notification),
        }
    }

    /// Take the notification shown with `id` away, if it is still there.
    pub fn withdraw(&self, id: &str) {
        match &self.backend {
            Backend::System(system) => system.withdraw(id),
            Backend::Mock(mock) => mock.withdraw(id),
        }
    }

    /// Where the permission stands, without asking the user. A system that
    /// never asks answers [`PermissionState::Granted`].
    pub fn permission(&self) -> Reply<PermissionState> {
        match &self.backend {
            Backend::System(system) => system.permission(),
            Backend::Mock(mock) => mock.permission(),
        }
    }

    /// Ask the user, if the permission is undecided, and answer where it
    /// stands after; a decided permission answers at once, asking no one.
    pub fn request_permission(&self) -> Reply<PermissionState> {
        match &self.backend {
            Backend::System(system) => system.request_permission(),
            Backend::Mock(mock) => mock.request_permission(),
        }
    }

    /// What the user does with the app's notifications from now on (opens
    /// one, chooses one of its actions, dismisses it), and what they did
    /// while no stream was held: the notification that launched the app,
    /// say. The system's responses are the app's, whichever notifier
    /// showed the notification.
    pub fn responses(&self) -> Responses {
        self.responses_with_prefix("")
    }

    /// The responses to the notifications whose ids start with `prefix`
    /// alone: those of a library showing notifications under ids of its
    /// own. A response is kept for the next stream while no stream taking
    /// it is held, so such a stream leaves the app's own waiting for it.
    pub fn responses_with_prefix(&self, prefix: &str) -> Responses {
        match &self.backend {
            Backend::System(_) => SYSTEM.stream(prefix),
            Backend::Mock(mock) => mock.responses(prefix),
        }
    }
}

impl fmt::Debug for Notifier {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let backend = match self.backend {
            Backend::System(_) => "system",
            Backend::Mock(_) => "mock",
        };
        f.debug_struct("Notifier")
            .field("backend", &backend)
            .finish()
    }
}
