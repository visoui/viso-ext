use std::future::Future;
use std::pin::pin;
use std::task::{Context, Poll, Waker};

use crate::{Brightness, Call, Mock, ServiceError};

/// The future's answer, which a mock gives without waiting.
fn now<F: Future>(future: F) -> F::Output {
    let mut cx = Context::from_waker(Waker::noop());
    match pin!(future).poll(&mut cx) {
        Poll::Ready(value) => value,
        Poll::Pending => panic!("the mock did not answer at once"),
    }
}

#[test]
fn the_system_level_is_read_and_set() {
    let mock = Mock::new();
    let brightness = Brightness::mock(&mock);
    assert_eq!(now(brightness.system()), Ok(0.5));
    now(brightness.set_system(0.8)).unwrap();
    assert_eq!(now(brightness.system()), Ok(0.8));
    assert_eq!(mock.system_level(), 0.8);
}

#[test]
fn levels_are_held_to_the_range() {
    let mock = Mock::new();
    let brightness = Brightness::mock(&mock);
    now(brightness.set_system(1.7)).unwrap();
    now(brightness.set_application(-0.3)).unwrap();
    assert_eq!(mock.system_level(), 1.0);
    assert_eq!(mock.application_level(), Some(0.0));
}

#[test]
fn not_a_number_is_refused_before_the_screen() {
    let mock = Mock::new();
    let brightness = Brightness::mock(&mock);
    assert!(matches!(
        now(brightness.set_application(f32::NAN)),
        Err(ServiceError::Failed(_))
    ));
    assert!(mock.calls().is_empty());
}

#[test]
fn the_app_level_shows_until_reset() {
    let mock = Mock::new();
    let brightness = Brightness::mock(&mock);
    assert_eq!(now(brightness.application()), Ok(0.5));
    now(brightness.set_application(0.9)).unwrap();
    assert_eq!(now(brightness.application()), Ok(0.9));
    assert_eq!(now(brightness.system()), Ok(0.5));
    now(brightness.reset_application()).unwrap();
    assert_eq!(now(brightness.application()), Ok(0.5));
    assert_eq!(
        mock.calls(),
        [
            Call::Application,
            Call::SetApplication(0.9),
            Call::Application,
            Call::System,
            Call::ResetApplication,
            Call::Application,
        ]
    );
}

#[test]
fn a_watch_holds_the_newest_level() {
    let mock = Mock::new();
    let brightness = Brightness::mock(&mock);
    let mut watch = brightness.watch_system();
    assert_eq!(watch.try_next(), None);
    mock.move_system(0.2);
    mock.move_system(0.3);
    assert_eq!(watch.try_next(), Some(Ok(0.3)));
    now(brightness.set_system(0.6)).unwrap();
    assert_eq!(now(watch.next()), Some(Ok(0.6)));
    assert!(!watch.is_ended());
}

#[test]
fn a_dropped_watch_is_let_go() {
    let mock = Mock::new();
    let brightness = Brightness::mock(&mock);
    let watch = brightness.watch_system();
    watch.cancel();
    let mut kept = brightness.watch_system();
    mock.move_system(0.1);
    assert_eq!(kept.try_next(), Some(Ok(0.1)));
}

#[test]
fn a_failed_watch_ends_with_its_error() {
    let mock = Mock::new();
    mock.fail_next(ServiceError::Unsupported);
    let mut watch = Brightness::mock(&mock).watch_system();
    assert!(watch.is_ended());
    assert_eq!(now(watch.next()), Some(Err(ServiceError::Unsupported)));
    assert_eq!(now(watch.next()), None);
}

#[test]
fn keep_awake_is_recorded() {
    let mock = Mock::new();
    let brightness = Brightness::mock(&mock);
    now(brightness.keep_awake(true)).unwrap();
    assert!(mock.is_awake());
    now(brightness.keep_awake(false)).unwrap();
    assert!(!mock.is_awake());
}

#[test]
fn a_queued_failure_answers_the_next_call() {
    let mock = Mock::new();
    mock.fail_next(ServiceError::Denied);
    let brightness = Brightness::mock(&mock);
    assert_eq!(now(brightness.set_system(0.4)), Err(ServiceError::Denied));
    assert_eq!(now(brightness.set_system(0.4)), Ok(()));
}
