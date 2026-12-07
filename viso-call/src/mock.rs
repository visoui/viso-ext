//! A stand-in for the system's call integration, for headless tests: it
//! records what the app asked, carries it out at once, and plays the user.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex, MutexGuard};

use viso_common::{Reply, ServiceError};

use crate::ledger::Ledger;
use crate::os::{Action, Done, Update, local};
use crate::{CallEvent, CallId, CallState, Handle, IncomingCall, OutgoingCall};

/// One thing the app asked of a [`Mock`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Request {
    ReportIncoming(IncomingCall),
    StartOutgoing(OutgoingCall),
    Act(CallId, Action),
    Update(CallId, Update),
    PushToken,
    ScreenOffAtEar(bool),
}

#[derive(Default)]
struct State {
    requests: Vec<Request>,
    failures: VecDeque<ServiceError>,
}

/// Records every request, carries it out at once as a system without call
/// integration does (failing those a test scripts with
/// [`fail_next`](Self::fail_next)), and does what the user would through
/// the system's call screen.
///
/// Clones share one state: a test keeps a clone to see what the code under
/// test did with the [`Calls`](crate::Calls) it was given.
#[derive(Clone, Default)]
pub struct Mock {
    state: Arc<Mutex<State>>,
    ledger: Arc<Ledger>,
}

impl Mock {
    pub fn new() -> Mock {
        Mock::default()
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub(crate) fn ledger(&self) -> &Ledger {
        &self.ledger
    }

    /// What the app asked so far, oldest first.
    pub fn requests(&self) -> Vec<Request> {
        self.state().requests.clone()
    }

    /// Fails the next report, start or action with `error`, as a system
    /// refusing it would.
    pub fn fail_next(&self, error: ServiceError) {
        self.state().failures.push_back(error);
    }

    /// The user answers the call `id` on the system's screen.
    pub fn answer(&self, id: &CallId) {
        self.as_user(id, Action::Answer);
    }

    /// The user declines the call `id` ringing, or ends it.
    pub fn hang_up(&self, id: &CallId) {
        self.as_user(id, Action::HangUp);
    }

    /// The user mutes the call `id`, or not.
    pub fn mute(&self, id: &CallId, muted: bool) {
        self.as_user(id, Action::Mute(muted));
    }

    /// The user, or another call, holds the call `id`, or takes it back.
    pub fn hold(&self, id: &CallId, held: bool) {
        self.as_user(id, Action::Hold(held));
    }

    /// The user presses `digits` on the system's keypad.
    pub fn digits(&self, id: &CallId, digits: &str) {
        self.ledger
            .deliver(CallEvent::Digits(id.clone(), digits.to_owned()));
    }

    /// A push rings `call`, carrying `data`.
    pub fn push(&self, call: IncomingCall, data: &str) {
        self.ledger.deliver(CallEvent::Pushed {
            call,
            data: data.to_owned(),
        });
    }

    /// The user calls `handle` back from the system's call log.
    pub fn dial(&self, handle: Handle, video: bool) {
        self.ledger.deliver(CallEvent::Dial { handle, video });
    }

    /// The token pushes go to changes to `token`.
    pub fn new_token(&self, token: &str) {
        self.ledger.deliver(CallEvent::PushToken(token.to_owned()));
    }

    fn as_user(&self, id: &CallId, action: Action) {
        local::act(&self.ledger, id, action, Box::new(|_| {}));
    }

    /// The scripted failure for the request just recorded, if any.
    fn record(&self, request: Request) -> Option<ServiceError> {
        let mut state = self.state();
        state.requests.push(request);
        state.failures.pop_front()
    }

    pub(crate) fn report_incoming(&self, call: &IncomingCall, done: Done<()>) {
        match self.record(Request::ReportIncoming(call.clone())) {
            Some(error) => done(Err(error)),
            None => done(Ok(())),
        }
    }

    pub(crate) fn start_outgoing(&self, call: &OutgoingCall, done: Done<()>) {
        match self.record(Request::StartOutgoing(call.clone())) {
            Some(error) => done(Err(error)),
            None => local::start(&self.ledger, call, done),
        }
    }

    pub(crate) fn act(&self, id: &CallId, action: Action, done: Done<()>) {
        match self.record(Request::Act(id.clone(), action)) {
            Some(error) => done(Err(error)),
            None => local::act(&self.ledger, id, action, done),
        }
    }

    pub(crate) fn update(&self, id: &CallId, update: Update) {
        self.state()
            .requests
            .push(Request::Update(id.clone(), update));
        local::update(&self.ledger, id, update);
    }

    pub(crate) fn push_token(&self) -> Reply<String> {
        self.state().requests.push(Request::PushToken);
        Reply::ready(Ok("mock-push-token".into()))
    }

    pub(crate) fn screen_off_at_ear(&self, on: bool) {
        self.state().requests.push(Request::ScreenOffAtEar(on));
    }

    /// Where the call `id` stands, for a test's checks.
    pub fn state_of(&self, id: &CallId) -> Option<CallState> {
        self.ledger.call(id).map(|c| c.state)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Calls, EndReason};

    #[test]
    fn a_call_rings_is_answered_and_ended_by_the_other_side() {
        let mock = Mock::new();
        let calls = Calls::mock(&mock);
        let mut events = calls.events();
        let id = CallId::new();
        let call = IncomingCall::new(id.clone(), Handle::generic("ada")).name("Ada");
        assert_eq!(calls.report_incoming(call.clone()).try_take(), Some(Ok(())));
        // The same call again is refused, and asks nothing.
        assert!(matches!(
            calls.report_incoming(call.clone()).try_take(),
            Some(Err(ServiceError::Failed(_)))
        ));
        assert!(calls.connected(&id).is_err());
        mock.answer(&id);
        assert_eq!(events.try_next(), Some(CallEvent::Answered(id.clone())));
        assert_eq!(events.try_next(), Some(CallEvent::AudioStarted));
        calls.connected(&id).unwrap();
        assert_eq!(mock.state_of(&id), Some(CallState::Connected));
        // Muted from the app's screen: told back as from the system's.
        assert_eq!(calls.set_muted(&id, true).try_take(), Some(Ok(())));
        assert_eq!(events.try_next(), Some(CallEvent::Muted(id.clone(), true)));
        calls.end(&id, EndReason::RemoteEnded);
        assert_eq!(events.try_next(), Some(CallEvent::AudioStopped));
        assert_eq!(events.try_next(), None);
        assert!(calls.calls().is_empty());
        assert_eq!(
            mock.requests(),
            [
                Request::ReportIncoming(call),
                Request::Update(id.clone(), Update::Connected),
                Request::Act(id.clone(), Action::Mute(true)),
                Request::Update(id, Update::Ended(EndReason::RemoteEnded)),
            ]
        );
    }

    #[test]
    fn a_call_placed_starts_and_is_hung_up() {
        let mock = Mock::new();
        let calls = Calls::mock(&mock);
        let mut events = calls.events();
        let id = CallId::new();
        let call = OutgoingCall::new(id.clone(), Handle::phone("+15550100")).video(true);
        assert_eq!(calls.start_outgoing(call).try_take(), Some(Ok(())));
        assert_eq!(events.try_next(), Some(CallEvent::Started(id.clone())));
        assert_eq!(events.try_next(), Some(CallEvent::AudioStarted));
        calls.connecting(&id).unwrap();
        assert!(calls.connecting(&id).is_err());
        calls.connected(&id).unwrap();
        mock.hold(&id, true);
        assert_eq!(events.try_next(), Some(CallEvent::Held(id.clone(), true)));
        assert_eq!(calls.hang_up(&id).try_take(), Some(Ok(())));
        assert_eq!(events.try_next(), Some(CallEvent::Ended(id.clone())));
        assert_eq!(events.try_next(), Some(CallEvent::AudioStopped));
        assert!(calls.hang_up(&id).try_take().is_some_and(|r| r.is_err()));
    }

    #[test]
    fn a_call_the_system_refuses_is_forgotten() {
        let mock = Mock::new();
        let calls = Calls::mock(&mock);
        mock.fail_next(ServiceError::Denied);
        let id = CallId::new();
        let call = IncomingCall::new(id.clone(), Handle::generic("bob"));
        assert_eq!(
            calls.report_incoming(call.clone()).try_take(),
            Some(Err(ServiceError::Denied))
        );
        assert!(calls.call(&id).is_none());
        // Reported again, it rings, and is declined from the system's screen.
        let mut events = calls.events();
        assert_eq!(calls.report_incoming(call).try_take(), Some(Ok(())));
        mock.hang_up(&id);
        assert_eq!(events.try_next(), Some(CallEvent::Declined(id)));
        assert_eq!(events.try_next(), None);
    }

    #[test]
    fn what_the_user_does_elsewhere_is_told() {
        let mock = Mock::new();
        let calls = Calls::mock(&mock);
        let call = IncomingCall::new(CallId::new(), Handle::generic("cyd")).video(true);
        mock.push(call.clone(), r#"{"room":"r1"}"#);
        mock.dial(Handle::email("dee@example.com"), false);
        mock.new_token("ab12");
        let mut events = calls.events();
        assert_eq!(
            events.try_next(),
            Some(CallEvent::Pushed {
                call: call.clone(),
                data: r#"{"room":"r1"}"#.into()
            })
        );
        assert_eq!(
            events.try_next(),
            Some(CallEvent::Dial {
                handle: Handle::email("dee@example.com"),
                video: false
            })
        );
        assert_eq!(events.try_next(), Some(CallEvent::PushToken("ab12".into())));
        // The pushed call rings, for the app to answer.
        assert_eq!(calls.answer(&call.id).try_take(), Some(Ok(())));
        assert_eq!(
            events.try_next(),
            Some(CallEvent::Answered(call.id.clone()))
        );
        mock.digits(&call.id, "12#");
        assert_eq!(events.try_next(), Some(CallEvent::AudioStarted));
        assert_eq!(
            events.try_next(),
            Some(CallEvent::Digits(call.id, "12#".into()))
        );
        assert_eq!(
            calls.push_token().try_take(),
            Some(Ok("mock-push-token".into()))
        );
    }
}
