//! Native file and media pickers, each on the OS's own API.
//!
//! A [`FileDialog`] collects what the dialog shows; each pick or save hands
//! back a [`Reply`] at once, which the OS answers once the user is done. A
//! reply is a future any executor can await, and code without one takes
//! the answer through [`Reply::try_take`].
//!
//! Every answer is a [`ServiceResult`]: dismissing a dialog is
//! [`ServiceError::Cancelled`], a platform without the dialog
//! [`ServiceError::Unsupported`], and an OS error
//! [`ServiceError::Failed`].
//!
//! ## Platforms
//!
//! * **macOS**: `NSOpenPanel` and `NSSavePanel`.
//! * **Windows**: the common item dialogs, each on a thread of its own,
//!   owned by the active window.
//! * **Linux and the BSDs**: the XDG desktop portal's `FileChooser` on the
//!   session bus, behind the default `desktop` feature; the desktop (GNOME,
//!   KDE, …) answers with its own dialog.
//! * **iOS**: `UIDocumentPickerViewController`; media through
//!   `PHPickerViewController`.
//! * **Android**: the storage access framework's document pickers; media
//!   through the system Photo Picker where the device has it, else the
//!   document picker. The crate carries its own Java class, loaded at run
//!   time; the VM and the framework's Activity come through
//!   `viso-android-env`. Minimum API 26.
//! * **Web**: a file `<input>` and a download link. Browsers show the
//!   chooser only during a user activation, so pick from the handler of the
//!   click or key that asked for it.
//!
//! AppKit and UIKit show their panels on the main thread; a dialog asked
//! for on another thread is posted to the main queue.
//!
//! ## Permissions
//!
//! No pick asks for a permission. The system pickers run outside the app
//! and hand it only what the user picked: `PHPickerViewController` needs no
//! photo library access, Android's Photo Picker and document pickers no
//! storage or media permission, and a file `<input>` none either. An app
//! that only picks needs no photo library usage description in its
//! `Info.plist` and no `READ_MEDIA_*` permission in its manifest.
//!
//! ## Picked files
//!
//! A [`PickedFile`] carries the file's bytes, read in full: mobile and web
//! pickers grant the contents rather than a path, so the contents are always
//! read. Its [`location`](PickedFile::location) is the file's path on the
//! desktop and its `content://` URI on Android; iOS and the web have none.

mod mock;
mod os;

use std::path::{Path, PathBuf};

pub use mock::{Call, Mock};
use viso_common::reply;
pub use viso_common::{FileLocation, Reply, ServiceError, ServiceResult};

/// A one-shot answer handed to a platform dialog, called from any thread.
pub(crate) type Done<T> = Box<dyn FnOnce(ServiceResult<T>) + Send>;

/// The image extensions a media pick filters by on the desktop and in
/// their document-picker fallbacks, unless the dialog has filters of its
/// own. The mobile media pickers and the web filter by the "images" category
/// instead.
pub const DEFAULT_IMAGE_EXTENSIONS: &[&str] = &[
    // Common display and web formats.
    "jpg", "jpeg", "jfif", "png", "apng", "gif", "bmp", "dib", "webp", "avif", "heic", "heif",
    "tif", "tiff", "svg", "svgz", "ico", "jp2", "jxl", "pbm", "pgm", "ppm", "tga", "psd",
    // Common camera RAW formats.
    "raw", "dng", "cr2", "cr3", "nef", "nrw", "arw", "srf", "sr2", "orf", "rw2", "raf", "pef",
    "srw", "dcr", "x3f",
];

/// The video extensions a media pick filters by on the desktop, unless the
/// dialog has filters of its own. The mobile media pickers and the web
/// filter by the "videos" category instead.
pub const DEFAULT_VIDEO_EXTENSIONS: &[&str] = &[
    "mp4", "m4v", "mov", "qt", "avi", "mkv", "webm", "wmv", "asf", "flv", "f4v", "ogv", "ogm",
    "mpg", "mpeg", "mpe", "m2v", "mp2", "mts", "m2ts", "ts", "3gp", "3g2", "mxf", "vob", "rm",
    "rmvb", "divx", "m4p",
];

/// A file the user picked, read in full.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PickedFile {
    /// The file's name, as the picker showed it.
    pub name: String,
    /// Where the file lives, where the OS exposes it: a path on the
    /// desktop, a `content://` URI on Android, none on iOS and the web.
    pub location: Option<FileLocation>,
    /// The file's bytes.
    pub contents: Vec<u8>,
}

impl PickedFile {
    /// The file's path, where it has one.
    pub fn path(&self) -> Option<&Path> {
        self.location.as_ref()?.path()
    }
}

/// The kind of media a media picker offers.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum MediaKind {
    #[doc(alias("photo", "picture"))]
    Image,
    #[doc(alias = "movie")]
    Video,
    #[doc(alias("photos", "pictures", "movies"))]
    ImageOrVideo,
}

impl MediaKind {
    /// Whether images are offered.
    pub fn is_image(self) -> bool {
        matches!(self, Self::Image | Self::ImageOrVideo)
    }

    /// Whether videos are offered.
    pub fn is_video(self) -> bool {
        matches!(self, Self::Video | Self::ImageOrVideo)
    }
}

/// A well-known folder a dialog may open in; see
/// [`FileDialog::set_start_location`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum StartLocation {
    Desktop,
    Documents,
    Downloads,
    #[doc(alias("photo", "image"))]
    Pictures,
    #[doc(alias = "audio")]
    Music,
    #[doc(alias = "movie")]
    Videos,
}

/// A named group of extensions a dialog offers, such as
/// `("Images", ["png", "jpg"])`. No extensions admits any file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct FileFilter {
    pub(crate) name: String,
    /// Extensions without the dot, none empty.
    pub(crate) extensions: Vec<String>,
}

impl FileFilter {
    fn new<E: ToString>(name: impl Into<String>, extensions: impl IntoIterator<Item = E>) -> Self {
        Self {
            name: name.into(),
            extensions: extensions
                .into_iter()
                .filter_map(|e| {
                    let e = e.to_string();
                    let e = e.trim().trim_start_matches('.');
                    (!e.is_empty()).then(|| e.to_owned())
                })
                .collect(),
        }
    }
}

/// What an open dialog lets the user choose, unless it admits any file.
#[derive(Debug, PartialEq, Eq)]
#[cfg_attr(
    not(any(target_vendor = "apple", target_os = "android", target_arch = "wasm32")),
    allow(dead_code)
)]
pub(crate) struct Accept<'a> {
    /// The filters' extensions, each once.
    pub(crate) extensions: Vec<&'a str>,
    pub(crate) mime_type: Option<&'a str>,
}

/// A native file dialog: what it shows, then the pick or save that shows it.
///
/// ```no_run
/// # async fn pick() -> viso_file_picker::ServiceResult<()> {
/// use viso_file_picker::FileDialog;
///
/// let file = FileDialog::new()
///     .add_filter("Text", &["txt", "md"])
///     .pick_file()
///     .await?;
/// println!("{} ({} bytes)", file.name, file.contents.len());
/// # Ok(())
/// # }
/// ```
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FileDialog {
    pub(crate) filters: Vec<FileFilter>,
    pub(crate) mime_type: Option<String>,
    pub(crate) directory: Option<PathBuf>,
    pub(crate) start_location: Option<StartLocation>,
    pub(crate) file_name: Option<String>,
    pub(crate) title: Option<String>,
}

impl FileDialog {
    pub fn new() -> Self {
        Self::default()
    }

    /// Append a named group of extensions (with or without the leading dot).
    /// A group without extensions admits any file.
    ///
    /// With no filters a dialog admits any file; a media pick with no
    /// filters uses [`DEFAULT_IMAGE_EXTENSIONS`] and
    /// [`DEFAULT_VIDEO_EXTENSIONS`] where it filters by extension.
    #[must_use]
    pub fn add_filter(mut self, name: impl Into<String>, extensions: &[impl ToString]) -> Self {
        self.filters.push(FileFilter::new(
            name,
            extensions.iter().map(ToString::to_string),
        ));
        self
    }

    /// Replace every filter with `filters`; none clears them.
    ///
    /// ```no_run
    /// # use viso_file_picker::FileDialog;
    /// let dialog = FileDialog::new().set_filters([
    ///     ("Images", &["png", "jpg"]),
    ///     ("Documents", &["pdf", "txt"]),
    /// ]);
    /// ```
    #[must_use]
    pub fn set_filters<N, X, E>(mut self, filters: impl IntoIterator<Item = (N, X)>) -> Self
    where
        N: Into<String>,
        X: IntoIterator<Item = E>,
        E: ToString,
    {
        self.filters = filters
            .into_iter()
            .map(|(name, extensions)| FileFilter::new(name, extensions))
            .collect();
        self
    }

    /// A MIME type: when opening, one more type the dialog accepts besides
    /// the filters (such as `image/*`), where the dialog filters by type
    /// (Apple, the Linux portal, Android, the web); when saving, the saved
    /// file's type (Android, the web).
    #[must_use]
    pub fn set_mime_type(mut self, mime_type: impl Into<String>) -> Self {
        self.mime_type = Some(mime_type.into()).filter(|m| !m.is_empty());
        self
    }

    /// The folder the dialog opens in (macOS, Windows, Linux, iOS). An empty
    /// path clears it.
    #[must_use]
    pub fn set_directory(mut self, path: impl AsRef<Path>) -> Self {
        let path = path.as_ref();
        self.directory = (!path.as_os_str().is_empty()).then(|| path.to_owned());
        self
    }

    /// A well-known folder for the dialog to open in, when no directory is
    /// set (macOS, Windows, Linux, Android). Only a hint: the OS may open
    /// where the user was last.
    #[must_use]
    pub fn set_start_location(mut self, location: StartLocation) -> Self {
        self.start_location = Some(location);
        self
    }

    /// The name a save dialog proposes.
    #[must_use]
    pub fn set_file_name(mut self, file_name: impl Into<String>) -> Self {
        self.file_name = Some(file_name.into()).filter(|n| !n.is_empty());
        self
    }

    /// The dialog's title (macOS, Windows, Linux).
    #[must_use]
    pub fn set_title(mut self, title: impl Into<String>) -> Self {
        self.title = Some(title.into()).filter(|t| !t.is_empty());
        self
    }

    /// Let the user pick one file.
    pub fn pick_file(self) -> Reply<PickedFile> {
        let (completer, reply) = reply();
        self.pick(
            Pick::Files { multiple: false },
            Box::new(move |files| completer.complete(files.and_then(first))),
        );
        reply
    }

    /// Let the user pick one file or several.
    pub fn pick_files(self) -> Reply<Vec<PickedFile>> {
        let (completer, reply) = reply();
        self.pick(
            Pick::Files { multiple: true },
            Box::new(move |files| completer.complete(files)),
        );
        reply
    }

    /// Let the user pick an image; see [`pick_media`](Self::pick_media).
    pub fn pick_image(self) -> Reply<PickedFile> {
        self.pick_media(MediaKind::Image)
    }

    /// Let the user pick a video; see [`pick_media`](Self::pick_media).
    pub fn pick_video(self) -> Reply<PickedFile> {
        self.pick_media(MediaKind::Video)
    }

    /// Let the user pick an image or a video; see
    /// [`pick_media`](Self::pick_media).
    pub fn pick_image_or_video(self) -> Reply<PickedFile> {
        self.pick_media(MediaKind::ImageOrVideo)
    }

    /// Let the user pick one image or video through the platform's media
    /// picker: the Photo Picker on Android (else the document picker),
    /// `PHPickerViewController` on iOS, a file chooser for images or videos
    /// elsewhere. The mobile media pickers ignore filters.
    ///
    /// With no directory or start location set, the dialog starts in
    /// Pictures or Videos where it has a start location.
    pub fn pick_media(mut self, kind: MediaKind) -> Reply<PickedFile> {
        if self.directory.is_none() && self.start_location.is_none() {
            self.start_location = Some(match kind {
                MediaKind::Image | MediaKind::ImageOrVideo => StartLocation::Pictures,
                MediaKind::Video => StartLocation::Videos,
            });
        }
        let (completer, reply) = reply();
        self.pick(
            Pick::Media(kind),
            Box::new(move |files| completer.complete(files.and_then(first))),
        );
        reply
    }

    /// Let the user choose where `data` goes, and write it there. The answer
    /// is where it was written: a path on the desktop and iOS, a `content://`
    /// URI on Android, none on the web, where the browser downloads it.
    ///
    /// The dialog proposes the name set with
    /// [`set_file_name`](Self::set_file_name).
    pub fn save_data(self, data: impl Into<Vec<u8>>) -> Reply<Option<FileLocation>> {
        let contents = data.into();
        let (completer, reply) = reply();
        let done: Done<Option<FileLocation>> = Box::new(move |saved| completer.complete(saved));
        match mock::installed() {
            Some(mock) => done(mock.save(self, contents)),
            None => os::save(self, contents, done),
        }
        reply
    }

    fn pick(self, pick: Pick, done: Done<Vec<PickedFile>>) {
        if let Some(mock) = mock::installed() {
            return done(mock.pick(self, pick));
        }
        match pick {
            Pick::Files { multiple } => os::open(self, multiple, done),
            Pick::Media(kind) => os::pick_media(self, kind, done),
        }
    }

    /// What an open dialog accepts; `None` admits any file.
    #[cfg_attr(
        not(any(target_vendor = "apple", target_os = "android", target_arch = "wasm32")),
        allow(dead_code)
    )]
    pub(crate) fn accept(&self) -> Option<Accept<'_>> {
        if self.filters.iter().any(|f| f.extensions.is_empty()) {
            return None;
        }
        let mut extensions: Vec<&str> = Vec::new();
        for extension in self.filters.iter().flat_map(|f| &f.extensions) {
            if !extensions.iter().any(|e| e.eq_ignore_ascii_case(extension)) {
                extensions.push(extension);
            }
        }
        let mime_type = self.mime_type.as_deref();
        (!extensions.is_empty() || mime_type.is_some()).then_some(Accept {
            extensions,
            mime_type,
        })
    }

    /// This dialog for a media pick on a platform that picks media from
    /// files: the default media extensions unless it has filters.
    #[cfg_attr(
        not(any(
            target_os = "macos",
            target_os = "windows",
            all(
                any(
                    target_os = "linux",
                    target_os = "freebsd",
                    target_os = "openbsd",
                    target_os = "netbsd",
                    target_os = "dragonfly"
                ),
                feature = "desktop"
            )
        )),
        allow(dead_code)
    )]
    pub(crate) fn for_media(mut self, kind: MediaKind) -> Self {
        if self.filters.is_empty() {
            if kind.is_image() {
                self.filters
                    .push(FileFilter::new("Images", DEFAULT_IMAGE_EXTENSIONS));
            }
            if kind.is_video() {
                self.filters
                    .push(FileFilter::new("Videos", DEFAULT_VIDEO_EXTENSIONS));
            }
        }
        self
    }

    /// The proposed name as a bare file name, if there is one.
    #[cfg_attr(
        not(any(
            target_os = "android",
            target_vendor = "apple",
            target_os = "windows",
            all(target_arch = "wasm32", target_os = "unknown"),
            all(
                any(
                    target_os = "linux",
                    target_os = "freebsd",
                    target_os = "openbsd",
                    target_os = "netbsd",
                    target_os = "dragonfly"
                ),
                feature = "desktop"
            )
        )),
        allow(dead_code)
    )]
    pub(crate) fn suggested_name(&self) -> Option<&str> {
        let name = self.file_name.as_deref()?;
        name.rsplit(['/', '\\'])
            .next()
            .filter(|n| !n.is_empty() && *n != "." && *n != "..")
    }
}

/// What a pick asks for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Pick {
    Files { multiple: bool },
    Media(MediaKind),
}

/// The one file a single pick answers; picking none is dismissing.
fn first(files: Vec<PickedFile>) -> ServiceResult<PickedFile> {
    files.into_iter().next().ok_or(ServiceError::Cancelled)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn filters_drop_dots_and_blanks() {
        let dialog = FileDialog::new().add_filter("Text", &[".txt", "md", "", " .rs "]);
        assert_eq!(
            dialog.filters,
            vec![FileFilter {
                name: "Text".into(),
                extensions: vec!["txt".into(), "md".into(), "rs".into()],
            }]
        );
    }

    #[test]
    fn set_filters_replaces_and_clears() {
        let dialog = FileDialog::new()
            .add_filter("A", &["a"])
            .set_filters([("B", ["b", "c"])]);
        assert_eq!(dialog.filters.len(), 1);
        assert_eq!(dialog.filters[0].extensions, ["b", "c"]);
        let cleared = dialog.set_filters(Vec::<(&str, Vec<&str>)>::new());
        assert!(cleared.filters.is_empty());
    }

    #[test]
    fn accept_admits_any_file_without_filters_or_with_an_open_one() {
        assert_eq!(FileDialog::new().accept(), None);
        let open = FileDialog::new()
            .add_filter("Text", &["txt"])
            .add_filter("All", &[] as &[&str]);
        assert_eq!(open.accept(), None);
    }

    #[test]
    fn accept_merges_extensions_once_with_the_mime_type() {
        let dialog = FileDialog::new()
            .add_filter("Text", &["txt", "md"])
            .add_filter("More", &["TXT", "csv"])
            .set_mime_type("text/plain");
        assert_eq!(
            dialog.accept(),
            Some(Accept {
                extensions: vec!["txt", "md", "csv"],
                mime_type: Some("text/plain"),
            })
        );
        let only_mime = FileDialog::new().set_mime_type("image/*");
        assert_eq!(
            only_mime.accept(),
            Some(Accept {
                extensions: vec![],
                mime_type: Some("image/*"),
            })
        );
    }

    #[test]
    fn media_defaults_yield_to_the_dialogs_filters() {
        let both = FileDialog::new().for_media(MediaKind::ImageOrVideo);
        let names: Vec<&str> = both.filters.iter().map(|f| f.name.as_str()).collect();
        assert_eq!(names, ["Images", "Videos"]);
        assert_eq!(
            both.filters[0].extensions.len(),
            DEFAULT_IMAGE_EXTENSIONS.len()
        );
        let video = FileDialog::new().for_media(MediaKind::Video);
        assert_eq!(video.filters.len(), 1);
        assert_eq!(video.filters[0].name, "Videos");
        let own = FileDialog::new()
            .add_filter("TIFF", &["tiff"])
            .for_media(MediaKind::Image);
        assert_eq!(own.filters.len(), 1);
        assert_eq!(own.filters[0].name, "TIFF");
    }

    #[test]
    fn the_suggested_name_is_a_bare_file_name() {
        let named = |name: &str| FileDialog::new().set_file_name(name);
        assert_eq!(named("report.pdf").suggested_name(), Some("report.pdf"));
        assert_eq!(named("a/b\\c.txt").suggested_name(), Some("c.txt"));
        assert_eq!(named("dir/").suggested_name(), None);
        assert_eq!(named("..").suggested_name(), None);
        assert_eq!(FileDialog::new().set_file_name("").file_name, None);
    }

    #[test]
    fn empty_settings_clear() {
        let dialog = FileDialog::new()
            .set_directory("")
            .set_title("")
            .set_mime_type("");
        assert_eq!(dialog, FileDialog::new());
    }
}
