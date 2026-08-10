//! A scripted stand-in for the platform dialogs, for headless tests.

use std::cell::RefCell;
use std::collections::VecDeque;
use std::rc::Rc;

use crate::{FileDialog, FileLocation, MediaKind, Pick, PickedFile, ServiceError, ServiceResult};

/// One dialog a [`Mock`] answered in place of the platform's.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum Call {
    /// [`pick_file`](FileDialog::pick_file) (`multiple: false`) or
    /// [`pick_files`](FileDialog::pick_files).
    PickFiles { dialog: FileDialog, multiple: bool },
    /// [`pick_media`](FileDialog::pick_media) and its shorthands.
    PickMedia { dialog: FileDialog, kind: MediaKind },
    /// [`save_data`](FileDialog::save_data).
    Save {
        dialog: FileDialog,
        contents: Vec<u8>,
    },
}

#[derive(Default)]
struct State {
    calls: Vec<Call>,
    picks: VecDeque<ServiceResult<Vec<PickedFile>>>,
    saves: VecDeque<ServiceResult<Option<FileLocation>>>,
}

thread_local! {
    // Already `const`; Android's thread-local storage makes clippy ask anyway.
    #[allow(clippy::missing_const_for_thread_local)]
    static INSTALLED: RefCell<Option<Rc<RefCell<State>>>> = const { RefCell::new(None) };
}

/// Answers every dialog this thread shows, from a script, while it lives.
///
/// - Picks answer the queued pick results in order, then
///   [`ServiceError::Cancelled`], as if the user dismissed the dialog. A
///   single pick answers the first file of its result, and dismissal when
///   the result has none.
/// - Saves answer the queued save results in order, then cancel.
/// - Every dialog is recorded, as the [`FileDialog`] it was asked with.
///
/// Answers are ready at once. Dropping the mock gives the thread back to the
/// platform dialogs.
///
/// ```
/// use viso_file_picker::{Call, FileDialog, Mock, PickedFile, ServiceError};
///
/// let mock = Mock::install();
/// let file = PickedFile { name: "a.txt".into(), location: None, contents: b"hi".to_vec() };
/// mock.answer_pick(Ok(vec![file.clone()]));
/// let dialog = FileDialog::new().add_filter("Text", &["txt"]);
/// assert_eq!(dialog.clone().pick_file().try_take(), Some(Ok(file)));
/// assert_eq!(dialog.clone().pick_file().try_take(), Some(Err(ServiceError::Cancelled)));
/// assert_eq!(mock.calls()[0], Call::PickFiles { dialog, multiple: false });
/// ```
pub struct Mock {
    state: Rc<RefCell<State>>,
}

impl Mock {
    /// Answer this thread's dialogs from now on, in place of any mock
    /// installed before.
    pub fn install() -> Self {
        let state = Rc::new(RefCell::new(State::default()));
        INSTALLED.with(|installed| *installed.borrow_mut() = Some(state.clone()));
        Self { state }
    }

    /// Queue the next pick's answer.
    pub fn answer_pick(&self, result: ServiceResult<Vec<PickedFile>>) {
        self.state.borrow_mut().picks.push_back(result);
    }

    /// Queue the next save's answer.
    pub fn answer_save(&self, result: ServiceResult<Option<FileLocation>>) {
        self.state.borrow_mut().saves.push_back(result);
    }

    /// The dialogs asked for so far, oldest first.
    pub fn calls(&self) -> Vec<Call> {
        self.state.borrow().calls.clone()
    }
}

impl Drop for Mock {
    fn drop(&mut self) {
        INSTALLED.with(|installed| {
            let mut installed = installed.borrow_mut();
            if installed
                .as_ref()
                .is_some_and(|state| Rc::ptr_eq(state, &self.state))
            {
                *installed = None;
            }
        });
    }
}

/// The installed mock's script, which answers in place of the platform.
pub(crate) struct Script(Rc<RefCell<State>>);

/// This thread's mock, if one is installed.
pub(crate) fn installed() -> Option<Script> {
    INSTALLED.with(|installed| installed.borrow().clone().map(Script))
}

impl Script {
    pub(crate) fn pick(&self, dialog: FileDialog, pick: Pick) -> ServiceResult<Vec<PickedFile>> {
        let mut state = self.0.borrow_mut();
        state.calls.push(match pick {
            Pick::Files { multiple } => Call::PickFiles { dialog, multiple },
            Pick::Media(kind) => Call::PickMedia { dialog, kind },
        });
        state
            .picks
            .pop_front()
            .unwrap_or(Err(ServiceError::Cancelled))
    }

    pub(crate) fn save(
        &self,
        dialog: FileDialog,
        contents: Vec<u8>,
    ) -> ServiceResult<Option<FileLocation>> {
        let mut state = self.0.borrow_mut();
        state.calls.push(Call::Save { dialog, contents });
        state
            .saves
            .pop_front()
            .unwrap_or(Err(ServiceError::Cancelled))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::StartLocation;

    fn file(name: &str) -> PickedFile {
        PickedFile {
            name: name.into(),
            location: Some(FileLocation::from_path(name)),
            contents: name.as_bytes().to_vec(),
        }
    }

    #[test]
    fn picks_answer_the_script_then_cancel() {
        let mock = Mock::install();
        mock.answer_pick(Ok(vec![file("a"), file("b")]));
        mock.answer_pick(Ok(Vec::new()));
        let dialog = FileDialog::new().add_filter("Any", &["a", "b"]);
        assert_eq!(
            dialog.clone().pick_files().try_take(),
            Some(Ok(vec![file("a"), file("b")]))
        );
        // A single pick of nothing is a dismissal.
        assert_eq!(
            dialog.clone().pick_file().try_take(),
            Some(Err(ServiceError::Cancelled))
        );
        assert_eq!(
            dialog.clone().pick_file().try_take(),
            Some(Err(ServiceError::Cancelled))
        );
        assert_eq!(
            mock.calls(),
            vec![
                Call::PickFiles {
                    dialog: dialog.clone(),
                    multiple: true
                },
                Call::PickFiles {
                    dialog: dialog.clone(),
                    multiple: false
                },
                Call::PickFiles {
                    dialog,
                    multiple: false
                },
            ]
        );
    }

    #[test]
    fn media_picks_record_their_kind_and_start_location() {
        let mock = Mock::install();
        mock.answer_pick(Ok(vec![file("clip.mp4"), file("other.mp4")]));
        assert_eq!(
            FileDialog::new().pick_video().try_take(),
            Some(Ok(file("clip.mp4")))
        );
        mock.answer_pick(Err(ServiceError::Denied));
        let in_downloads = FileDialog::new().set_start_location(StartLocation::Downloads);
        assert_eq!(
            in_downloads.clone().pick_image().try_take(),
            Some(Err(ServiceError::Denied))
        );
        assert_eq!(
            mock.calls(),
            vec![
                Call::PickMedia {
                    dialog: FileDialog::new().set_start_location(StartLocation::Videos),
                    kind: MediaKind::Video,
                },
                Call::PickMedia {
                    dialog: in_downloads,
                    kind: MediaKind::Image,
                },
            ]
        );
    }

    #[test]
    fn saves_record_their_contents() {
        let mock = Mock::install();
        let at = FileLocation::from_uri("content://saved");
        mock.answer_save(Ok(Some(at.clone())));
        let dialog = FileDialog::new().set_file_name("report.pdf");
        assert_eq!(
            dialog.clone().save_data(b"pdf".as_slice()).try_take(),
            Some(Ok(Some(at)))
        );
        assert_eq!(
            dialog.clone().save_data(vec![1]).try_take(),
            Some(Err(ServiceError::Cancelled))
        );
        assert_eq!(
            mock.calls(),
            vec![
                Call::Save {
                    dialog: dialog.clone(),
                    contents: b"pdf".to_vec()
                },
                Call::Save {
                    dialog,
                    contents: vec![1]
                },
            ]
        );
    }

    #[test]
    fn a_dropped_mock_uninstalls_only_itself() {
        let first = Mock::install();
        let second = Mock::install();
        drop(first);
        assert!(installed().is_some());
        drop(second);
        assert!(installed().is_none());
    }
}
