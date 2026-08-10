//! Where pushed messages go: to every stream the app holds, or, while it
//! holds none, into a queue the next stream starts with, so a message that
//! launched the app is not lost before the app asks for its messages.

use std::collections::VecDeque;
use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex, MutexGuard, Weak};
use std::task::{Context, Poll, Waker};

use crate::Message;

/// The most messages kept for an app that takes none; the oldest go first.
const KEPT: usize = 64;

#[derive(Default)]
struct Queue {
    messages: VecDeque<Message>,
    waker: Option<Waker>,
}

impl Queue {
    /// Queue `message`, dropping the oldest beyond what is kept; the waker
    /// to wake.
    fn push(&mut self, message: Message) -> Option<Waker> {
        if self.messages.len() == KEPT {
            self.messages.pop_front();
        }
        self.messages.push_back(message);
        self.waker.take()
    }
}

type Shared = Arc<Mutex<Queue>>;

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

#[derive(Default)]
struct State {
    streams: Vec<Weak<Mutex<Queue>>>,
    /// Messages that came while no stream was held.
    waiting: Queue,
}

/// The messages of one source: the system's, or a mock's.
#[derive(Default)]
pub(crate) struct Feed(Mutex<State>);

/// The system's messages.
pub(crate) static SYSTEM: Feed = Feed(Mutex::new(State {
    streams: Vec::new(),
    waiting: Queue {
        messages: VecDeque::new(),
        waker: None,
    },
}));

impl Feed {
    /// Hand `message` to every stream held, or keep it for the next.
    pub(crate) fn deliver(&self, message: Message) {
        let mut wakers = Vec::new();
        {
            let mut state = lock(&self.0);
            state.streams.retain(|s| s.strong_count() > 0);
            let streams: Vec<Shared> = state.streams.iter().filter_map(Weak::upgrade).collect();
            if streams.is_empty() {
                state.waiting.push(message);
            } else {
                for stream in &streams {
                    wakers.extend(lock(stream).push(message.clone()));
                }
            }
        }
        for waker in wakers {
            waker.wake();
        }
    }

    /// A new stream, starting with the messages kept for it.
    pub(crate) fn stream(&self) -> Messages {
        let mut state = lock(&self.0);
        let queue = Queue {
            messages: std::mem::take(&mut state.waiting.messages),
            waker: None,
        };
        let shared = Arc::new(Mutex::new(queue));
        state.streams.push(Arc::downgrade(&shared));
        Messages { queue: shared }
    }
}

/// The messages pushed to the app, from the moment the stream is made (and
/// those that came before while no stream was held) until it is dropped.
///
/// Every stream the app holds gets every message. Messages it does not
/// take are kept, the newest 64. Take them from anywhere, by polling or
/// awaiting; the system delivers from its own thread.
#[must_use = "messages are only kept while the stream is held"]
pub struct Messages {
    queue: Shared,
}

impl Messages {
    /// The oldest message not taken yet, if one came.
    pub fn try_next(&mut self) -> Option<Message> {
        lock(&self.queue).messages.pop_front()
    }

    /// The next message, once it comes.
    // A future, as a stream's next is, not an iterator's.
    #[allow(clippy::should_implement_trait)]
    pub fn next(&mut self) -> Next<'_> {
        Next { messages: self }
    }
}

impl fmt::Debug for Messages {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Messages")
            .field("queued", &lock(&self.queue).messages.len())
            .finish()
    }
}

/// The future [`Messages::next`] returns.
#[must_use = "a future does nothing unless awaited or polled"]
pub struct Next<'a> {
    messages: &'a mut Messages,
}

impl Future for Next<'_> {
    type Output = Message;

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Message> {
        let mut queue = lock(&self.messages.queue);
        match queue.messages.pop_front() {
            Some(message) => Poll::Ready(message),
            None => {
                queue.waker = Some(cx.waker().clone());
                Poll::Pending
            }
        }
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

    fn message(id: usize) -> Message {
        Message::new().with("id", id.to_string())
    }

    #[test]
    fn messages_before_a_stream_wait_for_it() {
        let feed = Feed::default();
        feed.deliver(message(1));
        let mut first = feed.stream();
        let mut second = feed.stream();
        feed.deliver(message(2));
        assert_eq!(first.try_next(), Some(message(1)));
        assert_eq!(first.try_next(), Some(message(2)));
        assert_eq!(second.try_next(), Some(message(2)));
        assert_eq!(second.try_next(), None);
        drop((first, second));
        feed.deliver(message(3));
        assert_eq!(feed.stream().try_next(), Some(message(3)));
    }

    #[test]
    fn a_message_wakes_the_task_waiting() {
        let feed = Feed::default();
        let mut messages = feed.stream();
        let count = Arc::new(Count(AtomicUsize::new(0)));
        let waker = Waker::from(count.clone());
        let mut cx = Context::from_waker(&waker);
        assert!(Pin::new(&mut messages.next()).poll(&mut cx).is_pending());
        feed.deliver(message(7));
        assert_eq!(count.0.load(Ordering::SeqCst), 1);
        assert_eq!(
            Pin::new(&mut messages.next()).poll(&mut cx),
            Poll::Ready(message(7))
        );
    }

    #[test]
    fn an_unread_queue_keeps_the_newest() {
        let feed = Feed::default();
        for i in 0..100 {
            feed.deliver(message(i));
        }
        assert_eq!(feed.stream().try_next(), Some(message(36)));
    }
}
