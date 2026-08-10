//! Deadlines, so a timeout needs no async runtime: kept by one thread of
//! the crate's, which sleeps until the next and calls what was due then;
//! on the web, which has no threads, by one `setTimeout` armed for the
//! next.

use std::cmp::Reverse;
use std::collections::{BinaryHeap, HashMap};
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll, Waker};
use std::time::Duration;

use crate::clock::Instant;

type Due = Box<dyn FnOnce() + Send>;

/// What a deadline is named by, to cancel it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct Key(u64);

#[derive(Default)]
struct Deadlines {
    next: u64,
    order: BinaryHeap<Reverse<(Instant, u64)>>,
    due: HashMap<u64, Due>,
}

impl Deadlines {
    /// Adds `due` at `when`; its key, and whether it is now the first.
    fn add(&mut self, when: Instant, due: Due) -> (Key, bool) {
        let id = self.next;
        self.next += 1;
        let first = self
            .order
            .peek()
            .is_none_or(|&Reverse((next, _))| when < next);
        self.order.push(Reverse((when, id)));
        self.due.insert(id, due);
        (Key(id), first)
    }

    /// Takes what is due by `now`.
    fn take_due(&mut self, now: Instant) -> Vec<Due> {
        let mut ready = Vec::new();
        while let Some(&Reverse((when, id))) = self.order.peek() {
            if when > now {
                break;
            }
            self.order.pop();
            ready.extend(self.due.remove(&id));
        }
        ready
    }

    /// When the next not cancelled is due.
    fn next_due(&mut self) -> Option<Instant> {
        while let Some(&Reverse((when, id))) = self.order.peek() {
            if self.due.contains_key(&id) {
                return Some(when);
            }
            self.order.pop();
        }
        None
    }
}

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
mod imp {
    use std::sync::{Condvar, Mutex, OnceLock};

    use super::{Deadlines, Due, Key};
    use crate::clock::Instant;

    struct Timer {
        deadlines: Mutex<Deadlines>,
        changed: Condvar,
    }

    fn timer() -> &'static Timer {
        static TIMER: OnceLock<&'static Timer> = OnceLock::new();
        TIMER.get_or_init(|| {
            let timer: &'static Timer = Box::leak(Box::new(Timer {
                deadlines: Mutex::new(Deadlines::default()),
                changed: Condvar::new(),
            }));
            std::thread::Builder::new()
                .name("viso-net timer".into())
                .spawn(move || run(timer))
                .expect("the timer thread starts");
            timer
        })
    }

    fn run(timer: &Timer) {
        let mut deadlines = timer.deadlines.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            let now = Instant::now();
            let ready = deadlines.take_due(now);
            if !ready.is_empty() {
                drop(deadlines);
                for due in ready {
                    due();
                }
                deadlines = timer.deadlines.lock().unwrap_or_else(|e| e.into_inner());
                continue;
            }
            deadlines = match deadlines.next_due() {
                Some(when) => {
                    let wait = when.saturating_duration_since(now);
                    timer
                        .changed
                        .wait_timeout(deadlines, wait)
                        .unwrap_or_else(|e| e.into_inner())
                        .0
                }
                None => timer
                    .changed
                    .wait(deadlines)
                    .unwrap_or_else(|e| e.into_inner()),
            };
        }
    }

    pub(super) fn at(when: Instant, due: Due) -> Key {
        let timer = timer();
        let (key, first) = timer
            .deadlines
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .add(when, due);
        if first {
            timer.changed.notify_one();
        }
        key
    }

    pub(super) fn cancel(key: Key) {
        let mut deadlines = timer().deadlines.lock().unwrap_or_else(|e| e.into_inner());
        deadlines.due.remove(&key.0);
    }
}

#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
mod imp {
    use std::cell::RefCell;

    use wasm_bindgen::prelude::*;

    use super::{Deadlines, Due, Key};
    use crate::clock::Instant;

    #[wasm_bindgen]
    extern "C" {
        #[wasm_bindgen(js_name = setTimeout)]
        fn set_timeout(tick: &Closure<dyn FnMut()>, milliseconds: f64) -> f64;
        #[wasm_bindgen(js_name = clearTimeout)]
        fn clear_timeout(handle: f64);
    }

    #[derive(Default)]
    struct Timer {
        deadlines: Deadlines,
        /// When the armed `setTimeout` fires, and its handle.
        armed: Option<(Instant, f64)>,
    }

    thread_local! {
        static TIMER: RefCell<Timer> = RefCell::default();
        /// The one callback every `setTimeout` calls, made once and kept.
        static TICK: Closure<dyn FnMut()> = Closure::new(tick);
    }

    /// Calls what is due, then arms for the next.
    fn tick() {
        let ready = TIMER.with_borrow_mut(|timer| {
            timer.armed = None;
            timer.deadlines.take_due(Instant::now())
        });
        for due in ready {
            due();
        }
        TIMER.with_borrow_mut(arm);
    }

    /// Arms the `setTimeout` for the next deadline, if it is sooner than
    /// the one armed.
    fn arm(timer: &mut Timer) {
        let Some(next) = timer.deadlines.next_due() else {
            return;
        };
        if let Some((armed, handle)) = timer.armed {
            if armed <= next {
                return;
            }
            clear_timeout(handle);
        }
        let wait = next.saturating_duration_since(Instant::now());
        let handle = TICK.with(|tick| set_timeout(tick, wait.as_secs_f64() * 1000.0));
        timer.armed = Some((next, handle));
    }

    pub(super) fn at(when: Instant, due: Due) -> Key {
        TIMER.with_borrow_mut(|timer| {
            let (key, _) = timer.deadlines.add(when, due);
            arm(timer);
            key
        })
    }

    pub(super) fn cancel(key: Key) {
        TIMER.with_borrow_mut(|timer| timer.deadlines.due.remove(&key.0));
    }
}

/// Calls `due` at `when`, unless cancelled first: on the timer's thread,
/// or on the web, the page's.
pub(crate) fn at(when: Instant, due: impl FnOnce() + Send + 'static) -> Key {
    imp::at(when, Box::new(due))
}

/// Forgets a deadline not yet due.
pub(crate) fn cancel(key: Key) {
    imp::cancel(key);
}

/// A future done after `duration`, on any executor or none: for an
/// interceptor's backoff.
pub fn sleep(duration: Duration) -> Sleep {
    Sleep {
        when: Instant::now() + duration,
        state: Arc::new(Mutex::new(Wait::default())),
        key: None,
    }
}

#[derive(Default)]
struct Wait {
    done: bool,
    waker: Option<Waker>,
}

/// What [`sleep`] gives.
pub struct Sleep {
    when: Instant,
    state: Arc<Mutex<Wait>>,
    key: Option<Key>,
}

impl Future for Sleep {
    type Output = ();

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<()> {
        if Instant::now() >= self.when {
            return Poll::Ready(());
        }
        {
            let mut wait = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if wait.done {
                return Poll::Ready(());
            }
            wait.waker = Some(cx.waker().clone());
        }
        if self.key.is_none() {
            let state = self.state.clone();
            let when = self.when;
            self.key = Some(at(when, move || {
                let waker = {
                    let mut wait = state.lock().unwrap_or_else(|e| e.into_inner());
                    wait.done = true;
                    wait.waker.take()
                };
                if let Some(waker) = waker {
                    waker.wake();
                }
            }));
        }
        Poll::Pending
    }
}

impl Drop for Sleep {
    fn drop(&mut self) {
        if let Some(key) = self.key.take() {
            cancel(key);
        }
    }
}

#[cfg(all(test, not(all(target_arch = "wasm32", target_os = "unknown"))))]
mod tests {
    use super::*;
    use std::sync::mpsc;

    #[test]
    fn deadlines_come_in_order_and_a_cancelled_one_never() {
        let (sender, told) = mpsc::channel();
        let now = Instant::now();
        for (n, ms) in [(3, 60), (1, 20), (2, 40)] {
            let sender = sender.clone();
            at(now + Duration::from_millis(ms), move || {
                sender.send(n).unwrap()
            });
        }
        let gone = at(now + Duration::from_millis(30), move || {
            sender.send(9).unwrap()
        });
        cancel(gone);
        let order: Vec<i32> = (0..3)
            .map(|_| told.recv_timeout(Duration::from_secs(2)).unwrap())
            .collect();
        assert_eq!(order, [1, 2, 3]);
        assert!(now.elapsed() >= Duration::from_millis(60));
        assert!(told.recv_timeout(Duration::from_millis(50)).is_err());
    }

    #[test]
    fn a_sleep_wakes_its_task() {
        let start = Instant::now();
        crate::block_on(sleep(Duration::from_millis(30)));
        assert!(start.elapsed() >= Duration::from_millis(30));
    }
}
