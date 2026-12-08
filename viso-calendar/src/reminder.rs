//! Reminders: what the user means to do, in Apple's Reminders lists.

use std::time::SystemTime;

use crate::day::Day;
use crate::event::Alarm;

/// A reminder in one of the user's lists.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Reminder {
    /// What names it to the store; empty for one not yet saved.
    pub id: String,
    /// The list's [`Calendar::id`](crate::Calendar::id); empty for the
    /// default list.
    pub calendar: String,
    pub title: String,
    pub notes: String,
    pub due: Option<Due>,
    /// 1, the highest, to 9, the lowest; 0 for none. Apple's app shows 1
    /// as high, 5 as medium and 9 as low.
    pub priority: u8,
    /// When it was done; `None` while it is not. Saving it with a time
    /// marks it done.
    pub completed: Option<SystemTime>,
    pub alarms: Vec<Alarm>,
}

impl Reminder {
    /// A new reminder `title`, for the default list.
    pub fn new(title: impl Into<String>) -> Self {
        Self {
            id: String::new(),
            calendar: String::new(),
            title: title.into(),
            notes: String::new(),
            due: None,
            priority: 0,
            completed: None,
            alarms: Vec::new(),
        }
    }
}

/// When a reminder is due.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Due {
    /// On a day, at no hour.
    Day(Day),
    /// At an instant.
    At(SystemTime),
}

/// Which reminders to read.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Filter {
    /// Those not done.
    Incomplete,
    /// Those done.
    Completed,
    All,
}
