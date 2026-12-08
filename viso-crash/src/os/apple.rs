//! Apple systems: an Objective-C exception no one caught, written as it
//! happens, with a minidump of the moment where a monitor runs; on iOS,
//! the crashes and hangs MetricKit tells of at a later launch, with what
//! the run kept in its trail.

use std::ffi::c_void;
use std::path::PathBuf;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicPtr, Ordering};

use objc2_foundation::{NSException, NSGetUncaughtExceptionHandler, NSSetUncaughtExceptionHandler};

use crate::report::{CrashKind, Draft, new_id};

/// The folder the reports go in.
static DIR: OnceLock<PathBuf> = OnceLock::new();

/// The handler there was, which each exception is handed on to.
static PREVIOUS: AtomicPtr<c_void> = AtomicPtr::new(std::ptr::null_mut());

type Handler = unsafe extern "C-unwind" fn(*mut NSException);

/// Writes the reports of this run's exceptions, and on iOS of the crashes
/// and hangs MetricKit tells of, in `dir`; MetricKit's are sent to
/// `send_to` as they come.
pub(crate) fn install(dir: PathBuf, send_to: Option<String>) {
    if DIR.set(dir.clone()).is_err() {
        return;
    }
    PREVIOUS.store(NSGetUncaughtExceptionHandler(), Ordering::Release);
    let handler: Handler = uncaught;
    // SAFETY: a handler of the type Foundation calls it as.
    unsafe { NSSetUncaughtExceptionHandler(handler as *mut c_void) };
    #[cfg(target_os = "ios")]
    subscriber::subscribe(dir, send_to);
    #[cfg(not(target_os = "ios"))]
    let _ = send_to;
}

/// The exception no one caught, which ends the app once its handlers ran.
unsafe extern "C-unwind" fn uncaught(exception: *mut NSException) {
    // SAFETY: Foundation passes the exception, live for the call.
    if let (Some(dir), Some(exception)) = (DIR.get(), unsafe { exception.as_ref() }) {
        let name = exception.name().to_string();
        let message = match exception.reason() {
            Some(reason) => format!("{name}: {reason}"),
            None => name,
        };
        let symbols = exception.callStackSymbols();
        let backtrace: Vec<String> = symbols.iter().map(|s| s.to_string()).collect();
        let id = new_id();
        let minidump = crate::native_dump(&id);
        let draft = Draft {
            kind: Some(CrashKind::Exception),
            message,
            thread: std::thread::current().name().map(str::to_owned),
            backtrace: Some(backtrace.join("\n")),
            breadcrumbs: crate::breadcrumbs(),
            tags: crate::tags(),
            minidump,
            ..Draft::default()
        };
        let _ = draft.write(dir, &id);
        crate::ending::reported(dir);
    }
    let previous = PREVIOUS.load(Ordering::Acquire);
    if !previous.is_null() {
        // SAFETY: Foundation's handler before this one, of its type.
        let previous: Handler = unsafe { std::mem::transmute::<*mut c_void, Handler>(previous) };
        // SAFETY: as Foundation would have called it.
        unsafe { previous(exception) };
    }
}

#[cfg(target_os = "ios")]
mod subscriber {
    use std::path::{Path, PathBuf};

    use objc2::rc::Retained;
    use objc2::runtime::NSObjectProtocol;
    use objc2::{AllocAnyThread, DefinedClass, define_class, msg_send};
    use objc2_foundation::{NSArray, NSObject};
    use objc2_metric_kit::{MXDiagnosticPayload, MXMetricManager, MXMetricManagerSubscriber};

    use crate::metrickit::Diagnostic;
    use crate::report::{Attachment, CrashKind, Draft, Report, new_id};

    pub(super) struct Ivars {
        dir: PathBuf,
        send_to: Option<String>,
    }

    define_class!(
        // SAFETY: NSObject has no subclassing requirements; the ivars have
        // no `Drop` that runs Objective-C.
        #[unsafe(super(NSObject))]
        #[name = "VisoCrashMetricSubscriber"]
        #[ivars = Ivars]
        struct Subscriber;

        // SAFETY: NSObject conforms to the protocol.
        unsafe impl NSObjectProtocol for Subscriber {}

        // SAFETY: the method has the protocol's signature.
        unsafe impl MXMetricManagerSubscriber for Subscriber {
            #[unsafe(method(didReceiveDiagnosticPayloads:))]
            fn did_receive_diagnostic_payloads(&self, payloads: &NSArray<MXDiagnosticPayload>) {
                let ivars = self.ivars();
                let mut written = Vec::new();
                for payload in payloads.iter() {
                    // SAFETY: plain getters of a payload MetricKit made.
                    let (json, begin) = unsafe {
                        (
                            payload.JSONRepresentation().to_vec(),
                            payload.timeStampBegin().timeIntervalSince1970(),
                        )
                    };
                    let time = (begin > 0.0).then_some(begin as u64);
                    for diagnostic in crate::metrickit::read(&json) {
                        written.extend(write(&ivars.dir, diagnostic, time));
                    }
                }
                if let Some(url) = &ivars.send_to {
                    crate::send_in_background(written, url.clone());
                }
            }
        }
    );

    /// Has MetricKit tell of the crashes and hangs it recorded.
    pub(super) fn subscribe(dir: PathBuf, send_to: Option<String>) {
        let subscriber = Subscriber::alloc().set_ivars(Ivars { dir, send_to });
        // SAFETY: `init` is NSObject's designated initializer.
        let subscriber: Retained<Subscriber> = unsafe { msg_send![super(subscriber), init] };
        // SAFETY: the manager keeps the subscriber, which lives for the
        // process: it is never released.
        unsafe {
            MXMetricManager::sharedManager()
                .addSubscriber(objc2::runtime::ProtocolObject::from_ref(&*subscriber));
        }
        std::mem::forget(subscriber);
    }

    /// Writes the report of `diagnostic`, unless a report of this app's
    /// told of the same end.
    fn write(dir: &Path, diagnostic: Diagnostic, time: Option<u64>) -> Option<Report> {
        let ended = diagnostic.kind != CrashKind::Hang
            && match diagnostic.pid {
                Some(pid) => crate::ending::was_reported(dir, pid, None),
                // Before iOS 17 a diagnostic names no process: an abort is
                // taken for the end of the last report's run.
                None => diagnostic.signal == Some(libc::SIGABRT) && crate::ending::take_latest(dir),
            };
        if ended {
            return None;
        }
        let kept = match diagnostic.pid {
            Some(pid) => crate::trail::of(dir, pid),
            None => crate::trail::latest(dir),
        }
        .unwrap_or_default();
        let id = new_id();
        let draft = Draft {
            kind: Some(diagnostic.kind),
            message: diagnostic.message,
            backtrace: Some(diagnostic.backtrace),
            breadcrumbs: kept.lines,
            tags: kept.tags,
            attachment: Some(Attachment {
                extension: "metrickit.json",
                bytes: diagnostic.json,
            }),
            time,
            version: diagnostic
                .version
                .or((!kept.version.is_empty()).then_some(kept.version)),
            ..Draft::default()
        };
        let path = draft.write(dir, &id).ok()?;
        Report::read(&path)
    }
}
