//! The calls the system knows of and where each stands: what the app asks
//! is checked against it before the system is asked, and what the system
//! tells is applied to it before the app hears of it, so the app hears of
//! each change once and in an order that makes sense.

use std::collections::VecDeque;
use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex, MutexGuard, Weak};
use std::task::{Context, Poll, Waker};

use viso_common::{ServiceError, ServiceResult};

use crate::{CallEvent, CallId, CallInfo, CallState, IncomingCall, OutgoingCall};

/// The most events kept for an app that holds no stream; the oldest go
/// first.
const KEPT: usize = 64;

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

/// What the app asks of a call it knows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Ask {
    Answer,
    HangUp,
    Mute,
    Hold,
    Connecting,
    Connected,
}

#[derive(Default)]
struct Queue {
    events: VecDeque<CallEvent>,
    waker: Option<Waker>,
}

impl Queue {
    fn push(&mut self, event: CallEvent) -> Option<Waker> {
        if self.events.len() == KEPT {
            self.events.pop_front();
        }
        self.events.push_back(event);
        self.waker.take()
    }
}

#[derive(Default)]
struct State {
    calls: Vec<CallInfo>,
    streams: Vec<Weak<Mutex<Queue>>>,
    /// Events that came while no stream was held: those of the push that
    /// launched the app, say.
    waiting: Queue,
}

/// The calls of one source, the system's or a mock's, and the streams of
/// their events.
#[derive(Default)]
pub(crate) struct Ledger(Mutex<State>);

/// The system's calls.
pub(crate) static SYSTEM: Ledger = Ledger(Mutex::new(State {
    calls: Vec::new(),
    streams: Vec::new(),
    waiting: Queue {
        events: VecDeque::new(),
        waker: None,
    },
}));

impl Ledger {
    /// The calls under way, oldest first.
    pub(crate) fn calls(&self) -> Vec<CallInfo> {
        lock(&self.0).calls.clone()
    }

    pub(crate) fn call(&self, id: &CallId) -> Option<CallInfo> {
        lock(&self.0).calls.iter().find(|c| c.id == *id).cloned()
    }

    /// Takes `call` in, ringing, as the app reports it.
    pub(crate) fn incoming(&self, call: &IncomingCall) -> ServiceResult<()> {
        let mut state = lock(&self.0);
        if state.calls.iter().any(|c| c.id == call.id) {
            return Err(ServiceError::Failed(format!(
                "call {} is already known",
                call.id
            )));
        }
        state.calls.push(CallInfo {
            id: call.id.clone(),
            handle: call.handle.clone(),
            name: call.name.clone(),
            video: call.video,
            incoming: true,
            state: CallState::Ringing,
            muted: false,
            held: false,
        });
        Ok(())
    }

    /// Takes `call` in, dialing, as the app places it.
    pub(crate) fn outgoing(&self, call: &OutgoingCall) -> ServiceResult<()> {
        let mut state = lock(&self.0);
        if state.calls.iter().any(|c| c.id == call.id) {
            return Err(ServiceError::Failed(format!(
                "call {} is already known",
                call.id
            )));
        }
        state.calls.push(CallInfo {
            id: call.id.clone(),
            handle: call.handle.clone(),
            name: call.name.clone(),
            video: call.video,
            incoming: false,
            state: CallState::Dialing,
            muted: false,
            held: false,
        });
        Ok(())
    }

    /// Lets go of a call the system refused to take.
    pub(crate) fn forget(&self, id: &CallId) {
        lock(&self.0).calls.retain(|c| c.id != *id);
    }

    /// Whether the app may ask `ask` of the call `id` as it stands.
    pub(crate) fn check(&self, id: &CallId, ask: Ask) -> ServiceResult<CallInfo> {
        let state = lock(&self.0);
        let Some(call) = state.calls.iter().find(|c| c.id == *id) else {
            return Err(ServiceError::Failed(format!("no call {id}")));
        };
        let fits = match ask {
            Ask::Answer => call.state == CallState::Ringing,
            Ask::HangUp | Ask::Mute => true,
            // A call is held once it is answered or reached.
            Ask::Hold => matches!(call.state, CallState::Connecting | CallState::Connected),
            Ask::Connecting => !call.incoming && call.state == CallState::Dialing,
            Ask::Connected => matches!(
                call.state,
                CallState::Dialing | CallState::Connecting | CallState::Connected
            ),
        };
        if !fits {
            return Err(ServiceError::Failed(format!(
                "call {id} is {:?}: it cannot be {ask:?}",
                call.state
            )));
        }
        Ok(call.clone())
    }

    /// Moves the call `id` on, as the app says it went.
    pub(crate) fn advance(&self, id: &CallId, to: CallState) {
        let mut state = lock(&self.0);
        if let Some(call) = state.calls.iter_mut().find(|c| c.id == *id) {
            call.state = to;
        }
    }

    /// Ends the call `id`, as the app says it ended; whether it was known.
    pub(crate) fn end(&self, id: &CallId) -> bool {
        let mut state = lock(&self.0);
        let before = state.calls.len();
        state.calls.retain(|c| c.id != *id);
        state.calls.len() != before
    }

    /// Applies what the system tells, and hands it to the app where it
    /// changed something: an answer to a call no longer ringing, a mute
    /// it already had, is let go of. An end of a call ringing is told as
    /// declined.
    pub(crate) fn deliver(&self, event: CallEvent) {
        let mut wakers = Vec::new();
        {
            let mut state = lock(&self.0);
            let Some(event) = state.apply(event) else {
                return;
            };
            state.streams.retain(|s| s.strong_count() > 0);
            let streams: Vec<Arc<Mutex<Queue>>> =
                state.streams.iter().filter_map(Weak::upgrade).collect();
            if streams.is_empty() {
                wakers.extend(state.waiting.push(event));
            } else {
                for stream in &streams {
                    wakers.extend(lock(stream).push(event.clone()));
                }
            }
        }
        for waker in wakers {
            waker.wake();
        }
    }

    /// A new stream, starting with the events kept for it.
    pub(crate) fn stream(&self) -> CallEvents {
        let mut state = lock(&self.0);
        let queue = Queue {
            events: std::mem::take(&mut state.waiting.events),
            waker: None,
        };
        let shared = Arc::new(Mutex::new(queue));
        state.streams.push(Arc::downgrade(&shared));
        CallEvents { queue: shared }
    }
}

impl State {
    fn find(&mut self, id: &CallId) -> Option<&mut CallInfo> {
        self.calls.iter_mut().find(|c| c.id == *id)
    }

    fn apply(&mut self, event: CallEvent) -> Option<CallEvent> {
        match event {
            CallEvent::Pushed { call, data } => {
                if self.calls.iter().any(|c| c.id == call.id) {
                    return None;
                }
                self.calls.push(CallInfo {
                    id: call.id.clone(),
                    handle: call.handle.clone(),
                    name: call.name.clone(),
                    video: call.video,
                    incoming: true,
                    state: CallState::Ringing,
                    muted: false,
                    held: false,
                });
                Some(CallEvent::Pushed { call, data })
            }
            CallEvent::Answered(id) => {
                let call = self.find(&id).filter(|c| c.state == CallState::Ringing)?;
                call.state = CallState::Connecting;
                Some(CallEvent::Answered(id))
            }
            CallEvent::Ended(id) | CallEvent::Declined(id) => {
                let at = self.calls.iter().position(|c| c.id == id)?;
                let call = self.calls.remove(at);
                Some(if call.state == CallState::Ringing {
                    CallEvent::Declined(id)
                } else {
                    CallEvent::Ended(id)
                })
            }
            CallEvent::Missed(id) => {
                let at = self.calls.iter().position(|c| c.id == id)?;
                let call = self.calls.remove(at);
                Some(if call.state == CallState::Ringing {
                    CallEvent::Missed(id)
                } else {
                    CallEvent::Ended(id)
                })
            }
            CallEvent::Started(id) => {
                self.find(&id).filter(|c| !c.incoming)?;
                Some(CallEvent::Started(id))
            }
            CallEvent::Muted(id, muted) => {
                let call = self.find(&id).filter(|c| c.muted != muted)?;
                call.muted = muted;
                Some(CallEvent::Muted(id, muted))
            }
            CallEvent::Held(id, held) => {
                let call = self.find(&id).filter(|c| c.held != held)?;
                call.held = held;
                Some(CallEvent::Held(id, held))
            }
            CallEvent::Digits(id, digits) => {
                self.find(&id)?;
                Some(CallEvent::Digits(id, digits))
            }
            other => Some(other),
        }
    }
}

/// The events of the system's calls, from the moment the stream is made
/// (and those that came before while no stream was held) until it is
/// dropped.
///
/// Every stream the app holds gets every event; those it does not take are
/// kept, the newest 64. Take them from anywhere, by polling or awaiting;
/// the system delivers from its own thread.
#[must_use = "events are only kept while the stream is held"]
pub struct CallEvents {
    queue: Arc<Mutex<Queue>>,
}

impl CallEvents {
    /// The oldest event not taken yet, if one came.
    pub fn try_next(&mut self) -> Option<CallEvent> {
        lock(&self.queue).events.pop_front()
    }

    /// The next event, once it comes.
    // A future, as a stream's next is, not an iterator's.
    #[allow(clippy::should_implement_trait)]
    pub fn next(&mut self) -> NextEvent<'_> {
        NextEvent { events: self }
    }
}

impl fmt::Debug for CallEvents {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CallEvents")
            .field("queued", &lock(&self.queue).events.len())
            .finish()
    }
}

/// The future [`CallEvents::next`] returns.
#[must_use = "a future does nothing unless awaited or polled"]
pub struct NextEvent<'a> {
    events: &'a mut CallEvents,
}

impl Future for NextEvent<'_> {
    type Output = CallEvent;

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<CallEvent> {
        let mut queue = lock(&self.events.queue);
        match queue.events.pop_front() {
            Some(event) => Poll::Ready(event),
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
    use crate::Handle;

    fn ringing(ledger: &Ledger) -> CallId {
        let id = CallId::new();
        ledger
            .incoming(&IncomingCall::new(id.clone(), Handle::generic("ada")))
            .unwrap();
        id
    }

    #[test]
    fn an_answer_counts_once_and_only_while_the_call_rings() {
        let ledger = Ledger::default();
        let mut events = ledger.stream();
        let id = ringing(&ledger);
        assert!(ledger.check(&id, Ask::Answer).is_ok());
        assert!(ledger.check(&id, Ask::Connecting).is_err());
        assert!(ledger.check(&id, Ask::Hold).is_err());
        ledger.deliver(CallEvent::Answered(id.clone()));
        ledger.deliver(CallEvent::Answered(id.clone()));
        assert_eq!(events.try_next(), Some(CallEvent::Answered(id.clone())));
        assert_eq!(events.try_next(), None);
        assert_eq!(ledger.call(&id).unwrap().state, CallState::Connecting);
        assert!(ledger.check(&id, Ask::Answer).is_err());
        assert!(ledger.check(&id, Ask::Connected).is_ok());
        ledger.advance(&id, CallState::Connected);
        // Ended once connected: told as ended, and gone.
        ledger.deliver(CallEvent::Ended(id.clone()));
        ledger.deliver(CallEvent::Ended(id.clone()));
        assert_eq!(events.try_next(), Some(CallEvent::Ended(id.clone())));
        assert_eq!(events.try_next(), None);
        assert!(ledger.calls().is_empty());
        assert!(ledger.check(&id, Ask::HangUp).is_err());
    }

    #[test]
    fn a_call_ended_while_it_rings_is_declined() {
        let ledger = Ledger::default();
        let mut events = ledger.stream();
        let id = ringing(&ledger);
        ledger.deliver(CallEvent::Ended(id.clone()));
        assert_eq!(events.try_next(), Some(CallEvent::Declined(id)));
    }

    #[test]
    fn a_call_that_rang_out_is_missed() {
        let ledger = Ledger::default();
        let mut events = ledger.stream();
        let id = ringing(&ledger);
        ledger.deliver(CallEvent::Missed(id.clone()));
        ledger.deliver(CallEvent::Missed(id.clone()));
        assert_eq!(events.try_next(), Some(CallEvent::Missed(id)));
        assert_eq!(events.try_next(), None);
        assert!(ledger.calls().is_empty());
    }

    #[test]
    fn a_placed_call_dials_connects_and_mutes_once() {
        let ledger = Ledger::default();
        let mut events = ledger.stream();
        let id = CallId::new();
        let call = OutgoingCall::new(id.clone(), Handle::phone("+15550100"));
        ledger.outgoing(&call).unwrap();
        assert!(ledger.outgoing(&call).is_err());
        assert!(ledger.check(&id, Ask::Answer).is_err());
        ledger.deliver(CallEvent::Started(id.clone()));
        assert!(ledger.check(&id, Ask::Connecting).is_ok());
        ledger.advance(&id, CallState::Connecting);
        assert!(ledger.check(&id, Ask::Connecting).is_err());
        ledger.advance(&id, CallState::Connected);
        ledger.deliver(CallEvent::Muted(id.clone(), true));
        ledger.deliver(CallEvent::Muted(id.clone(), true));
        ledger.deliver(CallEvent::Held(id.clone(), false));
        assert_eq!(events.try_next(), Some(CallEvent::Started(id.clone())));
        assert_eq!(events.try_next(), Some(CallEvent::Muted(id.clone(), true)));
        assert_eq!(events.try_next(), None);
        assert!(ledger.call(&id).unwrap().muted);
        // The app's own end tells nothing.
        assert!(ledger.end(&id));
        assert!(!ledger.end(&id));
        assert_eq!(events.try_next(), None);
    }

    #[test]
    fn a_pushed_call_waits_for_the_first_stream() {
        let ledger = Ledger::default();
        let call = IncomingCall::new(CallId::new(), Handle::generic("bob")).video(true);
        let pushed = CallEvent::Pushed {
            call: call.clone(),
            data: "{}".into(),
        };
        ledger.deliver(pushed.clone());
        // The same push again rings nothing more.
        ledger.deliver(pushed.clone());
        ledger.deliver(CallEvent::Answered(call.id.clone()));
        let mut events = ledger.stream();
        assert_eq!(events.try_next(), Some(pushed));
        assert_eq!(
            events.try_next(),
            Some(CallEvent::Answered(call.id.clone()))
        );
        assert_eq!(events.try_next(), None);
        assert!(ledger.call(&call.id).unwrap().video);
        // Events of calls no one knows are let go of.
        ledger.deliver(CallEvent::Muted(CallId::new(), true));
        ledger.deliver(CallEvent::AudioStarted);
        assert_eq!(events.try_next(), Some(CallEvent::AudioStarted));
    }

    #[test]
    fn a_waiting_queue_keeps_the_newest() {
        let ledger = Ledger::default();
        for n in 0..100 {
            ledger.deliver(CallEvent::Digits(CallId::new(), n.to_string()));
            ledger.deliver(CallEvent::PushToken(n.to_string()));
        }
        assert_eq!(
            ledger.stream().try_next(),
            Some(CallEvent::PushToken("36".into()))
        );
    }
}
