//! Asks the permission, shows a notification, replaces it, then withdraws
//! it, printing each answer: `cargo run --example notify`. With `status`
//! as its argument it only prints where the permission stands, asking no
//! one; with `actions` it shows an urgent notification with two actions
//! instead, and prints the responses that come within a minute.

use std::future::Future;
use std::pin::pin;
use std::sync::Arc;
use std::task::{Context, Poll, Wake, Waker};
use std::thread::{self, Thread};
use std::time::{Duration, Instant};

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
    match std::env::args().nth(1).as_deref() {
        Some("status") => return,
        Some("actions") => {
            actions(&notifier);
            return;
        }
        _ => {}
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

/// Show a notification with actions, and print what the user does with it.
fn actions(notifier: &Notifier) {
    let mut responses = notifier.responses();
    println!("request: {:?}", block_on(notifier.request_permission()));
    let call = Notification::new("call", "Ada", "Incoming call")
        .foreground_action("answer", "Answer")
        .action("decline", "Decline")
        .urgent(true);
    println!("notify: {:?}", block_on(notifier.notify(call)));
    let until = Instant::now() + Duration::from_secs(60);
    while Instant::now() < until {
        while let Some(response) = responses.try_next() {
            println!("response: {response:?}");
        }
        wait(Duration::from_millis(100));
    }
    notifier.withdraw("call");
    thread::sleep(Duration::from_secs(1));
    println!("withdrawn");
}

/// Wait a while, letting the main run loop run where the system tells
/// responses on it (Apple's systems).
#[cfg(target_vendor = "apple")]
fn wait(time: Duration) {
    use std::ffi::c_void;

    #[link(name = "CoreFoundation", kind = "framework")]
    unsafe extern "C" {
        static kCFRunLoopDefaultMode: *const c_void;
        fn CFRunLoopRunInMode(mode: *const c_void, seconds: f64, once: u8) -> i32;
    }
    // SAFETY: the default mode is an immutable constant; running the
    // current thread's run loop for a while has no other requirement.
    unsafe {
        CFRunLoopRunInMode(kCFRunLoopDefaultMode, time.as_secs_f64(), 0);
    }
}

#[cfg(not(target_vendor = "apple"))]
fn wait(time: Duration) {
    thread::sleep(time);
}
