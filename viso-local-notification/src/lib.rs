//! Local notifications on each platform's own API: show one, replace it by
//! its id, withdraw it, and ask the user's leave to show them.
//!
//! ```no_run
//! use viso_local_notification::{Notification, Notifier, PermissionState};
//!
//! # async fn remind() -> viso_local_notification::ServiceResult<()> {
//! let notifier = Notifier::new("Notes");
//! if notifier.request_permission().await? == PermissionState::Granted {
//!     notifier
//!         .notify(Notification::new("reminder", "Stand-up", "In five minutes"))
//!         .await?;
//! }
//! // Later: the same id replaces it, or takes it away.
//! notifier.withdraw("reminder");
//! # Ok(())
//! # }
//! ```
//!
//! Every asynchronous call returns a [`Reply`], a one-shot future that
//! needs no async runtime: any executor awaits it, and code without one
//! polls it with [`Reply::try_take`]. The OS answers from its own thread.
//! A call fails with a [`ServiceError`]: [`Unsupported`] where there is no
//! notification service, [`Denied`] without the user's leave where the
//! system asks for it, [`Cancelled`] when the request was abandoned,
//! [`Failed`] with the system's reason otherwise.
//!
//! A [`Notifier`] belongs to the thread that made it, normally the UI
//! thread; its replies may be sent anywhere. For tests without a desktop,
//! [`Notifier::mock`] answers from a scripted [`Mock`] instead.
//!
//! # Platforms
//!
//! | Platform | Shown through | Permission |
//! |---|---|---|
//! | macOS, iOS | `UNUserNotificationCenter` | asked (alert, sound, badge) |
//! | Android | `NotificationManager`, one channel (API 26+) | `POST_NOTIFICATIONS`, asked on API 33+ |
//! | Linux, BSDs | `org.freedesktop.Notifications` on the session bus (`desktop` feature) | always granted |
//! | Windows | a tray icon's balloon, shown as a toast on Windows 10+ | always granted |
//! | Web | the Notification API | asked |
//!
//! - **macOS and iOS.** UserNotifications works only in an app run from
//!   its bundle (one with a bundle identifier). A bare executable, such as
//!   `cargo run` of a binary, answers [`Unsupported`] to every call
//!   instead of letting the framework raise. While the app is frontmost
//!   its notifications show as banners too, unless the app set its own
//!   `UNUserNotificationCenter` delegate first.
//! - **Android.** The crate carries its own Java, loaded from memory under
//!   the app's class loader, which needs API 26; the VM and the Activity
//!   Viso's Android backend shows come through `viso-android-env`, and
//!   without them every call answers [`Unsupported`]. The manifest must
//!   declare `android.permission.POST_NOTIFICATIONS` (in a Viso app,
//!   `notifications` under `[package.permissions]` in `Viso.toml`). Asking
//!   the user goes through Viso's activity; a host activity of another
//!   framework answers [`Unsupported`] to the request. After one refusal
//!   the system may ask once more, so [`Notifier::permission`] can answer
//!   [`PermissionState::Prompt`] again until the second refusal.
//! - **Linux and the BSDs.** The notifications are shown under the name
//!   given to [`Notifier::new`]. Without a notification server installed,
//!   or without the `desktop` feature (an embedded build with no session
//!   bus), posting answers [`Unsupported`].
//! - **Windows.** One balloon shows at a time: a new notification replaces
//!   the one showing whatever its id, and withdrawing the one showing
//!   removes the icon.
//! - **Web.** Browsers show the permission prompt only while the page has
//!   transient user activation, so request it from a click or key handler.
//!   Browsers that show notifications only from a service worker (Chrome
//!   on Android) answer [`Unsupported`].
//!
//! [`Unsupported`]: ServiceError::Unsupported
//! [`Denied`]: ServiceError::Denied
//! [`Cancelled`]: ServiceError::Cancelled
//! [`Failed`]: ServiceError::Failed

mod mock;
mod notification;
mod notifier;
mod os;

pub use mock::{Call, Mock};
pub use notification::Notification;
pub use notifier::Notifier;
pub use viso_common::{PermissionState, Reply, ServiceError, ServiceResult};
