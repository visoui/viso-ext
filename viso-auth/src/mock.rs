//! A scripted, recording stand-in for the system's biometrics, for headless
//! tests.

use std::cell::RefCell;
use std::collections::VecDeque;
use std::rc::Rc;

use viso_common::{Completer, Reply, ServiceError, ServiceResult, reply};

use crate::{Availability, BiometricState, Biometry, Prompt};

/// One call a [`Mock`] received.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Call {
    Availability,
    Authenticate(Prompt),
    Cancel,
}

struct State {
    calls: Vec<Call>,
    availability: Availability,
    answers: VecDeque<ServiceResult<()>>,
    hold: bool,
    showing: Option<Completer<()>>,
}

impl Default for State {
    fn default() -> Self {
        Self {
            calls: Vec::new(),
            availability: Availability {
                biometrics: BiometricState::Ready,
                kinds: vec![Biometry::Fingerprint],
                passcode: true,
            },
            answers: VecDeque::new(),
            hold: false,
            showing: None,
        }
    }
}

/// Records every call and answers from a script:
///
/// - the device starts with an enrolled fingerprint and a passcode;
///   [`set_availability`](Self::set_availability) changes it;
/// - a prompt the device can answer succeeds, one it cannot answers
///   [`ServiceError::Unsupported`]; answers queued by
///   [`answer_next`](Self::answer_next) come first;
/// - after [`hold`](Self::hold), a prompt stays up until
///   [`respond`](Self::respond) answers it or it is cancelled, and a new
///   prompt cancels the one up, as on a real device.
///
/// Clones share one state: a test keeps a clone to see what the code under
/// test did with the [`Authenticator`](crate::Authenticator) it was given.
#[derive(Clone, Default)]
pub struct Mock {
    state: Rc<RefCell<State>>,
}

impl Mock {
    pub fn new() -> Self {
        Self::default()
    }

    /// The calls received so far, oldest first.
    pub fn calls(&self) -> Vec<Call> {
        self.state.borrow().calls.clone()
    }

    /// What the device can verify the user with from now on.
    pub fn set_availability(&self, availability: Availability) {
        self.state.borrow_mut().availability = availability;
    }

    /// Answer the next prompt with `result`, whatever the device has.
    pub fn answer_next(&self, result: ServiceResult<()>) {
        self.state.borrow_mut().answers.push_back(result);
    }

    /// Keep each prompt up until [`respond`](Self::respond) answers it.
    pub fn hold(&self) {
        self.state.borrow_mut().hold = true;
    }

    /// Whether a held prompt is up.
    pub fn showing(&self) -> bool {
        self.state.borrow().showing.is_some()
    }

    /// Answer the prompt up with `result`; nothing when none is.
    pub fn respond(&self, result: ServiceResult<()>) {
        let showing = self.state.borrow_mut().showing.take();
        if let Some(completer) = showing {
            completer.complete(result);
        }
    }

    fn record(&self, call: Call) -> std::cell::RefMut<'_, State> {
        let mut state = self.state.borrow_mut();
        state.calls.push(call);
        state
    }

    pub(crate) fn availability(&self) -> Reply<Availability> {
        let state = self.record(Call::Availability);
        Reply::ready(Ok(state.availability.clone()))
    }

    pub(crate) fn authenticate(&self, prompt: &Prompt) -> Reply<()> {
        let mut state = self.record(Call::Authenticate(prompt.clone()));
        let replaced = state.showing.take();
        let answer = state.answers.pop_front();
        let reply = match answer {
            Some(result) => Reply::ready(result),
            None if !state.availability.can_authenticate(prompt) => {
                Reply::err(ServiceError::Unsupported)
            }
            None if state.hold => {
                let (completer, reply) = reply();
                state.showing = Some(completer);
                reply
            }
            None => Reply::ready(Ok(())),
        };
        drop(state);
        // Dropped unanswered, the replaced prompt answers `Cancelled`.
        drop(replaced);
        reply
    }

    pub(crate) fn cancel(&self) {
        let showing = self.record(Call::Cancel).showing.take();
        if let Some(completer) = showing {
            completer.complete(Err(ServiceError::Cancelled));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Authenticator;

    fn answer<T>(mut reply: Reply<T>) -> Option<ServiceResult<T>> {
        reply.try_take()
    }

    #[test]
    fn an_enrolled_device_verifies() {
        let mock = Mock::new();
        let auth = Authenticator::mock(&mock);
        assert_eq!(answer(auth.authenticate("unlock")), Some(Ok(())));
        assert_eq!(
            mock.calls(),
            vec![Call::Authenticate(Prompt::new("unlock"))]
        );
    }

    #[test]
    fn the_passcode_stands_in_unless_refused() {
        let mock = Mock::new();
        mock.set_availability(Availability {
            biometrics: BiometricState::NotEnrolled,
            kinds: vec![Biometry::Face],
            passcode: true,
        });
        let auth = Authenticator::mock(&mock);
        assert_eq!(answer(auth.authenticate("unlock")), Some(Ok(())));
        assert_eq!(
            answer(auth.authenticate(Prompt::new("unlock").biometrics_only())),
            Some(Err(ServiceError::Unsupported))
        );
        mock.set_availability(Availability::none());
        assert_eq!(
            answer(auth.authenticate("unlock")),
            Some(Err(ServiceError::Unsupported))
        );
    }

    #[test]
    fn scripted_answers_come_first() {
        let mock = Mock::new();
        mock.answer_next(Err(ServiceError::Denied));
        let auth = Authenticator::mock(&mock);
        assert_eq!(
            answer(auth.authenticate("pay")),
            Some(Err(ServiceError::Denied))
        );
        assert_eq!(answer(auth.authenticate("pay")), Some(Ok(())));
    }

    #[test]
    fn a_held_prompt_waits_and_cancels() {
        let mock = Mock::new();
        mock.hold();
        let auth = Authenticator::mock(&mock);
        let mut first = auth.authenticate("one");
        assert_eq!(first.try_take(), None);
        let mut second = auth.authenticate("two");
        // The second replaced the first.
        assert_eq!(first.try_take(), Some(Err(ServiceError::Cancelled)));
        assert!(mock.showing());
        auth.cancel();
        assert_eq!(second.try_take(), Some(Err(ServiceError::Cancelled)));
        let mut third = auth.authenticate("three");
        mock.respond(Ok(()));
        assert_eq!(third.try_take(), Some(Ok(())));
        assert!(!mock.showing());
    }
}
