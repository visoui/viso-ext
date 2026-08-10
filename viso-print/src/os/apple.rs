//! What the macOS and iOS print dialogs share: the main thread.

use objc2::MainThreadMarker;

/// Run `show` on the main thread: at once when called there, else posted
/// to the main queue.
pub(super) fn on_main(show: impl FnOnce(MainThreadMarker) + Send + 'static) {
    match MainThreadMarker::new() {
        Some(mtm) => show(mtm),
        None => dispatch2::DispatchQueue::main().exec_async(move || {
            // SAFETY: the main queue runs its work on the main thread.
            show(unsafe { MainThreadMarker::new_unchecked() })
        }),
    }
}
