//! Widgets and Live Activities kept in memory, for tests.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, MutexGuard};

use viso_common::{Reply, ServiceError};

use crate::{ActivityState, Dismissal, TEMPLATE, Timeline};

/// What a test's [`Widgets`](crate::Widgets) and
/// [`Activities`](crate::Activities) keep: each kind's timeline, the
/// widgets placed, and the activities started. Clones share it.
#[derive(Clone, Default)]
pub struct Mock {
    state: Arc<Mutex<State>>,
}

#[derive(Default)]
struct State {
    timelines: BTreeMap<String, Timeline>,
    placed: Vec<String>,
    pinnable: bool,
    reloads: Vec<Option<String>>,
    activities: Vec<MockActivity>,
    started: u64,
}

/// An activity a [`Mock`] keeps: as it was started and last updated.
#[derive(Debug, Clone, PartialEq)]
pub struct MockActivity {
    pub id: String,
    pub name: String,
    pub state: ActivityState,
    /// How it was ended, once it was.
    pub ended: Option<Dismissal>,
}

impl std::fmt::Debug for Mock {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let state = self.state();
        f.debug_struct("Mock")
            .field("kinds", &state.timelines.keys().collect::<Vec<_>>())
            .field("placed", &state.placed)
            .field("activities", &state.activities.len())
            .finish()
    }
}

impl Mock {
    pub fn new() -> Self {
        Self::default()
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The timeline last set for `kind`, if one was.
    pub fn timeline(&self, kind: &str) -> Option<Timeline> {
        self.state().timelines.get(kind).cloned()
    }

    /// As if the user placed a widget of `kind`.
    pub fn place(&self, kind: &str) {
        self.state().placed.push(kind.to_owned());
    }

    /// Whether a request to place the crate's widget is shown to the user
    /// (and the widget placed): as a launcher that can, or one that cannot.
    pub fn set_pinnable(&self, pinnable: bool) {
        self.state().pinnable = pinnable;
    }

    /// The reloads asked for, in order: a kind, or `None` for all.
    pub fn reloads(&self) -> Vec<Option<String>> {
        self.state().reloads.clone()
    }

    /// The activities started, in order.
    pub fn activities(&self) -> Vec<MockActivity> {
        self.state().activities.clone()
    }

    pub(crate) fn set_timeline(&self, kind: &str, timeline: &Timeline) -> Reply<()> {
        self.state()
            .timelines
            .insert(kind.to_owned(), timeline.clone());
        Reply::ready(Ok(()))
    }

    pub(crate) fn reload(&self, kind: Option<&str>) -> Reply<()> {
        self.state().reloads.push(kind.map(str::to_owned));
        Reply::ready(Ok(()))
    }

    pub(crate) fn placed(&self) -> Reply<Vec<String>> {
        Reply::ready(Ok(self.state().placed.clone()))
    }

    pub(crate) fn request_pin(&self) -> Reply<bool> {
        let mut state = self.state();
        if state.pinnable {
            state.placed.push(TEMPLATE.to_owned());
        }
        Reply::ready(Ok(state.pinnable))
    }

    pub(crate) fn start(&self, name: &str, activity: &ActivityState) -> Reply<String> {
        let mut state = self.state();
        state.started += 1;
        let id = format!("mock-{}", state.started);
        state.activities.push(MockActivity {
            id: id.clone(),
            name: name.to_owned(),
            state: activity.clone(),
            ended: None,
        });
        Reply::ready(Ok(id))
    }

    pub(crate) fn update(&self, id: &str, activity: &ActivityState) -> Reply<()> {
        match self.running_mut(id, |found| found.state = activity.clone()) {
            Ok(()) => Reply::ready(Ok(())),
            Err(error) => Reply::err(error),
        }
    }

    pub(crate) fn end(
        &self,
        id: &str,
        last: Option<&ActivityState>,
        dismissal: Dismissal,
    ) -> Reply<()> {
        let ended = self.running_mut(id, |found| {
            if let Some(last) = last {
                found.state = last.clone();
            }
            found.ended = Some(dismissal);
        });
        match ended {
            Ok(()) => Reply::ready(Ok(())),
            Err(error) => Reply::err(error),
        }
    }

    pub(crate) fn running(&self) -> Reply<Vec<String>> {
        Reply::ready(Ok(self
            .state()
            .activities
            .iter()
            .filter(|a| a.ended.is_none())
            .map(|a| a.id.clone())
            .collect()))
    }

    fn running_mut(
        &self,
        id: &str,
        change: impl FnOnce(&mut MockActivity),
    ) -> Result<(), ServiceError> {
        let mut state = self.state();
        let found = state
            .activities
            .iter_mut()
            .find(|a| a.id == id && a.ended.is_none())
            .ok_or_else(|| ServiceError::Failed(format!("no running activity `{id}`")))?;
        change(found);
        Ok(())
    }
}
