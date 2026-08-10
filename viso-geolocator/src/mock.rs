//! A scripted, recording stand-in for the system's location service, for
//! headless tests.

use std::cell::RefCell;
use std::collections::VecDeque;
use std::rc::Rc;

use viso_common::{PermissionState, Reply, ServiceError, ServiceResult};

use crate::os::Settings;
use crate::watch::Sink;
use crate::{LocationAccuracy, LocationSettings, Position};

/// One call a [`Mock`] received.
#[derive(Debug, Clone, PartialEq)]
pub enum Call {
    Permission,
    RequestPermission,
    ServiceEnabled,
    CurrentPosition(LocationAccuracy),
    LastKnownPosition,
    WatchPosition(LocationSettings),
    OpenAppSettings,
    OpenLocationSettings,
}

struct State {
    calls: Vec<Call>,
    permission: PermissionState,
    answer: PermissionState,
    enabled: bool,
    position: Option<Position>,
    failures: VecDeque<ServiceError>,
    watches: Vec<Sink>,
}

impl Default for State {
    fn default() -> Self {
        Self {
            calls: Vec::new(),
            permission: PermissionState::Prompt,
            answer: PermissionState::Granted,
            enabled: true,
            position: None,
            failures: VecDeque::new(),
            watches: Vec::new(),
        }
    }
}

/// Records every call and answers from a script:
///
/// - the permission starts [`PermissionState::Prompt`]; a request answers
///   [`answer_request`](Self::answer_request)'s state (granted unless set)
///   and keeps it, and a decided permission answers as it stands;
/// - a position needs the permission granted and the service on
///   ([`set_service_enabled`](Self::set_service_enabled)), answering
///   [`ServiceError::Denied`] or [`ServiceError::Disabled`] otherwise; it
///   is where the device is ([`move_to`](Self::move_to)), or
///   [`ServiceError::TimedOut`] before it is anywhere; one queued by
///   [`fail_next_position`](Self::fail_next_position) fails instead;
/// - a watch reports each [`move_to`](Self::move_to), through its distance
///   filter, and each [`fail_watches`](Self::fail_watches); a withdrawn
///   permission or a service turned off is reported as on a device.
///
/// Clones share one state: a test keeps a clone to drive the device the
/// [`Geolocator`](crate::Geolocator) it handed the code under test reads.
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

    /// Set where the permission stands now. Watches end, denied, once it
    /// is no longer granted.
    pub fn set_permission(&self, state: PermissionState) {
        let mut mock = self.state.borrow_mut();
        mock.permission = state;
        if state != PermissionState::Granted {
            for watch in mock.watches.drain(..) {
                watch.end(ServiceError::Denied);
            }
        }
    }

    /// What the user answers when the permission is requested.
    pub fn answer_request(&self, state: PermissionState) {
        self.state.borrow_mut().answer = state;
    }

    /// Turn the location services on or off; watches report
    /// [`ServiceError::Disabled`] as they go off.
    pub fn set_service_enabled(&self, enabled: bool) {
        let mut mock = self.state.borrow_mut();
        if mock.enabled && !enabled {
            for watch in &mock.watches {
                watch.error(ServiceError::Disabled);
            }
        }
        mock.enabled = enabled;
    }

    /// Put the device at `position`: positions answer it from now, and
    /// every watch reports it, while the service is on.
    pub fn move_to(&self, position: Position) {
        let mut mock = self.state.borrow_mut();
        mock.position = Some(position);
        if mock.enabled {
            mock.watches.retain(Sink::is_open);
            for watch in &mock.watches {
                watch.position(position);
            }
        }
    }

    /// Make the next position asked for fail with `error`.
    pub fn fail_next_position(&self, error: ServiceError) {
        self.state.borrow_mut().failures.push_back(error);
    }

    /// Report `error` to every watch, which goes on.
    pub fn fail_watches(&self, error: ServiceError) {
        for watch in &self.state.borrow().watches {
            watch.error(error.clone());
        }
    }

    fn record(&self, call: Call) -> std::cell::RefMut<'_, State> {
        let mut state = self.state.borrow_mut();
        state.calls.push(call);
        state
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

    pub(crate) fn service_enabled(&self) -> Reply<bool> {
        let state = self.record(Call::ServiceEnabled);
        Reply::ready(Ok(state.enabled))
    }

    pub(crate) fn current_position(&self, accuracy: LocationAccuracy) -> Reply<Position> {
        let mut state = self.record(Call::CurrentPosition(accuracy));
        Reply::ready(locate(&mut state))
    }

    pub(crate) fn last_known_position(&self) -> Reply<Option<Position>> {
        let state = self.record(Call::LastKnownPosition);
        Reply::ready(if state.permission == PermissionState::Granted {
            Ok(state.position)
        } else {
            Err(ServiceError::Denied)
        })
    }

    pub(crate) fn watch(&self, settings: LocationSettings, sink: Sink) {
        let mut state = self.record(Call::WatchPosition(settings));
        if state.permission != PermissionState::Granted {
            return sink.end(ServiceError::Denied);
        }
        if !state.enabled {
            sink.error(ServiceError::Disabled);
        } else if let Some(position) = state.position {
            sink.position(position);
        }
        state.watches.push(sink);
    }

    pub(crate) fn open_settings(&self, settings: Settings) -> ServiceResult<()> {
        self.record(match settings {
            Settings::App => Call::OpenAppSettings,
            Settings::Location => Call::OpenLocationSettings,
        });
        Ok(())
    }
}

fn locate(state: &mut State) -> ServiceResult<Position> {
    if state.permission != PermissionState::Granted {
        return Err(ServiceError::Denied);
    }
    if !state.enabled {
        return Err(ServiceError::Disabled);
    }
    if let Some(error) = state.failures.pop_front() {
        return Err(error);
    }
    state.position.ok_or(ServiceError::TimedOut)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Geolocator;

    fn answer<T>(mut reply: Reply<T>) -> ServiceResult<T> {
        reply.try_take().expect("the mock answers at once")
    }

    fn granted() -> (Mock, Geolocator) {
        let mock = Mock::new();
        mock.set_permission(PermissionState::Granted);
        let geolocator = Geolocator::mock(&mock);
        (mock, geolocator)
    }

    #[test]
    fn a_request_asks_only_while_undecided() {
        let mock = Mock::new();
        let geolocator = Geolocator::mock(&mock);
        assert_eq!(answer(geolocator.permission()), Ok(PermissionState::Prompt));
        mock.answer_request(PermissionState::Denied);
        assert_eq!(
            answer(geolocator.request_permission()),
            Ok(PermissionState::Denied)
        );
        mock.answer_request(PermissionState::Granted);
        assert_eq!(
            answer(geolocator.request_permission()),
            Ok(PermissionState::Denied)
        );
        assert_eq!(
            mock.calls(),
            [
                Call::Permission,
                Call::RequestPermission,
                Call::RequestPermission
            ]
        );
    }

    #[test]
    fn a_position_needs_the_permission_and_the_service() {
        let mock = Mock::new();
        let geolocator = Geolocator::mock(&mock);
        let high = LocationAccuracy::High;
        mock.move_to(Position::new(1.0, 2.0));
        assert_eq!(
            answer(geolocator.current_position(high)),
            Err(ServiceError::Denied)
        );
        assert_eq!(
            answer(geolocator.request_permission()),
            Ok(PermissionState::Granted)
        );
        mock.set_service_enabled(false);
        assert_eq!(answer(geolocator.service_enabled()), Ok(false));
        assert_eq!(
            answer(geolocator.current_position(high)),
            Err(ServiceError::Disabled)
        );
        mock.set_service_enabled(true);
        let here = answer(geolocator.current_position(high)).unwrap();
        assert_eq!((here.latitude, here.longitude), (1.0, 2.0));
        assert_eq!(
            answer(geolocator.last_known_position()).map(|p| p.map(|p| p.latitude)),
            Ok(Some(1.0))
        );
    }

    #[test]
    fn a_scripted_failure_fails_one_position_and_nowhere_times_out() {
        let (mock, geolocator) = granted();
        let low = LocationAccuracy::Low;
        assert_eq!(
            answer(geolocator.current_position(low)),
            Err(ServiceError::TimedOut)
        );
        mock.move_to(Position::new(1.0, 2.0));
        mock.fail_next_position(ServiceError::Failed("no signal".into()));
        assert_eq!(
            answer(geolocator.current_position(low)),
            Err(ServiceError::Failed("no signal".into()))
        );
        assert!(answer(geolocator.current_position(low)).is_ok());
        assert_eq!(mock.calls()[0], Call::CurrentPosition(low));
    }

    #[test]
    fn a_watch_follows_the_device_through_its_filter() {
        let (mock, geolocator) = granted();
        mock.move_to(Position::new(0.0, 0.0));
        let settings = LocationSettings {
            distance_filter: 50.0,
            ..LocationSettings::default()
        };
        let mut watch = geolocator.watch_position(settings);
        // About 11 m, then about 111 m, from where it started.
        mock.move_to(Position::new(0.0001, 0.0));
        mock.move_to(Position::new(0.001, 0.0));
        mock.set_service_enabled(false);
        mock.move_to(Position::new(0.01, 0.0));
        mock.set_service_enabled(true);
        mock.fail_watches(ServiceError::Failed("no signal".into()));
        let reports: Vec<_> = std::iter::from_fn(|| watch.try_next())
            .map(|report| report.map(|p| p.latitude))
            .collect();
        assert_eq!(
            reports,
            [
                Ok(0.0),
                Ok(0.001),
                Err(ServiceError::Disabled),
                Err(ServiceError::Failed("no signal".into()))
            ]
        );
        assert_eq!(mock.calls()[0], Call::WatchPosition(settings));
    }

    #[test]
    fn a_watch_ends_denied_without_the_permission() {
        let mock = Mock::new();
        let geolocator = Geolocator::mock(&mock);
        let mut refused = geolocator.watch_position(LocationSettings::default());
        assert_eq!(refused.try_next(), Some(Err(ServiceError::Denied)));
        assert!(refused.is_ended());

        mock.set_permission(PermissionState::Granted);
        let mut watch = geolocator.watch_position(LocationSettings::default());
        mock.move_to(Position::new(1.0, 1.0));
        mock.set_permission(PermissionState::Denied);
        mock.move_to(Position::new(2.0, 2.0));
        assert!(matches!(watch.try_next(), Some(Ok(_))));
        assert_eq!(watch.try_next(), Some(Err(ServiceError::Denied)));
        assert_eq!(watch.try_next(), None);
        assert!(watch.is_ended());
    }

    #[test]
    fn a_dropped_watch_is_let_go() {
        let (mock, geolocator) = granted();
        drop(geolocator.watch_position(LocationSettings::default()));
        mock.move_to(Position::new(1.0, 1.0));
        assert!(mock.state.borrow().watches.is_empty());
    }

    #[test]
    fn settings_open_on_the_mock() {
        let (mock, geolocator) = granted();
        assert_eq!(geolocator.open_app_settings(), Ok(()));
        assert_eq!(geolocator.open_location_settings(), Ok(()));
        assert_eq!(
            mock.calls(),
            [Call::OpenAppSettings, Call::OpenLocationSettings]
        );
    }
}
