//! A `.vs` view registers hotkeys through `viso::hotkey` and hears their
//! presses, with no Rust of the app's own.

#![cfg(feature = "dsl")]

use std::time::Duration;

use viso::__test_support::drive_accessible;
use viso::prelude::*;
use viso_hotkey::{Hotkey, Hotkeys, Key, Mock};

const STEP: Duration = Duration::from_millis(16);

struct App;

impl Application for App {
    fn new(_cx: &mut AppCx) -> Self {
        App
    }

    fn build(&mut self, cx: &mut BuildCx<'_>) {
        viso::view!("fixtures/launcher.vs")(cx);
    }
}

#[test]
fn a_view_registers_hotkeys_and_hears_their_presses() {
    let mock = Mock::new();
    let search = Hotkey::primary(Key::Char('k')).shift();
    mock.take(Hotkey::primary(Key::Space));
    viso_hotkey::dsl::use_hotkeys(Hotkeys::mock(&mock));
    let mut app = drive_accessible::<App>(STEP);
    app.step([], 4);
    assert!(app.says(&format!("bound {search}")), "{:?}", app.published());
    assert!(app.says("other taken"), "{:?}", app.published());
    assert!(app.says("pressed 0"));
    assert_eq!(mock.registered(), [(search, "Search".to_owned())]);
    assert!(mock.press(search));
    app.step([], 4);
    assert!(app.says("pressed 1"), "{:?}", app.published());
    assert!(mock.press(search));
    app.step([], 4);
    assert!(app.says("pressed 2"), "{:?}", app.published());
}
