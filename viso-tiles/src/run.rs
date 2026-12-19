//! Where work runs off the caller's thread: blocking file reads on a small
//! pool of the crate's threads, and network-backed lookups as tasks on one
//! thread of the crate's that polls them as they wake. On the web, which
//! has one thread, tasks go to the page's queue and work runs in place.

use std::future::Future;
use std::task::Poll;

use viso_common::{Reply, reply};

use crate::Result;

/// Runs `work` on the crate's I/O pool and answers with what it returns.
/// The work is skipped when the reply is dropped before it starts.
pub fn blocking<T, F>(work: F) -> Reply<T>
where
    T: Send + 'static,
    F: FnOnce() -> Result<T> + Send + 'static,
{
    let (completer, reply) = reply();
    imp::run(Box::new(move || {
        if !completer.is_abandoned() {
            completer.complete(work().map_err(Into::into));
        }
    }));
    reply
}

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
/// Runs `work` on the crate's I/O pool, answering no one: writes that must
/// land whether or not anyone waits for them.
pub fn background(work: impl FnOnce() + Send + 'static) {
    imp::run(Box::new(work));
}

/// Polls `future` to its end on the crate's task thread and answers with
/// its output.
pub fn spawn<T, F>(future: F) -> Reply<T>
where
    T: Send + 'static,
    F: Future<Output = Result<T>> + Send + 'static,
{
    let (completer, reply) = reply();
    imp::spawn(Box::pin(async move {
        // Dropping the reply drops the future at once, ending its download.
        let mut future = std::pin::pin!(future);
        let out = std::future::poll_fn(|cx| {
            if completer.poll_abandoned(cx).is_ready() {
                return Poll::Ready(None);
            }
            future.as_mut().poll(cx).map(Some)
        })
        .await;
        if let Some(out) = out {
            completer.complete(out.map_err(Into::into));
        }
    }));
    reply
}

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
/// Polls `future` to its end on the crate's task thread, answering no one.
pub fn detach(future: impl Future<Output = ()> + Send + 'static) {
    imp::spawn(Box::pin(future));
}

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
mod imp {
    use std::collections::VecDeque;
    use std::future::Future;
    use std::pin::Pin;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::mpsc::{Sender, channel};
    use std::sync::{Arc, Condvar, Mutex, OnceLock};
    use std::task::{Context, Wake, Waker};

    type Job = Box<dyn FnOnce() + Send>;
    type Task = Pin<Box<dyn Future<Output = ()> + Send>>;

    struct Pool {
        jobs: Mutex<VecDeque<Job>>,
        ready: Condvar,
    }

    fn pool() -> &'static Pool {
        static POOL: OnceLock<&'static Pool> = OnceLock::new();
        POOL.get_or_init(|| {
            let pool: &'static Pool = Box::leak(Box::new(Pool {
                jobs: Mutex::new(VecDeque::new()),
                ready: Condvar::new(),
            }));
            let threads = std::thread::available_parallelism()
                .map_or(2, |n| n.get())
                .clamp(2, 4);
            for i in 0..threads {
                std::thread::Builder::new()
                    .name(format!("viso-tiles-io-{i}"))
                    .spawn(move || {
                        loop {
                            let job = {
                                let mut jobs = pool.jobs.lock().unwrap_or_else(|e| e.into_inner());
                                loop {
                                    // The newest request first: a moving map
                                    // wants the tiles it asked for last.
                                    if let Some(job) = jobs.pop_back() {
                                        break job;
                                    }
                                    jobs = pool.ready.wait(jobs).unwrap_or_else(|e| e.into_inner());
                                }
                            };
                            job();
                        }
                    })
                    .expect("spawn a tile I/O thread");
            }
            pool
        })
    }

    pub fn run(job: Job) {
        let pool = pool();
        pool.jobs
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push_back(job);
        pool.ready.notify_one();
    }

    struct Slot {
        future: Mutex<Option<Task>>,
        queued: AtomicBool,
        queue: Sender<Arc<Slot>>,
    }

    impl Wake for Slot {
        fn wake(self: Arc<Self>) {
            if !self.queued.swap(true, Ordering::AcqRel) {
                let queue = self.queue.clone();
                let _ = queue.send(self);
            }
        }
    }

    fn queue() -> &'static Sender<Arc<Slot>> {
        static QUEUE: OnceLock<Sender<Arc<Slot>>> = OnceLock::new();
        QUEUE.get_or_init(|| {
            let (sender, receiver) = channel::<Arc<Slot>>();
            std::thread::Builder::new()
                .name("viso-tiles-tasks".into())
                .spawn(move || {
                    for slot in receiver {
                        slot.queued.store(false, Ordering::Release);
                        let waker = Waker::from(slot.clone());
                        let mut cx = Context::from_waker(&waker);
                        let mut future = slot.future.lock().unwrap_or_else(|e| e.into_inner());
                        if let Some(task) = future.as_mut()
                            && task.as_mut().poll(&mut cx).is_ready()
                        {
                            *future = None;
                        }
                    }
                })
                .expect("spawn the tile task thread");
            sender
        })
    }

    pub fn spawn(task: Task) {
        let queue = queue();
        let slot = Arc::new(Slot {
            future: Mutex::new(Some(task)),
            queued: AtomicBool::new(true),
            queue: queue.clone(),
        });
        let _ = queue.send(slot);
    }
}

#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
mod imp {
    use std::future::Future;
    use std::pin::Pin;

    pub fn run(job: Box<dyn FnOnce() + Send>) {
        job();
    }

    pub fn spawn(task: Pin<Box<dyn Future<Output = ()> + Send>>) {
        wasm_bindgen_futures::spawn_local(task);
    }
}

/// Runs `future` to its end on this thread; for tools and tests, never on
/// a UI thread.
#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
pub fn block_on<F: Future>(future: F) -> F::Output {
    viso_net::block_on(future)
}

#[cfg(all(test, not(all(target_arch = "wasm32", target_os = "unknown"))))]
mod tests {
    use super::*;
    use crate::Error;
    use std::sync::mpsc::{Sender, channel};
    use std::time::Duration;

    #[test]
    fn work_answers_from_the_pool() {
        let answers: Vec<_> = (0..32).map(|i| blocking(move || Ok(i * 2))).collect();
        for (i, answer) in answers.into_iter().enumerate() {
            assert_eq!(block_on(answer), Ok(i * 2));
        }
        let failed = block_on(blocking::<(), _>(|| Err(Error::Cancelled)));
        assert_eq!(failed, Err(viso_common::ServiceError::Cancelled));
    }

    #[test]
    fn tasks_wake_and_finish() {
        let inner = blocking(|| Ok(5));
        let outer = spawn(async move { Ok(inner.await? + 1) });
        assert_eq!(block_on(outer), Ok(6));
    }

    /// Says when it is dropped.
    struct Gone(Sender<()>);

    impl Drop for Gone {
        fn drop(&mut self) {
            let _ = self.0.send(());
        }
    }

    #[test]
    fn dropping_a_reply_drops_the_task_waiting_for_it() {
        let (tx, rx) = channel();
        let gone = Gone(tx);
        let reply = spawn(async move {
            let _gone = gone;
            std::future::pending::<crate::Result<()>>().await
        });
        assert!(
            rx.recv_timeout(Duration::from_millis(50)).is_err(),
            "still waiting"
        );
        drop(reply);
        rx.recv_timeout(Duration::from_secs(5))
            .expect("the task is dropped with its reply");
    }
}
