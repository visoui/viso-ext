//! A recording stand-in for the system's scheduler, for headless tests.

use std::cell::RefCell;
use std::collections::VecDeque;
use std::rc::Rc;

use viso_common::{OnceCompleter, Reply, ServiceError, reply};

use crate::{Request, Task, task};

/// One call a [`Mock`] received.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Call {
    Schedule(Request),
    Cancel(String),
    CancelAll,
}

#[derive(Default)]
struct State {
    calls: Vec<Call>,
    scheduled: Vec<Request>,
    failures: VecDeque<ServiceError>,
}

/// Records every call and keeps what is scheduled, one request per id, as
/// the system would; runs a task only when [`run`](Self::run) says so, and
/// fails a schedule queued by [`fail_next_schedule`](Self::fail_next_schedule).
///
/// Clones share one state: a test keeps a clone to see what the code under
/// test did with the [`Scheduler`](crate::Scheduler) it was given.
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

    /// The requests standing, in the order first scheduled.
    pub fn scheduled(&self) -> Vec<Request> {
        self.state.borrow().scheduled.clone()
    }

    /// Make the next schedule fail with `error`.
    pub fn fail_next_schedule(&self, error: ServiceError) {
        self.state.borrow_mut().failures.push_back(error);
    }

    /// Start the registered task `id` as the system would, handing its
    /// handler a [`Task`]; the reply answers with what the task completed
    /// with. A one-off request it ran is withdrawn, as the system does.
    pub fn run(&self, id: &str) -> Reply<bool> {
        let (completer, reply) = reply();
        let slot = OnceCompleter::new(completer);
        let (task, _expiry) = Task::new(id, move |success| slot.complete(Ok(success)));
        {
            let mut state = self.state.borrow_mut();
            state
                .scheduled
                .retain(|request| request.id != id || request.interval.is_some());
        }
        if !task::run(task) {
            return Reply::err(ServiceError::Failed(format!(
                "no task is registered as `{id}`"
            )));
        }
        reply
    }

    /// Start the task `id` and take its time away before its handler
    /// returns: the handler sees it expired at once.
    pub fn run_expired(&self, id: &str) -> Reply<bool> {
        let (completer, reply) = reply();
        let slot = OnceCompleter::new(completer);
        let (task, expiry) = Task::new(id, move |success| slot.complete(Ok(success)));
        expiry.expire();
        task::run(task);
        reply
    }

    fn record(&self, call: Call) -> std::cell::RefMut<'_, State> {
        let mut state = self.state.borrow_mut();
        state.calls.push(call);
        state
    }

    pub(crate) fn schedule(&self, request: &Request) -> Reply<()> {
        let mut state = self.record(Call::Schedule(request.clone()));
        if let Some(error) = state.failures.pop_front() {
            return Reply::err(error);
        }
        match state.scheduled.iter_mut().find(|s| s.id == request.id) {
            Some(standing) => *standing = request.clone(),
            None => state.scheduled.push(request.clone()),
        }
        Reply::ready(Ok(()))
    }

    pub(crate) fn cancel(&self, id: &str) {
        let mut state = self.record(Call::Cancel(id.to_owned()));
        state.scheduled.retain(|request| request.id != id);
    }

    pub(crate) fn cancel_all(&self) {
        self.record(Call::CancelAll).scheduled.clear();
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;
    use crate::{Network, Scheduler, register};

    fn answer<T>(mut reply: Reply<T>) -> Option<viso_common::ServiceResult<T>> {
        reply.try_take()
    }

    #[test]
    fn scheduling_needs_a_registered_task() {
        let mock = Mock::new();
        let scheduler = Scheduler::mock(&mock);
        assert!(matches!(
            answer(scheduler.schedule(&Request::new("mock.unknown"))),
            Some(Err(ServiceError::Failed(_)))
        ));
        assert!(mock.calls().is_empty());
    }

    #[test]
    fn a_request_replaces_the_one_standing() {
        register("mock.sync", |task| task.complete(true));
        let mock = Mock::new();
        let scheduler = Scheduler::mock(&mock);
        let first = Request::new("mock.sync").network(Network::Any);
        let second = Request::new("mock.sync").every(Duration::from_secs(3600));
        assert_eq!(answer(scheduler.schedule(&first)), Some(Ok(())));
        assert_eq!(answer(scheduler.schedule(&second)), Some(Ok(())));
        assert_eq!(mock.scheduled(), vec![second.clone()]);
        scheduler.cancel("mock.sync");
        assert!(mock.scheduled().is_empty());
        assert_eq!(
            mock.calls(),
            vec![
                Call::Schedule(first),
                Call::Schedule(second),
                Call::Cancel("mock.sync".into()),
            ]
        );
    }

    #[test]
    fn running_hands_the_handler_a_task() {
        register("mock.ok", |task| task.complete(true));
        register("mock.dropped", drop);
        register("mock.expiring", |task| {
            let expired = task.is_expired();
            task.complete(!expired);
        });
        let mock = Mock::new();
        let scheduler = Scheduler::mock(&mock);
        assert_eq!(
            answer(scheduler.schedule(&Request::new("mock.ok"))),
            Some(Ok(()))
        );
        assert_eq!(answer(mock.run("mock.ok")), Some(Ok(true)));
        // A one-off request that ran is gone.
        assert!(mock.scheduled().is_empty());
        assert_eq!(answer(mock.run("mock.dropped")), Some(Ok(false)));
        assert_eq!(answer(mock.run_expired("mock.expiring")), Some(Ok(false)));
        assert!(matches!(
            answer(mock.run("mock.missing")),
            Some(Err(ServiceError::Failed(_)))
        ));
    }

    #[test]
    fn a_scripted_failure_fails_one_schedule() {
        register("mock.flaky", |task| task.complete(true));
        let mock = Mock::new();
        mock.fail_next_schedule(ServiceError::Denied);
        let scheduler = Scheduler::mock(&mock);
        let request = Request::new("mock.flaky");
        assert_eq!(
            answer(scheduler.schedule(&request)),
            Some(Err(ServiceError::Denied))
        );
        assert_eq!(answer(scheduler.schedule(&request)), Some(Ok(())));
        scheduler.cancel_all();
        assert!(mock.scheduled().is_empty());
    }
}
