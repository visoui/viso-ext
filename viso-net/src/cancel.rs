//! Cancelling requests from outside their futures.

use std::sync::{Arc, Mutex, MutexGuard, Weak};
use std::task::Waker;

use crate::Error;
use crate::exchange::Exchange;

#[derive(Default)]
struct State {
    cancelled: bool,
    exchanges: Vec<Weak<Exchange>>,
    wakers: Vec<Waker>,
}

/// Cancels the requests sent with it, and the bodies they are reading, at
/// once: their futures answer [`Error::Cancelled`]. Clones cancel together.
#[derive(Clone, Default)]
pub struct CancelToken {
    state: Arc<Mutex<State>>,
}

impl std::fmt::Debug for CancelToken {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CancelToken")
            .field("cancelled", &self.is_cancelled())
            .finish()
    }
}

impl CancelToken {
    pub fn new() -> CancelToken {
        CancelToken::default()
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn cancel(&self) {
        let (exchanges, wakers) = {
            let mut state = self.lock();
            if state.cancelled {
                return;
            }
            state.cancelled = true;
            (
                std::mem::take(&mut state.exchanges),
                std::mem::take(&mut state.wakers),
            )
        };
        for exchange in exchanges.iter().filter_map(Weak::upgrade) {
            exchange.abort(Error::Cancelled);
        }
        for waker in wakers {
            waker.wake();
        }
    }

    pub fn is_cancelled(&self) -> bool {
        self.lock().cancelled
    }

    /// Cancels `exchange` with the rest; at once if already cancelled.
    pub(crate) fn hold(&self, exchange: &Arc<Exchange>) {
        let mut state = self.lock();
        if state.cancelled {
            drop(state);
            return exchange.abort(Error::Cancelled);
        }
        state.exchanges.retain(|e| e.strong_count() > 0);
        state.exchanges.push(Arc::downgrade(exchange));
    }

    /// Wakes `waker` when cancelled; whether it already is.
    pub(crate) fn wake_on_cancel(&self, waker: &Waker) -> bool {
        let mut state = self.lock();
        if state.cancelled {
            return true;
        }
        if !state.wakers.iter().any(|w| w.will_wake(waker)) {
            state.wakers.push(waker.clone());
        }
        false
    }
}
