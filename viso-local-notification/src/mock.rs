//! A scripted, recording stand-in for the system's notifications, for
//! headless tests.

use std::cell::RefCell;
use std::collections::VecDeque;
use std::rc::Rc;

use viso_common::{Reply, ServiceError, ServiceResult};

use crate::feed::{Feed, Responses};
use crate::{Notification, PermissionState, Response};

/// One call a [`Mock`] received.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Call {
    Notify(Notification),
    Withdraw(String),
    Permission,
    RequestPermission,
}

struct State {
    calls: Vec<Call>,
    shown: Vec<Notification>,
    permission: PermissionState,
    answer: PermissionState,
    failures: VecDeque<ServiceError>,
}

impl Default for State {
    fn default() -> Self {
        Self {
            calls: Vec::new(),
            shown: Vec::new(),
            permission: PermissionState::Prompt,
            answer: PermissionState::Granted,
            failures: VecDeque::new(),
        }
    }
}

/// Records every call and answers from a script:
///
/// - the permission starts [`PermissionState::Prompt`]; a request answers
///   [`answer_request`](Self::answer_request)'s state (granted unless set)
///   and keeps it, and a decided permission answers as it stands;
/// - a notification needs the permission granted, and answers
///   [`ServiceError::Denied`] otherwise; one queued by
///   [`fail_next_notify`](Self::fail_next_notify) fails instead;
/// - shown notifications replace each other by id and are withdrawn by it,
///   as on a real system;
/// - the user's [`open`](Self::open), [`choose`](Self::choose) and
///   [`dismiss`](Self::dismiss) reach the notifier's response streams, and
///   take the notification off the screen.
///
/// Clones share one state: a test keeps a clone to see what the code under
/// test did with the [`Notifier`](crate::Notifier) it was given.
#[derive(Clone, Default)]
pub struct Mock {
    state: Rc<RefCell<State>>,
    /// Apart from the state, so a stream's reader may call the notifier
    /// back as a response is delivered.
    feed: Rc<Feed>,
}

impl Mock {
    pub fn new() -> Self {
        Self::default()
    }

    /// The calls received so far, oldest first.
    pub fn calls(&self) -> Vec<Call> {
        self.state.borrow().calls.clone()
    }

    /// The notifications on screen now, in the order first shown.
    pub fn shown(&self) -> Vec<Notification> {
        self.state.borrow().shown.clone()
    }

    /// Set where the permission stands now.
    pub fn set_permission(&self, state: PermissionState) {
        self.state.borrow_mut().permission = state;
    }

    /// What the user answers when the permission is requested.
    pub fn answer_request(&self, state: PermissionState) {
        self.state.borrow_mut().answer = state;
    }

    /// Make the next notification that would be shown fail with `error`.
    pub fn fail_next_notify(&self, error: ServiceError) {
        self.state.borrow_mut().failures.push_back(error);
    }

    /// The user opens the notification shown with `id`:
    /// [`Response::Opened`] reaches the streams, and the notification goes.
    /// One not on screen is let be, as the system would.
    pub fn open(&self, id: &str) {
        if self.take_off(id, None) {
            self.feed.deliver(Response::Opened { id: id.to_owned() });
        }
    }

    /// The user chooses the action `action` of the notification shown with
    /// `id`: [`Response::Action`] reaches the streams, and the notification
    /// goes. One not on screen, or without that action, is let be.
    pub fn choose(&self, id: &str, action: &str) {
        if self.take_off(id, Some(action)) {
            self.feed.deliver(Response::Action {
                id: id.to_owned(),
                action: action.to_owned(),
            });
        }
    }

    /// The user dismisses the notification shown with `id`:
    /// [`Response::Dismissed`] reaches the streams. One not on screen is
    /// let be.
    pub fn dismiss(&self, id: &str) {
        if self.take_off(id, None) {
            self.feed.deliver(Response::Dismissed { id: id.to_owned() });
        }
    }

    /// Take the notification `id` off the screen, if it is there with
    /// `action` among its actions; whether it was.
    fn take_off(&self, id: &str, action: Option<&str>) -> bool {
        let mut state = self.state.borrow_mut();
        let Some(at) = state.shown.iter().position(|shown| {
            shown.id == id && action.is_none_or(|a| shown.actions.iter().any(|b| b.id == a))
        }) else {
            return false;
        };
        state.shown.remove(at);
        true
    }

    pub(crate) fn responses(&self, prefix: &str) -> Responses {
        self.feed.stream(prefix)
    }

    fn record(&self, call: Call) -> std::cell::RefMut<'_, State> {
        let mut state = self.state.borrow_mut();
        state.calls.push(call);
        state
    }

    pub(crate) fn notify(&self, notification: Notification) -> Reply<()> {
        let mut state = self.record(Call::Notify(notification.clone()));
        Reply::ready(show(&mut state, notification))
    }

    pub(crate) fn withdraw(&self, id: &str) {
        let mut state = self.record(Call::Withdraw(id.to_owned()));
        state.shown.retain(|shown| shown.id != id);
    }

    pub(crate) fn permission(&self) -> Reply<PermissionState> {
        let state = self.record(Call::Permission);
        Reply::ready(Ok(state.permission))
    }

    pub(crate) fn request_permission(&self) -> Reply<PermissionState> {
        let mut state = self.record(Call::RequestPermission);
        if state.permission == PermissionState::Prompt {
            state.permission = state.answer;
        }
        Reply::ready(Ok(state.permission))
    }
}

fn show(state: &mut State, notification: Notification) -> ServiceResult<()> {
    if state.permission != PermissionState::Granted {
        return Err(ServiceError::Denied);
    }
    if let Some(error) = state.failures.pop_front() {
        return Err(error);
    }
    match state.shown.iter_mut().find(|s| s.id == notification.id) {
        Some(shown) => *shown = notification,
        None => state.shown.push(notification),
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Notifier;

    fn answer<T>(mut reply: Reply<T>) -> ServiceResult<T> {
        reply.try_take().expect("the mock answers at once")
    }

    #[test]
    fn posting_needs_the_permission() {
        let mock = Mock::new();
        let notifier = Notifier::mock(&mock);
        let note = Notification::new("a", "Title", "Body");
        assert_eq!(
            answer(notifier.notify(note.clone())),
            Err(ServiceError::Denied)
        );
        mock.set_permission(PermissionState::Denied);
        assert_eq!(
            answer(notifier.notify(note.clone())),
            Err(ServiceError::Denied)
        );
        assert!(mock.shown().is_empty());
        mock.set_permission(PermissionState::Granted);
        assert_eq!(answer(notifier.notify(note.clone())), Ok(()));
        assert_eq!(mock.shown(), vec![note]);
    }

    #[test]
    fn a_request_asks_only_while_undecided() {
        let mock = Mock::new();
        let notifier = Notifier::mock(&mock);
        assert_eq!(answer(notifier.permission()), Ok(PermissionState::Prompt));
        mock.answer_request(PermissionState::Denied);
        assert_eq!(
            answer(notifier.request_permission()),
            Ok(PermissionState::Denied)
        );
        // Decided: the user's answer no longer matters.
        mock.answer_request(PermissionState::Granted);
        assert_eq!(
            answer(notifier.request_permission()),
            Ok(PermissionState::Denied)
        );
        assert_eq!(answer(notifier.permission()), Ok(PermissionState::Denied));
    }

    #[test]
    fn a_granted_request_lets_notifications_through() {
        let mock = Mock::new();
        let notifier = Notifier::mock(&mock);
        assert_eq!(
            answer(notifier.request_permission()),
            Ok(PermissionState::Granted)
        );
        let note = Notification::new("a", "Title", "Body");
        assert_eq!(answer(notifier.notify(note)), Ok(()));
    }

    #[test]
    fn an_id_replaces_and_withdraws() {
        let mock = Mock::new();
        mock.set_permission(PermissionState::Granted);
        let notifier = Notifier::mock(&mock);
        let first = Notification::new("a", "One", "");
        let other = Notification::new("b", "Other", "");
        let second = Notification::new("a", "Two", "");
        for note in [&first, &other, &second] {
            assert_eq!(answer(notifier.notify(note.clone())), Ok(()));
        }
        assert_eq!(mock.shown(), vec![second.clone(), other.clone()]);
        notifier.withdraw("a");
        notifier.withdraw("missing");
        assert_eq!(mock.shown(), vec![other.clone()]);
        assert_eq!(
            mock.calls(),
            vec![
                Call::Notify(first),
                Call::Notify(other),
                Call::Notify(second),
                Call::Withdraw("a".into()),
                Call::Withdraw("missing".into()),
            ]
        );
    }

    #[test]
    fn a_scripted_failure_fails_one_notification() {
        let mock = Mock::new();
        mock.set_permission(PermissionState::Granted);
        mock.fail_next_notify(ServiceError::Failed("busy".into()));
        let notifier = Notifier::mock(&mock);
        let note = Notification::new("a", "Title", "Body");
        assert_eq!(
            answer(notifier.notify(note.clone())),
            Err(ServiceError::Failed("busy".into()))
        );
        assert!(mock.shown().is_empty());
        assert_eq!(answer(notifier.notify(note.clone())), Ok(()));
        assert_eq!(mock.shown(), vec![note]);
    }

    #[test]
    fn the_user_responds_to_what_is_shown() {
        let mock = Mock::new();
        mock.set_permission(PermissionState::Granted);
        let notifier = Notifier::mock(&mock);
        let mut responses = notifier.responses();
        let call = Notification::new("call", "Ada", "Incoming call")
            .foreground_action("answer", "Answer")
            .action("decline", "Decline")
            .urgent(true);
        assert_eq!(answer(notifier.notify(call.clone())), Ok(()));
        assert_eq!(
            answer(notifier.notify(Notification::new("a", "A", ""))),
            Ok(())
        );
        assert_eq!(mock.calls()[0], Call::Notify(call));
        // An action it does not have, or a notification not shown, tells
        // nothing.
        mock.choose("call", "mute");
        mock.open("missing");
        assert_eq!(responses.try_next(), None);
        mock.choose("call", "answer");
        assert_eq!(
            responses.try_next(),
            Some(Response::Action {
                id: "call".into(),
                action: "answer".into()
            })
        );
        // Answered, it is gone: a second answer tells nothing.
        mock.choose("call", "answer");
        assert_eq!(responses.try_next(), None);
        mock.dismiss("a");
        assert_eq!(
            responses.try_next(),
            Some(Response::Dismissed { id: "a".into() })
        );
        assert!(mock.shown().is_empty());
    }

    #[test]
    fn a_library_hears_the_responses_to_its_own() {
        let mock = Mock::new();
        mock.set_permission(PermissionState::Granted);
        let notifier = Notifier::mock(&mock);
        let mut responses = notifier.responses_with_prefix("call.");
        assert_eq!(
            answer(notifier.notify(Notification::new("call.1", "", ""))),
            Ok(())
        );
        assert_eq!(
            answer(notifier.notify(Notification::new("note", "", ""))),
            Ok(())
        );
        mock.open("note");
        mock.open("call.1");
        assert_eq!(
            responses.try_next(),
            Some(Response::Opened {
                id: "call.1".into()
            })
        );
        assert_eq!(responses.try_next(), None);
        // The note's response waits for a stream taking it.
        assert_eq!(
            notifier.responses().try_next(),
            Some(Response::Opened { id: "note".into() })
        );
    }

    #[test]
    fn clones_share_one_script() {
        let mock = Mock::new();
        let notifier = Notifier::mock(&mock.clone());
        mock.set_permission(PermissionState::Granted);
        assert_eq!(answer(notifier.permission()), Ok(PermissionState::Granted));
        assert_eq!(mock.calls(), vec![Call::Permission]);
    }
}
