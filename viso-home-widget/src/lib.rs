//! Home-screen widgets and Live Activities: what the app's widget shows
//! and when, and something under way the user follows from the Lock
//! Screen, with no Swift or Kotlin of the app's own.
//!
//! ```no_run
//! use std::time::{Duration, SystemTime};
//! use viso_home_widget::{Activities, ActivityState, Color, Content, Timeline, Widgets, TEMPLATE};
//!
//! # async fn show() -> viso_home_widget::ServiceResult<()> {
//! let widgets = Widgets::new();
//! widgets
//!     .show(
//!         &Content::new()
//!             .title("Steps")
//!             .value("8 214")
//!             .subtitle("82% of today's goal")
//!             .background(Color::rgb(0x1E, 0x88, 0xE5))
//!             .foreground(Color::rgb(255, 255, 255))
//!             .link("steps://today"),
//!     )
//!     .await?;
//!
//! // What it shows at midnight, while the app is not running.
//! let midnight = SystemTime::now() + Duration::from_secs(3 * 3600);
//! let timeline = Timeline::now(Content::new().title("Steps").value("8 214"))
//!     .then(midnight, Content::new().title("Steps").value("0"));
//! widgets.set_timeline(TEMPLATE, &timeline).await?;
//!
//! let activities = Activities::new();
//! let id = activities
//!     .start("Order 1042", &ActivityState::new("Out for delivery").value("3 stops").progress(0.6))
//!     .await?;
//! # let _ = id;
//! # Ok(())
//! # }
//! ```
//!
//! The crate's widget draws a [`Content`]: a title over a large value, a
//! line under it, on a picture or a color, opening the app with a link
//! when tapped. A [`Timeline`] says what it shows from when. The picture
//! is any PNG as large as the widget: a chart or a view the app drew, a
//! photo. An app that wants a widget of its own draws it in SwiftUI or
//! with `RemoteViews` and still sets its timeline here; see the README.
//!
//! With the `dsl` feature, [`dsl`] is the `viso::home_widget` library
//! `.vs` views import.
//!
//! # Platforms
//!
//! | Platform | Widget | Live Activity |
//! |---|---|---|
//! | iOS 16.2+ | WidgetKit: the home screen's sizes and the Lock Screen's | ActivityKit: the Lock Screen and the Dynamic Island |
//! | Android 8+ | an app widget the user resizes | an ongoing notification, a status-bar chip from Android 16 QPR1 |
//! | elsewhere | none | none |
//!
//! - **iOS.** The app carries the `VisoWidget` extension (the `template`
//!   feature, on by default), which Viso's packager compiles from the
//!   crate's `ios/extensions/VisoWidget`; the app and the extension share
//!   an app group, which Viso names and signs both with. A device build
//!   signs the extension with a provisioning profile of
//!   `<app id>.VisoWidget`, named in `[package.ios] extension_profiles`,
//!   that allows the group. The widget gallery names the widget after the
//!   app; `VisoWidgetDescription` in the app's `ios/Info.plist` describes
//!   it.
//! - **Android.** The crate's manifest declares the widget's provider and
//!   its resources describe it (`viso_widget_description`, which the app's
//!   own `android/res/values` may replace). Live Activities need the
//!   user's leave to notify, which `viso-local-notification` asks for.

mod activities;
mod activity;
mod content;
#[cfg(feature = "dsl")]
pub mod dsl;
mod mock;
mod os;
mod widgets;
mod wire;

pub use activities::Activities;
pub use activity::{ActivityState, Dismissal};
pub use content::{Color, Content, Timeline};
#[cfg(feature = "dsl")]
pub use dsl::NATIVES;
pub use mock::{Mock, MockActivity};
pub use viso_common::{Reply, ServiceError, ServiceResult};
pub use widgets::{TEMPLATE, Widgets};
