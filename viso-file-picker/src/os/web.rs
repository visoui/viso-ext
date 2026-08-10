//! The web: a file `<input>` to open, a download link to save.
//!
//! Browsers show the file chooser only while the page has transient user
//! activation, so a pick belongs in the handler of the click or key that
//! asked for it. A chooser dismissed in a browser without the input's
//! `cancel` event never answers.

use std::cell::RefCell;
use std::rc::Rc;

use js_sys::{Array, Uint8Array};
use wasm_bindgen::closure::Closure;
use wasm_bindgen::{JsCast, JsValue};
use wasm_bindgen_futures::{JsFuture, spawn_local};
use web_sys::{
    Blob, BlobPropertyBag, Document, DomException, Event, EventTarget, FileList, HtmlAnchorElement,
    HtmlInputElement, Url,
};

use crate::{Done, FileDialog, FileLocation, MediaKind, PickedFile, ServiceError, ServiceResult};

/// How long a download's object URL outlives the click that starts it.
const DOWNLOAD_URL_MS: i32 = 60_000;

pub(crate) fn open(dialog: FileDialog, multiple: bool, done: Done<Vec<PickedFile>>) {
    let accept = dialog.accept().map(|accept| {
        let mut patterns: Vec<String> = accept.extensions.iter().map(|e| format!(".{e}")).collect();
        patterns.extend(accept.mime_type.map(str::to_owned));
        patterns.join(",")
    });
    choose(accept.as_deref(), multiple, done);
}

pub(crate) fn pick_media(dialog: FileDialog, kind: MediaKind, done: Done<Vec<PickedFile>>) {
    if !dialog.filters.is_empty() || dialog.mime_type.is_some() {
        return open(dialog, false, done);
    }
    let accept = match kind {
        MediaKind::Image => "image/*",
        MediaKind::Video => "video/*",
        MediaKind::ImageOrVideo => "image/*,video/*",
    };
    choose(Some(accept), false, done);
}

pub(crate) fn save(dialog: FileDialog, contents: Vec<u8>, done: Done<Option<FileLocation>>) {
    let name = dialog.suggested_name().unwrap_or("download");
    let mime = dialog
        .mime_type
        .as_deref()
        .unwrap_or("application/octet-stream");
    done(download(name, mime, &contents).map(|()| None));
}

/// Show a file chooser that accepts `accept` (any file when `None`); `done`
/// answers with the files read in full.
fn choose(accept: Option<&str>, multiple: bool, done: Done<Vec<PickedFile>>) {
    let input = match chooser(accept, multiple) {
        Ok(input) => input,
        Err(error) => return done(Err(error)),
    };
    let picked = input.clone();
    // `done` waits in a shared cell so it can still answer if listening fails.
    let waiting = Rc::new(RefCell::new(Some(done)));
    let answer = waiting.clone();
    let listened = first_of(&input, &["change", "cancel"], move |event| {
        picked.remove();
        let Some(done) = answer.borrow_mut().take() else {
            return;
        };
        let files = picked.files().filter(|files| files.length() > 0);
        match files {
            Some(files) if event.type_() == "change" => {
                spawn_local(async move { done(read(files).await) });
            }
            _ => done(Err(ServiceError::Cancelled)),
        }
    });
    match listened {
        Ok(()) => input.click(),
        Err(error) => {
            input.remove();
            if let Some(done) = waiting.borrow_mut().take() {
                done(Err(failure(error)));
            }
        }
    }
}

/// A hidden file input in the page: some browsers deliver `change` only to
/// an input in the document.
fn chooser(accept: Option<&str>, multiple: bool) -> ServiceResult<HtmlInputElement> {
    let document = document()?;
    let input: HtmlInputElement = document
        .create_element("input")
        .map_err(failure)?
        .unchecked_into();
    input.set_type("file");
    input.set_multiple(multiple);
    if let Some(accept) = accept {
        input.set_accept(accept);
    }
    input.set_hidden(true);
    let body = document
        .body()
        .ok_or_else(|| ServiceError::Failed("the page has no body".to_owned()))?;
    body.append_child(&input).map_err(failure)?;
    Ok(input)
}

async fn read(files: FileList) -> ServiceResult<Vec<PickedFile>> {
    let mut picked = Vec::with_capacity(files.length() as usize);
    for index in 0..files.length() {
        let Some(file) = files.item(index) else {
            continue;
        };
        let buffer = JsFuture::from(file.array_buffer()).await.map_err(failure)?;
        picked.push(PickedFile {
            name: file.name(),
            location: None,
            contents: Uint8Array::new(&buffer).to_vec(),
        });
    }
    Ok(picked)
}

/// Have the browser download `contents` as `name`.
fn download(name: &str, mime: &str, contents: &[u8]) -> ServiceResult<()> {
    let document = document()?;
    let parts = Array::of1(&Uint8Array::from(contents));
    let properties = BlobPropertyBag::new();
    properties.set_type(mime);
    let blob =
        Blob::new_with_u8_array_sequence_and_options(&parts, &properties).map_err(failure)?;
    let url = Url::create_object_url_with_blob(&blob).map_err(failure)?;
    let link: HtmlAnchorElement = document
        .create_element("a")
        .map_err(failure)?
        .unchecked_into();
    link.set_href(&url);
    link.set_download(name);
    link.click();
    // The browser fetches the URL after the click returns.
    let revoke = Closure::once_into_js(move || {
        let _ = Url::revoke_object_url(&url);
    });
    window()?
        .set_timeout_with_callback_and_timeout_and_arguments_0(
            revoke.unchecked_ref(),
            DOWNLOAD_URL_MS,
        )
        .map_err(failure)?;
    Ok(())
}

/// Run `run` on the first of `events` to reach `target`, then stop
/// listening.
fn first_of(
    target: &EventTarget,
    events: &'static [&'static str],
    run: impl FnOnce(Event) + 'static,
) -> Result<(), JsValue> {
    type Listener = Closure<dyn FnMut(Event)>;
    struct Once {
        run: Option<Box<dyn FnOnce(Event)>>,
        listener: Option<Listener>,
    }
    let state = Rc::new(RefCell::new(Once {
        run: Some(Box::new(run)),
        listener: None,
    }));
    let owner = target.clone();
    let inner = state.clone();
    let listener = Listener::new(move |event: Event| {
        let (run, listener) = {
            let mut state = inner.borrow_mut();
            (state.run.take(), state.listener.take())
        };
        if let Some(listener) = &listener {
            for name in events {
                let _ = owner
                    .remove_event_listener_with_callback(name, listener.as_ref().unchecked_ref());
            }
        }
        // A closure must not be freed while it runs; free it afterwards.
        spawn_local(async move { drop(listener) });
        if let Some(run) = run {
            run(event);
        }
    });
    for name in events {
        target.add_event_listener_with_callback(name, listener.as_ref().unchecked_ref())?;
    }
    state.borrow_mut().listener = Some(listener);
    Ok(())
}

fn window() -> ServiceResult<web_sys::Window> {
    web_sys::window().ok_or(ServiceError::Unsupported)
}

fn document() -> ServiceResult<Document> {
    window()?.document().ok_or(ServiceError::Unsupported)
}

/// The service error a rejected browser call stands for.
fn failure(error: JsValue) -> ServiceError {
    if let Some(exception) = error.dyn_ref::<DomException>() {
        return match exception.name().as_str() {
            "AbortError" => ServiceError::Cancelled,
            "NotAllowedError" | "SecurityError" => ServiceError::Denied,
            "NotSupportedError" => ServiceError::Unsupported,
            _ => ServiceError::Failed(exception.message()),
        };
    }
    if let Some(error) = error.dyn_ref::<js_sys::Error>() {
        return ServiceError::Failed(error.message().into());
    }
    ServiceError::Failed(error.as_string().unwrap_or_else(|| format!("{error:?}")))
}
