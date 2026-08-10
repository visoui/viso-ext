//! The web: the document as a `Blob` shown in a hidden frame, whose
//! window the browser is asked to print once it loaded. Browsers do not
//! tell whether the user printed, so the answer comes once the print
//! dialog was asked for. The frame and its object URL go once the frame's
//! window reports `afterprint`, else with the next job: removing them
//! while the dialog is up would empty it.

use std::cell::RefCell;
use std::rc::Rc;

use js_sys::{Array, Function, Reflect, Uint8Array};
use wasm_bindgen::closure::Closure;
use wasm_bindgen::{JsCast, JsValue};
use web_sys::{AddEventListenerOptions, Blob, BlobPropertyBag, HtmlIFrameElement, Url};

use crate::{PrintJob, ServiceError, ServiceResult};
use viso_common::Completer;

/// The marker the frame carries, for pages and tests that look for it.
const FRAME_ATTRIBUTE: &str = "data-viso-print";

thread_local! {
    /// The last job's frame and object URL, removed when the next starts.
    static LAST: RefCell<Option<(HtmlIFrameElement, String)>> = const { RefCell::new(None) };
}

pub(crate) fn is_supported() -> bool {
    web_sys::window().is_some_and(|window| window.document().is_some())
}

pub(crate) fn print(job: PrintJob, done: Completer<()>) {
    let done = Rc::new(RefCell::new(Some(done)));
    if let Err(error) = show(&job, done.clone())
        && let Some(done) = done.borrow_mut().take()
    {
        done.complete(Err(error));
    }
}

/// Shows the document in a new hidden frame, which prints once loaded and
/// answers `done` then.
fn show(job: &PrintJob, done: Rc<RefCell<Option<Completer<()>>>>) -> ServiceResult<()> {
    let document = web_sys::window()
        .and_then(|w| w.document())
        .ok_or(ServiceError::Unsupported)?;
    let body = document.body().ok_or(ServiceError::Unsupported)?;
    clear_last();

    let frame: HtmlIFrameElement = document
        .create_element("iframe")
        .map_err(|e| js_failure(&e))?
        .dyn_into()
        .map_err(|_| ServiceError::Unsupported)?;
    let _ = frame.set_attribute(FRAME_ATTRIBUTE, "");
    frame.set_title(job.name());
    // Out of sight, but laid out: browsers do not load a PDF viewer into a
    // frame that is not rendered.
    let style = frame.style();
    for (name, value) in [
        ("position", "fixed"),
        ("right", "0"),
        ("bottom", "0"),
        ("width", "1px"),
        ("height", "1px"),
        ("border", "0"),
        ("opacity", "0"),
        ("pointer-events", "none"),
    ] {
        let _ = style.set_property(name, value);
    }

    let url = object_url(job.pdf()).map_err(|e| js_failure(&e))?;
    let loaded = frame.clone();
    let onload = Closure::once_into_js(move || {
        if let Some(done) = done.borrow_mut().take() {
            done.complete(print_frame(&loaded));
        }
    });
    frame.set_onload(Some(onload.unchecked_ref()));
    frame.set_src(&url);
    LAST.with(|last| *last.borrow_mut() = Some((frame.clone(), url)));
    body.append_child(&frame).map_err(|e| js_failure(&e))?;
    Ok(())
}

/// Asks the browser to print the frame's window.
fn print_frame(frame: &HtmlIFrameElement) -> ServiceResult<()> {
    let window = frame
        .content_window()
        .ok_or_else(|| ServiceError::Failed("the frame has no window".into()))?;
    let print = Reflect::get(&window, &JsValue::from_str("print"))
        .ok()
        .and_then(|print| print.dyn_into::<Function>().ok())
        .ok_or(ServiceError::Unsupported)?;
    // Gone once the browser is done printing, where it says so; else with
    // the next job.
    let printed = frame.clone();
    let cleanup = Closure::once_into_js(move || {
        let last = LAST.with(|last| last.borrow().as_ref().map(|(f, _)| f == &printed));
        if last == Some(true) {
            clear_last();
        }
    });
    let options = AddEventListenerOptions::new();
    options.set_once(true);
    let _ = window.add_event_listener_with_callback_and_add_event_listener_options(
        "afterprint",
        cleanup.unchecked_ref(),
        &options,
    );
    window.focus().ok();
    print
        .call0(&window)
        .map(|_| ())
        .map_err(|error| js_failure(&error))
}

/// An object URL for the document as an `application/pdf` blob.
fn object_url(pdf: &[u8]) -> Result<String, JsValue> {
    let bytes = Uint8Array::from(pdf);
    let parts = Array::of1(&bytes);
    let options = BlobPropertyBag::new();
    options.set_type("application/pdf");
    let blob = Blob::new_with_u8_array_sequence_and_options(&parts, &options)?;
    Url::create_object_url_with_blob(&blob)
}

/// Removes the last job's frame and frees its URL.
fn clear_last() {
    if let Some((frame, url)) = LAST.with(|last| last.borrow_mut().take()) {
        frame.remove();
        let _ = Url::revoke_object_url(&url);
    }
}

fn js_failure(error: &JsValue) -> ServiceError {
    let message = Reflect::get(error, &JsValue::from_str("message"))
        .ok()
        .and_then(|m| m.as_string())
        .or_else(|| error.as_string())
        .unwrap_or_else(|| "the browser refused".into());
    ServiceError::Failed(message)
}
