//! A `.vs` page offers the reports of earlier runs through `viso::crash`,
//! sends them and discards what the server refused, with no Rust of the
//! app's own.

#![cfg(feature = "dsl")]

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use viso::__test_support::drive_accessible;
use viso::prelude::*;
use viso_crash::Crashes;
use viso_net::{Client, Method, Mock, Reply};

const STEP: Duration = Duration::from_millis(16);

struct App;

impl Application for App {
    fn new(_cx: &mut AppCx) -> Self {
        App
    }

    fn build(&mut self, cx: &mut BuildCx<'_>) {
        viso::view!("fixtures/home.vs")(cx);
    }
}

/// A report as an earlier run left it.
fn leave(dir: &std::path::Path, id: &str, time: u64, message: &str) {
    std::fs::create_dir_all(dir).unwrap();
    let report = serde_json::json!({
        "format": "viso-crash",
        "id": id,
        "kind": "panic",
        "time": time,
        "version": "1.4.0",
        "message": message,
    });
    std::fs::write(dir.join(format!("{id}.json")), report.to_string()).unwrap();
}

#[test]
fn a_page_sends_the_reports_and_discards_what_was_refused() {
    let dir = std::env::temp_dir().join(format!("viso-crash-view-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    leave(&dir, "a1", 100, "the note is gone");
    leave(&dir, "b2", 200, "the list is empty");
    // The server takes the first report and refuses the second.
    let taken = Arc::new(AtomicUsize::new(0));
    let counted = taken.clone();
    let mock = Mock::new().on(Method::Post, "/notes", move |_| {
        if counted.fetch_add(1, Ordering::SeqCst) == 0 {
            Reply::new(200)
        } else {
            Reply::new(503)
        }
    });
    viso_crash::dsl::use_crashes(Crashes::at(&dir));
    viso_crash::dsl::use_client(Client::builder().transport(mock.clone()).build());
    let mut app = drive_accessible::<App>(STEP);
    for _ in 0..40 {
        app.step([], 2);
        if app.says("refused, 1 kept") {
            break;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    // The first was taken and deleted, the second refused and kept: the
    // page reads it back, then discards it.
    assert!(app.says("refused, 1 kept"), "{:?}", app.published());
    assert!(app.says("last panic: the list is empty in 1.4.0"));
    assert_eq!(taken.load(Ordering::SeqCst), 2);
    assert!(Crashes::at(&dir).reports().is_empty());
    let sent = mock.requests();
    let kind = sent[0].headers.get("content-type").unwrap_or_default();
    assert!(kind.starts_with("multipart/form-data"), "{kind}");
    let _ = std::fs::remove_dir_all(&dir);
}
