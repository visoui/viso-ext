//! What the macOS and iOS dialogs share: the main thread, and the content
//! types a dialog accepts.

use objc2::rc::Retained;
use objc2::{MainThreadMarker, Message};
use objc2_foundation::{NSArray, NSString};
use objc2_uniform_type_identifiers::{UTType, UTTypeAudio, UTTypeImage, UTTypeMovie, UTTypeText};

use crate::FileDialog;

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

/// The content types `dialog` accepts; empty when it admits any file.
pub(super) fn content_types(dialog: &FileDialog) -> Retained<NSArray<UTType>> {
    let Some(accept) = dialog.accept() else {
        return NSArray::new();
    };
    let mut types: Vec<Retained<UTType>> = accept
        .extensions
        .iter()
        .filter_map(|e| UTType::typeWithFilenameExtension(&NSString::from_str(e)))
        .collect();
    if let Some(mime) = accept.mime_type {
        types.extend(mime_content_type(mime));
    }
    NSArray::from_retained_slice(&types)
}

/// The content type a MIME type names, wildcards for the top-level kinds
/// included.
fn mime_content_type(mime: &str) -> Option<Retained<UTType>> {
    // SAFETY: immutable framework constants.
    let wildcard = unsafe {
        match mime {
            "image/*" => Some(UTTypeImage),
            "video/*" => Some(UTTypeMovie),
            "audio/*" => Some(UTTypeAudio),
            "text/*" => Some(UTTypeText),
            _ => None,
        }
    };
    match wildcard {
        Some(ty) => Some(ty.retain()),
        None => UTType::typeWithMIMEType(&NSString::from_str(mime)),
    }
}
