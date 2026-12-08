//! A report sent as a multipart form: its minidump as
//! `upload_file_minidump`, which Breakpad, Crashpad and Sentry servers
//! take, what the system recorded of it as `attachment`, the report itself
//! as `report.json`, and what it says as fields.

use std::fmt;

use viso_net::{Client, Form};

use crate::Report;

/// Why a report was not sent.
#[derive(Debug)]
pub struct SendError(pub viso_net::Error);

impl fmt::Display for SendError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "the crash report was not sent: {}", self.0)
    }
}

impl std::error::Error for SendError {}

/// The program's name, as a report's `product`.
fn product() -> String {
    std::env::current_exe()
        .ok()
        .and_then(|p| p.file_stem().map(|s| s.to_string_lossy().into_owned()))
        .unwrap_or_default()
}

impl Report {
    /// The form it is sent as.
    fn form(&self) -> Form {
        let mut form = Form::new()
            .text("product", product())
            .text("version", self.version())
            .text("kind", self.kind().name())
            .text("message", self.message())
            .bytes("report", "report.json", "application/json", self.json());
        if let Some(dump) = self.minidump() {
            form = form.file("upload_file_minidump", dump, "application/octet-stream");
        }
        if let Some(attachment) = self.attachment() {
            let kind = match attachment.extension().and_then(|e| e.to_str()) {
                Some("json") => "application/json",
                Some("txt") => "text/plain",
                _ => "application/octet-stream",
            };
            form = form.file("attachment", attachment, kind);
        }
        form
    }

    /// Sends it to `url`. It is kept: [`Report::remove`] it once sent.
    pub async fn send(&self, url: &str) -> Result<(), SendError> {
        self.send_with(&Client::builder().build(), url).await
    }

    /// Sends it to `url` through `client`: its headers, such as a key the
    /// server asks for, and its interceptors.
    pub async fn send_with(&self, client: &Client, url: &str) -> Result<(), SendError> {
        client
            .post(url)
            .multipart(self.form())
            .send()
            .await
            .map(drop)
            .map_err(SendError)
    }
}
