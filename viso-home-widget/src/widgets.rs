//! The handle an app sets its widgets' content through.

use serde_json::json;
use viso_common::{Reply, ServiceError};

use crate::mock::Mock;
use crate::{Content, Timeline, os, wire};

/// The kind of the widget the crate draws (the `template` feature): the
/// one [`Widgets::show`] sets.
pub const TEMPLATE: &str = "viso";

/// The app's home-screen widgets: what they show and when.
///
/// The crate's own widget (kind [`TEMPLATE`]) draws a [`Content`]: on iOS
/// a WidgetKit widget in the home screen's sizes and the Lock Screen's,
/// on Android an app widget the user resizes. An app that draws its own
/// (without the `template` feature on iOS, with `viso_widget_enabled` set
/// to `false` in its `android/res/values` on Android) still sets their
/// timelines here, each under its own kind, and reads them in its Swift or
/// Java as the README tells.
///
/// Where there are no widgets (desktops, the web) a call fails with
/// [`ServiceError::Unsupported`]; [`Widgets::mock`] keeps them in memory.
#[derive(Clone)]
pub struct Widgets {
    backend: Backend,
}

#[derive(Clone)]
enum Backend {
    System(os::System),
    Mock(Mock),
}

impl Default for Widgets {
    fn default() -> Self {
        Self::new()
    }
}

impl std::fmt::Debug for Widgets {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let backend = match self.backend {
            Backend::System(_) => "system",
            Backend::Mock(_) => "mock",
        };
        f.debug_struct("Widgets")
            .field("backend", &backend)
            .finish()
    }
}

impl Widgets {
    /// The system's widgets.
    pub fn new() -> Self {
        Self {
            backend: Backend::System(os::System::shared()),
        }
    }

    /// Widgets a [`Mock`] keeps, for tests.
    pub fn mock(mock: &Mock) -> Self {
        Self {
            backend: Backend::Mock(mock.clone()),
        }
    }

    /// Shows `content` in the crate's widget from now on, in place of what
    /// it showed and was to show.
    pub fn show(&self, content: &Content) -> Reply<()> {
        self.set_timeline(TEMPLATE, &Timeline::now(content.clone()))
    }

    /// Sets what the widgets of `kind` show and when, in place of their
    /// timeline, and has the system draw them again.
    pub fn set_timeline(&self, kind: &str, timeline: &Timeline) -> Reply<()> {
        if let Err(error) = check(kind) {
            return Reply::err(error);
        }
        match &self.backend {
            Backend::System(system) => {
                system.call("set", wire::timeline(kind, timeline), wire::unit)
            }
            Backend::Mock(mock) => mock.set_timeline(kind, timeline),
        }
    }

    /// Empties the widgets of `kind`: they show the app's name.
    pub fn clear(&self, kind: &str) -> Reply<()> {
        self.set_timeline(kind, &Timeline::default())
    }

    /// Has the system draw the widgets of `kind` again, or every one of the
    /// app's when `None`: for an app's own widget, after it changed what
    /// that reads.
    pub fn reload(&self, kind: Option<&str>) -> Reply<()> {
        if let Some(Err(error)) = kind.map(check) {
            return Reply::err(error);
        }
        match &self.backend {
            Backend::System(system) => system.call("reload", json!({"kind": kind}), wire::unit),
            Backend::Mock(mock) => mock.reload(kind),
        }
    }

    /// The kinds of the app's widgets the user has placed, one for each
    /// placed widget.
    pub fn placed(&self) -> Reply<Vec<String>> {
        match &self.backend {
            Backend::System(system) => system.call("placed", json!({}), wire::strings),
            Backend::Mock(mock) => mock.placed(),
        }
    }

    /// Asks the launcher to let the user place the crate's widget, and
    /// answers whether it will ask them (Android 8 and later, where the
    /// launcher can; iOS lets only the user add widgets: `Unsupported`).
    pub fn request_pin(&self) -> Reply<bool> {
        match &self.backend {
            Backend::System(system) => system.call("pin", json!({}), wire::boolean),
            Backend::Mock(mock) => mock.request_pin(),
        }
    }
}

/// A kind names a widget in both systems' records: letters, digits, `.`,
/// `_` and `-`.
fn check(kind: &str) -> Result<(), ServiceError> {
    let fits = !kind.is_empty()
        && kind.len() <= 64
        && kind
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'));
    if fits {
        Ok(())
    } else {
        Err(ServiceError::Failed(format!(
            "`{kind}` is no widget kind: up to 64 letters, digits, `.`, `_` and `-`"
        )))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_kind_is_a_plain_name() {
        assert!(check("viso").is_ok());
        assert!(check("inbox.today-2").is_ok());
        assert!(check("").is_err());
        assert!(check("a/b").is_err());
        assert!(check(&"k".repeat(65)).is_err());
    }
}
