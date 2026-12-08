//! `viso::scanner` for `.vs` views (the `dsl` feature): a `CodeScanner`
//! that shows the camera and reports each code it reads, and the codes in
//! an image file, with no Rust of the app's own.
//!
//! ```vs
//! export component Scan {
//!     state found = "Point the camera at a code"
//!     state scanning = true
//!
//!     view {
//!         Column {
//!             CodeScanner {
//!                 formats: ["qr", "ean_13"]
//!                 playing: scanning
//!                 width: 320dp
//!                 height: 320dp
//!                 on scanned(code) {
//!                     found = "{code.format}: {code.text}"
//!                     scanning = false
//!                 }
//!             }
//!             Text(found)
//!             Button("Scan again") {
//!                 on click { scanning = true }
//!             }
//!         }
//!     }
//! }
//! ```
//!
//! `CodeScanner` shows the camera covering its box (the back one unless
//! `facing` says), a viewfinder over it unless `viewfinder: false`, and an
//! outline round each code of its `formats` (every one when none) in the
//! viewfinder; `scanned` reports each code as it comes into view, once
//! until it has been out of view for a second. `playing: false` lets the
//! camera go, and with it the scanning; `mirror` shows it mirrored or not,
//! as a `CameraView`'s.
//!
//! `scan_file(path, formats)` reads the codes in the image file at `path`.
//! A [`Code`]'s corners are in the picture's texels, from its top left.

use viso::native::{NativeData, NativeLibrary, NativeWidget, WidgetImpl, native};

use crate::code::Format;

/// The library `.vs` imports as `viso::scanner`.
pub static NATIVES: &[&NativeLibrary] = &[&SCANNER];

/// The library's widget, `CodeScanner`.
pub static WIDGETS: &[WidgetImpl] = &[WidgetImpl {
    name: "CodeScanner",
    new: || Box::<crate::widget::CodeScanner>::default(),
}];

static SCANNER: NativeLibrary = NativeLibrary {
    path: "viso::scanner",
    version: 1,
    functions: &[
        // The codes of `formats` (every one when empty) in the image file
        // at `path`.
        native!(task "scan_file" async |_cx, path: String, formats: Vec<String>| -> Result<Vec<Code>, String> {
            let formats = formats_named(&formats);
            Ok(async move {
                let codes = match (formats, std::fs::read(&path)) {
                    (Err(unknown), _) => return Ok(Err(format!("no format is named {unknown}"))),
                    (_, Err(error)) => return Ok(Err(format!("{path}: {error}"))),
                    (Ok(formats), Ok(bytes)) => crate::read_image(bytes, &formats).await,
                };
                Ok(codes
                    .map(|codes| codes.iter().map(Code::from).collect())
                    .map_err(|e| e.to_string()))
            })
        }),
    ],
    types: &[Code::TYPE, Point::TYPE],
    traits: &[],
    derives: &[],
    widgets: &[NativeWidget::rust("CodeScanner")
        .properties(&[&crate::widget::PROPERTIES])
        .events(&[&crate::widget::EVENTS])],
    session: None,
};

/// Has every `CodeScanner` mounted from now on read only the pictures
/// [`offer`] hands it, not the cameras': for a test.
pub fn offered_only() {
    crate::widget::offered_only();
}

/// Hands `picture`, captured at `time` on a clock that only goes forward,
/// to every `CodeScanner` reading, as a camera would.
pub fn offer(picture: &crate::Picture<'_>, time: std::time::Duration) {
    crate::widget::offer(picture, time);
}

/// A code read ([`crate::Code`]).
#[derive(Debug, Clone, PartialEq, Default, NativeData)]
#[native(path = "viso::scanner::Code")]
pub struct Code {
    /// `qr`, `ean_13`, `code_128`… ([`Format::as_str`]).
    pub format: String,
    pub text: String,
    /// Its corners in the picture, clockwise from the code's own top left.
    pub corners: Vec<Point>,
}

/// A place in a picture, in texels from its top left.
#[derive(Debug, Clone, PartialEq, Default, NativeData)]
#[native(path = "viso::scanner::Point")]
pub struct Point {
    pub x: f64,
    pub y: f64,
}

impl From<&crate::Code> for Code {
    fn from(code: &crate::Code) -> Self {
        Code {
            format: code.format.as_str().to_owned(),
            text: code.text.clone(),
            corners: code
                .corners
                .iter()
                .map(|p| Point {
                    x: f64::from(p.x),
                    y: f64::from(p.y),
                })
                .collect(),
        }
    }
}

/// The formats `names` names, or the first name that names none.
fn formats_named(names: &[String]) -> Result<Vec<Format>, String> {
    names
        .iter()
        .map(|name| Format::from_name(name).ok_or_else(|| name.clone()))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn schema() {
        viso::native::check(NATIVES, "natives.json");
    }

    #[test]
    fn widgets() {
        viso::native::check_widgets(NATIVES, WIDGETS);
    }

    #[test]
    fn formats_go_by_their_names() {
        assert_eq!(
            formats_named(&["qr".into(), "ean_13".into()]),
            Ok(vec![Format::Qr, Format::Ean13])
        );
        assert_eq!(formats_named(&["qr_code".into()]), Err("qr_code".into()));
    }
}
