//! A scripted stand-in for the platform's push service, for headless
//! tests.

use std::cell::RefCell;
use std::collections::VecDeque;
use std::rc::Rc;
use std::sync::Arc;

use viso_common::{Reply, ServiceResult};

use crate::feed::{Feed, Messages};
use crate::{Config, Message};

/// One call a [`Mock`] received.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Call {
    Register(Config),
    Unregister,
    Messages,
}

#[derive(Default)]
struct State {
    calls: Vec<Call>,
    answers: VecDeque<ServiceResult<String>>,
}

/// Records every call, answers registrations from a script (a token
/// `"mock-token"` once the script runs out), and delivers the messages a
/// test pushes with [`deliver`](Self::deliver).
///
/// Clones share one state: a test keeps a clone to see what the code under
/// test did with the [`Push`](crate::Push) it was given.
#[derive(Clone, Default)]
pub struct Mock {
    state: Rc<RefCell<State>>,
    feed: Arc<Feed>,
}

impl Mock {
    pub fn new() -> Self {
        Self::default()
    }

    /// The calls received so far, oldest first.
    pub fn calls(&self) -> Vec<Call> {
        self.state.borrow().calls.clone()
    }

    /// Answer the next registration with `answer`.
    pub fn answer_next(&self, answer: ServiceResult<String>) {
        self.state.borrow_mut().answers.push_back(answer);
    }

    /// Push `message` to the app, as the service would.
    pub fn deliver(&self, message: Message) {
        self.feed.deliver(message);
    }

    pub(crate) fn register(&self, config: &Config) -> Reply<String> {
        let mut state = self.state.borrow_mut();
        state.calls.push(Call::Register(config.clone()));
        let answer = state
            .answers
            .pop_front()
            .unwrap_or_else(|| Ok("mock-token".into()));
        Reply::ready(answer)
    }

    pub(crate) fn unregister(&self) -> Reply<()> {
        self.state.borrow_mut().calls.push(Call::Unregister);
        Reply::ready(Ok(()))
    }

    pub(crate) fn messages(&self) -> Messages {
        self.state.borrow_mut().calls.push(Call::Messages);
        self.feed.stream()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Push;
    use viso_common::ServiceError;

    #[test]
    fn the_mock_answers_from_its_script() {
        let mock = Mock::new();
        mock.answer_next(Err(ServiceError::Denied));
        let push = Push::mock(&mock);
        let config = Config::new().vapid_key("key");
        assert_eq!(
            push.register(&config).try_take(),
            Some(Err(ServiceError::Denied))
        );
        assert_eq!(
            push.register(&config).try_take(),
            Some(Ok("mock-token".into()))
        );
        assert_eq!(push.unregister().try_take(), Some(Ok(())));
        assert_eq!(
            mock.calls(),
            [
                Call::Register(config.clone()),
                Call::Register(config),
                Call::Unregister
            ]
        );
    }

    #[test]
    fn the_mock_delivers_what_the_test_pushes() {
        let mock = Mock::new();
        let push = Push::mock(&mock);
        // Kept until the app asks for its messages, as a launch message is.
        mock.deliver(Message::new().with("chat", "1").opened(true));
        let mut messages = push.messages();
        mock.deliver(Message::new().with("chat", "2"));
        assert!(messages.try_next().is_some_and(|m| m.is_opened()));
        assert_eq!(
            messages
                .try_next()
                .and_then(|m| m.get("chat").map(str::to_owned)),
            Some("2".into())
        );
        assert_eq!(mock.calls(), [Call::Messages]);
    }
}
