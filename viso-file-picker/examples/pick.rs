//! A manual check on macOS: an open panel for text files, then a save panel
//! that writes a copy of the picked file. Both are asked for from a
//! background thread while the main thread runs the application.
//!
//! `cargo run -p viso-file-picker --example pick`

#[cfg(target_os = "macos")]
fn main() {
    use objc2::MainThreadMarker;
    use objc2_app_kit::{NSApplication, NSApplicationActivationPolicy};
    use viso_file_picker::FileDialog;

    let mtm = MainThreadMarker::new().expect("runs on the main thread");
    let app = NSApplication::sharedApplication(mtm);
    app.setActivationPolicy(NSApplicationActivationPolicy::Regular);
    #[allow(deprecated)]
    app.activateIgnoringOtherApps(true);

    std::thread::spawn(|| {
        let picked = block_on(
            FileDialog::new()
                .set_title("Pick a text file")
                .add_filter("Text", &["txt", "md"])
                .pick_file(),
        );
        println!(
            "picked: {:?}",
            picked
                .as_ref()
                .map(|f| (&f.name, f.path(), f.contents.len()))
        );
        if let Ok(file) = picked {
            let saved = block_on(
                FileDialog::new()
                    .set_file_name(format!("copy of {}", file.name))
                    .save_data(file.contents),
            );
            println!("saved: {saved:?}");
        }
        std::process::exit(0);
    });
    app.run();
}

#[cfg(not(target_os = "macos"))]
fn main() {
    eprintln!("this example shows the macOS panels");
}

/// Wait for `future` on this thread.
#[cfg(target_os = "macos")]
fn block_on<F: std::future::Future>(future: F) -> F::Output {
    use std::sync::Arc;
    use std::task::{Context, Poll, Wake, Waker};

    struct Unpark(std::thread::Thread);
    impl Wake for Unpark {
        fn wake(self: Arc<Self>) {
            self.0.unpark();
        }
    }
    let waker = Waker::from(Arc::new(Unpark(std::thread::current())));
    let mut cx = Context::from_waker(&waker);
    let mut future = std::pin::pin!(future);
    loop {
        match future.as_mut().poll(&mut cx) {
            Poll::Ready(output) => return output,
            Poll::Pending => std::thread::park(),
        }
    }
}
