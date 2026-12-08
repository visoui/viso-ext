//! `.vs` views open, write and read a database through `viso::sqlite`,
//! with no Rust of the app's own, against in-memory databases.

#![cfg(feature = "dsl")]

use std::future::Future;
use std::pin::pin;
use std::sync::Arc;
use std::task::{Context, Poll, Wake, Waker};
use std::time::Duration;

use viso::__test_support::drive_accessible;
use viso::prelude::*;
use viso_sqlite::{Database, params};

const STEP: Duration = Duration::from_millis(16);

/// Waits for `future` on this thread.
fn wait<F: Future>(future: F) -> F::Output {
    struct Unpark(std::thread::Thread);
    impl Wake for Unpark {
        fn wake(self: Arc<Self>) {
            self.0.unpark();
        }
    }
    let waker = Waker::from(Arc::new(Unpark(std::thread::current())));
    let mut cx = Context::from_waker(&waker);
    let mut future = pin!(future);
    loop {
        match future.as_mut().poll(&mut cx) {
            Poll::Ready(done) => return done,
            Poll::Pending => std::thread::park(),
        }
    }
}

/// Steps `app` until it says `text`, a frame at a time: the database
/// answers from its own thread.
fn until<A: Application>(app: &mut viso::__test_support::DrivenApp<A>, text: &str) -> bool {
    for _ in 0..200 {
        if app.says(text) {
            return true;
        }
        app.step([], 1);
        std::thread::sleep(Duration::from_millis(2));
    }
    false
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
fn a_view_writes_reads_and_closes_a_database() {
    let db = wait(Database::in_memory(&[])).unwrap();
    viso_sqlite::dsl::use_database("plan.db", db.clone());
    let mut app = drive_accessible::<Plan>(STEP);
    let said = "2 added, 1 sold, 1 unpriced, no kiwi, fig:0:0:true;pear:1.5:2:false;";
    assert!(until(&mut app, said), "{:?}", app.published());
    // Closed, it is not there to read.
    let closed = "`plan.db` is not open: `open` it first";
    assert!(until(&mut app, closed), "{:?}", app.published());
    // The view's migration ran on the database put in place of its name.
    let version: Option<i64> = wait(db.query_one("PRAGMA user_version", params![])).unwrap();
    assert_eq!(version, Some(1));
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
fn the_documented_view_lists_and_adds_notes() {
    let db = wait(Database::in_memory(&[])).unwrap();
    viso_sqlite::dsl::use_database("notes.db", db.clone());
    let mut app = drive_accessible::<Documented>(STEP);
    app.step([], 6);
    assert!(app.click("Add"), "{:?}", app.published());
    assert!(until(&mut app, "Note 1"), "{:?}", app.published());
    assert!(app.click("Add"));
    assert!(until(&mut app, "Note 2"), "{:?}", app.published());
    let titles: Vec<String> =
        wait(db.query("SELECT title FROM note ORDER BY id", params![])).unwrap();
    assert_eq!(titles, ["Note 1", "Note 2"]);
}
