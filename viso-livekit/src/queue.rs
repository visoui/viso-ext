//! Hand-offs between the app's tasks and the room's driver: a queue one
//! taker waits on, and an answer to one request.

use std::collections::VecDeque;
use std::future::poll_fn;
use std::sync::{Arc, Mutex, MutexGuard};
use std::task::{Context, Poll, Waker};

/// Items for one taker, in order, until it is closed.
pub(crate) struct Queue<T> {
    inner: Mutex<Items<T>>,
}

struct Items<T> {
    items: VecDeque<T>,
    waker: Option<Waker>,
    closed: bool,
}

impl<T> Default for Queue<T> {
    fn default() -> Queue<T> {
        Queue {
            inner: Mutex::new(Items {
                items: VecDeque::new(),
                waker: None,
                closed: false,
            }),
        }
    }
}

impl<T> Queue<T> {
    fn lock(&self) -> MutexGuard<'_, Items<T>> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Adds `item`, waking the taker; answers it back where the queue
    /// closed.
    pub(crate) fn push(&self, item: T) -> Result<(), T> {
        let waker = {
            let mut inner = self.lock();
            if inner.closed {
                return Err(item);
            }
            inner.items.push_back(item);
            inner.waker.take()
        };
        if let Some(waker) = waker {
            waker.wake();
        }
        Ok(())
    }

    /// Takes no more; what is in it is still taken.
    pub(crate) fn close(&self) {
        let waker = {
            let mut inner = self.lock();
            inner.closed = true;
            inner.waker.take()
        };
        if let Some(waker) = waker {
            waker.wake();
        }
    }

    pub(crate) fn poll_next(&self, cx: &mut Context<'_>) -> Poll<Option<T>> {
        let mut inner = self.lock();
        if let Some(item) = inner.items.pop_front() {
            return Poll::Ready(Some(item));
        }
        if inner.closed {
            return Poll::Ready(None);
        }
        inner.waker = Some(cx.waker().clone());
        Poll::Pending
    }

    /// The next item; `None` once it closed and every item was taken.
    pub(crate) async fn next(&self) -> Option<T> {
        poll_fn(|cx| self.poll_next(cx)).await
    }
}

/// Where an answer to one request is given.
pub(crate) struct Answerer<T> {
    slot: Arc<Mutex<Slot<T>>>,
}

/// An answer to one request, waited for; `None` where the request was
/// dropped unanswered.
pub(crate) struct Answer<T> {
    slot: Arc<Mutex<Slot<T>>>,
}

struct Slot<T> {
    value: Option<T>,
    waker: Option<Waker>,
    dropped: bool,
}

/// An answer, and where to give it.
pub(crate) fn answer<T>() -> (Answerer<T>, Answer<T>) {
    let slot = Arc::new(Mutex::new(Slot {
        value: None,
        waker: None,
        dropped: false,
    }));
    (Answerer { slot: slot.clone() }, Answer { slot })
}

fn lock<T>(slot: &Mutex<Slot<T>>) -> MutexGuard<'_, Slot<T>> {
    slot.lock().unwrap_or_else(|e| e.into_inner())
}

impl<T> Answerer<T> {
    pub(crate) fn give(self, value: T) {
        let waker = {
            let mut slot = lock(&self.slot);
            slot.value = Some(value);
            slot.waker.take()
        };
        if let Some(waker) = waker {
            waker.wake();
        }
    }
}

impl<T> Drop for Answerer<T> {
    fn drop(&mut self) {
        let waker = {
            let mut slot = lock(&self.slot);
            slot.dropped = true;
            slot.waker.take()
        };
        if let Some(waker) = waker {
            waker.wake();
        }
    }
}

impl<T> Answer<T> {
    pub(crate) async fn get(self) -> Option<T> {
        poll_fn(|cx| {
            let mut slot = lock(&self.slot);
            if let Some(value) = slot.value.take() {
                return Poll::Ready(Some(value));
            }
            if slot.dropped {
                return Poll::Ready(None);
            }
            slot.waker = Some(cx.waker().clone());
            Poll::Pending
        })
        .await
    }
}

#[cfg(all(test, not(all(target_arch = "wasm32", target_os = "unknown"))))]
mod tests {
    use super::*;

    #[test]
    fn a_queue_hands_its_items_in_order_and_ends_when_closed() {
        let queue = Queue::default();
        queue.push(1).unwrap();
        queue.push(2).unwrap();
        queue.close();
        assert_eq!(queue.push(3), Err(3));
        let taken = viso_net::block_on(async {
            let mut taken = Vec::new();
            while let Some(item) = queue.next().await {
                taken.push(item);
            }
            taken
        });
        assert_eq!(taken, [1, 2]);
    }

    #[test]
    fn an_answer_comes_from_another_thread_or_not_at_all() {
        let (answerer, given) = answer();
        std::thread::spawn(move || answerer.give("done"));
        assert_eq!(viso_net::block_on(given.get()), Some("done"));
        let (answerer, dropped) = answer::<()>();
        drop(answerer);
        assert_eq!(viso_net::block_on(dropped.get()), None);
    }
}
