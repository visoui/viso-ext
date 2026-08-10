//! One request's answer as a transport hands it over — the head, the body
//! a chunk at a time, the end — and as the client takes it, on any thread:
//! a transport calls from its own, the client's futures wake as it does.
//! A body the app reads slower than it comes holds the transport back.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex, MutexGuard, Weak};
use std::task::{Context, Poll, Waker};
use std::time::Duration;

use crate::clock::Instant;

use crate::timer::{self, Key};
use crate::{Error, Headers, Result};

/// Bytes held unread past which the transport is held back, and under
/// which it goes on.
const HIGH: usize = 4 << 20;
const LOW: usize = 1 << 20;

/// What a transport is told as bytes go: those so far, and of how many.
pub type Progress = Arc<dyn Fn(u64, Option<u64>) + Send + Sync>;

/// A response's status line and header fields.
#[derive(Clone, Debug)]
pub(crate) struct Head {
    pub status: u16,
    pub headers: Headers,
    pub url: String,
}

#[derive(Default)]
struct Inner {
    head: Option<Head>,
    head_taken: bool,
    chunks: VecDeque<Vec<u8>>,
    buffered: usize,
    finished: bool,
    error: Option<Error>,
    failed: bool,
    waker: Option<Waker>,
    abort: Option<Box<dyn FnOnce() + Send>>,
    flow: Option<Arc<dyn Fn(bool) + Send + Sync>>,
    paused: bool,
    received: u64,
    length: Option<u64>,
    on_receive: Option<Progress>,
    on_send: Option<Progress>,
    last: Option<Instant>,
    deadline: Option<Key>,
    quiet: Option<Key>,
}

impl Inner {
    fn done(&self) -> bool {
        self.finished || self.failed
    }

    /// The deadlines, no longer wanted.
    fn deadlines(&mut self) -> [Option<Key>; 2] {
        [self.deadline.take(), self.quiet.take()]
    }

    fn wake(&mut self) -> Option<Waker> {
        self.waker.take()
    }
}

/// One request's answer, between the transport carrying it and the client
/// reading it. A [`Transport`](crate::Transport) is handed one with each
/// request and tells it what happens, from any thread; everything it is
/// told after the end is ignored.
pub struct Exchange {
    inner: Mutex<Inner>,
}

impl std::fmt::Debug for Exchange {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let inner = self.lock();
        f.debug_struct("Exchange")
            .field("status", &inner.head.as_ref().map(|h| h.status))
            .field("received", &inner.received)
            .field("done", &inner.done())
            .finish()
    }
}

impl Exchange {
    pub(crate) fn new(on_send: Option<Progress>, on_receive: Option<Progress>) -> Arc<Exchange> {
        Arc::new(Exchange {
            inner: Mutex::new(Inner {
                on_send,
                on_receive,
                last: Some(Instant::now()),
                ..Inner::default()
            }),
        })
    }

    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The response's status and header fields came, after any redirects
    /// to `url`.
    pub fn respond(&self, status: u16, headers: Headers, url: String) {
        let waker = {
            let mut inner = self.lock();
            if inner.done() || inner.head.is_some() {
                return;
            }
            // A body the transport decodes on the way is longer than it says.
            inner.length = headers
                .get("content-length")
                .filter(|_| !headers.contains("content-encoding"))
                .and_then(|n| n.trim().parse().ok());
            inner.head = Some(Head {
                status,
                headers,
                url,
            });
            inner.last = Some(Instant::now());
            inner.wake()
        };
        if let Some(waker) = waker {
            waker.wake();
        }
    }

    /// A chunk of the body came.
    pub fn receive(&self, bytes: Vec<u8>) {
        if bytes.is_empty() {
            return;
        }
        let (waker, hold, progress) = {
            let mut inner = self.lock();
            if inner.done() {
                return;
            }
            inner.received += bytes.len() as u64;
            inner.buffered += bytes.len();
            inner.chunks.push_back(bytes);
            inner.last = Some(Instant::now());
            let hold = if inner.buffered > HIGH && !inner.paused {
                inner.paused = true;
                inner.flow.clone()
            } else {
                None
            };
            let progress = inner
                .on_receive
                .clone()
                .map(|f| (f, inner.received, inner.length));
            (inner.wake(), hold, progress)
        };
        if let Some(flow) = hold {
            flow(false);
        }
        if let Some((progress, got, of)) = progress {
            progress(got, of);
        }
        if let Some(waker) = waker {
            waker.wake();
        }
    }

    /// `sent` bytes of the request's body have gone, of `total`.
    pub fn sent(&self, sent: u64, total: Option<u64>) {
        let progress = {
            let mut inner = self.lock();
            if inner.done() {
                return;
            }
            inner.last = Some(Instant::now());
            inner.on_send.clone()
        };
        if let Some(progress) = progress {
            progress(sent, total);
        }
    }

    /// The body ended.
    pub fn finish(&self) {
        self.end(|inner| inner.finished = true);
    }

    /// The request failed with `error`.
    pub fn fail(&self, error: Error) {
        self.end(|inner| {
            inner.error = Some(error);
            inner.failed = true;
        });
    }

    fn end(&self, how: impl FnOnce(&mut Inner)) {
        let (waker, deadlines) = {
            let mut inner = self.lock();
            if inner.done() {
                return;
            }
            how(&mut inner);
            inner.abort = None;
            inner.flow = None;
            (inner.wake(), inner.deadlines())
        };
        for key in deadlines.into_iter().flatten() {
            timer::cancel(key);
        }
        if let Some(waker) = waker {
            waker.wake();
        }
    }

    /// What stops the request, called once if the client gives it up first
    /// — at once where it already has.
    pub fn on_abort(&self, abort: impl FnOnce() + Send + 'static) {
        let mut inner = self.lock();
        if inner.failed {
            drop(inner);
            return abort();
        }
        if !inner.finished {
            inner.abort = Some(Box::new(abort));
        }
    }

    /// What holds the transport back (`false`) and lets it go on (`true`)
    /// while the app reads slower than the body comes.
    pub fn on_flow(&self, flow: impl Fn(bool) + Send + Sync + 'static) {
        let mut inner = self.lock();
        if !inner.done() {
            inner.flow = Some(Arc::new(flow));
        }
    }

    /// Whether it ended, so a transport may stop.
    pub fn is_done(&self) -> bool {
        self.lock().done()
    }

    /// Gives the request up with `error`, stopping the transport.
    pub(crate) fn abort(&self, error: Error) {
        let (abort, waker, deadlines) = {
            let mut inner = self.lock();
            if inner.done() {
                return;
            }
            inner.error = Some(error);
            inner.failed = true;
            inner.flow = None;
            (inner.abort.take(), inner.wake(), inner.deadlines())
        };
        for key in deadlines.into_iter().flatten() {
            timer::cancel(key);
        }
        if let Some(abort) = abort {
            abort();
        }
        if let Some(waker) = waker {
            waker.wake();
        }
    }

    /// Fails it after `total`, and when the transport is quiet for `quiet`
    /// while the app is not holding it back.
    pub(crate) fn watch(self: &Arc<Self>, total: Option<Duration>, quiet: Option<Duration>) {
        let now = Instant::now();
        if let Some(total) = total {
            let weak = Arc::downgrade(self);
            let key = timer::at(now + total, move || {
                if let Some(exchange) = weak.upgrade() {
                    exchange.abort(Error::Timeout);
                }
            });
            let mut inner = self.lock();
            if inner.done() {
                drop(inner);
                timer::cancel(key);
            } else {
                inner.deadline = Some(key);
            }
        }
        if let Some(quiet) = quiet {
            quiet_check(Arc::downgrade(self), now + quiet, quiet);
        }
    }

    pub(crate) fn poll_head(&self, cx: &mut Context<'_>) -> Poll<Result<Head>> {
        let mut inner = self.lock();
        if let Some(head) = inner.head.clone().filter(|_| !inner.head_taken) {
            inner.head_taken = true;
            return Poll::Ready(Ok(head));
        }
        if inner.failed {
            return Poll::Ready(Err(inner.error.take().unwrap_or(Error::Cancelled)));
        }
        if inner.finished {
            return Poll::Ready(Err(Error::Platform(
                "the response ended with no head".into(),
            )));
        }
        inner.waker = Some(cx.waker().clone());
        Poll::Pending
    }

    /// The body's next chunk; `None` at its end.
    pub(crate) fn poll_chunk(&self, cx: &mut Context<'_>) -> Poll<Result<Option<Vec<u8>>>> {
        let (chunk, go) = {
            let mut inner = self.lock();
            match inner.chunks.pop_front() {
                Some(chunk) => {
                    inner.buffered -= chunk.len();
                    let go = if inner.paused && inner.buffered < LOW {
                        inner.paused = false;
                        inner.last = Some(Instant::now());
                        inner.flow.clone()
                    } else {
                        None
                    };
                    (chunk, go)
                }
                None if inner.finished => return Poll::Ready(Ok(None)),
                None if inner.failed => {
                    return Poll::Ready(Err(inner.error.take().unwrap_or(Error::Cancelled)));
                }
                None => {
                    inner.waker = Some(cx.waker().clone());
                    return Poll::Pending;
                }
            }
        };
        if let Some(flow) = go {
            flow(true);
        }
        Poll::Ready(Ok(Some(chunk)))
    }

    /// The body's length, where the response says it.
    pub(crate) fn length(&self) -> Option<u64> {
        self.lock().length
    }
}

/// Fails the exchange if nothing came for `quiet` by `when`, else looks
/// again `quiet` after the last that did.
fn quiet_check(weak: Weak<Exchange>, when: Instant, quiet: Duration) {
    let next = weak.clone();
    let key = timer::at(when, move || {
        let Some(exchange) = next.upgrade() else {
            return;
        };
        let last = {
            let mut inner = exchange.lock();
            if inner.done() {
                return;
            }
            if inner.paused {
                inner.last = Some(Instant::now());
            }
            inner.last.unwrap_or_else(Instant::now)
        };
        if last.elapsed() >= quiet {
            exchange.abort(Error::Timeout);
        } else {
            quiet_check(next, last + quiet, quiet);
        }
    });
    let keep = weak.upgrade().is_some_and(|exchange| {
        let mut inner = exchange.lock();
        let keep = !inner.done();
        if keep {
            inner.quiet = Some(key);
        }
        keep
    });
    if !keep {
        timer::cancel(key);
    }
}
