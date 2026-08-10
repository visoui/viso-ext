//! macOS: PDFKit's print operation for the document. With a key window the
//! print panel is a sheet on it, answered through a delegate when the sheet
//! closes; without one the panel runs app-modal and answers on return.

use std::cell::Cell;
use std::ffi::c_void;

use objc2::rc::Retained;
use objc2::runtime::{AnyObject, NSObject};
use objc2::{
    AnyThread, DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send, sel,
};
use objc2_app_kit::{NSApplication, NSPrintInfo, NSPrintOperation, NSPrintPanelOptions, NSWindow};
use objc2_foundation::{NSCopying, NSData, NSObjectProtocol, NSString};
use objc2_pdf_kit::{PDFDocument, PDFPrintScalingMode};
use viso_common::Completer;

use super::apple::on_main;
use crate::{PrintJob, ServiceError};

pub(crate) fn is_supported() -> bool {
    true
}

pub(crate) fn print(job: PrintJob, done: Completer<()>) {
    on_main(move |mtm| run(mtm, job, done));
}

fn run(mtm: MainThreadMarker, job: PrintJob, done: Completer<()>) {
    let info = NSPrintInfo::sharedPrintInfo().copy();
    let Some(operation) = operation(mtm, &job, &info) else {
        return done.complete(Err(ServiceError::Failed(
            "PDFKit could not read the document".into(),
        )));
    };
    let panel = operation.printPanel();
    panel.setOptions(
        panel.options()
            | NSPrintPanelOptions::ShowsCopies
            | NSPrintPanelOptions::ShowsPageRange
            | NSPrintPanelOptions::ShowsPaperSize
            | NSPrintPanelOptions::ShowsOrientation
            | NSPrintPanelOptions::ShowsPreview,
    );
    match sheet_window(mtm) {
        Some(window) => {
            let delegate = SheetDelegate::new(mtm, done);
            let delegate_object: &AnyObject = &delegate;
            let delegate_ptr: *const AnyObject = delegate_object;
            // The delegate's own reference, released by its callback.
            let context = Retained::into_raw(delegate).cast::<c_void>();
            // SAFETY: the delegate implements the selector with the
            // signature AppKit calls it with, and `context` is the
            // delegate's own reference, which the callback takes back.
            unsafe {
                operation.runOperationModalForWindow_delegate_didRunSelector_contextInfo(
                    &window,
                    Some(&*delegate_ptr),
                    Some(sel!(printOperationDidRun:success:contextInfo:)),
                    context,
                );
            }
        }
        None => {
            let printed = operation.runOperation();
            done.complete(if printed {
                Ok(())
            } else {
                Err(ServiceError::Cancelled)
            });
        }
    }
}

/// The window the panel attaches to as a sheet: the key window, else the
/// main one, unless it is hidden or already shows a sheet.
fn sheet_window(mtm: MainThreadMarker) -> Option<Retained<NSWindow>> {
    let app = NSApplication::sharedApplication(mtm);
    let window = app.keyWindow().or_else(|| app.mainWindow())?;
    (window.isVisible() && window.attachedSheet().is_none()).then_some(window)
}

/// PDFKit's print operation for the job's document under `info`, scaled
/// down to fit the paper and turned to match its orientation.
fn operation(
    mtm: MainThreadMarker,
    job: &PrintJob,
    info: &NSPrintInfo,
) -> Option<Retained<NSPrintOperation>> {
    let data = NSData::with_bytes(job.pdf());
    // SAFETY: `initWithData:` copies nothing it does not retain; `data`
    // is a live NSData.
    let document = unsafe { PDFDocument::initWithData(PDFDocument::alloc(), &data) }?;
    // SAFETY: a document with no pages prints nothing; asking is harmless.
    if unsafe { document.pageCount() } == 0 {
        return None;
    }
    // SAFETY: a live document and print info, on the main thread.
    let operation = unsafe {
        document.printOperationForPrintInfo_scalingMode_autoRotate(
            Some(info),
            PDFPrintScalingMode::PageScaleDownToFit,
            true,
            mtm,
        )
    }?;
    if let Some(title) = &job.title {
        operation.setJobTitle(Some(&NSString::from_str(title)));
    }
    Some(operation)
}

struct Ivars {
    done: Cell<Option<Completer<()>>>,
}

define_class!(
    // SAFETY: NSObject has no subclassing requirements; the ivars need no
    // more than their `Drop`, and the class is used on the main thread only.
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "VisoPrintSheetDelegate"]
    #[ivars = Ivars]
    struct SheetDelegate;

    // SAFETY: NSObject conforms to the protocol, which needs nothing more.
    unsafe impl NSObjectProtocol for SheetDelegate {}

    impl SheetDelegate {
        /// The print sheet closed: `success` when the job was printed.
        #[unsafe(method(printOperationDidRun:success:contextInfo:))]
        fn did_run(&self, _operation: &NSPrintOperation, success: bool, context: *mut c_void) {
            if let Some(done) = self.ivars().done.take() {
                done.complete(if success {
                    Ok(())
                } else {
                    Err(ServiceError::Cancelled)
                });
            }
            // SAFETY: `context` is the reference `run` gave up for this
            // callback, which AppKit calls once.
            if let Some(this) = unsafe { Retained::from_raw(context.cast::<Self>()) } {
                // Released once the run loop drains its pool, after this
                // method returned.
                let _ = Retained::autorelease_ptr(this);
            }
        }
    }
);

impl SheetDelegate {
    fn new(mtm: MainThreadMarker, done: Completer<()>) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(Ivars {
            done: Cell::new(Some(done)),
        });
        // SAFETY: `init` is NSObject's designated initializer.
        unsafe { msg_send![super(this), init] }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use objc2_app_kit::{NSPrintJobSavingURL, NSPrintSaveJob};
    use objc2_foundation::NSURL;

    /// Runs the print pipeline without panels, saving the job to a file
    /// instead of a printer, and reads the pages back.
    #[test]
    fn a_job_saved_to_a_file_keeps_its_pages() {
        // SAFETY: AppKit runs print operations without panels off the main
        // thread; nothing else in this test binary uses AppKit meanwhile.
        let mtm = unsafe { MainThreadMarker::new_unchecked() };
        let out = std::env::temp_dir().join(format!("viso-print-{}.pdf", std::process::id()));
        let _ = std::fs::remove_file(&out);

        let info = NSPrintInfo::sharedPrintInfo().copy();
        // SAFETY: immutable AppKit constants.
        let (disposition, key) = unsafe { (NSPrintSaveJob, NSPrintJobSavingURL) };
        info.setJobDisposition(disposition);
        let url = NSURL::fileURLWithPath(&NSString::from_str(out.to_str().unwrap()));
        // SAFETY: the saving URL key takes an NSURL.
        unsafe {
            info.dictionary()
                .setObject_forKey(&url, objc2::runtime::ProtocolObject::from_ref(key));
        }

        let job = PrintJob::new(crate::tests::sample_pdf()).title("viso-print test");
        let operation = operation(mtm, &job, &info).expect("PDFKit reads the sample");
        operation.setShowsPrintPanel(false);
        operation.setShowsProgressPanel(false);
        assert!(operation.runOperation());

        let saved = std::fs::read(&out).expect("the job was saved");
        assert!(saved.starts_with(b"%PDF-"));
        let data = NSData::with_bytes(&saved);
        // SAFETY: a live NSData.
        let document = unsafe { PDFDocument::initWithData(PDFDocument::alloc(), &data) }
            .expect("the saved job is a PDF");
        // SAFETY: a live document.
        assert_eq!(unsafe { document.pageCount() }, 2);
        println!("saved {} bytes to {}", saved.len(), out.display());
    }

    /// The sheet's delegate answers through the selector AppKit calls when
    /// the sheet closes, and gives up the reference it was handed.
    #[test]
    fn the_sheet_delegate_answers_once() {
        // SAFETY: as above; no window or panel is made.
        let mtm = unsafe { MainThreadMarker::new_unchecked() };
        let job = PrintJob::new(crate::tests::sample_pdf());
        let operation = operation(mtm, &job, &NSPrintInfo::sharedPrintInfo()).unwrap();
        for (success, answer) in [(true, Ok(())), (false, Err(ServiceError::Cancelled))] {
            let (done, mut reply) = viso_common::reply();
            let delegate = SheetDelegate::new(mtm, done);
            let held = delegate.clone();
            let context = Retained::into_raw(delegate).cast::<c_void>();
            objc2::rc::autoreleasepool(|_| {
                // SAFETY: the selector's own argument types, as AppKit
                // passes them; `context` is a reference the callback takes.
                let _: () = unsafe {
                    msg_send![
                        &*held,
                        printOperationDidRun: &*operation,
                        success: success,
                        contextInfo: context,
                    ]
                };
            });
            assert_eq!(reply.try_take(), Some(answer));
            assert_eq!(held.retainCount(), 1);
        }
    }

    /// A document PDFKit cannot read makes no operation.
    #[test]
    fn a_broken_document_makes_no_operation() {
        // SAFETY: as above; no panel is shown.
        let mtm = unsafe { MainThreadMarker::new_unchecked() };
        let job = PrintJob::new(b"%PDF-1.4\nnot really".to_vec());
        assert!(operation(mtm, &job, &NSPrintInfo::sharedPrintInfo()).is_none());
    }
}
