//! Prints a PDF document through the system's print dialog:
//! `cargo run -p viso-print --example print [file.pdf]`. Without a file it
//! prints a generated one-page document. On macOS, `--window` opens a
//! window first, so the dialog is a sheet on it rather than app-modal.

use std::future::Future;
use std::sync::Arc;
use std::task::{Context, Poll, Wake, Waker};

use viso_print::PrintJob;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let window = args.iter().any(|a| a == "--window");
    let pdf = match args.iter().find(|a| !a.starts_with("--")) {
        Some(path) => std::fs::read(path).expect("could not read the PDF"),
        None => one_page_pdf("Printed by viso-print"),
    };
    println!("supported: {}", viso_print::is_supported());
    let job = PrintJob::new(pdf).title("viso-print example");
    run(window, move || {
        println!("showing the print dialog");
        let answer = block_on(job.print());
        println!("answer: {answer:?}");
        std::process::exit(0);
    });
}

/// Runs `work` on a thread of its own while the main thread runs the
/// application, on macOS; elsewhere on this thread.
#[cfg(target_os = "macos")]
fn run(window: bool, work: impl FnOnce() + Send + 'static) {
    use objc2::MainThreadMarker;
    use objc2_app_kit::{
        NSApplication, NSApplicationActivationPolicy, NSBackingStoreType, NSWindow,
        NSWindowStyleMask,
    };
    use objc2_foundation::{NSPoint, NSRect, NSSize, NSString};

    let mtm = MainThreadMarker::new().expect("runs on the main thread");
    let app = NSApplication::sharedApplication(mtm);
    app.setActivationPolicy(NSApplicationActivationPolicy::Regular);
    #[allow(deprecated)]
    app.activateIgnoringOtherApps(true);
    let _window = window.then(|| {
        // SAFETY: a plain titled window, kept alive until the process exits.
        let window = unsafe {
            NSWindow::initWithContentRect_styleMask_backing_defer(
                mtm.alloc(),
                NSRect::new(NSPoint::new(200.0, 200.0), NSSize::new(480.0, 320.0)),
                NSWindowStyleMask::Titled | NSWindowStyleMask::Closable,
                NSBackingStoreType::Buffered,
                false,
            )
        };
        // SAFETY: the window is retained by `_window` while the app runs.
        unsafe { window.setReleasedWhenClosed(false) };
        window.setTitle(&NSString::from_str("viso-print"));
        window.makeKeyAndOrderFront(None);
        window
    });
    std::thread::spawn(work);
    app.run();
}

#[cfg(not(target_os = "macos"))]
fn run(_window: bool, work: impl FnOnce() + Send + 'static) {
    work();
}

/// Wait for `future` on this thread.
fn block_on<F: Future>(future: F) -> F::Output {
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

/// A one-page A4 PDF document showing `text`.
fn one_page_pdf(text: &str) -> Vec<u8> {
    let content = format!("BT /F1 28 Tf 72 720 Td ({text}) Tj ET");
    let objects = [
        "<< /Type /Catalog /Pages 2 0 R >>".to_owned(),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_owned(),
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 595 842] /Contents 4 0 R \
         /Resources << /Font << /F1 5 0 R >> >> >>"
            .to_owned(),
        format!(
            "<< /Length {} >>\nstream\n{content}\nendstream",
            content.len()
        ),
        "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_owned(),
    ];
    let mut pdf = b"%PDF-1.4\n".to_vec();
    let mut offsets = Vec::new();
    for (index, object) in objects.iter().enumerate() {
        offsets.push(pdf.len());
        pdf.extend_from_slice(format!("{} 0 obj\n{object}\nendobj\n", index + 1).as_bytes());
    }
    let xref = pdf.len();
    pdf.extend_from_slice(
        format!("xref\n0 {}\n0000000000 65535 f \n", objects.len() + 1).as_bytes(),
    );
    for offset in offsets {
        pdf.extend_from_slice(format!("{offset:010} 00000 n \n").as_bytes());
    }
    pdf.extend_from_slice(
        format!(
            "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n",
            objects.len() + 1
        )
        .as_bytes(),
    );
    pdf
}
