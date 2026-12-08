//! Phones, the web and the rest: an app there has the keyboard only while
//! it is in front, so there are no global hotkeys.

use viso_common::Completer;

use crate::{Hotkey, HotkeyError, HotkeyId};

pub(crate) fn supported() -> bool {
    false
}

pub(crate) fn register(
    _id: HotkeyId,
    _hotkey: Hotkey,
    _description: String,
    done: Completer<Result<(), HotkeyError>>,
) {
    done.complete(Ok(Err(HotkeyError::Unsupported)));
}

pub(crate) fn unregister(_id: HotkeyId) {}
