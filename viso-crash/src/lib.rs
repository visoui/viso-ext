//! `viso-crash` — crash reports for Viso apps.
//!
//! [`install`] first thing in `main` and every crash after leaves a report.
//! A Rust panic is written as it happens: its message, place, thread and
//! backtrace. A native crash, such as a bad access, an abort or an illegal
//! instruction, is written as a minidump on a desktop: the state of every
//! thread, which the program's debug symbols turn into a backtrace. An
//! Objective-C or a Java exception no one caught is written as it happens.
//! On iOS and Android the crashes and hangs the system records are read at
//! a later launch. Each report carries the app's version, the last lines
//! the app logged ([`breadcrumb`], or the `log` crate with the `log`
//! feature) and the tags it set ([`set_tag`]).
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
//! Sentry servers take them, what the system recorded as `attachment`, and
//! the report as `report.json`.
//!
//! On macOS, Windows and Linux a native crash is written by a monitor: the
//! app's program started again, which is why `install` must come before
//! anything else in `main`. In that process `install` never returns. On iOS
//! MetricKit tells of a crash or a hang; on Android 11 and later the
//! system's exit records do. The web keeps no files, so no report is kept
//! there.
//!
//! With the `dsl` feature, the `viso::crash` library gives a `.vs` view the
//! reports to offer and send: see [`dsl`].

mod ending;
mod names;
mod os;
mod panic;
mod report;
mod send;

#[cfg(any(target_os = "ios", all(test, unix)))]
mod metrickit;
#[cfg(any(target_os = "macos", windows, target_os = "linux"))]
mod monitor;
#[cfg(any(target_os = "android", test))]
mod tombstone;
#[cfg(any(target_os = "ios", target_os = "android", all(test, unix)))]
mod trail;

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
    ending::sweep(&dir);
    #[cfg(any(target_os = "ios", target_os = "android"))]
    {
        trail::sweep(&dir);
        trail::open(&dir, report::app_version());
    }
    panic::install(dir.clone());
    #[cfg(any(target_os = "macos", windows, target_os = "linux"))]
    let native = config.native && monitor::start(&dir);
    #[cfg(not(any(target_os = "macos", windows, target_os = "linux")))]
    let native = false;
    #[cfg(target_vendor = "apple")]
    os::apple::install(dir.clone(), config.send_to.clone());
    #[cfg(target_os = "android")]
    os::android::install(dir.clone());
    let crashes = Crashes {
        dir: dir.clone(),
        native,
    };
    let crashes = INSTALLED.get_or_init(|| crashes).clone();
    // The web keeps no files, so there is nothing to send there.
    #[cfg(not(target_arch = "wasm32"))]
    if cfg!(target_os = "android") || config.send_to.is_some() {
        let (send_to, keep) = (config.send_to, config.keep);
        let _ = std::thread::Builder::new()
            .name("viso-crash".into())
            .spawn(move || {
                // Android tells of the ends of earlier runs it recorded.
                #[cfg(target_os = "android")]
                {
                    os::android::collect(&dir);
                    report::prune(&dir, keep);
                }
                #[cfg(not(target_os = "android"))]
                let _ = keep;
                if let Some(url) = send_to {
                    send_each(report::list(&dir), &url);
                }
            });
    }
    crashes
}

/// Sends each of `reports` to `url`, deleting each the server takes.
#[cfg(not(target_arch = "wasm32"))]
fn send_each(reports: Vec<Report>, url: &str) {
    for report in reports {
        if viso_net::block_on(report.send(url)).is_ok() {
            let _ = report.remove();
        }
    }
}

/// Sends `reports` to `url` on a thread of their own.
#[cfg(target_os = "ios")]
pub(crate) fn send_in_background(reports: Vec<Report>, url: String) {
    if reports.is_empty() {
        return;
    }
    let _ = std::thread::Builder::new()
        .name("viso-crash send".into())
        .spawn(move || send_each(reports, &url));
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
    #[cfg(any(target_os = "ios", target_os = "android"))]
    trail::line(&line);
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
    #[cfg(any(target_os = "ios", target_os = "android"))]
    trail::tags(&tags);
}

pub(crate) fn breadcrumbs() -> Vec<String> {
    let lines = BREADCRUMBS.lock().unwrap_or_else(|e| e.into_inner());
    lines.iter().cloned().collect()
}

pub(crate) fn tags() -> Vec<(String, String)> {
    TAGS.lock().unwrap_or_else(|e| e.into_inner()).clone()
}

/// Has the monitor write a minidump for the panic or the exception whose
/// report is `id`.
pub(crate) fn native_dump(id: &str) -> bool {
    #[cfg(any(target_os = "macos", windows, target_os = "linux"))]
    return monitor::dump(id);
    #[cfg(not(any(target_os = "macos", windows, target_os = "linux")))]
    {
        let _ = id;
        false
    }
}
