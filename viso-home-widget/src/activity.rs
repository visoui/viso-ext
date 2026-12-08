//! What a Live Activity shows: [`ActivityState`], and how it goes,
//! [`Dismissal`].

use std::time::SystemTime;

use crate::Color;

/// What a Live Activity shows now: a title and a value, a line under them,
/// a bar of how far it has come or a clock counting down to when it ends.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ActivityState {
    /// What is happening: "Out for delivery".
    pub title: String,
    /// Shown large beside the title, and in the Dynamic Island: "3 stops".
    pub value: Option<String>,
    /// A line under them.
    pub subtitle: Option<String>,
    /// How far it has come, from 0 to 1.
    pub progress: Option<f32>,
    /// When it ends: a clock counts down to it, in place of the value.
    pub ends: Option<SystemTime>,
    /// The color of its bar, clock and outline.
    pub tint: Option<Color>,
    /// The link the app opens with when the user taps it.
    pub link: Option<String>,
}

impl ActivityState {
    pub fn new(title: impl Into<String>) -> Self {
        Self {
            title: title.into(),
            ..Self::default()
        }
    }

    pub fn value(mut self, value: impl Into<String>) -> Self {
        self.value = Some(value.into());
        self
    }

    pub fn subtitle(mut self, subtitle: impl Into<String>) -> Self {
        self.subtitle = Some(subtitle.into());
        self
    }

    /// How far it has come, clamped to 0 to 1.
    pub fn progress(mut self, progress: f32) -> Self {
        self.progress = Some(progress.clamp(0.0, 1.0));
        self
    }

    pub fn ends(mut self, at: SystemTime) -> Self {
        self.ends = Some(at);
        self
    }

    pub fn tint(mut self, color: Color) -> Self {
        self.tint = Some(color);
        self
    }

    pub fn link(mut self, link: impl Into<String>) -> Self {
        self.link = Some(link.into());
        self
    }
}

/// How an ended Live Activity leaves the screen.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Dismissal {
    /// As the system does: on iOS it stays on the Lock Screen up to four
    /// hours; on Android its notification stays, no longer ongoing, until
    /// the user clears it or four hours pass.
    #[default]
    Default,
    /// At once.
    Immediately,
    /// At that instant (on iOS within four hours of the end).
    At(SystemTime),
}
