//! The web: `navigator.share`, the browser's own share sheet.
//!
//! Browsers show the sheet only while the page has transient user
//! activation, so a share belongs in the handler of the click or key that
//! asked for it. A browser without `navigator.share` (most desktop Firefox)
//! answers `Unsupported`. Files are paths or URIs the page cannot read
//! synchronously, so they are `UnsupportedItem`.

use js_sys::Reflect;
use wasm_bindgen::JsValue;
use wasm_bindgen::closure::Closure;
use web_sys::ShareData;

use crate::{Error, Result, ShareItem, ShareOptions};

pub(crate) fn share(options: ShareOptions) -> Result<()> {
    let navigator = web_sys::window().ok_or(Error::Unsupported)?.navigator();
    if !has(&navigator, "share") {
        return Err(Error::Unsupported);
    }
    let data = ShareData::new();
    if let Some(title) = options.title.as_deref().or(options.subject.as_deref()) {
        data.set_title(title);
    }
    let mut text = String::new();
    let mut url = None;
    for item in &options.items {
        let line = match item {
            ShareItem::File(_) => return Err(Error::UnsupportedItem),
            // One URL goes in the URL field; any more ride in the text.
            ShareItem::Url(link) if url.is_none() => {
                url = Some(link.as_str());
                continue;
            }
            ShareItem::Text(line) | ShareItem::Url(line) => line,
        };
        if !text.is_empty() {
            text.push('\n');
        }
        text.push_str(line);
    }
    if !text.is_empty() {
        data.set_text(&text);
    }
    if let Some(url) = url {
        data.set_url(url);
    }
    if has(&navigator, "canShare") && !navigator.can_share_with_data(&data) {
        return Err(Error::UnsupportedItem);
    }
    // The promise settles when the user picks a target or dismisses the
    // sheet; a dismissal rejects it, which is not an error to report.
    let shared = navigator.share_with_data(&data);
    IGNORE.with(|ignore| {
        let _ = shared.catch(ignore);
    });
    Ok(())
}

/// Whether `object` has a property `name`; a missing API is not called.
fn has(object: &JsValue, name: &str) -> bool {
    Reflect::has(object, &JsValue::from_str(name)).unwrap_or(false)
}

thread_local! {
    /// One rejection handler that ignores its reason, made once per thread.
    static IGNORE: Closure<dyn FnMut(JsValue)> = Closure::new(|_| {});
}
