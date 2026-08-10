//! Asks the permission, shows a notification, replaces it, then withdraws
//! it, printing each answer: `cargo run --example notify`. With `status`
//! as its argument it only prints where the permission stands, asking no
//! one.

use std::future::Future;
use std::pin::pin;
use std::sync::Arc;
use std::task::{Context, Poll, Wake, Waker};
use std::thread::{self, Thread};
use std::time::Duration;

use viso_local_notification::{Notification, Notifier};

struct Unpark(Thread);

impl Wake for Unpark {
    fn wake(self: Arc<Self>) {
        self.0.unpark();
    }
}

/// Wait for `future` on this thread.
fn block_on<F: Future>(future: F) -> F::Output {
    let waker = Waker::from(Arc::new(Unpark(thread::current())));
    let mut cx = Context::from_waker(&waker);
    let mut future = pin!(future);
    loop {
        if let Poll::Ready(output) = future.as_mut().poll(&mut cx) {
            return output;
        }
        thread::park();
    }
}

fn main() {
    let notifier = Notifier::new("viso-local-notification");
    println!("permission: {:?}", block_on(notifier.permission()));
    if std::env::args().nth(1).as_deref() == Some("status") {
        return;
    }
    println!("request: {:?}", block_on(notifier.request_permission()));
    let first = Notification::new("demo", "Hello", "The first notification");
    println!("notify: {:?}", block_on(notifier.notify(first)));
    thread::sleep(Duration::from_secs(2));
    let second = Notification::new("demo", "Hello again", "It replaced the first");
    println!("replace: {:?}", block_on(notifier.notify(second)));
    thread::sleep(Duration::from_secs(2));
    notifier.withdraw("demo");
    // Give the withdrawal time to reach the system before exiting.
    thread::sleep(Duration::from_secs(1));
    println!("withdrawn");
}
