//! Where responses go: to every stream the app holds that takes them, or,
//! while it holds none, into a queue the next such stream starts with, so
//! the response that launched the app is not lost before the app asks for
//! its responses.

use std::collections::VecDeque;
use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex, MutexGuard, Weak};
use std::task::{Context, Poll, Waker};

use crate::Response;

/// The most responses kept for an app that takes none; the oldest go
/// first.
const KEPT: usize = 64;

#[derive(Default)]
struct Queue {
    responses: VecDeque<Response>,
    waker: Option<Waker>,
}

impl Queue {
    /// Queue `response`, dropping the oldest beyond what is kept; the waker
    /// to wake.
    fn push(&mut self, response: Response) -> Option<Waker> {
        if self.responses.len() == KEPT {
            self.responses.pop_front();
        }
        self.responses.push_back(response);
        self.waker.take()
    }
}

type Shared = Arc<Mutex<Queue>>;

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

/// A stream held, and the ids it takes: those starting with `prefix`.
struct Held {
    queue: Weak<Mutex<Queue>>,
    prefix: String,
}

#[derive(Default)]
struct State {
    streams: Vec<Held>,
    /// Responses that came while no stream taking them was held.
    waiting: Queue,
}

/// The responses of one source: the system's, or a mock's.
#[derive(Default)]
pub(crate) struct Feed(Mutex<State>);

/// The system's responses.
pub(crate) static SYSTEM: Feed = Feed(Mutex::new(State {
    streams: Vec::new(),
    waiting: Queue {
        responses: VecDeque::new(),
        waker: None,
    },
}));

impl Feed {
    /// Hand `response` to every stream held that takes it, or keep it for
    /// the next.
    pub(crate) fn deliver(&self, response: Response) {
        let mut wakers = Vec::new();
        {
            let mut state = lock(&self.0);
            state.streams.retain(|s| s.queue.strong_count() > 0);
            let streams: Vec<Shared> = state
                .streams
                .iter()
                .filter(|s| response.id().starts_with(&s.prefix))
                .filter_map(|s| s.queue.upgrade())
                .collect();
            if streams.is_empty() {
                state.waiting.push(response);
            } else {
                for stream in &streams {
                    wakers.extend(lock(stream).push(response.clone()));
                }
            }
        }
        for waker in wakers {
            waker.wake();
        }
    }

    /// A new stream of the responses to ids starting with `prefix` (all of
    /// them for an empty one), starting with those kept for it.
    pub(crate) fn stream(&self, prefix: &str) -> Responses {
        let mut state = lock(&self.0);
        let (taken, left): (VecDeque<Response>, VecDeque<Response>) =
            std::mem::take(&mut state.waiting.responses)
                .into_iter()
                .partition(|r| r.id().starts_with(prefix));
        state.waiting.responses = left;
        let queue = Queue {
            responses: taken,
            waker: None,
        };
        let shared = Arc::new(Mutex::new(queue));
        state.streams.push(Held {
            queue: Arc::downgrade(&shared),
            prefix: prefix.to_owned(),
        });
        Responses { queue: shared }
    }
}

/// What the user does with the app's notifications, from the moment the
/// stream is made (and what they did before, while no stream taking it was
/// held) until it is dropped.
///
/// Every stream the app holds gets every response it takes. Responses it
/// does not take are kept, the newest 64. Take them from anywhere, by
/// polling or awaiting; the system delivers from its own thread.
#[must_use = "responses are only kept while the stream is held"]
pub struct Responses {
    queue: Shared,
}

impl Responses {
    /// The oldest response not taken yet, if one came.
    pub fn try_next(&mut self) -> Option<Response> {
        lock(&self.queue).responses.pop_front()
    }

    /// The next response, once it comes.
    // A future, as a stream's next is, not an iterator's.
    #[allow(clippy::should_implement_trait)]
    pub fn next(&mut self) -> NextResponse<'_> {
        NextResponse { responses: self }
    }
}

impl fmt::Debug for Responses {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Responses")
            .field("queued", &lock(&self.queue).responses.len())
            .finish()
    }
}

/// The future [`Responses::next`] returns.
#[must_use = "a future does nothing unless awaited or polled"]
pub struct NextResponse<'a> {
    responses: &'a mut Responses,
}

impl Future for NextResponse<'_> {
    type Output = Response;

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Response> {
        let mut queue = lock(&self.responses.queue);
        match queue.responses.pop_front() {
            Some(response) => Poll::Ready(response),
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

    fn opened(id: &str) -> Response {
        Response::Opened { id: id.into() }
    }

    #[test]
    fn responses_before_a_stream_wait_for_it() {
        let feed = Feed::default();
        feed.deliver(opened("a"));
        let mut first = feed.stream("");
        let mut second = feed.stream("");
        feed.deliver(opened("b"));
        assert_eq!(first.try_next(), Some(opened("a")));
        assert_eq!(first.try_next(), Some(opened("b")));
        assert_eq!(second.try_next(), Some(opened("b")));
        assert_eq!(second.try_next(), None);
        drop((first, second));
        feed.deliver(opened("c"));
        assert_eq!(feed.stream("").try_next(), Some(opened("c")));
    }

    #[test]
    fn a_prefixed_stream_takes_its_own_and_leaves_the_rest_kept() {
        let feed = Feed::default();
        feed.deliver(opened("call.1"));
        feed.deliver(opened("note"));
        let mut calls = feed.stream("call.");
        assert_eq!(calls.try_next(), Some(opened("call.1")));
        assert_eq!(calls.try_next(), None);
        // Held, it takes its own; the others wait for a stream taking them.
        feed.deliver(opened("call.2"));
        feed.deliver(opened("other"));
        assert_eq!(calls.try_next(), Some(opened("call.2")));
        assert_eq!(calls.try_next(), None);
        let mut all = feed.stream("");
        assert_eq!(all.try_next(), Some(opened("note")));
        assert_eq!(all.try_next(), Some(opened("other")));
        assert_eq!(all.try_next(), None);
        // Every stream taking a response gets it.
        feed.deliver(opened("call.3"));
        assert_eq!(calls.try_next(), Some(opened("call.3")));
        assert_eq!(all.try_next(), Some(opened("call.3")));
    }

    #[test]
    fn a_response_wakes_the_task_waiting() {
        let feed = Feed::default();
        let mut responses = feed.stream("");
        let count = Arc::new(Count(AtomicUsize::new(0)));
        let waker = Waker::from(count.clone());
        let mut cx = Context::from_waker(&waker);
        assert!(Pin::new(&mut responses.next()).poll(&mut cx).is_pending());
        feed.deliver(opened("a"));
        assert_eq!(count.0.load(Ordering::SeqCst), 1);
        assert_eq!(
            Pin::new(&mut responses.next()).poll(&mut cx),
            Poll::Ready(opened("a"))
        );
    }

    #[test]
    fn an_unread_queue_keeps_the_newest() {
        let feed = Feed::default();
        for i in 0..100 {
            feed.deliver(opened(&i.to_string()));
        }
        assert_eq!(feed.stream("").try_next(), Some(opened("36")));
    }
}
