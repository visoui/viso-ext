//! A `.vs` view checks the feed through `viso::updater`, installs what it
//! offers and follows the download, with no Rust of the app's own.

#![cfg(feature = "dsl")]

mod support;

use std::time::Duration;

use viso::__test_support::drive_accessible;
use viso::prelude::*;
use viso_net::{Client, Method, Mock, Reply};
use viso_updater::Updater;

const STEP: Duration = Duration::from_millis(16);

struct App;

impl Application for App {
    fn new(_cx: &mut AppCx) -> Self {
        App
    }

    fn build(&mut self, cx: &mut BuildCx<'_>) {
        viso::view!("fixtures/about.vs")(cx);
    }
}

#[test]
fn a_view_checks_installs_and_follows_the_download() {
    let package = vec![42u8; 4096];
    let feed = support::feed(
        "2.0.0",
        "test-target",
        "notes-2.0.0.dmg",
        &package,
        &support::key(),
    );
    let mock = Mock::new()
        .on(Method::Get, "/update.json", move |_| {
            Reply::new(200).text(feed.clone())
        })
        .on(Method::Get, "/notes-2.0.0.dmg", move |_| {
            Reply::new(200).body("application/x-apple-diskimage", package.clone())
        });
    let updater = Updater::new(
        "https://example.com/update.json",
        &support::public(),
        "1.0.0",
    )
    .unwrap()
    .client(Client::builder().transport(mock.clone()).build())
    .target("test-target");
    viso_updater::dsl::use_updater(updater);
    let mut app = drive_accessible::<App>(STEP);
    for _ in 0..40 {
        app.step([], 2);
        if app.says("failed not-installed") {
            break;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(app.says("version 1.0.0"), "{:?}", app.published());
    assert!(app.says("offered 2.0.0"), "{:?}", app.published());
    // Downloaded and verified, but a test runs outside any `.app`.
    assert!(app.says("failed not-installed"), "{:?}", app.published());
    assert!(app.says("reported"), "{:?}", app.published());
    let supported = if Updater::is_supported() {
        "updates itself"
    } else {
        "updated by its store"
    };
    assert!(app.says(supported));
}
