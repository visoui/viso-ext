//! A Rust panic: its message, place, thread and backtrace written as a
//! report as it happens, with a minidump of the thread where a monitor
//! runs, before the panic goes on as it would have.

use std::cell::Cell;
use std::path::PathBuf;

use crate::report::{CrashKind, Draft, new_id};

thread_local! {
    /// Whether this thread is writing a panic's report: a panic while it
    /// does is left to the hook before.
    static WRITING: Cell<bool> = const { Cell::new(false) };
}

/// Puts the report writer before the panic hook there is.
pub(crate) fn install(dir: PathBuf) {
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        if !WRITING.with(|w| w.replace(true)) {
            let payload = info.payload();
            let message = payload
                .downcast_ref::<&str>()
                .map(|s| (*s).to_owned())
                .or_else(|| payload.downcast_ref::<String>().cloned())
                .unwrap_or_else(|| "Box<dyn Any>".to_owned());
            let id = new_id();
            let minidump = crate::native_dump_for_panic(&id);
            let draft = Draft {
                kind: Some(CrashKind::Panic),
                message,
                location: info
                    .location()
                    .map(|l| format!("{}:{}:{}", l.file(), l.line(), l.column())),
                thread: std::thread::current().name().map(str::to_owned),
                backtrace: Some(std::backtrace::Backtrace::force_capture().to_string()),
                breadcrumbs: crate::breadcrumbs(),
                tags: crate::tags(),
                minidump,
            };
            let _ = draft.write(&dir, &id);
            WRITING.with(|w| w.set(false));
        }
        previous(info);
    }));
}
