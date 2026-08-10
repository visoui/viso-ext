//! Linux and the BSDs: the XDG desktop portal's FileChooser, which the
//! desktop (GNOME, KDE, …) answers with its own dialog, sandboxed apps
//! included. Each dialog waits on a thread and a session-bus connection of
//! its own; without a session bus or a portal, dialogs are unsupported.

mod file_uri;
mod user_dirs;

use std::collections::HashMap;
use std::fmt::Display;
use std::os::unix::ffi::OsStrExt;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};

use zbus::blocking::{Connection, MessageIterator};
use zbus::message::Type;
use zbus::zvariant::{OwnedObjectPath, OwnedValue, Value};
use zbus::{Error, MatchRule};

use super::read_paths;
use crate::{Done, FileDialog, FileLocation, MediaKind, PickedFile, ServiceError, ServiceResult};

const DESKTOP: &str = "org.freedesktop.portal.Desktop";
const DESKTOP_PATH: &str = "/org/freedesktop/portal/desktop";
const FILE_CHOOSER: &str = "org.freedesktop.portal.FileChooser";
const REQUEST: &str = "org.freedesktop.portal.Request";

pub(crate) fn open(dialog: FileDialog, multiple: bool, done: Done<Vec<PickedFile>>) {
    detached(done, move |connection| {
        let mut settings = settings(&dialog);
        settings.insert("multiple", Value::from(multiple));
        let chosen = request(connection, "OpenFile", &dialog, settings)?;
        let paths = uris(chosen)?
            .iter()
            .map(|uri| local_path(uri))
            .collect::<ServiceResult<Vec<PathBuf>>>()?;
        read_paths(paths, true)
    });
}

pub(crate) fn pick_media(dialog: FileDialog, kind: MediaKind, done: Done<Vec<PickedFile>>) {
    open(dialog.for_media(kind), false, done);
}

pub(crate) fn save(dialog: FileDialog, contents: Vec<u8>, done: Done<Option<FileLocation>>) {
    detached(done, move |connection| {
        let mut settings = settings(&dialog);
        if let Some(name) = dialog.suggested_name() {
            settings.insert("current_name", Value::from(name.to_owned()));
        }
        let chosen = request(connection, "SaveFile", &dialog, settings)?;
        let Some(uri) = uris(chosen)?.into_iter().next() else {
            return Err(ServiceError::Cancelled);
        };
        let path = local_path(&uri)?;
        std::fs::write(&path, contents).map_err(failed)?;
        Ok(Some(FileLocation::Path(path)))
    });
}

/// What both dialogs take: the filters and the starting folder.
fn settings(dialog: &FileDialog) -> HashMap<&'static str, Value<'static>> {
    let mut settings = HashMap::new();
    // Each filter as the portal takes them, `a(sa(us))`: patterns are
    // globs (0) or MIME types (1).
    let mut filters: Vec<(String, Vec<(u32, String)>)> = dialog
        .filters
        .iter()
        .map(|filter| {
            let patterns = if filter.extensions.is_empty() {
                vec![(0, "*".to_owned())]
            } else {
                filter
                    .extensions
                    .iter()
                    .map(|ext| (0, format!("*.{ext}")))
                    .collect()
            };
            (filter.name.clone(), patterns)
        })
        .collect();
    if let Some(mime) = &dialog.mime_type {
        filters.push((mime.clone(), vec![(1, mime.clone())]));
    }
    if !filters.is_empty() {
        settings.insert("filters", Value::from(filters));
    }
    let folder = dialog
        .directory
        .clone()
        .or_else(|| dialog.start_location.and_then(user_dirs::folder));
    if let Some(folder) = folder {
        // A NUL-terminated byte string, `ay`.
        let mut bytes = folder.as_os_str().as_bytes().to_vec();
        bytes.push(0);
        settings.insert("current_folder", Value::from(bytes));
    }
    settings
}

/// Make a portal request and wait for its `Response`: the results when the
/// user chose, `Cancelled` when they dismissed the dialog.
fn request(
    connection: &Connection,
    method: &str,
    dialog: &FileDialog,
    mut settings: HashMap<&'static str, Value<'_>>,
) -> ServiceResult<HashMap<String, OwnedValue>> {
    static NEXT: AtomicU32 = AtomicU32::new(0);
    let token = format!(
        "viso_{}_{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    );
    let sender = connection
        .unique_name()
        .ok_or_else(|| failed("the bus connection has no name"))?
        .trim_start_matches(':')
        .replace('.', "_");
    // The portal names the request object after the sender and the token;
    // subscribing before the call means its answer cannot be missed.
    let expected = format!("{DESKTOP_PATH}/request/{sender}/{token}");
    let mut responses = signals(connection, &expected)?;
    settings.insert("handle_token", Value::from(token));
    settings.insert("modal", Value::from(true));
    let title = dialog.title.as_deref().unwrap_or_default();
    let handle: OwnedObjectPath = connection
        .call_method(
            Some(DESKTOP),
            DESKTOP_PATH,
            Some(FILE_CHOOSER),
            method,
            &("", title, settings),
        )
        .map_err(failure)?
        .body()
        .deserialize()
        .map_err(failure)?;
    if handle.as_str() != expected {
        // A portal older than the naming scheme picked its own path.
        responses = signals(connection, handle.as_str())?;
    }
    let message = responses
        .next()
        .ok_or(ServiceError::Cancelled)?
        .map_err(failure)?;
    let (code, results): (u32, HashMap<String, OwnedValue>) =
        message.body().deserialize().map_err(failure)?;
    match code {
        0 => Ok(results),
        1 => Err(ServiceError::Cancelled),
        _ => Err(failed("the portal ended the request")),
    }
}

fn uris(mut results: HashMap<String, OwnedValue>) -> ServiceResult<Vec<String>> {
    let Some(uris) = results.remove("uris") else {
        return Ok(Vec::new());
    };
    Vec::<String>::try_from(uris).map_err(failed)
}

fn local_path(uri: &str) -> ServiceResult<PathBuf> {
    file_uri::file_path(uri).ok_or_else(|| failed(format!("not a local file: {uri}")))
}

/// Run `job` on a thread of its own with a connection of its own: a
/// dialog waits on the user for long.
fn detached<T: Send + 'static>(
    done: Done<T>,
    job: impl FnOnce(&Connection) -> ServiceResult<T> + Send + 'static,
) {
    let spawned = std::thread::Builder::new()
        .name("viso-file-dialog".into())
        .spawn(move || {
            done(match Connection::session() {
                Ok(connection) => job(&connection),
                Err(_) => Err(ServiceError::Unsupported),
            })
        });
    // On failure the closure, and the answer in it, is dropped: cancelled.
    drop(spawned);
}

/// Subscribe to the `Response` signals of the request object at `path`.
fn signals(connection: &Connection, path: &str) -> ServiceResult<MessageIterator> {
    let rule = MatchRule::builder()
        .msg_type(Type::Signal)
        .interface(REQUEST)
        .and_then(|b| b.member("Response"))
        .and_then(|b| b.path(path))
        .map_err(failure)?
        .build();
    MessageIterator::for_match_rule(rule, connection, None).map_err(failure)
}

/// A D-Bus failure as a service error: a portal that is not running, or
/// lacks the interface, means there is no dialog here.
fn failure(error: Error) -> ServiceError {
    const MISSING: [&str; 4] = [
        "org.freedesktop.DBus.Error.ServiceUnknown",
        "org.freedesktop.DBus.Error.UnknownInterface",
        "org.freedesktop.DBus.Error.UnknownMethod",
        "org.freedesktop.DBus.Error.UnknownObject",
    ];
    match &error {
        Error::MethodError(name, ..) if MISSING.contains(&name.as_str()) => {
            ServiceError::Unsupported
        }
        _ => ServiceError::Failed(error.to_string()),
    }
}

fn failed(reason: impl Display) -> ServiceError {
    ServiceError::Failed(reason.to_string())
}
