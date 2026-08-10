//! Targets without a file dialog, and Linux without the `desktop` feature.

use crate::{Done, FileDialog, FileLocation, MediaKind, PickedFile, ServiceError};

pub(crate) fn open(_: FileDialog, _: bool, done: Done<Vec<PickedFile>>) {
    done(Err(ServiceError::Unsupported));
}

pub(crate) fn pick_media(_: FileDialog, _: MediaKind, done: Done<Vec<PickedFile>>) {
    done(Err(ServiceError::Unsupported));
}

pub(crate) fn save(_: FileDialog, _: Vec<u8>, done: Done<Option<FileLocation>>) {
    done(Err(ServiceError::Unsupported));
}
