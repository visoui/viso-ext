//! Local notifications on each platform's own API: show one, replace it by
//! its id, withdraw it, ask the user's leave to show them, and hear what
//! the user does with them.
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
//! A notification may carry buttons, [`Notification::action`]s, and be
//! [`urgent`](Notification::urgent), as a call ringing is. What the user
//! does with the app's notifications comes back through
//! [`Notifier::responses`] as a [`Response`]: one opened, one of its
//! actions chosen, one dismissed, where the system tells.
//!
//! ```no_run
//! use viso_local_notification::{Notification, Notifier, Response};
//!
//! # async fn ring(notifier: &Notifier) -> viso_local_notification::ServiceResult<()> {
//! let mut responses = notifier.responses();
//! let call = Notification::new("call", "Ada", "Incoming call")
//!     .foreground_action("answer", "Answer")
//!     .action("decline", "Decline")
//!     .urgent(true);
//! notifier.notify(call).await?;
//! match responses.next().await {
//!     Response::Action { action, .. } if action == "answer" => { /* answer */ }
//!     Response::Action { .. } => { /* declined */ }
//!     Response::Opened { .. } | Response::Dismissed { .. } => {}
//! }
//! # Ok(())
//! # }
//! ```
//!
//! Every asynchronous call returns a [`Reply`], a one-shot future that
//! needs no async runtime: any executor awaits it, and code without one
//! polls it with [`Reply::try_take`]. The OS answers from its own thread.
//! [`Responses`] is a stream read the same ways; responses that come while
//! the app holds no stream (the one that launched it, say) are kept for
//! the first.
//! A call fails with a [`ServiceError`]: [`Unsupported`] where there is no
//! notification service, [`Denied`] without the user's leave where the
//! system asks for it, [`Cancelled`] when the request was abandoned,
//! [`Failed`] with the system's reason otherwise.
//!
//! A [`Notifier`] belongs to the thread that made it, normally the UI
//! thread; its replies and response streams may be sent anywhere. For
//! tests without a desktop, [`Notifier::mock`] answers from a scripted
//! [`Mock`] instead, which also plays the user.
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
//! | Platform | Actions | Responses | Urgent |
//! |---|---|---|---|
//! | macOS, iOS | buttons | opened, action, dismissed | time-sensitive, with the system's sound |
//! | Linux, BSDs | buttons, where the server shows them | opened, action, dismissed or expired | critical |
//! | Windows | not shown | opened (the balloon clicked), dismissed (timed out or closed) | as any other |
//! | Web | not shown | opened (clicked), dismissed (closed) | kept up until the user acts |
//! | Android | not shown yet | none yet | as any other |
//!
//! - **macOS and iOS.** UserNotifications works only in an app run from
//!   its bundle (one with a bundle identifier). A bare executable, such as
//!   `cargo run` of a binary, answers [`Unsupported`] to every call
//!   instead of letting the framework raise. As the app loads, the crate
//!   adds its response method to the class of the center's delegate,
//!   calling on to the one it had (so another library's, `viso-push`'s
//!   say, keeps working), or gives the center a delegate of its own,
//!   which also shows the app's notifications as banners while it is
//!   frontmost. An app that sets its own delegate after launch decides
//!   that, and hears the responses, itself. Each set of actions gets a
//!   category of the crate's, registered beside the app's own the first
//!   time it is used, which delays that first notification by a round
//!   trip to the center. An urgent notification is time-sensitive (it
//!   breaks through a Focus only for an app signed with the
//!   `com.apple.developer.usernotifications.time-sensitive` entitlement)
//!   and plays the system's sound; others are silent.
//! - **Android.** The crate carries its own Java, loaded from memory under
//!   the app's class loader, which needs API 26; the VM and the Activity
//!   Viso's Android backend shows come through `viso-android-env`, and
//!   without them every call answers [`Unsupported`]. The manifest must
//!   declare `android.permission.POST_NOTIFICATIONS` (in a Viso app,
//!   `notifications` under `[package.permissions]` in `Viso.toml`). Asking
//!   the user goes through Viso's activity; a host activity of another
//!   framework answers [`Unsupported`] to the request. After one refusal
//!   the system may ask once more, so [`Notifier::permission`] can answer
//!   [`PermissionState::Prompt`] again until the second refusal. Actions
//!   and responses are not there yet: a notification shows without its
//!   buttons, at the channel's default importance, and tells nothing back.
//! - **Linux and the BSDs.** The notifications are shown under the name
//!   given to [`Notifier::new`]. Without a notification server installed,
//!   or without the `desktop` feature (an embedded build with no session
//!   bus), posting answers [`Unsupported`]. Clicking a notification
//!   invokes its default action, told as opened. An urgent notification is
//!   critical, which servers show through do-not-disturb and keep up until
//!   the user acts.
//! - **Windows.** One balloon shows at a time: a new notification replaces
//!   the one showing whatever its id, and withdrawing the one showing
//!   removes the icon. A balloon has no buttons, so its actions are not
//!   shown: clicking it opens it. The tray tells the notifier's window
//!   through its thread's message loop, so responses come only while the
//!   thread runs one, as a UI thread does.
//! - **Web.** Browsers show the permission prompt only while the page has
//!   transient user activation, so request it from a click or key handler.
//!   Browsers that show notifications only from a service worker (Chrome
//!   on Android) answer [`Unsupported`]. Only a service worker's
//!   notifications have buttons, which the page's do not: actions are not
//!   shown. Clicking a notification opens it, closing it, and the browser
//!   brings the page forward; an urgent one stays up until the user acts
//!   (`requireInteraction`, where the browser has it).
//!
//! [`Unsupported`]: ServiceError::Unsupported
//! [`Denied`]: ServiceError::Denied
//! [`Cancelled`]: ServiceError::Cancelled
//! [`Failed`]: ServiceError::Failed

mod feed;
mod mock;
mod notification;
mod notifier;
mod os;
mod response;

pub use feed::{NextResponse, Responses};
pub use mock::{Call, Mock};
pub use notification::{Action, Notification};
pub use notifier::Notifier;
pub use response::Response;
pub use viso_common::{PermissionState, Reply, ServiceError, ServiceResult};
