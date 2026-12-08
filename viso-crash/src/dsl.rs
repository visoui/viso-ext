//! `viso::crash` for `.vs` views (the `dsl` feature): offer the reports of
//! earlier runs to the user, send or discard them, and keep the lines and
//! tags a crash's report carries, with no Rust of the app's own.
//!
//! ```vs
//! import viso::crash::{CrashReport, breadcrumb, discard, reports, send}
//!
//! export component Home {
//!     state kept: List<CrashReport> = reports()
//!
//!     task upload() -> Result<I64, String> {
//!         await send("https://crash.example.com/notes")
//!     }
//!
//!     action report() {
//!         start upload() as uploading {
//!             success (n) { kept = reports() }
//!             error (why) { kept = reports() }
//!         }
//!     }
//!
//!     action forget() {
//!         discard()
//!         kept = reports()
//!     }
//!
//!     view {
//!         Column {
//!             match kept.first() {
//!                 Some(last) => {
//!                     Text("The app closed unexpectedly: {last.message}")
//!                     Button("Send report") { on click: report() }
//!                     Button("Don't send") { on click: forget() }
//!                 }
//!                 None => {}
//!             }
//!             Button("Open note") { on click: breadcrumb("opened a note") }
//!         }
//!     }
//! }
//! ```
//!
//! The library reads the reports [`install`](crate::install) keeps, or
//! those in the folder it would keep them in when it did not run, and
//! sends them through a client of its own. [`use_crashes`] points it at
//! another folder, a test's; [`use_client`] sends through another client,
//! one adding the key the server asks for.

use std::sync::Mutex;

use viso::native::{NativeData, NativeLibrary, native};
use viso_net::Client;

use crate::{Crashes, Report};

/// The library `.vs` imports as `viso::crash`.
pub static NATIVES: &[&NativeLibrary] = &[&CRASH];

static CRASH: NativeLibrary = NativeLibrary {
    path: "viso::crash",
    version: 1,
    functions: &[
        // The reports kept, oldest first: those of earlier runs, and any
        // panic this run caught on a thread it did not end.
        native!(fn "reports" |_cx| -> Vec<CrashReport> {
            Ok(crashes().reports().iter().map(CrashReport::of).collect())
        }),
        // Sends every report to `url` as a multipart form, each deleted
        // once the server takes it: how many were sent. It stops at the
        // first the server refuses, failing with why.
        native!(task "send" async |_cx, url: String| -> Result<i64, String> {
            let crashes = crashes();
            let client = client();
            Ok(async move {
                Ok(crashes
                    .send_all_with(&client, &url)
                    .await
                    .map(|n| i64::try_from(n).unwrap_or(i64::MAX))
                    .map_err(|e| e.0.to_string()))
            })
        }),
        // Deletes every report unsent.
        native!(action "discard" |_cx| -> () {
            for report in crashes().reports() {
                let _ = report.remove();
            }
            Ok(())
        }),
        // Keeps `line` for a crash's report: the newest 50 go with it.
        native!(action "breadcrumb" |_cx, line: String| -> () {
            crate::breadcrumb(line);
            Ok(())
        }),
        // Sets the tag `key` every report after carries.
        native!(action "set_tag" |_cx, key: String, value: String| -> () {
            crate::set_tag(key, value);
            Ok(())
        }),
    ],
    types: &[CrashReport::TYPE],
    traits: &[],
    derives: &[],
    widgets: &[],
    session: None,
};

/// A crash of an earlier run, as a view shows it.
#[derive(Debug, Clone, PartialEq, Default, NativeData)]
#[native(path = "viso::crash::CrashReport")]
pub struct CrashReport {
    pub id: String,
    /// "panic", "native", "exception" or "hang".
    pub kind: String,
    /// A panic's message, a signal's or an exception's name.
    pub message: String,
    /// The version of the app that crashed.
    pub version: String,
    /// When it crashed, in seconds since 1970.
    pub time: i64,
}

impl CrashReport {
    fn of(report: &Report) -> CrashReport {
        let time = report
            .time()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX));
        CrashReport {
            id: report.id().to_owned(),
            kind: report.kind().name().to_owned(),
            message: report.message().to_owned(),
            version: report.version().to_owned(),
            time,
        }
    }
}

static CHOSEN: Mutex<Option<Crashes>> = Mutex::new(None);
static CLIENT: Mutex<Option<Client>> = Mutex::new(None);

/// Have the library read and send the reports of `crashes` from now on.
pub fn use_crashes(crashes: Crashes) {
    *CHOSEN.lock().unwrap_or_else(|e| e.into_inner()) = Some(crashes);
}

/// Have the library send reports through `client` from now on.
pub fn use_client(client: Client) {
    *CLIENT.lock().unwrap_or_else(|e| e.into_inner()) = Some(client);
}

fn crashes() -> Crashes {
    let chosen = CHOSEN.lock().unwrap_or_else(|e| e.into_inner()).clone();
    chosen
        .or_else(Crashes::installed)
        .unwrap_or_else(|| Crashes::at(crate::default_dir()))
}

fn client() -> Client {
    CLIENT
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get_or_insert_with(|| Client::builder().build())
        .clone()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn schema() {
        viso::native::check(NATIVES, "natives.json");
    }
}
