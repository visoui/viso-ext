//! Windows: the common item dialogs, each on an STA thread of its own: a
//! dialog runs a modal loop, which must not stall the UI thread's. The
//! dialog is owned by (and disables) the caller's active window.

use std::path::{Path, PathBuf};

use windows::Win32::Foundation::{ERROR_CANCELLED, HWND};
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoCreateInstance,
    CoInitializeEx, CoTaskMemFree, CoUninitialize,
};
use windows::Win32::UI::Input::KeyboardAndMouse::GetActiveWindow;
use windows::Win32::UI::Shell::Common::COMDLG_FILTERSPEC;
use windows::Win32::UI::Shell::{
    FOLDERID_Desktop, FOLDERID_Documents, FOLDERID_Downloads, FOLDERID_Music, FOLDERID_Pictures,
    FOLDERID_Videos, FOS_ALLOWMULTISELECT, FOS_FORCEFILESYSTEM, FileOpenDialog, FileSaveDialog,
    IFileDialog, IFileOpenDialog, IFileSaveDialog, IShellItem, KF_FLAG_DEFAULT,
    SHCreateItemFromParsingName, SHGetKnownFolderItem, SIGDN_FILESYSPATH,
};
use windows::Win32::UI::WindowsAndMessaging::GetForegroundWindow;
use windows::core::{HRESULT, HSTRING, PCWSTR};

use super::read_paths;
use crate::{
    Done, FileDialog, FileLocation, MediaKind, PickedFile, ServiceError, ServiceResult,
    StartLocation,
};

pub(crate) fn open(dialog: FileDialog, multiple: bool, done: Done<Vec<PickedFile>>) {
    on_worker(done, move |owner| {
        let paths = show_open(owner, &dialog, multiple).map_err(failure)?;
        read_paths(paths, true)
    });
}

pub(crate) fn pick_media(dialog: FileDialog, kind: MediaKind, done: Done<Vec<PickedFile>>) {
    open(dialog.for_media(kind), false, done);
}

pub(crate) fn save(dialog: FileDialog, contents: Vec<u8>, done: Done<Option<FileLocation>>) {
    on_worker(done, move |owner| {
        let path = show_save(owner, &dialog).map_err(failure)?;
        std::fs::write(&path, contents).map_err(|e| ServiceError::Failed(e.to_string()))?;
        Ok(Some(FileLocation::Path(path)))
    });
}

/// The window a dialog belongs to: the calling thread's active window,
/// else the foreground one.
fn owner() -> HWND {
    // SAFETY: both calls only read the window manager's state.
    let active = unsafe { GetActiveWindow() };
    if active.is_invalid() {
        // SAFETY: as above.
        unsafe { GetForegroundWindow() }
    } else {
        active
    }
}

/// Run `show` on a new STA thread, owned by the caller's window.
fn on_worker<T: Send + 'static>(
    done: Done<T>,
    show: impl FnOnce(HWND) -> ServiceResult<T> + Send + 'static,
) {
    // A window handle is a plain value across threads, though not `Send`.
    let owner = owner().0 as usize;
    let spawned = std::thread::Builder::new()
        .name("viso-file-dialog".into())
        .spawn(move || {
            // SAFETY: initializes COM for this new thread; balanced below.
            let init =
                unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) };
            if let Err(e) = init.ok() {
                return done(Err(failure(e)));
            }
            let result = show(HWND(owner as *mut _));
            // SAFETY: balances the CoInitializeEx above; `show` released
            // every COM object it made.
            unsafe { CoUninitialize() };
            done(result);
        });
    // On failure the closure, and the answer in it, is dropped: cancelled.
    drop(spawned);
}

fn failure(error: windows::core::Error) -> ServiceError {
    if error.code() == HRESULT::from_win32(ERROR_CANCELLED.0) {
        ServiceError::Cancelled
    } else {
        ServiceError::Failed(error.message())
    }
}

/// Apply what both dialogs share: title, filters, starting folder.
fn configure(dialog: &IFileDialog, options: &FileDialog) -> windows::core::Result<()> {
    if let Some(title) = &options.title {
        // SAFETY: a live dialog on this thread; the string outlives the call.
        unsafe { dialog.SetTitle(&HSTRING::from(title.as_str())) }?;
    }
    if !options.filters.is_empty() {
        let strings: Vec<(HSTRING, HSTRING)> = options
            .filters
            .iter()
            .map(|filter| {
                let spec = if filter.extensions.is_empty() {
                    "*.*".to_owned()
                } else {
                    let patterns: Vec<String> =
                        filter.extensions.iter().map(|e| format!("*.{e}")).collect();
                    patterns.join(";")
                };
                (HSTRING::from(filter.name.as_str()), HSTRING::from(spec))
            })
            .collect();
        let specs: Vec<COMDLG_FILTERSPEC> = strings
            .iter()
            .map(|(name, spec)| COMDLG_FILTERSPEC {
                pszName: PCWSTR(name.as_ptr()),
                pszSpec: PCWSTR(spec.as_ptr()),
            })
            .collect();
        // SAFETY: the specs point into `strings`, alive across the call,
        // which copies them.
        unsafe { dialog.SetFileTypes(&specs) }?;
    }
    // A folder that cannot be resolved leaves the dialog where it opens.
    if let Some(directory) = &options.directory {
        if let Ok(folder) = folder_item(directory) {
            // SAFETY: a live dialog and shell item on this thread.
            unsafe { dialog.SetFolder(&folder) }?;
        }
    } else if let Some(location) = options.start_location
        && let Ok(folder) = known_folder(location)
    {
        // SAFETY: as above. The default folder applies only when the dialog
        // has no recent folder of its own: a hint.
        unsafe { dialog.SetDefaultFolder(&folder) }?;
    }
    // SAFETY: a live dialog on this thread.
    unsafe { dialog.SetOptions(dialog.GetOptions()? | FOS_FORCEFILESYSTEM) }
}

fn folder_item(path: &Path) -> windows::core::Result<IShellItem> {
    let path = HSTRING::from(path);
    // SAFETY: COM is initialized on this thread; the string outlives the call.
    unsafe { SHCreateItemFromParsingName(&path, None) }
}

fn known_folder(location: StartLocation) -> windows::core::Result<IShellItem> {
    let id = match location {
        StartLocation::Desktop => &FOLDERID_Desktop,
        StartLocation::Documents => &FOLDERID_Documents,
        StartLocation::Downloads => &FOLDERID_Downloads,
        StartLocation::Pictures => &FOLDERID_Pictures,
        StartLocation::Music => &FOLDERID_Music,
        StartLocation::Videos => &FOLDERID_Videos,
    };
    // SAFETY: COM is initialized on this thread; `id` is a static known
    // folder id, and no token means the current user.
    unsafe { SHGetKnownFolderItem(id, KF_FLAG_DEFAULT, None) }
}

fn path_of(item: &IShellItem) -> windows::core::Result<PathBuf> {
    // SAFETY: GetDisplayName returns a NUL-terminated CoTaskMem string,
    // read once and freed here.
    unsafe {
        let name = item.GetDisplayName(SIGDN_FILESYSPATH)?;
        let path = String::from_utf16_lossy(name.as_wide());
        CoTaskMemFree(Some(name.0 as *const _));
        Ok(PathBuf::from(path))
    }
}

fn show_open(
    owner: HWND,
    options: &FileDialog,
    multiple: bool,
) -> windows::core::Result<Vec<PathBuf>> {
    // SAFETY: COM is initialized on this thread, and FileOpenDialog is the
    // in-process class implementing IFileOpenDialog.
    let dialog: IFileOpenDialog =
        unsafe { CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER) }?;
    configure(&dialog, options)?;
    // SAFETY: a live dialog on this thread; `owner` is a window handle or
    // null, both of which Show accepts.
    unsafe {
        if multiple {
            dialog.SetOptions(dialog.GetOptions()? | FOS_ALLOWMULTISELECT)?;
        }
        dialog.Show(Some(owner))?;
        let items = dialog.GetResults()?;
        (0..items.GetCount()?)
            .map(|i| path_of(&items.GetItemAt(i)?))
            .collect()
    }
}

fn show_save(owner: HWND, options: &FileDialog) -> windows::core::Result<PathBuf> {
    // SAFETY: COM is initialized on this thread, and FileSaveDialog is the
    // in-process class implementing IFileSaveDialog.
    let dialog: IFileSaveDialog =
        unsafe { CoCreateInstance(&FileSaveDialog, None, CLSCTX_INPROC_SERVER) }?;
    configure(&dialog, options)?;
    // SAFETY: a live dialog on this thread; the strings outlive the calls;
    // `owner` is a window handle or null.
    unsafe {
        if let Some(name) = options.suggested_name() {
            dialog.SetFileName(&HSTRING::from(name))?;
        }
        if let Some(extension) = options.filters.first().and_then(|f| f.extensions.first()) {
            dialog.SetDefaultExtension(&HSTRING::from(extension.as_str()))?;
        }
        dialog.Show(Some(owner))?;
        path_of(&dialog.GetResult()?)
    }
}
