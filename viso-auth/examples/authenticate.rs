//! Prints what the device can verify the user with, then shows the prompt
//! and prints its answer: `cargo run --example authenticate`. With
//! `status` it only prints the availability; with `cancel` it takes the
//! prompt away after three seconds; with `biometrics` it offers no
//! passcode.

use std::future::Future;
use std::pin::pin;
use std::sync::Arc;
use std::task::{Context, Poll, Wake, Waker};
use std::thread::{self, Thread};
use std::time::{Duration, Instant};

use viso_auth::{Authenticator, Prompt};

struct Unpark(Thread);

impl Wake for Unpark {
    fn wake(self: Arc<Self>) {
        self.0.unpark();
    }
}

/// Wait for `future` on this thread, running `tick` while it is pending.
fn block_on<F: Future>(future: F, mut tick: impl FnMut()) -> F::Output {
    let waker = Waker::from(Arc::new(Unpark(thread::current())));
    let mut cx = Context::from_waker(&waker);
    let mut future = pin!(future);
    loop {
        if let Poll::Ready(output) = future.as_mut().poll(&mut cx) {
            return output;
        }
        tick();
        thread::park_timeout(Duration::from_millis(100));
    }
}

fn main() {
    let mode = std::env::args().nth(1).unwrap_or_default();
    let auth = Authenticator::new();
    println!("availability: {:?}", block_on(auth.availability(), || ()));
    if mode == "status" {
        return;
    }
    let prompt = Prompt::new("verify the viso-auth example");
    let prompt = if mode == "biometrics" {
        prompt.biometrics_only()
    } else {
        prompt
    };
    let started = Instant::now();
    let mut cancelled = false;
    let answer = block_on(auth.authenticate(prompt), || {
        if mode == "cancel" && !cancelled && started.elapsed() > Duration::from_secs(3) {
            cancelled = true;
            auth.cancel();
        }
    });
    println!("authenticate: {answer:?} after {:?}", started.elapsed());
}
