//! The one-shot answer an asynchronous OS request returns.
//!
//! A request hands back a [`Reply`] at once and keeps the paired
//! [`Completer`]; the OS answers later, from whichever thread its callback
//! runs on. A reply needs no async runtime: any executor polls it, and code
//! without one takes it through [`Reply::try_take`].
//! A completer dropped
//! without answering (a dialog torn down with its window, say) yields
//! [`ServiceError::Cancelled`].

use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex, MutexGuard};
use std::task::{Context, Poll, Waker};

/// Why a request produced no result.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum ServiceError {
    /// This OS, or this build of it, has no such capability.
    Unsupported,
    /// The user or the system refused the permission the call needs.
    Denied,
    /// The user dismissed the request, or it was abandoned before answering.
    Cancelled,
    /// The service the call needs is switched off on the device, such as
    /// the location services.
    Disabled,
    /// No answer came in the time the call allows.
    TimedOut,
    /// The OS reported an error.
    Failed(String),
}

impl fmt::Display for ServiceError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unsupported => f.write_str("not supported here"),
            Self::Denied => f.write_str("permission denied"),
            Self::Cancelled => f.write_str("cancelled"),
            Self::Disabled => f.write_str("switched off"),
            Self::TimedOut => f.write_str("timed out"),
            Self::Failed(reason) => write!(f, "failed: {reason}"),
        }
    }
}

impl std::error::Error for ServiceError {}

/// A request's outcome.
pub type ServiceResult<T> = Result<T, ServiceError>;

enum Slot<T> {
    /// Unanswered: the task awaiting the answer, and the one awaiting the
    /// reply's drop.
    Waiting(Option<Waker>, Option<Waker>),
    Done(ServiceResult<T>),
    Taken,
}

/// The pending answer to one request.
#[must_use = "a reply does nothing unless awaited or polled"]
pub struct Reply<T> {
    slot: Arc<Mutex<Slot<T>>>,
}

/// The sending half of a [`Reply`]; completes it exactly once.
pub struct Completer<T> {
    slot: Option<Arc<Mutex<Slot<T>>>>,
}

/// A pending reply and the completer that answers it.
pub fn reply<T>() -> (Completer<T>, Reply<T>) {
    let slot = Arc::new(Mutex::new(Slot::Waiting(None, None)));
    (
        Completer {
            slot: Some(slot.clone()),
        },
        Reply { slot },
    )
}

/// The mutex locked, poisoned or not. A worker of a threaded web build may
/// hold it, and the page's thread may not wait (a wait traps there), so it
/// spins while the worker holds it.
fn lock<S>(mutex: &Mutex<S>) -> MutexGuard<'_, S> {
    #[cfg(all(target_arch = "wasm32", target_feature = "atomics"))]
    loop {
        match mutex.try_lock() {
            Ok(guard) => return guard,
            Err(std::sync::TryLockError::Poisoned(poisoned)) => return poisoned.into_inner(),
            Err(std::sync::TryLockError::WouldBlock) => std::hint::spin_loop(),
        }
    }
    #[cfg(not(all(target_arch = "wasm32", target_feature = "atomics")))]
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

impl<T> Reply<T> {
    /// A reply that is already answered.
    pub fn ready(result: ServiceResult<T>) -> Self {
        Self {
            slot: Arc::new(Mutex::new(Slot::Done(result))),
        }
    }

    /// A reply already failed with `error`.
    pub fn err(error: ServiceError) -> Self {
        Self::ready(Err(error))
    }

    /// The answer, if it has arrived and was not taken yet.
    pub fn try_take(&mut self) -> Option<ServiceResult<T>> {
        let mut slot = lock(&self.slot);
        match std::mem::replace(&mut *slot, Slot::Taken) {
            Slot::Done(result) => Some(result),
            waiting @ Slot::Waiting(..) => {
                *slot = waiting;
                None
            }
            Slot::Taken => None,
        }
    }
}

impl<T> Future for Reply<T> {
    type Output = ServiceResult<T>;

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let mut slot = lock(&self.slot);
        match std::mem::replace(&mut *slot, Slot::Taken) {
            Slot::Done(result) => Poll::Ready(result),
            Slot::Waiting(_, abandon) => {
                *slot = Slot::Waiting(Some(cx.waker().clone()), abandon);
                Poll::Pending
            }
            // Polled again after yielding its answer.
            Slot::Taken => Poll::Ready(Err(ServiceError::Cancelled)),
        }
    }
}

impl<T> Completer<T> {
    /// Answer the reply and wake whoever awaits it.
    pub fn complete(mut self, result: ServiceResult<T>) {
        self.fill(result);
    }

    /// Whether the reply was dropped, so no one will read the answer: work
    /// queued for it can be skipped.
    pub fn is_abandoned(&self) -> bool {
        self.slot
            .as_ref()
            .is_none_or(|slot| Arc::strong_count(slot) < 2 || matches!(*lock(slot), Slot::Taken))
    }

    /// Ready once the reply is dropped; until then the task polling this
    /// is woken when it is, so work for no one can stop midway.
    pub fn poll_abandoned(&self, cx: &mut Context<'_>) -> Poll<()> {
        let Some(slot) = &self.slot else {
            return Poll::Ready(());
        };
        match &mut *lock(slot) {
            Slot::Waiting(_, abandon) => {
                if !abandon.as_ref().is_some_and(|w| w.will_wake(cx.waker())) {
                    *abandon = Some(cx.waker().clone());
                }
                Poll::Pending
            }
            _ => Poll::Ready(()),
        }
    }

    fn fill(&mut self, result: ServiceResult<T>) {
        let Some(slot) = self.slot.take() else { return };
        let waker = {
            let mut slot = lock(&slot);
            match std::mem::replace(&mut *slot, Slot::Done(result)) {
                Slot::Waiting(waker, _) => waker,
                _ => None,
            }
        };
        if let Some(waker) = waker {
            waker.wake();
        }
    }
}

/// A completer shared with a callback the OS may call by reference, from
/// any thread, and more than once: the first call completes it.
pub struct OnceCompleter<T>(Mutex<Option<Completer<T>>>);

impl<T> OnceCompleter<T> {
    pub fn new(completer: Completer<T>) -> Self {
        Self(Mutex::new(Some(completer)))
    }

    /// Completes the reply, unless an earlier call did.
    pub fn complete(&self, result: ServiceResult<T>) {
        let completer = lock(&self.0).take();
        if let Some(completer) = completer {
            completer.complete(result);
        }
    }
}

impl<T> Drop for Completer<T> {
    fn drop(&mut self) {
        self.fill(Err(ServiceError::Cancelled));
    }
}

impl<T> Drop for Reply<T> {
    fn drop(&mut self) {
        let abandon = match std::mem::replace(&mut *lock(&self.slot), Slot::Taken) {
            Slot::Waiting(_, abandon) => abandon,
            _ => None,
        };
        if let Some(waker) = abandon {
            waker.wake();
        }
    }
}

impl<T> fmt::Debug for Reply<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let state = match *lock(&self.slot) {
            Slot::Waiting(..) => "waiting",
            Slot::Done(_) => "done",
            Slot::Taken => "taken",
        };
        f.debug_struct("Reply").field("state", &state).finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::task::Wake;

    struct Count(AtomicUsize);

    impl Wake for Count {
        fn wake(self: Arc<Self>) {
            self.0.fetch_add(1, Ordering::SeqCst);
        }
    }

    #[test]
    fn a_reply_completed_from_another_thread_wakes_its_task() {
        let (completer, mut reply) = reply::<u32>();
        let count = Arc::new(Count(AtomicUsize::new(0)));
        let waker = Waker::from(count.clone());
        let mut cx = Context::from_waker(&waker);
        assert!(Pin::new(&mut reply).poll(&mut cx).is_pending());
        std::thread::spawn(move || completer.complete(Ok(7)))
            .join()
            .unwrap();
        assert_eq!(count.0.load(Ordering::SeqCst), 1);
        assert_eq!(Pin::new(&mut reply).poll(&mut cx), Poll::Ready(Ok(7)));
        assert_eq!(
            Pin::new(&mut reply).poll(&mut cx),
            Poll::Ready(Err(ServiceError::Cancelled))
        );
    }

    #[test]
    fn a_dropped_completer_cancels() {
        let (completer, mut reply) = reply::<()>();
        assert_eq!(reply.try_take(), None);
        drop(completer);
        assert_eq!(reply.try_take(), Some(Err(ServiceError::Cancelled)));
        assert_eq!(reply.try_take(), None);
    }

    #[test]
    fn a_completer_sees_its_reply_dropped() {
        let (completer, reply) = reply::<()>();
        assert!(!completer.is_abandoned());
        drop(reply);
        assert!(completer.is_abandoned());
    }

    #[test]
    fn a_dropped_reply_wakes_the_work_for_it() {
        let (completer, reply) = reply::<()>();
        let count = Arc::new(Count(AtomicUsize::new(0)));
        let waker = Waker::from(count.clone());
        let mut cx = Context::from_waker(&waker);
        assert!(completer.poll_abandoned(&mut cx).is_pending());
        std::thread::spawn(move || drop(reply)).join().unwrap();
        assert_eq!(count.0.load(Ordering::SeqCst), 1);
        assert!(completer.poll_abandoned(&mut cx).is_ready());
        assert!(completer.is_abandoned());
    }

    #[test]
    fn a_ready_reply_answers_at_once() {
        let mut reply = Reply::ready(Ok("done"));
        assert_eq!(reply.try_take(), Some(Ok("done")));
    }
}
