//! Background tasks: work the OS runs while the app is in the background
//! or closed, on each platform's own scheduler.
//!
//! An app registers each task once per launch, with the handler that runs
//! it, then asks for runs with a [`Request`]:
//!
//! ```no_run
//! use std::time::Duration;
//! use viso_background::{Network, Request, Scheduler, Task};
//!
//! fn sync(task: Task) {
//!     // Hand the work to a thread, a runtime or a request of its own…
//!     std::thread::spawn(move || {
//!         let done = !task.is_expired();
//!         task.complete(done);
//!     });
//! }
//!
//! // Registered before `main`, so the system may start the app for it.
//! viso_background::tasks! {
//!     "com.example.notes.sync" => sync,
//! }
//!
//! # async fn later() -> viso_background::ServiceResult<()> {
//! Scheduler::new()
//!     .schedule(
//!         &Request::new("com.example.notes.sync")
//!             .every(Duration::from_secs(3600))
//!             .network(Network::Any),
//!     )
//!     .await?;
//! # Ok(())
//! # }
//! ```
//!
//! [`Scheduler::schedule`] returns a [`Reply`], a one-shot future that
//! needs no async runtime: any executor awaits it, and code without one
//! polls it with [`Reply::try_take`]. It fails with a [`ServiceError`]:
//! [`Unsupported`] where there is no scheduler, [`Denied`] where the user
//! or the browser refused background work, [`Failed`] with the reason when
//! the task is not registered or the app does not declare what the system
//! needs. For tests, [`Scheduler::mock`] records the requests and
//! [`Mock::run`] starts a task as the system would.
//!
//! The handler gets a [`Task`] and completes it when the work is done; the
//! system keeps the app running until then, within its budget, and tells
//! the task through [`Task::is_expired`] and [`Task::on_expire`] when the
//! time is up.
//!
//! # Platforms
//!
//! | Platform | Scheduler | Network, charging | Interval |
//! |---|---|---|---|
//! | iOS, tvOS, visionOS | `BGTaskScheduler`: app refresh, or processing ([`Request::processing`]) | processing tasks | resubmitted after each run |
//! | Android | `JobScheduler`, the crate's `JobService` | yes | periodic job, 15 minutes at least |
//! | macOS | `NSBackgroundActivityScheduler`, while the app runs | the system's own judgement | repeating activity |
//! | Web | Background Sync, Periodic Background Sync | one-off syncs wait to be online | Periodic Background Sync |
//! | Windows, Linux | unsupported | | |
//!
//! - **iOS.** Info.plist lists every task id under
//!   `BGTaskSchedulerPermittedIdentifiers` (the app's own `ios/Info.plist`
//!   gives them), and `UIBackgroundModes` holds `fetch` for app refresh and
//!   `processing` for processing tasks (the crate's `ios/Info.plist`, which
//!   Viso's packager merges in, does). The ids
//!   must be registered before the app finishes launching: use
//!   [`tasks!`], or [`register`] in `main` before the UI starts. There is
//!   one app refresh request at a time, and up to ten processing ones.
//!   The Simulator runs none; under the debugger,
//!   `e -l objc -- (void)[[BGTaskScheduler sharedScheduler]
//!   _simulateLaunchForTaskWithIdentifier:@"id"]` starts one.
//! - **Android.** The job service is Java under the crate's `android/java`,
//!   which Viso's packager compiles into the APK; the crate's
//!   `android/manifest.xml`, merged into the app's, declares it, with the
//!   permissions network and persisted jobs need:
//!   `<service android:name="dev.viso.background.VisoJobService"
//!   android:permission="android.permission.BIND_JOB_SERVICE"
//!   android:exported="false" />` inside `<application>`, and
//!   `ACCESS_NETWORK_STATE` for a network condition. With
//!   `RECEIVE_BOOT_COMPLETED` declared, requests outlive a reboot. When
//!   the app is closed, the service loads the app's library and runs the
//!   task with no activity: crates that need one answer unsupported then.
//!   Only [`tasks!`] registers in time for that.
//! - **macOS.** Tasks run only while the app runs (in the background
//!   too), when the system sees fit within the interval or the delay;
//!   nothing launches a closed app. [`Task::is_expired`] says the system
//!   would rather the work waited: complete the task then, and it is
//!   deferred.
//! - **Web.** The page's service worker includes [`SERVICE_WORKER`]: a
//!   Viso web bundle's does, from the crate's `web/worker.js` (elsewhere
//!   `importScripts` it, or append it); the task runs in an open page of
//!   the app, which the worker asks, so a sync fired with no page open is
//!   retried by the browser later. A page answers the worker once it has
//!   made a [`Scheduler`]: make one as the app starts. Periodic Background Sync runs in an
//!   installed app that holds the `periodic-background-sync` permission
//!   (Chromium only). The delay and charging are ignored, and a one-off
//!   sync cannot be withdrawn from the browser: a cancelled one is skipped
//!   when it fires.
//!
//! [`Unsupported`]: ServiceError::Unsupported
//! [`Denied`]: ServiceError::Denied
//! [`Failed`]: ServiceError::Failed

mod mock;
mod os;
mod request;
mod scheduler;
mod task;

pub use mock::{Call, Mock};
pub use request::{Network, Request};
pub use scheduler::Scheduler;
pub use task::{Task, register};
pub use viso_common::{Reply, ServiceError, ServiceResult};

/// The service worker's half of the crate on the web: hands each sync the
/// browser fires to an open page of the app, and tells the browser how it
/// went. Include it in the page's service worker.
pub const SERVICE_WORKER: &str = include_str!("../web/worker.js");

/// Register tasks before `main` runs, so the system finds their handlers
/// even when it starts the app for a task alone:
///
/// ```no_run
/// # fn sync(task: viso_background::Task) { task.complete(true) }
/// # fn clean(task: viso_background::Task) { task.complete(true) }
/// viso_background::tasks! {
///     "com.example.notes.sync" => sync,
///     "com.example.notes.clean" => clean,
/// }
/// ```
///
/// Each id is a string expression and each handler a function or closure
/// taking a [`Task`]. Use it once per set of tasks in the app's own crate
/// (a library crate nothing calls into may be left out of the link). The
/// registration runs as the app's executable or library loads, so it must
/// not depend on anything `main` sets up.
#[macro_export]
macro_rules! tasks {
    ($($id:expr => $handler:expr),+ $(,)?) => {
        const _: () = {
            extern "C" fn register_tasks() {
                $( $crate::register($id, $handler); )+
            }
            #[used]
            #[cfg_attr(
                any(
                    target_os = "linux",
                    target_os = "android",
                    target_os = "freebsd",
                    target_os = "openbsd",
                    target_os = "netbsd",
                    target_os = "dragonfly",
                    target_family = "wasm"
                ),
                unsafe(link_section = ".init_array")
            )]
            #[cfg_attr(target_vendor = "apple", unsafe(link_section = "__DATA,__mod_init_func"))]
            #[cfg_attr(target_os = "windows", unsafe(link_section = ".CRT$XCU"))]
            static REGISTER: extern "C" fn() = register_tasks;
        };
    };
}
