//! Barcodes and QR codes: read in the pictures the cameras capture as they
//! come, or in a picture or an image file; each [`Code`] with its format,
//! its text and its corners in the picture.
//!
//! ```no_run
//! use viso_scanner::{Format, Options, Scanner};
//!
//! # async fn scan() {
//! // While a `CameraView` shows the camera:
//! let mut scanner = Scanner::start(Options::new().formats(&[Format::Qr, Format::Ean13]));
//! let scan = scanner.next().await;
//! for code in &scan.codes {
//!     println!("{} {}", code.format.as_str(), code.text);
//! }
//! # }
//! ```
//!
//! [`read`] reads a picture already in memory, on the calling thread;
//! [`read_image`] an image file, on a thread of its own, answering a
//! [`Reply`], a one-shot future that needs no async runtime.
//!
//! With the `dsl` feature, [`dsl`] is the `viso::scanner` library `.vs`
//! views import: its `CodeScanner` shows the camera with a viewfinder,
//! outlines the codes it sees and reports each one, with no Rust of the
//! app's own.
//!
//! # Platforms
//!
//! | Platform | Reader |
//! |---|---|
//! | macOS, iOS, tvOS, visionOS | Vision (`VNDetectBarcodesRequest`) |
//! | Android, Windows, Linux, the BSDs | rxing, a pure-Rust port of ZXing, on a thread of its own |
//! | Web | rxing, on the page's thread, five pictures a second, at most 800 texels across |
//!
//! The pictures come from `viso-camera`'s taps; the app names why it uses
//! the camera in `Viso.toml` (`[package.permissions] camera`), as for any
//! `CameraView`.
//!
//! Both read every [`Format`]. Vision reads Codabar, DataBar and Micro QR
//! from macOS 12 and iOS 15, and a system without them leaves them unread;
//! it also reads the limited DataBar and the micro PDF417, which rxing does
//! not. A UPC-A comes as [`Format::UpcA`] on both, its twelve digits. A
//! code's text is what it holds as text; a binary payload is not handed
//! over.

mod code;
#[cfg(feature = "dsl")]
pub mod dsl;
#[cfg(test)]
mod fixtures;
mod picture;
mod read;
mod scanner;
#[cfg(feature = "dsl")]
mod widget;

pub use code::{Code, Format, Point};
#[cfg(feature = "dsl")]
pub use dsl::{NATIVES, WIDGETS};
pub use picture::{Picture, Pixels};
pub use read::{read, read_image};
pub use scanner::{Next, Options, Scan, Scanner};
pub use viso_camera::CameraFacing;
pub use viso_common::{Reply, ServiceError, ServiceResult};
