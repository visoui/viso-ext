//! The system's level as it changes: the newest is kept for the app, which
//! takes it at its own pace, polling or awaiting.

use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex, MutexGuard};
use std::task::{Context, Poll, Waker};

use viso_common::{ServiceError, ServiceResult};

#[derive(Default)]
struct State {
    /// The newest report not taken: a level replaces the one before it.
    latest: Option<ServiceResult<f32>>,
    waker: Option<Waker>,
    /// No more reports come.
    ended: bool,
    /// The app dropped the watch.
    dropped: bool,
}

#[derive(Default)]
struct Feed(Mutex<State>);

impl Feed {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }
}

/// The system's brightness each time it changes, from the moment the watch
/// is made until it is dropped.
///
/// A level not taken before the next comes gives way to it: the watch holds
/// the newest only. A watch the platform cannot keep reports its error and
/// ends; [`next`](Watch::next) then answers `None`. Reports come from the
/// platform's thread, never the caller's.
#[must_use = "a watch stops as soon as it is dropped"]
pub struct Watch {
    feed: Arc<Feed>,
    stop: Option<Box<dyn FnOnce() + Send>>,
}

/// The sending half of a [`Watch`], kept by the backend.
#[derive(Clone)]
pub(crate) struct Sink(Arc<Feed>);

/// A watch and the sink its backend reports to.
pub(crate) fn watch() -> (Sink, Watch) {
    let feed = Arc::new(Feed::default());
    (Sink(feed.clone()), Watch { feed, stop: None })
}

/// A watch that ended at once with `error`.
pub(crate) fn ended(error: ServiceError) -> Watch {
    let (sink, watch) = watch();
    sink.end(error);
    watch
}

/// A watch of `read`, called once a second on a thread of its own and
/// reported when its answer changes: for platforms that send no notice.
#[cfg(any(target_os = "macos", target_os = "windows", target_os = "linux"))]
pub(crate) fn polled(read: impl Fn() -> ServiceResult<f32> + Send + 'static) -> Watch {
    let (sink, watch) = watch();
    let polling = sink.clone();
    let spawned = std::thread::Builder::new()
        .name("viso-brightness".into())
        .spawn(move || {
            let mut last = None;
            while polling.wanted() {
                match read() {
                    Ok(level) => {
                        if last != Some(level) {
                            last = Some(level);
                            polling.level(level);
                        }
                    }
                    Err(error) => {
                        polling.end(error);
                        return;
                    }
                }
                std::thread::sleep(std::time::Duration::from_secs(1));
            }
        });
    if let Err(error) = spawned {
        sink.end(ServiceError::Failed(error.to_string()));
    }
    watch
}

impl Sink {
    /// Reports `level`, in place of one not taken.
    pub(crate) fn level(&self, level: f32) {
        let waker = {
            let mut state = self.0.lock();
            if state.ended {
                return;
            }
            state.latest = Some(Ok(level));
            state.waker.take()
        };
        if let Some(waker) = waker {
            waker.wake();
        }
    }

    /// Reports `error` and ends the watch.
    pub(crate) fn end(&self, error: ServiceError) {
        let waker = {
            let mut state = self.0.lock();
            if state.ended {
                return;
            }
            state.latest = Some(Err(error));
            state.ended = true;
            state.waker.take()
        };
        if let Some(waker) = waker {
            waker.wake();
        }
    }

    /// Whether the app still holds the watch.
    pub(crate) fn wanted(&self) -> bool {
        !self.0.lock().dropped
    }
}

impl Watch {
    /// Run `stop` once the watch is dropped, to let the system's watch go.
    #[cfg_attr(not(any(target_os = "android", target_os = "ios")), allow(dead_code))]
    pub(crate) fn on_drop(mut self, stop: impl FnOnce() + Send + 'static) -> Self {
        if self.feed.lock().dropped {
            stop();
        } else {
            self.stop = Some(Box::new(stop));
        }
        self
    }

    /// The newest report not taken yet, if one came.
    pub fn try_next(&mut self) -> Option<ServiceResult<f32>> {
        self.feed.lock().latest.take()
    }

    /// The next report, once it comes; `None` once the watch ended and its
    /// last report was taken.
    // A future, as a stream's next is, not an iterator's.
    #[allow(clippy::should_implement_trait)]
    pub fn next(&mut self) -> Next<'_> {
        Next { watch: self }
    }

    /// Whether the watch ended: no more reports come after the one held.
    pub fn is_ended(&self) -> bool {
        self.feed.lock().ended
    }

    /// Stops the watch now; dropping it does the same.
    pub fn cancel(self) {}
}

impl Drop for Watch {
    fn drop(&mut self) {
        {
            let mut state = self.feed.lock();
            state.dropped = true;
            state.ended = true;
            state.latest = None;
        }
        if let Some(stop) = self.stop.take() {
            stop();
        }
    }
}

impl fmt::Debug for Watch {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let state = self.feed.lock();
        f.debug_struct("Watch")
            .field("latest", &state.latest)
            .field("ended", &state.ended)
            .finish()
    }
}

/// The future [`Watch::next`] returns.
#[must_use = "a future does nothing unless awaited or polled"]
pub struct Next<'a> {
    watch: &'a mut Watch,
}

impl Future for Next<'_> {
    type Output = Option<ServiceResult<f32>>;

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let mut state = self.watch.feed.lock();
        if let Some(report) = state.latest.take() {
            return Poll::Ready(Some(report));
        }
        if state.ended {
            return Poll::Ready(None);
        }
        state.waker = Some(cx.waker().clone());
        Poll::Pending
    }
}
