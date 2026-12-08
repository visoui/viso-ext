//! Calendars, the events in them, and their alarms.

use std::time::{Duration, SystemTime};

use crate::day::Day;
use crate::recurrence::Recurrence;

/// What a calendar holds: events, or reminders (Apple's systems alone keep
/// reminders).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Kind {
    Events,
    Reminders,
}

/// One of the user's calendars, or lists of reminders.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Calendar {
    /// What names it to the store: an event's or reminder's `calendar`.
    pub id: String,
    pub title: String,
    /// Its color, `0xRRGGBB`.
    pub color: u32,
    /// The account it belongs to: iCloud, a Google account, the device.
    pub account: String,
    /// Whether the app may add to it and change what it holds.
    pub writable: bool,
    /// Whether what is added without naming a calendar goes to it.
    pub default: bool,
    pub kind: Kind,
}

/// An event in a calendar, or one occurrence of a repeating one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Event {
    /// What names it to the store, the same for each occurrence of a
    /// repeating event; empty for one not yet saved.
    pub id: String,
    /// The [`Calendar::id`] it is in; empty for the default calendar.
    pub calendar: String,
    pub title: String,
    pub location: String,
    pub notes: String,
    pub when: When,
    pub alarms: Vec<Alarm>,
    /// How it repeats; `None` for once.
    pub recurrence: Option<Recurrence>,
    /// For an occurrence of a repeating event, when the series starts it,
    /// before any change made to that occurrence alone: what tells it
    /// from the others. `None` for an event that does not repeat.
    pub occurrence: Option<SystemTime>,
}

impl Event {
    /// A new event `title` at `when`, for the default calendar.
    pub fn new(title: impl Into<String>, when: When) -> Self {
        Self {
            id: String::new(),
            calendar: String::new(),
            title: title.into(),
            location: String::new(),
            notes: String::new(),
            when,
            alarms: Vec::new(),
            recurrence: None,
            occurrence: None,
        }
    }

    /// When it starts: for an all-day event, its first day's midnight in
    /// UTC.
    pub fn start(&self) -> SystemTime {
        match &self.when {
            When::At { start, .. } => *start,
            When::Days { first, .. } => first.utc_start(),
        }
    }

    /// When it ends: for an all-day event, the midnight in UTC after its
    /// last day.
    pub fn end(&self) -> SystemTime {
        match &self.when {
            When::At { end, .. } => *end,
            When::Days { last, .. } => last.add_days(1).utc_start(),
        }
    }
}

/// When an event takes place.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum When {
    /// From `start` to `end`. `time_zone` is the zone it is kept in (an
    /// IANA name, `Europe/Paris`), so it stays at its hour as the user
    /// travels; `None` keeps it in the device's zone.
    At {
        start: SystemTime,
        end: SystemTime,
        time_zone: Option<String>,
    },
    /// All day, from `first` to `last`, both included, wherever the user
    /// is.
    Days { first: Day, last: Day },
}

impl When {
    /// From `start` to `end`, in the device's zone.
    pub fn at(start: SystemTime, end: SystemTime) -> When {
        When::At {
            start,
            end,
            time_zone: None,
        }
    }

    /// All of `day`.
    pub fn day(day: Day) -> When {
        When::Days {
            first: day,
            last: day,
        }
    }

    /// Whether it is all day.
    pub fn is_all_day(&self) -> bool {
        matches!(self, When::Days { .. })
    }
}

/// When the user is alerted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Alarm {
    /// This long before the event starts, or the reminder is due.
    Before(Duration),
    /// At this instant. Android alerts by the minutes before the event, so
    /// it keeps the minutes before the start this falls on.
    At(SystemTime),
}

impl Alarm {
    /// `minutes` before.
    pub fn minutes_before(minutes: u32) -> Alarm {
        Alarm::Before(Duration::from_secs(u64::from(minutes) * 60))
    }
}

/// Which occurrences of a repeating event a change or a removal takes.
/// For an event that does not repeat, both take it alone.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Span {
    /// The occurrence alone. On Android, in a calendar its account has not
    /// synced (a local one, or before the event is uploaded), an occurrence
    /// changed alone leaves its series and is saved as an event of its own:
    /// the calendar provider keeps exceptions only to a series its server
    /// knows.
    This,
    /// The occurrence and those after it; from the first occurrence, the
    /// whole series.
    Future,
}
