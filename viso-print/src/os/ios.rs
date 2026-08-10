//! iOS: `UIPrintInteractionController` with the document as its printing
//! item, presented full screen on iPhone and in a popover over the key
//! window on iPad. Its completion handler answers.

use std::cell::Cell;
use std::ptr::NonNull;
use std::rc::Rc;

use block2::RcBlock;
use objc2::MainThreadMarker;
use objc2::rc::Retained;
use objc2::runtime::Bool;
use objc2_foundation::{NSData, NSError, NSPoint, NSRect, NSSize, NSString};
use objc2_ui_kit::{
    UIApplication, UIDevice, UIPrintInfo, UIPrintInfoOutputType, UIPrintInteractionController,
    UIUserInterfaceIdiom, UIView, UIWindow,
};
use viso_common::Completer;

use super::apple::on_main;
use crate::{PrintJob, ServiceError};

pub(crate) fn is_supported() -> bool {
    match MainThreadMarker::new() {
        Some(mtm) => UIPrintInteractionController::isPrintingAvailable(mtm),
        None => dispatch2::run_on_main(UIPrintInteractionController::isPrintingAvailable),
    }
}

pub(crate) fn print(job: PrintJob, done: Completer<()>) {
    on_main(move |mtm| present(mtm, job, done));
}

fn present(mtm: MainThreadMarker, job: PrintJob, done: Completer<()>) {
    if !UIPrintInteractionController::isPrintingAvailable(mtm) {
        return done.complete(Err(ServiceError::Unsupported));
    }
    let data = NSData::with_bytes(job.pdf());
    if !UIPrintInteractionController::canPrintData(&data, mtm) {
        return done.complete(Err(ServiceError::Failed(
            "the document cannot be printed".into(),
        )));
    }
    let controller = UIPrintInteractionController::sharedPrintController(mtm);
    let info = UIPrintInfo::printInfo(mtm);
    info.setOutputType(UIPrintInfoOutputType::General);
    info.setJobName(&NSString::from_str(job.name()));
    controller.setPrintInfo(Some(&info));
    // SAFETY: an NSData is one of the printing item kinds the controller
    // takes.
    unsafe { controller.setPrintingItem(Some(&data)) };

    let done = Rc::new(Cell::new(Some(done)));
    let answer = done.clone();
    let handler = RcBlock::new(
        move |_controller: NonNull<UIPrintInteractionController>,
              completed: Bool,
              error: *mut NSError| {
            let Some(done) = answer.take() else { return };
            // SAFETY: UIKit passes a valid error or none.
            let error = unsafe { error.as_ref() };
            done.complete(match error {
                Some(error) => Err(ServiceError::Failed(
                    error.localizedDescription().to_string(),
                )),
                None if completed.as_bool() => Ok(()),
                None => Err(ServiceError::Cancelled),
            });
        },
    );
    let handler_ptr = RcBlock::as_ptr(&handler);

    let pad = UIDevice::currentDevice(mtm).userInterfaceIdiom() == UIUserInterfaceIdiom::Pad;
    let presented = match (pad, key_window(mtm)) {
        (true, Some(window)) => {
            let view: &UIView = &window;
            let bounds = view.bounds();
            let anchor = NSRect::new(
                NSPoint::new(bounds.size.width / 2.0, bounds.size.height / 2.0),
                NSSize::new(1.0, 1.0),
            );
            // SAFETY: the handler is a live block of the type UIKit calls,
            // which UIKit copies before this returns.
            unsafe {
                controller.presentFromRect_inView_animated_completionHandler(
                    anchor,
                    view,
                    true,
                    handler_ptr,
                )
            }
        }
        // SAFETY: as above.
        _ => unsafe { controller.presentAnimated_completionHandler(true, handler_ptr) },
    };
    if !presented && let Some(done) = done.take() {
        // UIKit refuses while another print dialog is up.
        done.complete(Err(ServiceError::Failed(
            "another print dialog is open".into(),
        )));
    }
}

/// The app's key window, else its first.
fn key_window(mtm: MainThreadMarker) -> Option<Retained<UIWindow>> {
    let application = UIApplication::sharedApplication(mtm);
    #[allow(deprecated)]
    if let Some(window) = application.keyWindow() {
        return Some(window);
    }
    #[allow(deprecated)]
    let windows = application.windows();
    windows
        .iter()
        .find(|window| window.isKeyWindow())
        .or_else(|| windows.iter().next())
}
