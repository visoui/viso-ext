//! The handle an app registers for pushes and reads its messages through.

use std::fmt;

use viso_common::Reply;

use crate::feed::{Messages, SYSTEM};
use crate::mock::Mock;
use crate::{Config, os};

/// The device's registration with its platform's push service, and the
/// messages pushed to it.
///
/// Make one as the app starts, before its launch finishes where the
/// platform tells the app which notification launched it (iOS, Android):
/// in the app's `new`, say. Its replies may be awaited anywhere, or taken
/// without an executor through [`Reply::try_take`].
pub struct Push {
    backend: Backend,
}

enum Backend {
    System(os::System),
    Mock(Mock),
}

impl Push {
    /// The platform's push service.
    pub fn new() -> Self {
        Self {
            backend: Backend::System(os::System::new()),
        }
    }

    /// A push service that answers from a [`Mock`] and records what it was
    /// asked, for tests.
    pub fn mock(mock: &Mock) -> Self {
        Self {
            backend: Backend::Mock(mock.clone()),
        }
    }

    /// Register the device with the push service and answer its token: the
    /// address the app's server pushes to. APNs answers the device token
    /// in hex, FCM its registration token, the web the subscription as
    /// JSON (`endpoint` and `keys`).
    ///
    /// Register at every launch: the token can change, and the server
    /// should be sent the one answered. The reply fails with
    /// [`ServiceError::Failed`](viso_common::ServiceError::Failed) when the
    /// app lacks the setup the service needs (its entitlement, Firebase
    /// project, service worker or VAPID key), with
    /// [`ServiceError::Denied`](viso_common::ServiceError::Denied) when the
    /// user refused notifications (web), and with
    /// [`ServiceError::Unsupported`](viso_common::ServiceError::Unsupported)
    /// where there is no push service for the app.
    pub fn register(&self, config: &Config) -> Reply<String> {
        match &self.backend {
            Backend::System(system) => system.register(config),
            Backend::Mock(mock) => mock.register(config),
        }
    }

    /// Withdraw the device's token, so the server can no longer push to it.
    pub fn unregister(&self) -> Reply<()> {
        match &self.backend {
            Backend::System(system) => system.unregister(),
            Backend::Mock(mock) => mock.unregister(),
        }
    }

    /// The messages pushed to the app from now on, and those that came
    /// before the app held a stream: the one whose notification launched
    /// it, say.
    ///
    /// A message comes here when the app is running in the foreground, and
    /// when the user opens one from its notification
    /// ([`Message::is_opened`](crate::Message::is_opened)). While the app
    /// is in the background or closed, the system shows a message's
    /// notification instead; data-only messages that come then are kept
    /// for the app where the platform hands them over (Android, and
    /// Apple's background pushes while the app runs).
    pub fn messages(&self) -> Messages {
        match &self.backend {
            Backend::System(system) => {
                let messages = SYSTEM.stream();
                system.listen();
                messages
            }
            Backend::Mock(mock) => mock.messages(),
        }
    }
}

impl Default for Push {
    fn default() -> Self {
        Self::new()
    }
}

impl fmt::Debug for Push {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let backend = match self.backend {
            Backend::System(_) => "system",
            Backend::Mock(_) => "mock",
        };
        f.debug_struct("Push").field("backend", &backend).finish()
    }
}
