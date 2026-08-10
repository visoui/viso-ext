//! The screen's brightness, on each OS's own API: the level the system
//! sets, a level of the app's own over it, notice of the system's changes,
//! and keeping the screen awake.
//!
//! Levels run from `0.0`, the darkest the screen goes, to `1.0`, the
//! brightest. A [`Brightness`] holds nothing: make one wherever it is
//! needed. Every call hands back a [`Reply`] at once, which a task awaits
//! (in a Viso app, `cx.spawn_then`) or code without one takes through
//! [`Reply::try_take`]; [`Brightness::watch_system`] is a [`Watch`] of the
//! system's level.
//!
//! ```no_run
//! # async fn dim() -> viso_brightness::ServiceResult<()> {
//! use viso_brightness::Brightness;
//!
//! let brightness = Brightness::new();
//! let level = brightness.system().await?;
//! // Full brightness while a code is shown, the system's again after.
//! brightness.set_application(1.0).await?;
//! brightness.keep_awake(true).await?;
//! // …
//! brightness.reset_application().await?;
//! brightness.keep_awake(false).await?;
//! # let _ = level;
//! # Ok(())
//! # }
//! ```
//!
//! ## The app's level and the system's
//!
//! - **Android**: the app's level is its windows' `screenBrightness`: it
//!   shows while the app is in front, on every activity it brings up, and
//!   the system's comes back when the app leaves or resets it; no
//!   permission. The system's level is `Settings.System.SCREEN_BRIGHTNESS`
//!   over the device's maximum; setting it needs the `WRITE_SETTINGS`
//!   permission, which the app declares itself and the user grants in the
//!   system's settings, and is [`ServiceError::Denied`] otherwise.
//! - **iOS**: there is one level, `UIScreen.brightness`. The app's level is
//!   set over the one the app found, which comes back when the app goes to
//!   the background or resets it, and is set again when it returns. Setting
//!   the system's level sets the screen's, which stays after the app.
//! - **macOS, Windows, Linux**: the display has no level per app, so the
//!   app's level sets the display's, and resetting it sets back the level
//!   found before; an app that sets one resets it before it quits. macOS
//!   reads and sets the built-in display through DisplayServices, a private
//!   framework loaded at run time (a Mac App Store app should not use it);
//!   Windows a monitor's own control over DDC/CI, else a built-in panel's
//!   through WMI; Linux the backlight under `/sys/class/backlight`, set
//!   through logind. A display with none of these is
//!   [`ServiceError::Unsupported`].
//! - **Web**: the page cannot read or set the screen's brightness. The
//!   app's level dims the page under a black layer instead: it darkens, and
//!   `1.0` is the screen as it is; the system's level is
//!   [`ServiceError::Unsupported`].
//!
//! ## Keeping the screen awake
//!
//! [`Brightness::keep_awake`] stops the screen dimming and locking while the
//! app is in front: Android's `FLAG_KEEP_SCREEN_ON`, iOS's idle timer, an
//! IOKit assertion on macOS, a display power request on Windows, the
//! desktop's screensaver inhibited on Linux (logind's idle lock where there
//! is none), and a Screen Wake Lock on the web, taken again each time the
//! page is shown.
//!
//! ## Adapting to the room
//!
//! The ambient light level is `viso-sensors`' `watch_light`, where the
//! platform reads it; an app that follows it sets its own level from each
//! reading. The systems' own automatic brightness does this already where
//! the user turned it on.

mod mock;
mod os;
mod watch;

pub use mock::{Call, Mock};
pub use viso_common::{Reply, ServiceError, ServiceResult};
pub use watch::{Next, Watch};

/// The screen's brightness: the system's level, the app's over it, and
/// whether the screen stays awake.
pub struct Brightness {
    backend: Backend,
}

enum Backend {
    System,
    Mock(Mock),
}

impl Default for Brightness {
    fn default() -> Self {
        Self::new()
    }
}

impl Brightness {
    /// The system's screen.
    pub fn new() -> Self {
        Self {
            backend: Backend::System,
        }
    }

    /// A brightness that sets no screen and answers from `mock`, for
    /// testing what an app does with it.
    pub fn mock(mock: &Mock) -> Self {
        Self {
            backend: Backend::Mock(mock.clone()),
        }
    }

    /// The level the system sets the screen to, whatever level of the
    /// app's own shows over it.
    pub fn system(&self) -> Reply<f32> {
        match &self.backend {
            Backend::System => os::system(),
            Backend::Mock(mock) => mock.system(),
        }
    }

    /// Sets the system's level, which stays after the app.
    ///
    /// Android needs the `WRITE_SETTINGS` permission for it, and answers
    /// [`ServiceError::Denied`] without; the web cannot.
    pub fn set_system(&self, level: f32) -> Reply<()> {
        let level = match checked(level) {
            Ok(level) => level,
            Err(error) => return Reply::err(error),
        };
        match &self.backend {
            Backend::System => os::set_system(level),
            Backend::Mock(mock) => mock.set_system(level),
        }
    }

    /// The level the app shows at: its own if it set one, else the
    /// system's (on the web, its dimming: `1.0` undimmed).
    pub fn application(&self) -> Reply<f32> {
        match &self.backend {
            Backend::System => os::application(),
            Backend::Mock(mock) => mock.application(),
        }
    }

    /// Shows the app at `level` over the system's, until
    /// [`reset_application`](Self::reset_application); how far the level
    /// reaches past the app is the platform's, as the crate's
    /// documentation tells.
    pub fn set_application(&self, level: f32) -> Reply<()> {
        let level = match checked(level) {
            Ok(level) => level,
            Err(error) => return Reply::err(error),
        };
        match &self.backend {
            Backend::System => os::set_application(level),
            Backend::Mock(mock) => mock.set_application(level),
        }
    }

    /// Lets the system's level show again; nothing to do without a level
    /// of the app's own.
    pub fn reset_application(&self) -> Reply<()> {
        match &self.backend {
            Backend::System => os::reset_application(),
            Backend::Mock(mock) => mock.reset_application(),
        }
    }

    /// The system's level each time it changes: the user's slider, the
    /// automatic brightness, another app. Desktops, which send no notice,
    /// are read once a second. A platform that cannot read it ends the
    /// watch with [`ServiceError::Unsupported`].
    pub fn watch_system(&self) -> Watch {
        match &self.backend {
            Backend::System => os::watch_system(),
            Backend::Mock(mock) => mock.watch_system(),
        }
    }

    /// Keeps the screen from dimming and locking while the app is in front,
    /// or lets it again.
    pub fn keep_awake(&self, on: bool) -> Reply<()> {
        match &self.backend {
            Backend::System => os::keep_awake(on),
            Backend::Mock(mock) => mock.keep_awake(on),
        }
    }
}

/// `level` held to `0.0..=1.0`; not a number is no level.
fn checked(level: f32) -> ServiceResult<f32> {
    if level.is_nan() {
        return Err(ServiceError::Failed("the level is not a number".into()));
    }
    Ok(level.clamp(0.0, 1.0))
}

#[cfg(test)]
mod tests;
