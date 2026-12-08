//! `.vs` views set the widget and run Live Activities through
//! `viso::home_widget`, with no Rust of the app's own, against mocks.

#![cfg(feature = "dsl")]

use std::time::Duration;

use viso::__test_support::drive_accessible;
use viso::prelude::*;
use viso_home_widget::{Activities, Color, Mock, TEMPLATE, Widgets};

const STEP: Duration = Duration::from_millis(16);

fn mocks() -> Mock {
    let mock = Mock::new();
    viso_home_widget::dsl::use_widgets(Widgets::mock(&mock), Activities::mock(&mock));
    mock
}

struct Plan;

impl Application for Plan {
    fn new(_cx: &mut AppCx) -> Self {
        Plan
    }

    fn build(&mut self, cx: &mut BuildCx<'_>) {
        viso::view!("fixtures/plan.vs")(cx);
    }
}

#[test]
fn a_view_shows_the_widget_and_runs_an_activity() {
    let mock = mocks();
    mock.set_pinnable(true);
    let mut app = drive_accessible::<Plan>(STEP);
    app.step([], 10);
    assert!(app.says("pinned true, 1 placed"), "{:?}", app.published());
    assert!(app.says("mock-1: 1 then 0"), "{:?}", app.published());
    // Shown, then cleared.
    assert!(mock.timeline(TEMPLATE).unwrap().entries().is_empty());
    let ran = &mock.activities()[0];
    assert_eq!(ran.name, "Order 7");
    assert_eq!(ran.state.title, "Out for delivery");
    assert_eq!(ran.state.subtitle.as_deref(), Some("3 stops"));
    assert_eq!(ran.state.progress, Some(0.8));
}

struct Documented;

impl Application for Documented {
    fn new(_cx: &mut AppCx) -> Self {
        Documented
    }

    fn build(&mut self, cx: &mut BuildCx<'_>) {
        viso::view!("fixtures/documented.vs")(cx);
    }
}

#[test]
fn the_documented_view_shows_its_steps_and_starts_a_run() {
    let mock = mocks();
    let mut app = drive_accessible::<Documented>(STEP);
    app.step([], 6);
    let timeline = mock.timeline(TEMPLATE).expect("the widget was shown");
    let (_, shown) = &timeline.entries()[0];
    assert_eq!(shown.value.as_deref(), Some("8214"));
    assert_eq!(shown.link.as_deref(), Some("steps://today"));
    assert_eq!(shown.background, Some(Color::rgb(0x1E, 0x88, 0xE5)));
    assert!(app.click("Start run"), "{:?}", app.published());
    app.step([], 6);
    let run = &mock.activities()[0];
    assert_eq!(
        (run.name.as_str(), run.state.value.as_deref()),
        ("Morning run", Some("5 km"))
    );
    assert!(run.state.ends.is_some());
}
