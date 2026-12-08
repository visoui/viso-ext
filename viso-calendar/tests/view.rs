//! `.vs` views read and write the calendars through `viso::calendar`, with
//! no Rust of the app's own, against a store in memory.

#![cfg(feature = "dsl")]

use std::time::Duration;

use viso::__test_support::drive_accessible;
use viso::prelude::*;
use viso_calendar::{Mock, Store};

const STEP: Duration = Duration::from_millis(16);

struct App;

impl Application for App {
    fn new(_cx: &mut AppCx) -> Self {
        App
    }

    fn build(&mut self, cx: &mut BuildCx<'_>) {
        viso::view!("fixtures/plan.vs")(cx);
    }
}

#[test]
fn a_view_adds_changes_and_removes_events_and_reminders() {
    let mock = Mock::new();
    viso_calendar::dsl::use_store(Store::mock(&mock));
    let mut app = drive_accessible::<App>(STEP);
    app.step([], 10);
    assert!(app.says("granted"), "{:?}", app.published());
    assert!(app.says("1 calendars, Calendar"), "{:?}", app.published());
    assert!(app.says("3 days"), "{:?}", app.published());
    // The first day, then the second moved alone, its alarm kept; the
    // third is gone.
    assert!(app.says("2 left, then Moved 1"), "{:?}", app.published());
    assert!(app.says("1 done: Buy milk 1"), "{:?}", app.published());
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
fn the_documented_agenda_reads_and_adds() {
    let mock = Mock::new();
    viso_calendar::dsl::use_store(Store::mock(&mock));
    let mut app = drive_accessible::<Documented>(STEP);
    app.step([], 6);
    assert!(app.click("Add"), "{:?}", app.published());
    app.step([], 6);
    assert!(app.says("added Dentist"), "{:?}", app.published());
}
