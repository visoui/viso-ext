//! The handle an app verifies its user through.

use std::fmt;

use viso_common::Reply;

use crate::mock::Mock;
use crate::os;
use crate::{Availability, Prompt};

/// Asks the device to verify that its owner is the one using the app.
///
/// Make one on the thread that runs the UI and keep it; its replies may be
/// awaited anywhere, or taken without an executor through
/// [`Reply::try_take`]. One prompt shows at a time: a new one cancels the
/// one showing.
pub struct Authenticator {
    backend: Backend,
}

enum Backend {
    System(os::System),
    Mock(Mock),
}

impl Authenticator {
    /// The system's biometrics.
    pub fn new() -> Self {
        Self {
            backend: Backend::System(os::System::new()),
        }
    }

    /// An authenticator that shows nothing and answers from `mock`'s
    /// script, for testing what an app does without a sensor.
    pub fn mock(mock: &Mock) -> Self {
        Self {
            backend: Backend::Mock(mock.clone()),
        }
    }

    /// What the device can verify the user with, asking no one.
    pub fn availability(&self) -> Reply<Availability> {
        match &self.backend {
            Backend::System(system) => system.availability(),
            Backend::Mock(mock) => mock.availability(),
        }
    }

    /// Show the system's prompt and answer once the user verified
    /// themselves: [`Cancelled`] when the user, the app or the system
    /// dismissed it, [`Denied`] when the user was not recognised (too many
    /// attempts, or locked out), [`Unsupported`] when nothing on the device
    /// can verify them as `prompt` asks.
    ///
    /// [`Cancelled`]: viso_common::ServiceError::Cancelled
    /// [`Denied`]: viso_common::ServiceError::Denied
    /// [`Unsupported`]: viso_common::ServiceError::Unsupported
    pub fn authenticate(&self, prompt: impl Into<Prompt>) -> Reply<()> {
        let prompt = prompt.into();
        match &self.backend {
            Backend::System(system) => system.authenticate(&prompt),
            Backend::Mock(mock) => mock.authenticate(&prompt),
        }
    }

    /// Take the prompt showing away; its reply answers
    /// [`Cancelled`](viso_common::ServiceError::Cancelled).
    pub fn cancel(&self) {
        match &self.backend {
            Backend::System(system) => system.cancel(),
            Backend::Mock(mock) => mock.cancel(),
        }
    }
}

impl Default for Authenticator {
    fn default() -> Self {
        Self::new()
    }
}

impl fmt::Debug for Authenticator {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let backend = match self.backend {
            Backend::System(_) => "system",
            Backend::Mock(_) => "mock",
        };
        f.debug_struct("Authenticator")
            .field("backend", &backend)
            .finish()
    }
}
