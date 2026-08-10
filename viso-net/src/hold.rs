//! What holds a transport's thread back while the app reads slower: the
//! thread that hands the body over waits in it, so the platform stops
//! reading the connection.

use std::sync::{Condvar, Mutex, MutexGuard};

#[derive(Default)]
pub(crate) struct Hold {
    state: Mutex<State>,
    changed: Condvar,
}

#[derive(Default)]
struct State {
    held: bool,
    given_up: bool,
}

impl Hold {
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Holds the transport back (`false`) or lets it go on (`true`), as
    /// the exchange's flow says.
    pub(crate) fn flow(&self, go: bool) {
        self.state().held = !go;
        self.changed.notify_all();
    }

    /// Lets it go for good: the request was given up.
    pub(crate) fn give_up(&self) {
        self.state().given_up = true;
        self.changed.notify_all();
    }

    /// Waits while held; whether to go on.
    pub(crate) fn wait(&self) -> bool {
        let mut state = self.state();
        while state.held && !state.given_up {
            state = self.changed.wait(state).unwrap_or_else(|e| e.into_inner());
        }
        !state.given_up
    }
}
