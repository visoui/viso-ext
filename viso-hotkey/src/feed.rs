//! Where presses go: to every stream the app holds. A press while it holds
//! none is not kept: a hotkey acts when it is pressed, not later.

use std::collections::VecDeque;
use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex, MutexGuard, Weak};
use std::task::{Context, Poll, Waker};

use crate::HotkeyId;

/// The most presses a stream keeps that the app has not taken; the oldest
/// go first.
const KEPT: usize = 32;

#[derive(Default)]
struct Queue {
    presses: VecDeque<HotkeyId>,
    waker: Option<Waker>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

/// The presses of one source: the system's, or a mock's.
#[derive(Default)]
pub(crate) struct Feed(Mutex<Vec<Weak<Mutex<Queue>>>>);

/// The system's presses.
pub(crate) static SYSTEM: Feed = Feed(Mutex::new(Vec::new()));

impl Feed {
    /// Hand a press of `id` to every stream held. From any thread.
    pub(crate) fn deliver(&self, id: HotkeyId) {
        let mut wakers = Vec::new();
        {
            let mut streams = lock(&self.0);
            streams.retain(|s| s.strong_count() > 0);
            for stream in streams.iter().filter_map(Weak::upgrade) {
                let mut queue = lock(&stream);
                if queue.presses.len() == KEPT {
                    queue.presses.pop_front();
                }
                queue.presses.push_back(id);
                wakers.extend(queue.waker.take());
            }
        }
        for waker in wakers {
            waker.wake();
        }
    }

    /// A new stream of the presses from now on.
    pub(crate) fn stream(&self) -> Presses {
        let queue = Arc::new(Mutex::new(Queue::default()));
        lock(&self.0).push(Arc::downgrade(&queue));
        Presses { queue }
    }
}

/// The presses of the app's hotkeys, from the moment the stream is made
/// until it is dropped.
///
/// Every stream the app holds gets every press; those it does not take are
/// kept, the newest 32. Take them from anywhere, by polling or awaiting:
/// the system delivers from its own thread.
pub struct Presses {
    queue: Arc<Mutex<Queue>>,
}

impl Presses {
    /// The oldest press not taken yet, if one came.
    pub fn try_next(&mut self) -> Option<HotkeyId> {
        lock(&self.queue).presses.pop_front()
    }

    /// The next press, once it comes.
    // A future, as a stream's next is, not an iterator's.
    #[allow(clippy::should_implement_trait)]
    pub fn next(&mut self) -> Next<'_> {
        Next { presses: self }
    }
}

impl fmt::Debug for Presses {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Presses")
            .field("queued", &lock(&self.queue).presses.len())
            .finish()
    }
}

/// The future [`Presses::next`] returns.
#[must_use = "a future does nothing unless awaited or polled"]
pub struct Next<'a> {
    presses: &'a mut Presses,
}

impl Future for Next<'_> {
    type Output = HotkeyId;

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<HotkeyId> {
        let mut queue = lock(&self.presses.queue);
        match queue.presses.pop_front() {
            Some(id) => Poll::Ready(id),
            None => {
                queue.waker = Some(cx.waker().clone());
                Poll::Pending
            }
        }
    }
}
