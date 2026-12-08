//! `viso::home_widget` for `.vs` views (the `dsl` feature): what the app's
//! widget shows, and its Live Activities, with no Rust of the app's own.
//!
//! ```vs
//! import viso::home_widget::{show_widget, start_activity, now}
//!
//! export component Steps {
//!     state count = 8214
//!     state trip = ""
//!     state said = ""
//!
//!     task publish(steps: I64) -> Result<(), String> {
//!         await show_widget("Steps", "{steps}", "today", "steps://today", "#1E88E5", "#FFFFFF")
//!     }
//!
//!     task begin(at: I64) -> Result<String, String> {
//!         await start_activity("Morning run", "Running", "5 km", "", 0.2, at + 1800000)
//!     }
//!
//!     effect shown when (count) {
//!         start publish(count) as publishing {
//!             error (why) { said = why }
//!         }
//!     }
//!
//!     view {
//!         Column {
//!             Text("{count} steps")
//!             Button("Start run") {
//!                 on click {
//!                     start begin(now()) as beginning {
//!                         success (id) { trip = id }
//!                         error (why) { said = why }
//!                     }
//!                 }
//!             }
//!             Text(said)
//!         }
//!     }
//! }
//! ```
//!
//! An empty string leaves a part out: a title, a value, a line, a link, a
//! color (`#RRGGBB` or `#RRGGBBAA`). A `progress` below 0 shows no bar,
//! and an `ends` of 0 no clock; `ends` is in milliseconds from the Unix
//! epoch, as `now()` answers (an action: read it in an effect or a
//! handler, and hand it to a task).
//!
//! The library holds one [`Widgets`] and one [`Activities`] for the
//! process, made on first use; [`use_widgets`] puts mocks in their place
//! for a headless test.

use std::cell::RefCell;
use std::time::{Duration, SystemTime};

use viso::native::{NativeLibrary, native};
use viso_common::{Reply, ServiceResult};

use crate::{Activities, ActivityState, Color, Content, Dismissal, Widgets, wire};

/// The library `.vs` imports as `viso::home_widget`.
pub static NATIVES: &[&NativeLibrary] = &[&HOME_WIDGET];

static HOME_WIDGET: NativeLibrary = NativeLibrary {
    path: "viso::home_widget",
    version: 1,
    functions: &[
        // The wall clock, in milliseconds from the epoch.
        native!(action "now" |_cx| -> i64 { Ok(wire::millis(SystemTime::now())) }),
        // Shows this in the app's widget from now on.
        native!(task "show_widget" async |_cx, title: String, value: String, subtitle: String, link: String, background: String, foreground: String| -> Result<(), String> {
            let content = content(&title, &value, &subtitle, &link, &background, &foreground);
            let reply = content.map(|content| with(|l| l.widgets.show(&content)));
            Ok(async move { Ok(answer(reply).await) })
        }),
        // Empties the app's widget: it shows the app's name.
        native!(task "clear_widget" async |_cx| -> Result<(), String> {
            let reply = with(|l| l.widgets.clear(crate::TEMPLATE));
            Ok(async move { Ok(answer(Ok(reply)).await) })
        }),
        // The kinds of the app's widgets the user placed, one a widget.
        native!(task "placed_widgets" async |_cx| -> Result<Vec<String>, String> {
            let reply = with(|l| l.widgets.placed());
            Ok(async move { Ok(answer(Ok(reply)).await) })
        }),
        // Asks the launcher to let the user place the app's widget (Android).
        native!(task "pin_widget" async |_cx| -> Result<bool, String> {
            let reply = with(|l| l.widgets.request_pin());
            Ok(async move { Ok(answer(Ok(reply)).await) })
        }),
        // Starts a Live Activity named `name`, answering its id.
        native!(task "start_activity" async |_cx, name: String, title: String, value: String, subtitle: String, progress: f64, ends: i64| -> Result<String, String> {
            let state = state(title, &value, &subtitle, progress, ends);
            let reply = with(|l| l.activities.start(&name, &state));
            Ok(async move { Ok(answer(Ok(reply)).await) })
        }),
        // Shows this in the running activity `id`.
        native!(task "update_activity" async |_cx, id: String, title: String, value: String, subtitle: String, progress: f64, ends: i64| -> Result<(), String> {
            let state = state(title, &value, &subtitle, progress, ends);
            let reply = with(|l| l.activities.update(&id, &state));
            Ok(async move { Ok(answer(Ok(reply)).await) })
        }),
        // Ends the activity `id`: at once, or as the system does.
        native!(task "end_activity" async |_cx, id: String, immediately: bool| -> Result<(), String> {
            let dismissal = if immediately { Dismissal::Immediately } else { Dismissal::Default };
            let reply = with(|l| l.activities.end(&id, None, dismissal));
            Ok(async move { Ok(answer(Ok(reply)).await) })
        }),
        // The ids of the app's activities still running.
        native!(task "running_activities" async |_cx| -> Result<Vec<String>, String> {
            let reply = with(|l| l.activities.running());
            Ok(async move { Ok(answer(Ok(reply)).await) })
        }),
    ],
    types: &[],
    traits: &[],
    derives: &[],
    widgets: &[],
    session: None,
};

/// Puts `widgets` and `activities` in place of the system's for this
/// thread's views: mocks, for a headless test.
pub fn use_widgets(widgets: Widgets, activities: Activities) {
    LIBRARY.with(|library| {
        *library.borrow_mut() = Some(Library {
            widgets,
            activities,
        })
    });
}

struct Library {
    widgets: Widgets,
    activities: Activities,
}

thread_local! {
    /// The library's handles: views run on the UI thread.
    static LIBRARY: RefCell<Option<Library>> = const { RefCell::new(None) };
}

fn with<T>(f: impl FnOnce(&mut Library) -> T) -> T {
    LIBRARY.with(|library| {
        f(library.borrow_mut().get_or_insert_with(|| Library {
            widgets: Widgets::new(),
            activities: Activities::new(),
        }))
    })
}

fn part(text: &str) -> Option<String> {
    (!text.is_empty()).then(|| text.to_owned())
}

/// `#RRGGBB` or `#RRGGBBAA`; `None` for an empty string.
fn color(text: &str) -> Result<Option<Color>, String> {
    if text.is_empty() {
        return Ok(None);
    }
    let digits = text
        .strip_prefix('#')
        .filter(|d| matches!(d.len(), 6 | 8) && d.chars().all(|c| c.is_ascii_hexdigit()))
        .ok_or_else(|| format!("`{text}` is no color: `#RRGGBB` or `#RRGGBBAA`"))?;
    let byte = |at: usize| u8::from_str_radix(&digits[at..at + 2], 16).unwrap_or(0);
    let alpha = if digits.len() == 8 { byte(6) } else { 255 };
    Ok(Some(Color::rgba(byte(0), byte(2), byte(4), alpha)))
}

fn content(
    title: &str,
    value: &str,
    subtitle: &str,
    link: &str,
    background: &str,
    foreground: &str,
) -> Result<Content, String> {
    Ok(Content {
        title: part(title),
        value: part(value),
        subtitle: part(subtitle),
        link: part(link),
        background: color(background)?,
        foreground: color(foreground)?,
        image: None,
    })
}

fn state(title: String, value: &str, subtitle: &str, progress: f64, ends: i64) -> ActivityState {
    ActivityState {
        title,
        value: part(value),
        subtitle: part(subtitle),
        progress: (progress >= 0.0).then(|| progress.min(1.0) as f32),
        ends: u64::try_from(ends)
            .ok()
            .filter(|&ms| ms > 0)
            .map(|ms| SystemTime::UNIX_EPOCH + Duration::from_millis(ms)),
        ..ActivityState::default()
    }
}

async fn answer<T>(reply: Result<Reply<T>, String>) -> Result<T, String> {
    let reply = reply?;
    let answered: ServiceResult<T> = reply.await;
    answered.map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn schema() {
        viso::native::check(NATIVES, "natives.json");
    }

    #[test]
    fn empty_parts_are_left_out_and_colors_read() {
        let shown = content("Steps", "", "", "", "#1E88E5", "#FFFFFF80").unwrap();
        assert_eq!(shown.value, None);
        assert_eq!(shown.background, Some(Color::rgb(0x1E, 0x88, 0xE5)));
        assert_eq!(shown.foreground, Some(Color::rgba(255, 255, 255, 0x80)));
        assert!(content("", "", "", "", "blue", "").is_err());
        let running = state("Run".into(), "5 km", "", -1.0, 0);
        assert_eq!((running.progress, running.ends), (None, None));
        assert_eq!(state("Run".into(), "", "", 3.0, 1).progress, Some(1.0));
    }
}
