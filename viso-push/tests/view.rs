//! A `.vs` view registers through `viso::push` and reads each message as
//! it comes, with no Rust of the app's own.

#![cfg(feature = "dsl")]

use std::time::Duration;

use viso::__test_support::drive_accessible;
use viso::prelude::*;
use viso_push::{Message, Mock, Push};

const STEP: Duration = Duration::from_millis(16);

struct App;

impl Application for App {
    fn new(_cx: &mut AppCx) -> Self {
        App
    }

    fn build(&mut self, cx: &mut BuildCx<'_>) {
        viso::view!("fixtures/inbox.vs")(cx);
    }
}

#[test]
fn a_view_registers_and_reads_the_messages_pushed() {
    let mock = Mock::new();
    viso_push::dsl::use_push(Push::mock(&mock));
    let mut app = drive_accessible::<App>(STEP);
    app.step([], 4);
    assert!(app.says("mock-token"), "{:?}", app.published());
    assert!(app.says("no messages"));
    mock.deliver(
        Message::new()
            .with("chat", "42")
            .notification("Ann", "Lunch?")
            .opened(true),
    );
    app.step([], 4);
    assert!(app.says("#1 Ann chat 42 opened true"), "{:?}", app.published());
    mock.deliver(Message::new().with("chat", "43"));
    app.step([], 4);
    assert!(app.says("#2 untitled chat 43 opened false"), "{:?}", app.published());
}
