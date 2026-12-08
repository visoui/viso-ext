//! What a widget shows: [`Content`], and when, a [`Timeline`] of it.

use std::fmt;
use std::time::SystemTime;

/// An sRGB color with alpha.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Color {
    pub r: u8,
    pub g: u8,
    pub b: u8,
    pub a: u8,
}

impl Color {
    /// An opaque color.
    pub const fn rgb(r: u8, g: u8, b: u8) -> Self {
        Self { r, g, b, a: 255 }
    }

    pub const fn rgba(r: u8, g: u8, b: u8, a: u8) -> Self {
        Self { r, g, b, a }
    }
}

/// As written for the system's half: `#RRGGBBAA`.
impl fmt::Display for Color {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "#{:02X}{:02X}{:02X}{:02X}",
            self.r, self.g, self.b, self.a
        )
    }
}

/// What the widget shows: a title over a value, a line under it, on a
/// picture or a color. Each part is left out when it is `None`; a widget
/// with nothing shows the app's name.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Content {
    /// A line above the value: what it is about.
    pub title: Option<String>,
    /// The value, large: a number, a temperature, a time.
    pub value: Option<String>,
    /// A line under the value.
    pub subtitle: Option<String>,
    /// A PNG filling the widget under the text, as large as the widget
    /// (about 510 by 510 pixels for a small one): a chart, a photo, a
    /// view the app drew.
    pub image: Option<Vec<u8>>,
    /// The color behind it all; the system's widget color when `None`.
    pub background: Option<Color>,
    /// The text's color; the system's when `None`.
    pub foreground: Option<Color>,
    /// The link the app opens with when the user taps the widget, as it
    /// opens with any link (`Application::on_open_url`, `on open_url`).
    pub link: Option<String>,
}

impl Content {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn title(mut self, title: impl Into<String>) -> Self {
        self.title = Some(title.into());
        self
    }

    pub fn value(mut self, value: impl Into<String>) -> Self {
        self.value = Some(value.into());
        self
    }

    pub fn subtitle(mut self, subtitle: impl Into<String>) -> Self {
        self.subtitle = Some(subtitle.into());
        self
    }

    /// The PNG `png` under the text.
    pub fn image(mut self, png: impl Into<Vec<u8>>) -> Self {
        self.image = Some(png.into());
        self
    }

    pub fn background(mut self, color: Color) -> Self {
        self.background = Some(color);
        self
    }

    pub fn foreground(mut self, color: Color) -> Self {
        self.foreground = Some(color);
        self
    }

    pub fn link(mut self, link: impl Into<String>) -> Self {
        self.link = Some(link.into());
        self
    }
}

/// What a widget shows from when: each entry from its instant until the
/// next one's, the system switching between them while the app is not
/// running. The entry in effect when the timeline is set is the latest one
/// whose instant has come; before the first, the widget shows nothing of
/// the app's.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Timeline {
    entries: Vec<(SystemTime, Content)>,
}

impl Timeline {
    /// `content`, from now on.
    pub fn now(content: Content) -> Self {
        Self::default().then(SystemTime::now(), content)
    }

    /// The timeline with `content` from `at` on, kept in instant order.
    pub fn then(mut self, at: SystemTime, content: Content) -> Self {
        let index = self.entries.partition_point(|(other, _)| *other <= at);
        self.entries.insert(index, (at, content));
        self
    }

    /// Its entries, in instant order.
    pub fn entries(&self) -> &[(SystemTime, Content)] {
        &self.entries
    }

    /// The content in effect at `at`, if an entry's instant has come.
    pub fn at(&self, at: SystemTime) -> Option<&Content> {
        self.entries
            .iter()
            .rev()
            .find(|(from, _)| *from <= at)
            .map(|(_, content)| content)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn a_timeline_keeps_instant_order_and_shows_the_latest_entry_that_has_come() {
        let start = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000);
        let hour = Duration::from_secs(3600);
        let timeline = Timeline::default()
            .then(start + hour, Content::new().value("later"))
            .then(start, Content::new().value("first"))
            .then(start + hour, Content::new().value("last"));
        let values: Vec<_> = timeline
            .entries()
            .iter()
            .map(|(_, c)| c.value.as_deref().unwrap())
            .collect();
        assert_eq!(values, ["first", "later", "last"]);
        assert_eq!(timeline.at(start - hour), None);
        assert_eq!(
            timeline.at(start + hour / 2).unwrap().value.as_deref(),
            Some("first")
        );
        assert_eq!(
            timeline.at(start + hour).unwrap().value.as_deref(),
            Some("last")
        );
        assert_eq!(Color::rgb(0x1E, 0x88, 0xE5).to_string(), "#1E88E5FF");
    }
}
