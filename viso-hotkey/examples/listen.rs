//! Registers a hotkey and prints each press, whatever program has the
//! keyboard: `cargo run --example listen -- "Primary+Shift+K" 3` waits for
//! three presses of ⇧⌘K (Ctrl+Shift+K off Apple systems), then exits.

use std::future::Future;
use std::pin::pin;
use std::sync::Arc;
use std::task::{Context, Poll, Wake, Waker};
use std::thread::{self, Thread};

use viso_hotkey::{Hotkey, Hotkeys};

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
    let mut args = std::env::args().skip(1);
    let text = args.next().unwrap_or_else(|| "Primary+Shift+K".into());
    let count: usize = args.next().and_then(|n| n.parse().ok()).unwrap_or(1);
    let Some(hotkey) = Hotkey::parse(&text) else {
        eprintln!("not a hotkey: {text}");
        std::process::exit(2);
    };
    let hotkeys = Hotkeys::new();
    let mut presses = hotkeys.presses();
    let mut registering = hotkeys.register(hotkey, "The viso-hotkey example");
    // Carbon answers on the main thread, which is this one: at once.
    let id = match registering.try_take() {
        Some(answer) => answer,
        None => block_on(registering),
    };
    let id = match id {
        Ok(id) => id,
        Err(error) => {
            eprintln!("{hotkey} not registered: {error}");
            std::process::exit(1);
        }
    };
    println!("registered {hotkey}; press it {count} time(s)");
    let mut listen = move || {
        for n in 1..=count {
            let pressed = block_on(presses.next());
            println!("press {n} of {pressed:?} (registered {id:?})");
        }
        std::process::exit(0);
    };
    if cfg!(target_os = "macos") {
        // The presses come through the main thread's event loop.
        thread::spawn(listen);
        run_main_loop();
    } else {
        listen();
    }
}

#[cfg(target_os = "macos")]
fn run_main_loop() {
    #[link(name = "Carbon", kind = "framework")]
    unsafe extern "C" {
        fn RunApplicationEventLoop();
    }
    // SAFETY: on the main thread, which the event loop runs on until exit.
    unsafe { RunApplicationEventLoop() };
}

#[cfg(not(target_os = "macos"))]
fn run_main_loop() {}
