//! Print a PDF document through the operating system's own print system.
//!
//! A [`PrintJob`] carries the bytes of a PDF document, however they were
//! made, and an optional title. [`PrintJob::print`] shows the platform's
//! print dialog and hands back a [`Reply`] at once, which the OS answers
//! once the user is done. A reply is a future any executor can await, and
//! code without one takes the answer through [`Reply::try_take`].
//!
//! ```no_run
//! # fn run(pdf: Vec<u8>) {
//! let mut reply = viso_print::PrintJob::new(pdf).title("Invoice").print();
//! // Later, or `.await` it:
//! match reply.try_take() {
//!     Some(Ok(())) => println!("sent to the printer"),
//!     Some(Err(viso_print::ServiceError::Cancelled)) => println!("cancelled"),
//!     Some(Err(e)) => println!("could not print: {e}"),
//!     None => println!("the dialog is still open"),
//! }
//! # }
//! ```
//!
//! Every answer is a [`ServiceResult`]: `Ok(())` once the document was
//! handed to the print system, [`ServiceError::Cancelled`] when the user
//! dismissed the dialog, [`ServiceError::Unsupported`] where the platform
//! has no print system to reach, and [`ServiceError::Failed`] for bytes that
//! are not a PDF document or an error the OS reported.
//! [`is_supported`] tells ahead of time whether printing is available.
//!
//! ## Platforms
//!
//! * **macOS**: PDFKit's print operation (`PDFDocument
//!   printOperationForPrintInfo:scalingMode:autoRotate:`), scaled down to
//!   fit the paper. With a key window the print panel is a sheet on it and
//!   the answer arrives when the sheet closes; without one the panel is
//!   app-modal, and `print` returns only once the user closed it.
//!   `Ok` means the job was spooled (or saved, for "Save as PDF");
//!   AppKit reports a failed job the same way as a cancelled one, so both
//!   are `Cancelled`.
//! * **iOS**: `UIPrintInteractionController` with the document as its
//!   printing item, in a popover over the key window on iPad. `Ok` means
//!   the user tapped Print and the job went to the printer.
//! * **Android**: `PrintManager.print` with the crate's own
//!   `PrintDocumentAdapter`, which hands over the document as is; the
//!   system's print preview pages it. `Ok` means the job was queued (or the
//!   "Save as PDF" service took it) once the print UI closed. The crate
//!   carries its own Java class, loaded at run time; the activity comes
//!   from `viso-android-env`. Minimum API 26.
//! * **Windows**: the common print dialog (`PrintDlgEx`), then each page,
//!   rendered by `Windows.Data.Pdf` into a Direct2D command list, goes to
//!   the chosen printer through `ID2D1PrintControl` as vector content, with
//!   the dialog's settings as the job's print ticket. The dialog runs on a
//!   thread of its own, owned by the caller's active window. `Ok` means the
//!   spooler accepted every page.
//! * **Linux**: the XDG desktop portal's `org.freedesktop.portal.Print` on
//!   the session bus: `PreparePrint` shows the desktop's print dialog, then
//!   `Print` hands the portal the document. `Ok` means the portal accepted
//!   the job. Without a portal printing is `Unsupported`.
//! * **Web**: the document is shown in a hidden frame and the browser's
//!   print dialog asked for over it. Browsers do not tell whether the user
//!   printed, so `Ok` means the dialog was asked for. Some browsers (Safari,
//!   and those that download PDFs instead of showing them) cannot print a
//!   PDF in a frame.
//!
//! AppKit and UIKit show their dialogs on the main thread; a job printed
//! from another thread is posted to the main queue.

mod os;

use viso_common::reply;
pub use viso_common::{Reply, ServiceError, ServiceResult};

/// Whether this platform can print here: a print system the crate can
/// reach, such as a desktop portal on Linux or a print service on Android.
pub fn is_supported() -> bool {
    os::is_supported()
}

/// A PDF document to print.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PrintJob {
    pdf: Vec<u8>,
    title: Option<String>,
}

impl PrintJob {
    /// A job printing the PDF document `pdf`.
    pub fn new(pdf: impl Into<Vec<u8>>) -> Self {
        Self {
            pdf: pdf.into(),
            title: None,
        }
    }

    /// Names the job: the print queue shows it, and dialogs that have a
    /// title show it there.
    #[must_use]
    pub fn title(mut self, title: impl Into<String>) -> Self {
        self.title = Some(title.into());
        self
    }

    /// The document's bytes.
    pub fn pdf(&self) -> &[u8] {
        &self.pdf
    }

    /// Shows the print dialog for the document. The reply answers once the
    /// user printed or dismissed it.
    pub fn print(self) -> Reply<()> {
        if let Err(error) = check_pdf(&self.pdf) {
            return Reply::err(error);
        }
        let (completer, reply) = reply();
        os::print(self, completer);
        reply
    }

    /// The job's name, a generic one when it has no title.
    #[cfg_attr(
        not(any(
            target_os = "android",
            target_os = "ios",
            target_os = "linux",
            target_os = "windows",
            target_arch = "wasm32"
        )),
        allow(dead_code)
    )]
    pub(crate) fn name(&self) -> &str {
        match self.title.as_deref().map(str::trim) {
            Some(title) if !title.is_empty() => title,
            _ => "Document",
        }
    }
}

/// Whether `bytes` start like a PDF document: the `%PDF-` header within the
/// first kilobyte, as readers accept it.
fn check_pdf(bytes: &[u8]) -> ServiceResult<()> {
    if bytes.is_empty() {
        return Err(ServiceError::Failed("the document is empty".into()));
    }
    let head = &bytes[..bytes.len().min(1024)];
    if head.windows(5).any(|w| w == b"%PDF-") {
        Ok(())
    } else {
        Err(ServiceError::Failed("the document is not a PDF".into()))
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// A two-page PDF document: US Letter, then A4 landscape.
    pub(crate) fn sample_pdf() -> Vec<u8> {
        let page = |text: &str| format!("BT /F1 36 Tf 72 400 Td ({text}) Tj ET");
        let first = page("viso-print page one");
        let second = page("viso-print page two");
        let objects = [
            "<< /Type /Catalog /Pages 2 0 R >>".to_owned(),
            "<< /Type /Pages /Kids [3 0 R 4 0 R] /Count 2 >>".to_owned(),
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 5 0 R \
             /Resources << /Font << /F1 7 0 R >> >> >>"
                .to_owned(),
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 842 595] /Contents 6 0 R \
             /Resources << /Font << /F1 7 0 R >> >> >>"
                .to_owned(),
            format!("<< /Length {} >>\nstream\n{first}\nendstream", first.len()),
            format!(
                "<< /Length {} >>\nstream\n{second}\nendstream",
                second.len()
            ),
            "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_owned(),
        ];
        let mut pdf = b"%PDF-1.4\n".to_vec();
        let mut offsets = Vec::new();
        for (index, object) in objects.iter().enumerate() {
            offsets.push(pdf.len());
            pdf.extend_from_slice(format!("{} 0 obj\n{object}\nendobj\n", index + 1).as_bytes());
        }
        let xref = pdf.len();
        pdf.extend_from_slice(
            format!("xref\n0 {}\n0000000000 65535 f \n", objects.len() + 1).as_bytes(),
        );
        for offset in offsets {
            pdf.extend_from_slice(format!("{offset:010} 00000 n \n").as_bytes());
        }
        pdf.extend_from_slice(
            format!(
                "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n",
                objects.len() + 1
            )
            .as_bytes(),
        );
        pdf
    }

    #[test]
    fn a_pdf_passes_the_check() {
        assert_eq!(check_pdf(&sample_pdf()), Ok(()));
        assert_eq!(check_pdf(b"\xef\xbb\xbf%PDF-1.7\n"), Ok(()));
    }

    #[test]
    fn other_bytes_fail_at_once() {
        let mut empty = PrintJob::new(Vec::new()).print();
        assert!(matches!(
            empty.try_take(),
            Some(Err(ServiceError::Failed(_)))
        ));
        let mut text = PrintJob::new(b"hello".to_vec()).print();
        assert!(matches!(
            text.try_take(),
            Some(Err(ServiceError::Failed(_)))
        ));
    }

    #[test]
    fn a_job_without_a_title_has_a_generic_name() {
        assert_eq!(PrintJob::new(sample_pdf()).name(), "Document");
        assert_eq!(PrintJob::new(sample_pdf()).title("  ").name(), "Document");
        assert_eq!(
            PrintJob::new(sample_pdf()).title("Invoice").name(),
            "Invoice"
        );
    }
}
