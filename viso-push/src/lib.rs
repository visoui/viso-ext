//! Push notifications: register the device with its platform's push
//! service, hand the token to the app's server, and receive what it
//! pushes.
//!
//! ```no_run
//! use viso_push::{Config, Push};
//!
//! # async fn start() -> viso_push::ServiceResult<()> {
//! let push = Push::new();
//! let mut messages = push.messages();
//! let token = push.register(&Config::new().vapid_key("BN4G…")).await?;
//! // … send `token` to the server, which pushes to it.
//! let message = messages.next().await;
//! if message.is_opened() {
//!     // The user tapped its notification: show what it is about.
//! }
//! # Ok(())
//! # }
//! ```
//!
//! [`Push::register`] returns a [`Reply`], a one-shot future that needs no
//! async runtime: any executor awaits it, and code without one polls it
//! with [`Reply::try_take`]. [`Messages`] is a stream read the same ways.
//! [`Push::mock`] answers from a script and delivers what a test pushes.
//!
//! With the `dsl` feature, [`dsl`] is the `viso::push` library `.vs`
//! views import: they register and read the messages with no Rust of the
//! app's own.
//!
//! A message whose data has a `link` ([`Message::link`]) opens the app
//! with it when the user opens its notification, as any link of a scheme
//! or host the app declares does: it reaches `Application::on_open_url`
//! (and `on open_url` in `.vs`), on a cold launch as while the app runs,
//! so pushes and links share the app's routing. Apple platforms hand it
//! to the application delegate's URL method, Android opens the app with a
//! view intent of the link, and the web goes to it.
//!
//! A notification shows the picture the message names, an `https` URL:
//! its data's `image`, or FCM's `notification.image` (`fcm_options.image`
//! in the APNs payload FCM sends). On iOS that takes the `images` feature,
//! which puts a notification service extension, `VisoNotificationService`,
//! in the app; the system runs it on a push whose `aps` has
//! `"mutable-content": 1`, and it attaches the picture. A device build
//! signs it with a provisioning profile of `<app id>.VisoNotificationService`,
//! named in `[package.ios] extension_profiles`. Android's receiver fetches
//! the picture itself, at most 5 MB within 8 seconds, and the web's
//! notification shows it where the browser does (Chrome). macOS shows
//! none.
//!
//! Showing notifications needs the user's permission, which
//! `viso-local-notification` asks for; the token does not, except on the
//! web, where subscribing asks.
//!
//! # Platforms
//!
//! | Platform | Service | Token |
//! |---|---|---|
//! | iOS, macOS, tvOS, visionOS | APNs | the device token, in hex |
//! | Android | FCM, through Google Play services | the FCM registration token |
//! | Web | the browser's push service (Push API) | the subscription, as JSON |
//! | Windows, Linux | unsupported | |
//!
//! - **Apple.** The app is signed with the `aps-environment` entitlement
//!   (`com.apple.developer.aps-environment` on macOS), `development` or
//!   `production`; background pushes need `remote-notification` under
//!   `UIBackgroundModes` in Info.plist. The crate's `ios/Info.plist`,
//!   `ios/entitlements.plist` and `macos/entitlements.plist` declare them,
//!   which Viso's packager merges in. The crate adds its methods to the
//!   app delegate's class and the notification center's delegate at run
//!   time, calling on to theirs; make the [`Push`] before the app finishes
//!   launching so a notification that launched it is heard.
//! - **Android.** FCM without Firebase's SDK: the crate's Java (under its
//!   `android/java`, which Viso's packager compiles into the APK) gets an
//!   installation from Firebase Installations and a token from Google Play
//!   services, for the [`Firebase`] project in the [`Config`]. The manifest
//!   declares the receiver that hears messages, and the permissions (the
//!   crate's `android/manifest.xml`, merged into the app's, does):
//!   `INTERNET`, `com.google.android.c2dm.permission.RECEIVE`, and
//!   `POST_NOTIFICATIONS` to show notifications (Android 13+). While the
//!   app is not in the foreground the receiver shows a message's
//!   notification itself, and keeps data-only messages (the newest 32)
//!   for the app's next stream. Devices without Google Play services
//!   answer unsupported.
//! - **Web.** The page's service worker includes [`SERVICE_WORKER`] (a Viso
//!   web bundle's does, from the crate's `web/worker.js`), which
//!   shows each push's notification when no page of the app is visible and
//!   hands the push to the pages otherwise; the token is the subscription
//!   for the server's VAPID key. The payload is JSON:
//!   `{"notification": {"title", "body", "image"}, "data": {…}}`.
//! - **Windows.** WNS needs a packaged app with an identity registered in
//!   the Partner Center, which a Viso app is not: unsupported.

mod config;
#[cfg(feature = "dsl")]
pub mod dsl;
mod feed;
mod message;
mod mock;
mod os;
mod push;

pub use config::{Config, Firebase};
#[cfg(feature = "dsl")]
pub use dsl::NATIVES;
pub use feed::{Messages, Next};
pub use message::Message;
pub use mock::{Call, Mock};
pub use push::Push;
pub use viso_common::{Reply, ServiceError, ServiceResult};

/// The service worker's half of the crate on the web: shows pushes and
/// hands them to the app's pages. Include it in the page's service worker.
pub const SERVICE_WORKER: &str = include_str!("../web/worker.js");
