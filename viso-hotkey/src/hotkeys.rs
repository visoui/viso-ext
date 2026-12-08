//! The service: registering hotkeys with the system, or with a mock.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::task::{Context, Poll};

use viso_common::{Reply, ServiceError, reply};

use crate::feed::{Presses, SYSTEM};
use crate::mock::MockState;
use crate::{Hotkey, HotkeyError, HotkeyId, Mock, os};

/// The app's global hotkeys: registered with the system by [`Hotkeys::new`],
/// with a script by [`Hotkeys::mock`]. Cheap to clone; every handle on the
/// system shares its hotkeys and presses.
#[derive(Clone)]
pub struct Hotkeys {
    mock: Option<Arc<MockState>>,
}

impl Default for Hotkeys {
    fn default() -> Self {
        Hotkeys::new()
    }
}

impl std::fmt::Debug for Hotkeys {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(if self.mock.is_some() {
            "Hotkeys(mock)"
        } else {
            "Hotkeys"
        })
    }
}

/// The numbers hotkeys are given, from 1, for the process.
static NEXT: AtomicU32 = AtomicU32::new(1);

impl Hotkeys {
    /// The system's hotkeys.
    pub fn new() -> Hotkeys {
        Hotkeys { mock: None }
    }

    /// Hotkeys that `mock` registers and presses.
    pub fn mock(mock: &Mock) -> Hotkeys {
        Hotkeys {
            mock: Some(mock.0.clone()),
        }
    }

    /// Whether hotkeys can be registered here at all.
    pub fn is_supported(&self) -> bool {
        self.mock.is_some() || os::supported()
    }

    /// Register `hotkey`, whatever program has the keyboard: its presses
    /// come through [`Hotkeys::presses`] under the id this answers.
    /// `description` says what it does, which a desktop that asks the user
    /// to bind it (Wayland) shows.
    pub fn register(&self, hotkey: Hotkey, description: &str) -> Registering {
        let id = HotkeyId(NEXT.fetch_add(1, Ordering::Relaxed));
        let (done, reply) = reply();
        match hotkey.check() {
            Err(error) => done.complete(Ok(Err(error))),
            Ok(()) => match &self.mock {
                Some(mock) => done.complete(Ok(mock.register(id, hotkey, description))),
                None => os::register(id, hotkey, description.to_owned(), done),
            },
        }
        Registering { id, reply }
    }

    /// Let go of hotkey `id`; one not registered is ignored.
    pub fn unregister(&self, id: HotkeyId) {
        match &self.mock {
            Some(mock) => mock.unregister(id),
            None => os::unregister(id),
        }
    }

    /// The presses of the hotkeys from now on.
    pub fn presses(&self) -> Presses {
        match &self.mock {
            Some(mock) => mock.feed.stream(),
            None => SYSTEM.stream(),
        }
    }
}

/// The future [`Hotkeys::register`] returns: the hotkey's id once the
/// system took it. Any executor awaits it; code without one polls it with
/// [`Registering::try_take`].
#[must_use = "a future does nothing unless awaited or polled"]
pub struct Registering {
    id: HotkeyId,
    reply: Reply<Result<(), HotkeyError>>,
}

impl Registering {
    /// The id the hotkey has if the system takes it.
    pub fn id(&self) -> HotkeyId {
        self.id
    }

    /// The answer, if it came and was not taken yet.
    pub fn try_take(&mut self) -> Option<Result<HotkeyId, HotkeyError>> {
        self.reply
            .try_take()
            .map(|answer| answered(self.id, answer))
    }
}

fn answered(
    id: HotkeyId,
    answer: Result<Result<(), HotkeyError>, ServiceError>,
) -> Result<HotkeyId, HotkeyError> {
    match answer {
        Ok(Ok(())) => Ok(id),
        Ok(Err(error)) => Err(error),
        Err(ServiceError::Unsupported) => Err(HotkeyError::Unsupported),
        Err(error) => Err(HotkeyError::Failed(error.to_string())),
    }
}

impl Future for Registering {
    type Output = Result<HotkeyId, HotkeyError>;

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let id = self.id;
        Pin::new(&mut self.reply)
            .poll(cx)
            .map(|answer| answered(id, answer))
    }
}
