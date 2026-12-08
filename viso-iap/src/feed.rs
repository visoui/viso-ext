//! Where transactions the store hands the app go: to every stream the app
//! holds, or, while it holds none, into a queue the next stream starts
//! with, so one that came as the app launched is not lost before the app
//! asks for its transactions.

use std::collections::VecDeque;
use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex, MutexGuard, Weak};
use std::task::{Context, Poll, Waker};

use crate::Transaction;

/// The most transactions kept for an app that takes none; the oldest go
/// first.
const KEPT: usize = 64;

#[derive(Default)]
struct Queue {
    transactions: VecDeque<Transaction>,
    waker: Option<Waker>,
}

impl Queue {
    /// Queue `transaction`, dropping the oldest beyond what is kept; the
    /// waker to wake.
    fn push(&mut self, transaction: Transaction) -> Option<Waker> {
        if self.transactions.len() == KEPT {
            self.transactions.pop_front();
        }
        self.transactions.push_back(transaction);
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
    /// Transactions that came while no stream was held.
    waiting: Queue,
}

/// The transactions of one source: the store's, or a mock's.
#[derive(Default)]
pub(crate) struct Feed(Mutex<State>);

/// The store's transactions.
pub(crate) static SYSTEM: Feed = Feed(Mutex::new(State {
    streams: Vec::new(),
    waiting: Queue {
        transactions: VecDeque::new(),
        waker: None,
    },
}));

impl Feed {
    /// Hand `transaction` to every stream held, or keep it for the next.
    pub(crate) fn deliver(&self, transaction: Transaction) {
        let mut wakers = Vec::new();
        {
            let mut state = lock(&self.0);
            state.streams.retain(|s| s.strong_count() > 0);
            let streams: Vec<Shared> = state.streams.iter().filter_map(Weak::upgrade).collect();
            if streams.is_empty() {
                state.waiting.push(transaction);
            } else {
                for stream in &streams {
                    wakers.extend(lock(stream).push(transaction.clone()));
                }
            }
        }
        for waker in wakers {
            waker.wake();
        }
    }

    /// A new stream, starting with the transactions kept for it.
    pub(crate) fn stream(&self) -> Transactions {
        let mut state = lock(&self.0);
        let queue = Queue {
            transactions: std::mem::take(&mut state.waiting.transactions),
            waker: None,
        };
        let shared = Arc::new(Mutex::new(queue));
        state.streams.push(Arc::downgrade(&shared));
        Transactions { queue: shared }
    }
}

/// The transactions the store hands the app outside a purchase it is
/// awaiting, from the moment the stream is made (and those that came
/// before while no stream was held) until it is dropped.
///
/// Every stream the app holds gets every transaction. Those it does not
/// take are kept, the newest 64. Take them from anywhere, by polling or
/// awaiting; the store delivers from its own thread.
#[must_use = "transactions are only kept while the stream is held"]
pub struct Transactions {
    queue: Shared,
}

impl Transactions {
    /// The oldest transaction not taken yet, if one came.
    pub fn try_next(&mut self) -> Option<Transaction> {
        lock(&self.queue).transactions.pop_front()
    }

    /// The next transaction, once it comes.
    // A future, as a stream's next is, not an iterator's.
    #[allow(clippy::should_implement_trait)]
    pub fn next(&mut self) -> Next<'_> {
        Next { transactions: self }
    }
}

impl fmt::Debug for Transactions {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Transactions")
            .field("queued", &lock(&self.queue).transactions.len())
            .finish()
    }
}

/// The future [`Transactions::next`] returns.
#[must_use = "a future does nothing unless awaited or polled"]
pub struct Next<'a> {
    transactions: &'a mut Transactions,
}

impl Future for Next<'_> {
    type Output = Transaction;

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Transaction> {
        let mut queue = lock(&self.transactions.queue);
        match queue.transactions.pop_front() {
            Some(transaction) => Poll::Ready(transaction),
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

    fn transaction(id: usize) -> Transaction {
        let mut transaction = Transaction::new(id.to_string(), "coins");
        transaction.purchased_at = std::time::UNIX_EPOCH;
        transaction
    }

    #[test]
    fn transactions_before_a_stream_wait_for_it() {
        let feed = Feed::default();
        feed.deliver(transaction(1));
        let mut first = feed.stream();
        let mut second = feed.stream();
        feed.deliver(transaction(2));
        assert_eq!(first.try_next(), Some(transaction(1)));
        assert_eq!(first.try_next(), Some(transaction(2)));
        assert_eq!(second.try_next(), Some(transaction(2)));
        assert_eq!(second.try_next(), None);
        drop((first, second));
        feed.deliver(transaction(3));
        assert_eq!(feed.stream().try_next(), Some(transaction(3)));
    }

    #[test]
    fn a_transaction_wakes_the_task_waiting() {
        let feed = Feed::default();
        let mut transactions = feed.stream();
        let count = Arc::new(Count(AtomicUsize::new(0)));
        let waker = Waker::from(count.clone());
        let mut cx = Context::from_waker(&waker);
        assert!(
            Pin::new(&mut transactions.next())
                .poll(&mut cx)
                .is_pending()
        );
        feed.deliver(transaction(7));
        assert_eq!(count.0.load(Ordering::SeqCst), 1);
        assert_eq!(
            Pin::new(&mut transactions.next()).poll(&mut cx),
            Poll::Ready(transaction(7))
        );
    }

    #[test]
    fn an_unread_queue_keeps_the_newest() {
        let feed = Feed::default();
        for i in 0..100 {
            feed.deliver(transaction(i));
        }
        assert_eq!(feed.stream().try_next(), Some(transaction(36)));
    }
}
