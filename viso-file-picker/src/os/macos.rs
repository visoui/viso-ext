//! macOS: NSOpenPanel and NSSavePanel, shown with a completion handler so
//! the run loop keeps going. The chosen files are read and written off the
//! main thread.

use std::cell::Cell;
use std::path::PathBuf;

use block2::RcBlock;
use objc2::rc::Retained;
use objc2_app_kit::{NSModalResponse, NSModalResponseOK, NSOpenPanel, NSSavePanel};
use objc2_foundation::{
    NSFileManager, NSSearchPathDirectory, NSSearchPathDomainMask, NSString, NSURL,
};

use super::apple::{content_types, on_main};
use super::{in_background, read_paths};
use crate::{Done, FileDialog, FileLocation, MediaKind, PickedFile, ServiceError, StartLocation};

pub(crate) fn open(dialog: FileDialog, multiple: bool, done: Done<Vec<PickedFile>>) {
    on_main(move |mtm| {
        let panel = NSOpenPanel::openPanel(mtm);
        panel.setCanChooseFiles(true);
        panel.setCanChooseDirectories(false);
        panel.setAllowsMultipleSelection(multiple);
        panel.setAllowedContentTypes(&content_types(&dialog));
        configure(&panel, &dialog);
        let open = panel.clone();
        begin(Retained::into_super(panel), move |chosen| {
            if chosen.is_none() {
                return done(Err(ServiceError::Cancelled));
            }
            let paths: Vec<PathBuf> = open
                .URLs()
                .iter()
                .filter_map(|u| u.to_file_path())
                .collect();
            in_background(move || done(read_paths(paths, true)));
        });
    });
}

pub(crate) fn pick_media(dialog: FileDialog, kind: MediaKind, done: Done<Vec<PickedFile>>) {
    open(dialog.for_media(kind), false, done);
}

pub(crate) fn save(dialog: FileDialog, contents: Vec<u8>, done: Done<Option<FileLocation>>) {
    on_main(move |mtm| {
        let panel = NSSavePanel::savePanel(mtm);
        panel.setCanCreateDirectories(true);
        if let Some(name) = dialog.suggested_name() {
            panel.setNameFieldStringValue(&NSString::from_str(name));
        }
        panel.setAllowedContentTypes(&content_types(&dialog));
        configure(&panel, &dialog);
        begin(panel, move |chosen| {
            let Some(panel) = chosen else {
                return done(Err(ServiceError::Cancelled));
            };
            let Some(path) = panel.URL().and_then(|url| url.to_file_path()) else {
                return done(Err(ServiceError::Failed(
                    "the save panel chose no file".into(),
                )));
            };
            in_background(move || {
                done(match std::fs::write(&path, contents) {
                    Ok(()) => Ok(Some(FileLocation::Path(path))),
                    Err(e) => Err(ServiceError::Failed(e.to_string())),
                })
            });
        });
    });
}

/// Apply what both panels share: the message and the starting folder.
fn configure(panel: &NSSavePanel, dialog: &FileDialog) {
    if let Some(title) = &dialog.title {
        panel.setMessage(Some(&NSString::from_str(title)));
    }
    let folder = match &dialog.directory {
        Some(directory) => NSURL::from_directory_path(directory),
        None => dialog.start_location.and_then(known_folder),
    };
    if let Some(folder) = folder {
        panel.setDirectoryURL(Some(&folder));
    }
}

/// The user's folder for `location`.
fn known_folder(location: StartLocation) -> Option<Retained<NSURL>> {
    let directory = match location {
        StartLocation::Desktop => NSSearchPathDirectory::DesktopDirectory,
        StartLocation::Documents => NSSearchPathDirectory::DocumentDirectory,
        StartLocation::Downloads => NSSearchPathDirectory::DownloadsDirectory,
        StartLocation::Pictures => NSSearchPathDirectory::PicturesDirectory,
        StartLocation::Music => NSSearchPathDirectory::MusicDirectory,
        StartLocation::Videos => NSSearchPathDirectory::MoviesDirectory,
    };
    NSFileManager::defaultManager()
        .URLsForDirectory_inDomains(directory, NSSearchPathDomainMask::UserDomainMask)
        .firstObject()
}

/// Show `panel`; `answer` runs on the main thread once the user closes it,
/// with the panel when they confirmed.
fn begin(panel: Retained<NSSavePanel>, answer: impl FnOnce(Option<&NSSavePanel>) + 'static) {
    let answer = Cell::new(Some(answer));
    let shown = panel.clone();
    let handler = RcBlock::new(move |response: NSModalResponse| {
        if let Some(answer) = answer.take() {
            answer((response == NSModalResponseOK).then_some(&*shown));
        }
    });
    panel.beginWithCompletionHandler(&handler);
}
