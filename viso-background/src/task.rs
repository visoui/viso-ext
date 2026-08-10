//! The tasks the app registered, and one run of one.

use std::fmt;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

use crate::os;

/// What runs a task.
pub(crate) type Handler = Arc<dyn Fn(Task) + Send + Sync>;

/// The registered tasks, by id.
static HANDLERS: Mutex<Vec<(String, Handler)>> = Mutex::new(Vec::new());

fn handlers() -> MutexGuard<'static, Vec<(String, Handler)>> {
    HANDLERS.lock().unwrap_or_else(|e| e.into_inner())
}

/// Register `handler` to run the task `id` whenever the system starts it.
///
/// Register every task on every launch, before the app finishes launching:
/// the system may start the app for a task alone, with no UI, and iOS
/// accepts a registration only while the app launches. The [`tasks!`]
/// macro registers before `main` runs, which covers every case; calling
/// this from `main`, before the app's UI starts, covers all but Android
/// starting a closed app for a task. Registering an id again replaces its
/// handler.
///
/// The handler runs off the UI thread (on the web, on its only one) and
/// should return soon, handing longer work on with the [`Task`].
///
/// [`tasks!`]: crate::tasks
pub fn register(id: &str, handler: impl Fn(Task) + Send + Sync + 'static) {
    let handler: Handler = Arc::new(handler);
    let fresh = {
        let mut handlers = handlers();
        match handlers.iter_mut().find(|(known, _)| known == id) {
            Some((_, known)) => {
                *known = handler;
                false
            }
            None => {
                handlers.push((id.to_owned(), handler));
                true
            }
        }
    };
    if fresh {
        os::registered(id);
    }
}

/// Whether a handler is registered for `id`.
pub(crate) fn is_registered(id: &str) -> bool {
    handlers().iter().any(|(known, _)| known == id)
}

/// Run the handler of `task`'s id; `false` (and the task failed) when
/// none is registered. A panicking handler fails its task.
pub(crate) fn run(task: Task) -> bool {
    let handler = handlers()
        .iter()
        .find(|(known, _)| *known == task.id)
        .map(|(_, handler)| handler.clone());
    let Some(handler) = handler else {
        task.complete(false);
        return false;
    };
    // A task the handler kept but panicked over is dropped, and so fails.
    let _ = catch_unwind(AssertUnwindSafe(|| handler(task)));
    true
}

type Finish = Box<dyn FnOnce(bool) + Send>;
type Check = Box<dyn Fn() -> bool + Send + Sync>;

struct State {
    expired: AtomicBool,
    /// Asks the system whether it wants the task to stop, where it is
    /// asked rather than told.
    check: Option<Check>,
    finish: Mutex<Option<Finish>>,
    on_expire: Mutex<Option<Box<dyn FnOnce() + Send>>>,
}

impl State {
    fn finish(&self, success: bool) {
        let finish = self.finish.lock().unwrap_or_else(|e| e.into_inner()).take();
        if let Some(finish) = finish {
            finish(success);
        }
    }
}

/// One run of a registered task, handed to its handler.
///
/// Call [`complete`](Self::complete) once the work is done; the system
/// keeps the app running until then, within its budget (about 30 seconds
/// for an iOS app refresh, minutes for processing, 10 minutes on Android).
/// A task dropped without completing has failed. It may be sent to any
/// thread.
pub struct Task {
    id: String,
    state: Arc<State>,
}

/// The system's side of a running task: tells it the system wants it to
/// stop.
#[derive(Clone)]
pub(crate) struct Expiry(Arc<State>);

impl Task {
    /// A run of `id`, finished by `finish` with whether it succeeded.
    pub(crate) fn new(id: &str, finish: impl FnOnce(bool) + Send + 'static) -> (Self, Expiry) {
        Self::with_check(id, finish, None)
    }

    /// As [`new`](Self::new), for a system asked whether the task should
    /// stop by `check`.
    pub(crate) fn with_check(
        id: &str,
        finish: impl FnOnce(bool) + Send + 'static,
        check: Option<Check>,
    ) -> (Self, Expiry) {
        let state = Arc::new(State {
            expired: AtomicBool::new(false),
            check,
            finish: Mutex::new(Some(Box::new(finish))),
            on_expire: Mutex::new(None),
        });
        (
            Self {
                id: id.to_owned(),
                state: state.clone(),
            },
            Expiry(state),
        )
    }

    /// The registered task this runs.
    pub fn id(&self) -> &str {
        &self.id
    }

    /// Whether the system wants the task to stop: its time is up, or (macOS)
    /// it would rather the work waited. Once it is, complete the task.
    pub fn is_expired(&self) -> bool {
        self.state.expired.load(Ordering::SeqCst) || self.state.check.as_ref().is_some_and(|c| c())
    }

    /// Run `f` when the system takes the task's time away, from the
    /// system's thread; at once if it already has. The task fails then,
    /// whether `f` completes it or not, so `f` should only stop the work.
    pub fn on_expire(&self, f: impl FnOnce() + Send + 'static) {
        if self.state.expired.load(Ordering::SeqCst) {
            f();
            return;
        }
        *self
            .state
            .on_expire
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = Some(Box::new(f));
        // Expired meanwhile: the expiry may have missed it.
        if self.state.expired.load(Ordering::SeqCst) {
            Expiry(self.state.clone()).run_callback();
        }
    }

    /// Tell the system the work is done, and whether it succeeded: Android
    /// and the web retry a one-off task that failed.
    pub fn complete(self, success: bool) {
        self.state.finish(success);
    }
}

impl Drop for Task {
    fn drop(&mut self) {
        self.state.finish(false);
    }
}

impl fmt::Debug for Task {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Task")
            .field("id", &self.id)
            .field("expired", &self.is_expired())
            .finish()
    }
}

impl Expiry {
    /// The system took the task's time away: tell the handler, and finish
    /// the task as failed, as the system needs it finished now.
    pub(crate) fn expire(&self) {
        self.0.expired.store(true, Ordering::SeqCst);
        self.run_callback();
        self.0.finish(false);
    }

    fn run_callback(&self) {
        let callback = self
            .0
            .on_expire
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take();
        if let Some(callback) = callback {
            let _ = catch_unwind(AssertUnwindSafe(callback));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;

    #[test]
    fn a_task_finishes_once() {
        let (sender, finished) = mpsc::channel();
        let (task, expiry) = Task::new("a", move |success| sender.send(success).unwrap());
        task.complete(true);
        expiry.expire();
        assert_eq!(finished.try_iter().collect::<Vec<_>>(), vec![true]);
    }

    #[test]
    fn a_dropped_task_failed() {
        let (sender, finished) = mpsc::channel();
        let (task, _expiry) = Task::new("a", move |success| sender.send(success).unwrap());
        drop(task);
        assert_eq!(finished.try_iter().collect::<Vec<_>>(), vec![false]);
    }

    #[test]
    fn an_expired_task_is_told_and_fails() {
        let (sender, finished) = mpsc::channel();
        let (told, heard) = mpsc::channel();
        let (task, expiry) = Task::new("a", move |success| sender.send(success).unwrap());
        task.on_expire(move || told.send(()).unwrap());
        assert!(!task.is_expired());
        expiry.expire();
        assert!(task.is_expired());
        assert!(heard.try_recv().is_ok());
        task.complete(true);
        assert_eq!(finished.try_iter().collect::<Vec<_>>(), vec![false]);
        // Asked after expiring, the callback runs at once.
        let (late, heard_late) = mpsc::channel();
        let (task, expiry) = Task::new("b", |_| ());
        expiry.expire();
        task.on_expire(move || late.send(()).unwrap());
        assert!(heard_late.try_recv().is_ok());
    }

    #[test]
    fn a_checked_task_asks_the_system() {
        let (task, _expiry) = Task::with_check("a", |_| (), Some(Box::new(|| true)));
        assert!(task.is_expired());
    }
}
