//! A scripted, recording stand-in for the screen, for headless tests.

use std::cell::RefCell;
use std::collections::VecDeque;
use std::rc::Rc;

use viso_common::{Reply, ServiceError, ServiceResult};

use crate::watch::{self, Sink, Watch};

/// One call a [`Mock`] received.
#[derive(Debug, Clone, PartialEq)]
pub enum Call {
    System,
    SetSystem(f32),
    Application,
    SetApplication(f32),
    ResetApplication,
    WatchSystem,
    KeepAwake(bool),
}

struct State {
    calls: Vec<Call>,
    system: f32,
    application: Option<f32>,
    awake: bool,
    failures: VecDeque<ServiceError>,
    watches: Vec<Sink>,
}

impl Default for State {
    fn default() -> Self {
        Self {
            calls: Vec::new(),
            system: 0.5,
            application: None,
            awake: false,
            failures: VecDeque::new(),
            watches: Vec::new(),
        }
    }
}

/// Records every call and answers as a screen would:
///
/// - the system's level starts at `0.5`; setting it, from the app or from
///   [`move_system`](Self::move_system) (the user's slider), reports it to
///   every watch;
/// - the app's level shows over the system's until reset, and
///   [`application`](crate::Brightness::application) answers it, else the
///   system's;
/// - [`is_awake`](Self::is_awake) tells what the app last asked of
///   `keep_awake`;
/// - an error queued by [`fail_next`](Self::fail_next) answers the next
///   call that replies, instead.
///
/// Clones share one state: a test keeps a clone to drive the screen the
/// [`Brightness`](crate::Brightness) it handed the code under test sets.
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

    /// The system's level now.
    pub fn system_level(&self) -> f32 {
        self.state.borrow().system
    }

    /// The app's own level, if it set one.
    pub fn application_level(&self) -> Option<f32> {
        self.state.borrow().application
    }

    /// Whether the app keeps the screen awake.
    pub fn is_awake(&self) -> bool {
        self.state.borrow().awake
    }

    /// The system's level moves to `level`, as the user's slider moves it.
    pub fn move_system(&self, level: f32) {
        self.state.borrow_mut().system = level.clamp(0.0, 1.0);
        self.report();
    }

    /// The next call that replies answers `error`.
    pub fn fail_next(&self, error: ServiceError) {
        self.state.borrow_mut().failures.push_back(error);
    }

    fn report(&self) {
        let state = self.state.borrow();
        for sink in &state.watches {
            sink.level(state.system);
        }
    }

    /// Records `call`, then answers the queued failure or `answer`.
    fn answer<T>(
        &self,
        call: Call,
        answer: impl FnOnce(&mut State) -> ServiceResult<T>,
    ) -> Reply<T> {
        let mut state = self.state.borrow_mut();
        state.calls.push(call);
        if let Some(error) = state.failures.pop_front() {
            return Reply::err(error);
        }
        Reply::ready(answer(&mut state))
    }

    pub(crate) fn system(&self) -> Reply<f32> {
        self.answer(Call::System, |state| Ok(state.system))
    }

    pub(crate) fn set_system(&self, level: f32) -> Reply<()> {
        let reply = self.answer(Call::SetSystem(level), |state| {
            state.system = level;
            Ok(())
        });
        self.report();
        reply
    }

    pub(crate) fn application(&self) -> Reply<f32> {
        self.answer(Call::Application, |state| {
            Ok(state.application.unwrap_or(state.system))
        })
    }

    pub(crate) fn set_application(&self, level: f32) -> Reply<()> {
        self.answer(Call::SetApplication(level), |state| {
            state.application = Some(level);
            Ok(())
        })
    }

    pub(crate) fn reset_application(&self) -> Reply<()> {
        self.answer(Call::ResetApplication, |state| {
            state.application = None;
            Ok(())
        })
    }

    pub(crate) fn watch_system(&self) -> Watch {
        let mut state = self.state.borrow_mut();
        state.calls.push(Call::WatchSystem);
        if let Some(error) = state.failures.pop_front() {
            return watch::ended(error);
        }
        let (sink, watch) = watch::watch();
        state.watches.retain(Sink::wanted);
        state.watches.push(sink);
        watch
    }

    pub(crate) fn keep_awake(&self, on: bool) -> Reply<()> {
        self.answer(Call::KeepAwake(on), |state| {
            state.awake = on;
            Ok(())
        })
    }
}
