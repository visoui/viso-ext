//! `viso::updater` for `.vs` views (the `dsl` feature): check the app's
//! feed, install the update it offers, and start the new version, with no
//! Rust of the app's own.
//!
//! ```vs
//! import viso::updater::{UpdateInfo, UpdateProgress, check, install, next_progress, restart}
//!
//! export component About {
//!     state offered: String = ""
//!     state percent: I64 = 0
//!     state ready = false
//!
//!     task look() -> Result<UpdateInfo, String> { await check() }
//!     task fetch() -> Result<String, String> { await install() }
//!     task follow(seen: I64) -> UpdateProgress { await next_progress(seen) }
//!
//!     action watch(seen: I64) {
//!         start follow(seen) as following {
//!             success (p) {
//!                 if p.total > 0 { percent = p.received * 100 / p.total }
//!                 watch(p.number)
//!             }
//!         }
//!     }
//!
//!     effect begin {
//!         start look() as looking {
//!             success (u) { if u.available { offered = u.version } }
//!         }
//!     }
//!
//!     action update() {
//!         transaction {
//!             watch(0)
//!             start fetch() as fetching {
//!                 success (version) { ready = true }
//!                 // "corrupt", "not-installed", "not-writable", or why it failed.
//!                 error (why) { offered = "" }
//!             }
//!         }
//!     }
//!
//!     view {
//!         Column {
//!             if offered != "" && !ready { Button("Update to " + offered) { on click: update() } }
//!             if ready { Button("Restart") { on click: restart() } }
//!         }
//!     }
//! }
//! ```
//!
//! The library holds one [`Updater`] for the process, the one
//! [`Updater::from_build`] makes, and the update `check` last found, which
//! `install` downloads, verifies and installs. [`use_updater`] puts another
//! in its place, one fetching from a [`viso_net::Mock`] in a test.

use std::cell::RefCell;
use std::future::poll_fn;
use std::sync::{Arc, Mutex};
use std::task::{Poll, Waker};

use viso::native::{NativeData, NativeLibrary, native};

use crate::{Installed, Update, UpdateError, Updater};

/// The library `.vs` imports as `viso::updater`.
pub static NATIVES: &[&NativeLibrary] = &[&UPDATER];

static UPDATER: NativeLibrary = NativeLibrary {
    path: "viso::updater",
    version: 1,
    functions: &[
        // The update the feed offers: `available` false when it offers no
        // newer version. Fails "unsupported" where the store updates the
        // app, "not-configured" without `[package.update]`,
        // "bad-signature" for an entry not signed with the app's key, or
        // with why.
        native!(task "check" async |_cx| -> Result<UpdateInfo, String> {
            let updater = with(|state| state.updater.clone());
            Ok(async move {
                let Some(updater) = updater else {
                    return Ok(Err("not-configured".to_owned()));
                };
                Ok(match updater.check().await {
                    Ok(update) => {
                        let info = UpdateInfo::of(update.as_ref());
                        with(|state| state.update = update);
                        Ok(info)
                    }
                    Err(error) => Err(reason(&error)),
                })
            })
        }),
        // Downloads the update `check` last found, checks it is the one
        // signed and installs it: the version installed. It runs once the
        // app is started again. Fails "no-update" before a check found
        // one, "corrupt", "not-installed", "not-writable", or with why.
        native!(task "install" async |_cx| -> Result<String, String> {
            let update = with(|state| state.update.clone());
            let progress = with(|state| state.progress.clone());
            Ok(async move {
                let Some(update) = update else {
                    return Ok(Err("no-update".to_owned()));
                };
                progress.reset();
                let reporting = progress.clone();
                let installed = async {
                    let downloaded = update
                        .download_with(move |got, of| reporting.report(got, of))
                        .await?;
                    downloaded.install().await
                }
                .await;
                Ok(match installed {
                    Ok(installed) => {
                        with(|state| state.installed = Some(installed));
                        Ok(update.version().to_owned())
                    }
                    Err(error) => Err(reason(&error)),
                })
            })
        }),
        // The download's progress past the report numbered `seen`, once
        // there is one.
        native!(task "next_progress" async |_cx, seen: i64| -> UpdateProgress {
            let progress = with(|state| state.progress.clone());
            Ok(poll_fn(move |cx| progress.poll_after(seen, cx.waker()).map(Ok)))
        }),
        // Starts the installed update and ends the app; nothing before one
        // is installed.
        native!(action "restart" |_cx| -> () {
            if let Some(installed) = with(|state| state.installed.take()) {
                installed.restart();
            }
            Ok(())
        }),
        // The version the app is, as `package.version` gives it.
        native!(fn "version" |_cx| -> String {
            Ok(with(|state| state.updater.as_ref().map(|u| u.version().to_owned())).unwrap_or_default())
        }),
        // Whether the app updates itself here: a desktop app with
        // `[package.update]`.
        native!(fn "supported" |_cx| -> bool {
            Ok(Updater::is_supported() && with(|state| state.updater.is_some()))
        }),
    ],
    types: &[UpdateInfo::TYPE, UpdateProgress::TYPE],
    traits: &[],
    derives: &[],
    widgets: &[],
    session: None,
};

/// What the feed offers.
#[derive(Debug, Clone, PartialEq, Default, NativeData)]
#[native(path = "viso::updater::UpdateInfo")]
pub struct UpdateInfo {
    /// Whether it offers a newer version for this machine.
    pub available: bool,
    pub version: String,
    /// Its release notes.
    pub notes: String,
    /// The bytes its package is.
    pub size: i64,
}

impl UpdateInfo {
    fn of(update: Option<&Update>) -> UpdateInfo {
        update.map_or_else(UpdateInfo::default, |u| UpdateInfo {
            available: true,
            version: u.version().to_owned(),
            notes: u.notes().to_owned(),
            size: i64::try_from(u.size()).unwrap_or(i64::MAX),
        })
    }
}

/// How far the download is, reported numbered from 1.
#[derive(Debug, Clone, PartialEq, Default, NativeData)]
#[native(path = "viso::updater::UpdateProgress")]
pub struct UpdateProgress {
    pub number: i64,
    /// The bytes received.
    pub received: i64,
    /// The bytes there are.
    pub total: i64,
}

/// What a view hears of why there is no update.
fn reason(error: &UpdateError) -> String {
    match error {
        UpdateError::Unsupported => "unsupported".into(),
        UpdateError::BadSignature => "bad-signature".into(),
        UpdateError::Corrupt => "corrupt".into(),
        UpdateError::NotInstalled(_) => "not-installed".into(),
        UpdateError::NotWritable(_) => "not-writable".into(),
        other => other.to_string(),
    }
}

/// Have the library check and install through `updater` from now on.
pub fn use_updater(updater: Updater) {
    STATE.with(|state| *state.borrow_mut() = Some(State::new(Some(updater))));
}

thread_local! {
    /// The library's updater and what it found: views run on the UI
    /// thread.
    static STATE: RefCell<Option<State>> = const { RefCell::new(None) };
}

fn with<T>(f: impl FnOnce(&mut State) -> T) -> T {
    STATE.with(|state| {
        f(state
            .borrow_mut()
            .get_or_insert_with(|| State::new(Updater::from_build())))
    })
}

struct State {
    updater: Option<Updater>,
    update: Option<Update>,
    installed: Option<Installed>,
    progress: Arc<Progress>,
}

impl State {
    fn new(updater: Option<Updater>) -> State {
        State {
            updater,
            update: None,
            installed: None,
            progress: Arc::default(),
        }
    }
}

/// The download's progress, which the transport's thread reports and the
/// views wait on.
#[derive(Default)]
struct Progress(Mutex<Reported>);

#[derive(Default)]
struct Reported {
    last: UpdateProgress,
    /// The hundredth part of the whole last reported, so a view hears at
    /// most a hundred reports.
    step: i64,
    wakers: Vec<Waker>,
}

impl Progress {
    fn lock(&self) -> std::sync::MutexGuard<'_, Reported> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn reset(&self) {
        let mut reported = self.lock();
        reported.step = -1;
        reported.last.received = 0;
    }

    fn report(&self, received: u64, total: u64) {
        let (received, total) = (
            i64::try_from(received).unwrap_or(i64::MAX),
            i64::try_from(total).unwrap_or(i64::MAX),
        );
        let step = if total > 0 {
            received.saturating_mul(100) / total
        } else {
            0
        };
        let wakers = {
            let mut reported = self.lock();
            if step == reported.step && received < total {
                return;
            }
            reported.step = step;
            reported.last = UpdateProgress {
                number: reported.last.number + 1,
                received,
                total,
            };
            std::mem::take(&mut reported.wakers)
        };
        for waker in wakers {
            waker.wake();
        }
    }

    fn poll_after(&self, seen: i64, waker: &Waker) -> Poll<UpdateProgress> {
        let mut reported = self.lock();
        if reported.last.number > seen {
            return Poll::Ready(reported.last.clone());
        }
        if !reported.wakers.iter().any(|w| w.will_wake(waker)) {
            reported.wakers.push(waker.clone());
        }
        Poll::Pending
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn schema() {
        viso::native::check(NATIVES, "natives.json");
    }

    #[test]
    fn progress_is_reported_a_hundredth_at_a_time() {
        let progress = Progress::default();
        progress.reset();
        for got in 0..=1000 {
            progress.report(got, 1000);
        }
        let last = progress.lock().last.clone();
        assert_eq!((last.number, last.received, last.total), (101, 1000, 1000));
    }
}
