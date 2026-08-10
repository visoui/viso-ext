//! iOS: the document picker, and PHPickerViewController for media, each
//! presented from the key window's topmost controller.
//!
//! The document picker hands out temporary copies, so a picked file keeps
//! its contents and no path. Saving exports a temporary copy of the data,
//! removed once the picker closes. Media is loaded as a file
//! representation, preferring the still image of a live photo when images
//! are asked for.

use std::cell::RefCell;
use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

use block2::RcBlock;
use objc2::rc::{Allocated, Retained};
use objc2::runtime::{AnyClass, NSObject, NSObjectProtocol, ProtocolObject};
use objc2::{
    AnyThread, DefinedClass, MainThreadMarker, MainThreadOnly, define_class, extern_class,
    extern_conformance, extern_methods, extern_protocol, msg_send,
};
use objc2_foundation::{NSArray, NSError, NSItemProvider, NSString, NSURL};
use objc2_photos_ui::{
    PHPickerConfiguration, PHPickerConfigurationAssetRepresentationMode, PHPickerFilter,
    PHPickerResult,
};
use objc2_ui_kit::{
    UIAdaptivePresentationControllerDelegate, UIApplication, UIDocumentPickerDelegate,
    UIDocumentPickerViewController, UIPresentationController, UIResponder, UIViewController,
    UIWindowScene,
};
use objc2_uniform_type_identifiers::{UTType, UTTypeImage, UTTypeItem, UTTypeMovie};

use super::apple::{content_types, on_main};
use super::{in_background, read_paths};
use crate::{Done, FileDialog, FileLocation, MediaKind, PickedFile, ServiceError, ServiceResult};

pub(crate) fn open(dialog: FileDialog, multiple: bool, done: Done<Vec<PickedFile>>) {
    on_main(move |mtm| {
        let mut types = content_types(&dialog);
        if types.is_empty() {
            // SAFETY: an immutable framework constant.
            types = NSArray::from_slice(&[unsafe { UTTypeItem }]);
        }
        let picker = UIDocumentPickerViewController::initForOpeningContentTypes_asCopy(
            UIDocumentPickerViewController::alloc(mtm),
            &types,
            true,
        );
        picker.setAllowsMultipleSelection(multiple);
        if let Some(folder) = dialog
            .directory
            .as_deref()
            .and_then(NSURL::from_directory_path)
        {
            picker.setDirectoryURL(Some(&folder));
        }
        present_documents(mtm, picker, Pending::Open(done));
    });
}

pub(crate) fn pick_media(_dialog: FileDialog, kind: MediaKind, done: Done<Vec<PickedFile>>) {
    on_main(move |mtm| {
        if AnyClass::get(c"PHPickerViewController").is_none() {
            // Before iOS 14: the document picker, for images or movies.
            return present_documents(mtm, media_document_picker(mtm, kind), Pending::Open(done));
        }
        // SAFETY: a fresh configuration, set up before the picker copies it;
        // the filter and mode are values the framework defines.
        let configuration = unsafe {
            let configuration = PHPickerConfiguration::init(PHPickerConfiguration::alloc());
            configuration.setSelectionLimit(1);
            configuration.setFilter(Some(&media_filter(kind)));
            configuration.setPreferredAssetRepresentationMode(
                PHPickerConfigurationAssetRepresentationMode::Current,
            );
            configuration
        };
        // SAFETY: `initWithConfiguration:` is the designated initializer.
        let picker = unsafe {
            PHPickerViewController::init_with_configuration(
                PHPickerViewController::alloc(mtm),
                &configuration,
            )
        };
        let delegate = PickerDelegate::new(mtm, Pending::Media(done, kind));
        // SAFETY: the delegate lives in `LIVE` until it answers.
        unsafe { picker.set_delegate(Some(ProtocolObject::from_ref(&*delegate))) };
        // Swiping the sheet away dismisses it without a pick.
        if let Some(presentation) = picker.presentationController() {
            // SAFETY: the delegate is weak here too, and lives in `LIVE`
            // until it answers.
            unsafe { presentation.setDelegate(Some(ProtocolObject::from_ref(&*delegate))) };
        }
        present(mtm, &picker, delegate);
    });
}

pub(crate) fn save(dialog: FileDialog, contents: Vec<u8>, done: Done<Option<FileLocation>>) {
    let name = dialog.suggested_name().unwrap_or("Untitled");
    let (folder, copy) = match temporary_copy(name, &contents) {
        Ok(copy) => copy,
        Err(error) => return done(Err(error)),
    };
    on_main(move |mtm| {
        let Some(url) = NSURL::from_file_path(&copy) else {
            let _ = std::fs::remove_dir_all(&folder);
            return done(Err(ServiceError::Failed(
                "the export path is not a file URL".into(),
            )));
        };
        let picker = UIDocumentPickerViewController::initForExportingURLs_asCopy(
            UIDocumentPickerViewController::alloc(mtm),
            &NSArray::from_retained_slice(&[url]),
            true,
        );
        present_documents(mtm, picker, Pending::Save(done, folder));
    });
}

/// What a picker answers once the user chose or dismissed it.
enum Pending {
    Open(Done<Vec<PickedFile>>),
    /// The folder of the exported copy, removed once the picker closes.
    Save(Done<Option<FileLocation>>, PathBuf),
    Media(Done<Vec<PickedFile>>, MediaKind),
}

impl Pending {
    fn fail(self, error: ServiceError) {
        match self {
            Self::Open(done) | Self::Media(done, _) => done(Err(error)),
            Self::Save(done, folder) => {
                let _ = std::fs::remove_dir_all(folder);
                done(Err(error));
            }
        }
    }
}

thread_local! {
    /// A picker holds its delegate weakly; open pickers' delegates live
    /// here until they answer.
    static LIVE: RefCell<Vec<Retained<PickerDelegate>>> = const { RefCell::new(Vec::new()) };
}

// The PhotosUI picker's delegate protocol. The macro documents the trait
// it generates without a safety section.
#[allow(clippy::missing_safety_doc)]
mod protocol {
    use super::*;

    extern_protocol!(
        pub(super) unsafe trait PHPickerViewControllerDelegate:
            NSObjectProtocol + MainThreadOnly
        {
            #[unsafe(method(picker:didFinishPicking:))]
            #[unsafe(method_family = none)]
            fn picker_did_finish_picking(
                &self,
                picker: &PHPickerViewController,
                results: &NSArray<PHPickerResult>,
            );
        }
    );
}
use protocol::PHPickerViewControllerDelegate;

extern_class!(
    /// PhotosUI's media picker, a view controller.
    // SAFETY: PHPickerViewController subclasses UIViewController, and UIKit
    // uses it on the main thread only.
    #[unsafe(super(UIViewController, UIResponder, NSObject))]
    #[thread_kind = MainThreadOnly]
    struct PHPickerViewController;
);

extern_conformance!(
    // SAFETY: every NSObject subclass conforms to NSObjectProtocol.
    unsafe impl NSObjectProtocol for PHPickerViewController {}
);

impl PHPickerViewController {
    extern_methods!(
        #[unsafe(method(initWithConfiguration:))]
        #[unsafe(method_family = init)]
        unsafe fn init_with_configuration(
            this: Allocated<Self>,
            configuration: &PHPickerConfiguration,
        ) -> Retained<Self>;

        #[unsafe(method(setDelegate:))]
        #[unsafe(method_family = none)]
        unsafe fn set_delegate(
            &self,
            delegate: Option<&ProtocolObject<dyn PHPickerViewControllerDelegate>>,
        );
    );
}

define_class!(
    // SAFETY: NSObject has no subclassing requirements; the ivars are
    // dropped by the class and there is no `Drop` impl.
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "VisoFilePickerDelegate"]
    #[ivars = RefCell<Option<Pending>>]
    struct PickerDelegate;

    // SAFETY: NSObject's conformance, inherited.
    unsafe impl NSObjectProtocol for PickerDelegate {}

    // SAFETY: each method has the signature the protocol declares.
    unsafe impl UIDocumentPickerDelegate for PickerDelegate {
        #[unsafe(method(documentPicker:didPickDocumentsAtURLs:))]
        fn did_pick(&self, _picker: &UIDocumentPickerViewController, urls: &NSArray<NSURL>) {
            self.picked_documents(urls);
        }

        #[unsafe(method(documentPickerWasCancelled:))]
        fn was_cancelled(&self, _picker: &UIDocumentPickerViewController) {
            self.cancel();
        }
    }

    // SAFETY: as above.
    unsafe impl PHPickerViewControllerDelegate for PickerDelegate {
        #[unsafe(method(picker:didFinishPicking:))]
        fn did_finish_picking(
            &self,
            picker: &PHPickerViewController,
            results: &NSArray<PHPickerResult>,
        ) {
            // The media picker leaves dismissing itself to its delegate.
            picker.dismissViewControllerAnimated_completion(true, None);
            self.picked_media(results);
        }
    }

    // SAFETY: as above.
    unsafe impl UIAdaptivePresentationControllerDelegate for PickerDelegate {
        #[unsafe(method(presentationControllerDidDismiss:))]
        fn did_dismiss(&self, _controller: &UIPresentationController) {
            self.cancel();
        }
    }
);

impl PickerDelegate {
    fn new(mtm: MainThreadMarker, pending: Pending) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(RefCell::new(Some(pending)));
        // SAFETY: `init` is NSObject's designated initializer.
        unsafe { msg_send![super(this), init] }
    }

    /// The pending answer, once: the delegate is done with after this.
    fn take(&self) -> Option<Pending> {
        let pending = self.ivars().borrow_mut().take();
        LIVE.with(|live| live.borrow_mut().retain(|d| !std::ptr::eq(&**d, self)));
        pending
    }

    fn cancel(&self) {
        if let Some(pending) = self.take() {
            pending.fail(ServiceError::Cancelled);
        }
    }

    fn picked_documents(&self, urls: &NSArray<NSURL>) {
        let paths: Vec<PathBuf> = urls.iter().filter_map(|url| url.to_file_path()).collect();
        match self.take() {
            Some(Pending::Open(done) | Pending::Media(done, _)) => in_background(move || {
                // The picker hands out temporary copies: keep the contents,
                // not the path.
                let files = read_paths(paths.clone(), false);
                for path in paths {
                    let _ = std::fs::remove_file(path);
                }
                done(files);
            }),
            Some(Pending::Save(done, folder)) => {
                let _ = std::fs::remove_dir_all(folder);
                done(Ok(paths.into_iter().next().map(FileLocation::Path)));
            }
            None => {}
        }
    }

    fn picked_media(&self, results: &NSArray<PHPickerResult>) {
        let (done, kind) = match self.take() {
            Some(Pending::Media(done, kind)) => (done, kind),
            Some(other) => return other.fail(ServiceError::Cancelled),
            None => return,
        };
        let Some(result) = results.firstObject() else {
            return done(Err(ServiceError::Cancelled));
        };
        // SAFETY: a picker result always has an item provider.
        let provider = unsafe { result.itemProvider() };
        let Some(type_identifier) = media_type_identifier(&provider, kind) else {
            return done(Err(ServiceError::Failed(
                "the picked item has no loadable representation".into(),
            )));
        };
        let suggested = provider.suggestedName().map(|name| name.to_string());
        // The provider may call the handler on any queue; the first call
        // answers, and a handler dropped uncalled cancels.
        let done = Mutex::new(Some(done));
        let handler = RcBlock::new(move |url: *mut NSURL, error: *mut NSError| {
            let Some(done) = done.lock().unwrap_or_else(|e| e.into_inner()).take() else {
                return;
            };
            // SAFETY: the provider passes a valid URL or nil, and a valid
            // error or nil, both alive for this call.
            let (url, error) = unsafe { (url.as_ref(), error.as_ref()) };
            done(match (url, error) {
                (_, Some(error)) => Err(ServiceError::Failed(
                    error.localizedDescription().to_string(),
                )),
                // The file is removed once the handler returns: read it now.
                (Some(url), None) => read_media(url, suggested.as_deref()).map(|file| vec![file]),
                (None, None) => Err(ServiceError::Failed(
                    "the picked item could not be loaded".into(),
                )),
            });
        });
        // SAFETY: the handler takes the URL and error the provider passes;
        // the returned progress only observes the load, which goes on
        // without it.
        let _ = unsafe {
            provider.loadFileRepresentationForTypeIdentifier_completionHandler(
                &type_identifier,
                &handler,
            )
        };
    }
}

fn present_documents(
    mtm: MainThreadMarker,
    picker: Retained<UIDocumentPickerViewController>,
    pending: Pending,
) {
    let delegate = PickerDelegate::new(mtm, pending);
    picker.setDelegate(Some(ProtocolObject::from_ref(&*delegate)));
    picker.setShouldShowFileExtensions(true);
    present(mtm, &picker, delegate);
}

/// Present `controller`, its delegate kept alive until it answers.
fn present(
    mtm: MainThreadMarker,
    controller: &UIViewController,
    delegate: Retained<PickerDelegate>,
) {
    match presenter(mtm) {
        Ok(top) => {
            LIVE.with(|live| live.borrow_mut().push(delegate));
            top.presentViewController_animated_completion(controller, true, None);
        }
        Err(error) => {
            if let Some(pending) = delegate.take() {
                pending.fail(error);
            }
        }
    }
}

/// The controller a picker is presented from: the key window's root, or
/// whatever it already presents.
fn presenter(mtm: MainThreadMarker) -> ServiceResult<Retained<UIViewController>> {
    let app = UIApplication::sharedApplication(mtm);
    let window = app
        .connectedScenes()
        .iter()
        .filter_map(|scene| scene.downcast::<UIWindowScene>().ok())
        .find_map(|scene| scene.keyWindow());
    #[allow(deprecated)]
    let window = window.or_else(|| app.keyWindow());
    let mut top = window
        .and_then(|w| w.rootViewController())
        .ok_or_else(|| ServiceError::Failed("no window to present from".into()))?;
    while let Some(next) = top.presentedViewController() {
        top = next;
    }
    Ok(top)
}

/// The document picker for media, before the media picker exists.
fn media_document_picker(
    mtm: MainThreadMarker,
    kind: MediaKind,
) -> Retained<UIDocumentPickerViewController> {
    // SAFETY: immutable framework constants.
    let types: Vec<&UTType> = unsafe {
        match kind {
            MediaKind::Image => vec![UTTypeImage],
            MediaKind::Video => vec![UTTypeMovie],
            MediaKind::ImageOrVideo => vec![UTTypeImage, UTTypeMovie],
        }
    };
    UIDocumentPickerViewController::initForOpeningContentTypes_asCopy(
        UIDocumentPickerViewController::alloc(mtm),
        &NSArray::from_slice(&types),
        true,
    )
}

fn media_filter(kind: MediaKind) -> Retained<PHPickerFilter> {
    // SAFETY: the framework's own filters, combined as it documents.
    unsafe {
        match kind {
            MediaKind::Image => PHPickerFilter::imagesFilter(),
            MediaKind::Video => PHPickerFilter::videosFilter(),
            MediaKind::ImageOrVideo => {
                let both = [
                    PHPickerFilter::imagesFilter(),
                    PHPickerFilter::videosFilter(),
                ];
                PHPickerFilter::anyFilterMatchingSubfilters(&NSArray::from_retained_slice(&both))
            }
        }
    }
}

/// Which representation of a picked item to load: an image when images are
/// asked for and the item has one (the still of a live photo), else a
/// movie, else whatever it offers first.
fn media_type_identifier(provider: &NSItemProvider, kind: MediaKind) -> Option<Retained<NSString>> {
    // SAFETY: immutable framework constants.
    let (image, movie) = unsafe { (UTTypeImage, UTTypeMovie) };
    let has = |ty: &UTType| provider.hasItemConformingToTypeIdentifier(&ty.identifier());
    if kind.is_image() && has(image) {
        Some(image.identifier())
    } else if kind.is_video() && has(movie) {
        Some(movie.identifier())
    } else {
        provider.registeredTypeIdentifiers().firstObject()
    }
}

/// Read a loaded media file, named after the item with the file's
/// extension.
fn read_media(url: &NSURL, suggested: Option<&str>) -> ServiceResult<PickedFile> {
    let path = url
        .to_file_path()
        .ok_or_else(|| ServiceError::Failed("the media is not a file".into()))?;
    let path = regular_file(path)?;
    let contents = std::fs::read(&path).map_err(|e| ServiceError::Failed(e.to_string()))?;
    let file_name = path.file_name().and_then(OsStr::to_str).unwrap_or("media");
    let name = match (suggested, path.extension().and_then(OsStr::to_str)) {
        (Some(stem), Some(extension)) if Path::new(stem).extension().is_none() => {
            format!("{stem}.{extension}")
        }
        (Some(name), _) => name.to_owned(),
        (None, _) => file_name.to_owned(),
    };
    Ok(PickedFile {
        name,
        location: None,
        contents,
    })
}

/// `path` itself when it is a file; for a package (a live photo's bundle,
/// say) the image in it, else the movie, else any file.
fn regular_file(path: PathBuf) -> ServiceResult<PathBuf> {
    let failed = |e: std::io::Error| ServiceError::Failed(e.to_string());
    if std::fs::metadata(&path).map_err(failed)?.is_file() {
        return Ok(path);
    }
    let priority = |file: &Path| {
        let ty = file
            .extension()
            .and_then(OsStr::to_str)
            .and_then(|e| UTType::typeWithFilenameExtension(&NSString::from_str(e)));
        // SAFETY: immutable framework constants.
        let (image, movie) = unsafe { (UTTypeImage, UTTypeMovie) };
        match ty {
            Some(ty) if ty.conformsToType(image) => 3,
            Some(ty) if ty.conformsToType(movie) => 2,
            _ => 1,
        }
    };
    std::fs::read_dir(&path)
        .map_err(failed)?
        .flatten()
        .map(|entry| entry.path())
        .filter(|file| file.is_file())
        .max_by_key(|file| priority(file))
        .ok_or_else(|| ServiceError::Failed("the picked package holds no file".into()))
}

/// Write `contents` as `name` in a folder of its own under the temporary
/// directory: the folder, and the file.
fn temporary_copy(name: &str, contents: &[u8]) -> ServiceResult<(PathBuf, PathBuf)> {
    let failed = |e: std::io::Error| ServiceError::Failed(e.to_string());
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let folder = std::env::temp_dir().join(format!("viso-file-picker-{stamp}"));
    std::fs::create_dir_all(&folder).map_err(failed)?;
    let copy = folder.join(name);
    if let Err(e) = std::fs::write(&copy, contents) {
        let _ = std::fs::remove_dir_all(&folder);
        return Err(failed(e));
    }
    Ok((folder, copy))
}
