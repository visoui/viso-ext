//! A stream of positions: what a backend reports is queued for the app,
//! which takes it at its own pace, polling or awaiting.

use std::collections::VecDeque;
use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex, MutexGuard};
use std::task::{Context, Poll, Waker};

use viso_common::{ServiceError, ServiceResult};

use crate::{LocationSettings, Position, distance_between};

/// The most reports kept for an app that takes none; the oldest go first.
const KEPT: usize = 64;

#[derive(Default)]
struct State {
    queue: VecDeque<ServiceResult<Position>>,
    waker: Option<Waker>,
    /// The last position let through, which the distance filter measures
    /// from.
    last: Option<(f64, f64)>,
    distance_filter: f64,
    /// No more reports come: the backend ended the watch, or the app
    /// dropped it.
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

/// The positions a [`Geolocator::watch_position`] reports, from the moment
/// it is made until it is dropped.
///
/// Each report is a fix or an error: [`ServiceError::Disabled`] while the
/// location services are off, [`ServiceError::Failed`] for a fix the system
/// could not take. A watch that cannot go on, the permission refused or
/// withdrawn, reports [`ServiceError::Denied`] and ends: [`next`] then
/// answers `None`. Fixes nearer the last one let through than the
/// settings' distance filter are left out. Reports the app does not take
/// are kept, the newest 64 of them.
///
/// The watch may be taken from anywhere; the system reports from its own
/// thread, never the caller's.
///
/// [`Geolocator::watch_position`]: crate::Geolocator::watch_position
/// [`next`]: Watch::next
#[must_use = "a watch stops as soon as it is dropped"]
pub struct Watch {
    feed: Arc<Feed>,
    stop: Option<Box<dyn FnOnce() + Send>>,
}

/// The sending half of a [`Watch`], kept by the backend.
#[derive(Clone)]
pub(crate) struct Sink(Arc<Feed>);

/// A watch and the sink its backend reports to.
pub(crate) fn watch(settings: &LocationSettings) -> (Sink, Watch) {
    let feed = Arc::new(Feed::default());
    feed.lock().distance_filter = settings.distance_filter.max(0.0);
    (Sink(feed.clone()), Watch { feed, stop: None })
}

impl Watch {
    /// Run `stop` once the watch is dropped, to let the system's watch go.
    pub(crate) fn on_drop(mut self, stop: impl FnOnce() + Send + 'static) -> Self {
        if self.feed.lock().dropped {
            stop();
        } else {
            self.stop = Some(Box::new(stop));
        }
        self
    }

    /// The oldest report not taken yet, if one came.
    pub fn try_next(&mut self) -> Option<ServiceResult<Position>> {
        self.feed.lock().queue.pop_front()
    }

    /// The next report, once it comes; `None` once the watch ended and
    /// every report was taken.
    // A future, as a stream's next is, not an iterator's.
    #[allow(clippy::should_implement_trait)]
    pub fn next(&mut self) -> Next<'_> {
        Next { watch: self }
    }

    /// Whether the watch ended: no more reports come after those queued.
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
            state.queue.clear();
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
            .field("queued", &state.queue.len())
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
    type Output = Option<ServiceResult<Position>>;

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let mut state = self.watch.feed.lock();
        if let Some(report) = state.queue.pop_front() {
            return Poll::Ready(Some(report));
        }
        if state.ended {
            return Poll::Ready(None);
        }
        state.waker = Some(cx.waker().clone());
        Poll::Pending
    }
}

impl Sink {
    /// Report a fix, unless it is nearer the last one let through than the
    /// distance filter.
    pub(crate) fn position(&self, position: Position) {
        let mut state = self.0.lock();
        if state.ended {
            return;
        }
        if let Some((latitude, longitude)) = state.last
            && distance_between(latitude, longitude, position.latitude, position.longitude)
                < state.distance_filter
        {
            return;
        }
        state.last = Some((position.latitude, position.longitude));
        push(state, Ok(position));
    }

    /// Report an error; the watch goes on.
    pub(crate) fn error(&self, error: ServiceError) {
        let state = self.0.lock();
        if !state.ended {
            push(state, Err(error));
        }
    }

    /// Report `error` and end the watch.
    pub(crate) fn end(&self, error: ServiceError) {
        let mut state = self.0.lock();
        if state.ended {
            return;
        }
        state.ended = true;
        push(state, Err(error));
    }

    /// Whether the app still holds the watch.
    #[cfg_attr(
        not(any(target_os = "linux", target_vendor = "apple")),
        allow(dead_code)
    )]
    pub(crate) fn is_open(&self) -> bool {
        !self.0.lock().dropped
    }
}

/// Queue `report`, dropping the oldest beyond what is kept, and wake the
/// app.
fn push(mut state: MutexGuard<'_, State>, report: ServiceResult<Position>) {
    if state.queue.len() == KEPT {
        state.queue.pop_front();
    }
    state.queue.push_back(report);
    let waker = state.waker.take();
    drop(state);
    if let Some(waker) = waker {
        waker.wake();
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

    fn settings(distance_filter: f64) -> LocationSettings {
        LocationSettings {
            distance_filter,
            ..LocationSettings::default()
        }
    }

    #[test]
    fn a_fix_nearer_than_the_filter_is_left_out() {
        let (sink, mut watch) = watch(&settings(100.0));
        sink.position(Position::new(0.0, 0.0));
        // About 55 m north, then about 111 m.
        sink.position(Position::new(0.0005, 0.0));
        sink.position(Position::new(0.001, 0.0));
        sink.error(ServiceError::Disabled);
        let latitudes: Vec<_> = std::iter::from_fn(|| watch.try_next())
            .map(|report| report.map(|p| p.latitude))
            .collect();
        assert_eq!(latitudes, [Ok(0.0), Ok(0.001), Err(ServiceError::Disabled)]);
    }

    #[test]
    fn a_report_wakes_the_task_waiting_and_an_end_ends_it() {
        let (sink, mut watch) = watch(&LocationSettings::default());
        let count = Arc::new(Count(AtomicUsize::new(0)));
        let waker = Waker::from(count.clone());
        let mut cx = Context::from_waker(&waker);
        assert!(Pin::new(&mut watch.next()).poll(&mut cx).is_pending());
        let sent = sink.clone();
        std::thread::spawn(move || sent.position(Position::new(1.0, 2.0)))
            .join()
            .unwrap();
        assert_eq!(count.0.load(Ordering::SeqCst), 1);
        let Poll::Ready(Some(Ok(position))) = Pin::new(&mut watch.next()).poll(&mut cx) else {
            panic!("the fix is ready");
        };
        assert_eq!((position.latitude, position.longitude), (1.0, 2.0));
        sink.end(ServiceError::Denied);
        sink.position(Position::new(3.0, 4.0));
        assert!(watch.is_ended());
        assert_eq!(watch.try_next(), Some(Err(ServiceError::Denied)));
        assert_eq!(Pin::new(&mut watch.next()).poll(&mut cx), Poll::Ready(None));
    }

    #[test]
    fn dropping_the_watch_stops_it_once() {
        let stopped = Arc::new(AtomicUsize::new(0));
        let (sink, watch) = watch(&LocationSettings::default());
        let count = stopped.clone();
        let watch = watch.on_drop(move || {
            count.fetch_add(1, Ordering::SeqCst);
        });
        assert!(sink.is_open());
        watch.cancel();
        assert!(!sink.is_open());
        assert_eq!(stopped.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn an_unread_watch_keeps_the_newest() {
        let (sink, mut watch) = watch(&LocationSettings::default());
        for i in 0..100 {
            sink.position(Position::new(f64::from(i) * 0.01, 0.0));
        }
        let first = watch.try_next().unwrap().unwrap();
        assert!((first.latitude - 0.36).abs() < 1e-9, "{}", first.latitude);
    }
}
