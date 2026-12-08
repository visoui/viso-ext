//! `viso-crash` — crash reports for Viso apps.
//!
//! [`install`] first thing in `main` and every crash after leaves a report.
//! A Rust panic is written as it happens: its message, place, thread and
//! backtrace. A native crash, such as a bad access, an abort or an illegal
//! instruction, is written as a minidump: the state of every thread, which
//! the program's debug symbols turn into a backtrace. Each report carries the app's version, the last lines the app
//! logged ([`breadcrumb`], or the `log` crate with the `log` feature) and
//! the tags it set ([`set_tag`]).
//!
//! ```ignore
//! fn main() {
//!     let crashes = viso_crash::install(
//!         viso_crash::Config::new().send_to("https://crash.example.com/notes"),
//!     );
//!     viso::run::<App>();
//! }
//! ```
//!
//! The reports wait in the app's data folder until a later launch sends them:
//! [`Config::send_to`] sends those of earlier runs as the app starts,
//! [`Crashes::send_all`] when the app chooses, or the app reads each
//! [`Report`] and sends it its own way. A report goes as a multipart form:
//! its minidump as `upload_file_minidump`, as Breakpad, Crashpad and
//! Sentry servers take them, and the report as `report.json`.
//!
//! On macOS, Windows and Linux a native crash is written by a monitor: the
//! app's program started again, which is why `install` must come before
//! anything else in `main`. In that process `install` never returns. On iOS
//! and Android only panics are caught; the web keeps no files, so no report
//! is kept there.
//!
//! With the `dsl` feature, the `viso::crash` library gives a `.vs` view the
//! reports to offer and send: see [`dsl`].

mod panic;
mod report;
mod send;

#[cfg(any(target_os = "macos", windows, target_os = "linux"))]
mod monitor;

#[cfg(feature = "dsl")]
pub mod dsl;

#[cfg(feature = "log")]
mod logger;

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

pub use report::{CrashKind, Report};
pub use send::SendError;

#[cfg(feature = "log")]
pub use logger::Logger;

#[cfg(feature = "dsl")]
pub use dsl::NATIVES;

/// How many lines a report keeps from before the crash.
pub(crate) const KEPT_LINES: usize = 50;

/// How crashes are caught and kept.
#[derive(Debug, Clone)]
pub struct Config {
    dir: Option<PathBuf>,
    send_to: Option<String>,
    keep: usize,
    native: bool,
}

impl Default for Config {
    fn default() -> Config {
        Config {
            dir: None,
            send_to: None,
            keep: 20,
            native: true,
        }
    }
}

impl Config {
    pub fn new() -> Config {
        Config::default()
    }

    /// Keeps the reports in `dir`, rather than `crashes` in the app's
    /// local data folder.
    pub fn dir(mut self, dir: impl Into<PathBuf>) -> Config {
        self.dir = Some(dir.into());
        self
    }

    /// Sends the reports of earlier runs to `url` as the app starts, on a
    /// thread of their own, each deleted once the server takes it.
    pub fn send_to(mut self, url: impl Into<String>) -> Config {
        self.send_to = Some(url.into());
        self
    }

    /// Keeps at most `keep` reports, the oldest deleted first: 20 unless
    /// told.
    pub fn keep(mut self, keep: usize) -> Config {
        self.keep = keep.max(1);
        self
    }

    /// Whether native crashes are caught, by a monitor process on macOS,
    /// Windows and Linux: on unless told.
    pub fn native(mut self, native: bool) -> Config {
        self.native = native;
        self
    }
}

/// The app's crash reports, in the folder they are kept in.
#[derive(Debug, Clone)]
pub struct Crashes {
    dir: PathBuf,
    native: bool,
}

static INSTALLED: OnceLock<Crashes> = OnceLock::new();

/// Catches the crashes of this run and keeps their reports, as `config`
/// says. Call it first in `main`: in the process a native crash's monitor
/// runs in, it never returns. Called again, it answers the first.
pub fn install(config: Config) -> Crashes {
    #[cfg(any(target_os = "macos", windows, target_os = "linux"))]
    monitor::serve_if_monitor();
    if let Some(installed) = INSTALLED.get() {
        return installed.clone();
    }
    let dir = config.dir.clone().unwrap_or_else(default_dir);
    report::prune(&dir, config.keep);
    // The web keeps no files, so there is nothing to send there.
    #[cfg(not(target_arch = "wasm32"))]
    let earlier = report::list(&dir);
    panic::install(dir.clone());
    #[cfg(any(target_os = "macos", windows, target_os = "linux"))]
    let native = config.native && monitor::start(&dir);
    #[cfg(not(any(target_os = "macos", windows, target_os = "linux")))]
    let native = false;
    let crashes = Crashes { dir, native };
    let crashes = INSTALLED.get_or_init(|| crashes).clone();
    #[cfg(not(target_arch = "wasm32"))]
    if let Some(url) = config.send_to
        && !earlier.is_empty()
    {
        let _ = std::thread::Builder::new()
            .name("viso-crash send".into())
            .spawn(move || {
                for report in earlier {
                    if viso_net::block_on(report.send(&url)).is_ok() {
                        let _ = report.remove();
                    }
                }
            });
    }
    crashes
}

/// The folder reports are kept in when the app names none: `crashes` in
/// the app's local data folder, under the program's name on a desktop.
fn default_dir() -> PathBuf {
    let base = viso_dir::BaseDirs::new()
        .map(|dirs| dirs.data_local_dir().to_owned())
        .unwrap_or_else(std::env::temp_dir);
    let desktop = cfg!(any(target_os = "macos", windows, target_os = "linux"));
    let program = std::env::current_exe()
        .ok()
        .and_then(|p| p.file_stem().map(|s| s.to_string_lossy().into_owned()));
    match program {
        Some(program) if desktop => base.join(program).join("crashes"),
        _ => base.join("crashes"),
    }
}

impl Crashes {
    /// The reports in `dir`, read without catching anything.
    pub fn at(dir: impl Into<PathBuf>) -> Crashes {
        Crashes {
            dir: dir.into(),
            native: false,
        }
    }

    /// What [`install`] answered, if it ran.
    pub fn installed() -> Option<Crashes> {
        INSTALLED.get().cloned()
    }

    /// The folder the reports are in.
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// Whether native crashes of this run are caught.
    pub fn catches_native(&self) -> bool {
        self.native
    }

    /// The reports kept, oldest first.
    pub fn reports(&self) -> Vec<Report> {
        report::list(&self.dir)
    }

    /// Sends every report to `url`, each deleted once the server takes it:
    /// how many were sent. It stops at the first the server refuses.
    pub async fn send_all(&self, url: &str) -> Result<usize, SendError> {
        self.send_all_with(&viso_net::Client::builder().build(), url)
            .await
    }

    /// Sends every report to `url` through `client`, such as one adding
    /// the key the server asks for: as [`send_all`](Self::send_all).
    pub async fn send_all_with(
        &self,
        client: &viso_net::Client,
        url: &str,
    ) -> Result<usize, SendError> {
        let mut sent = 0;
        for report in self.reports() {
            report.send_with(client, url).await?;
            let _ = report.remove();
            sent += 1;
        }
        Ok(sent)
    }
}

static BREADCRUMBS: Mutex<VecDeque<String>> = Mutex::new(VecDeque::new());
static TAGS: Mutex<Vec<(String, String)>> = Mutex::new(Vec::new());

/// Keeps `line` for a crash's report: the newest 50 go with it.
pub fn breadcrumb(line: impl Into<String>) {
    let line = line.into();
    #[cfg(any(target_os = "macos", windows, target_os = "linux"))]
    monitor::tell(monitor::BREADCRUMB, line.as_bytes());
    let mut lines = BREADCRUMBS.lock().unwrap_or_else(|e| e.into_inner());
    if lines.len() == KEPT_LINES {
        lines.pop_front();
    }
    lines.push_back(line);
}

/// Sets the tag `key` every report after carries, such as the build's
/// channel or the screen the user was on.
pub fn set_tag(key: impl Into<String>, value: impl Into<String>) {
    let (key, value) = (key.into(), value.into());
    #[cfg(any(target_os = "macos", windows, target_os = "linux"))]
    monitor::tell(monitor::TAG, format!("{key}\0{value}").as_bytes());
    let mut tags = TAGS.lock().unwrap_or_else(|e| e.into_inner());
    tags.retain(|(k, _)| *k != key);
    tags.push((key, value));
}

pub(crate) fn breadcrumbs() -> Vec<String> {
    let lines = BREADCRUMBS.lock().unwrap_or_else(|e| e.into_inner());
    lines.iter().cloned().collect()
}

pub(crate) fn tags() -> Vec<(String, String)> {
    TAGS.lock().unwrap_or_else(|e| e.into_inner()).clone()
}

/// Has the monitor write a minidump for the panic whose report is `id`.
pub(crate) fn native_dump_for_panic(id: &str) -> bool {
    #[cfg(any(target_os = "macos", windows, target_os = "linux"))]
    return monitor::dump_panic(id);
    #[cfg(not(any(target_os = "macos", windows, target_os = "linux")))]
    {
        let _ = id;
        false
    }
}
