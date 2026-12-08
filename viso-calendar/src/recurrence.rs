//! How an event repeats, as a recurrence rule (RFC 5545) says it, and the
//! occurrences it makes.

use std::time::SystemTime;

use crate::day::{DAY_MS, Day, Weekday, at_millis, millis};

/// How an event repeats: every `interval` days, weeks, months or years,
/// until it ends.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Recurrence {
    pub frequency: Frequency,
    /// Every how many days, weeks, months or years; 1 for each.
    pub interval: u32,
    /// The days of the week a weekly event falls on; none for the day it
    /// starts on.
    pub weekdays: Vec<Weekday>,
    pub ends: Ends,
}

/// How often an event repeats.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Frequency {
    Daily,
    Weekly,
    /// On the day of the month it starts on.
    Monthly,
    /// On the day of the year it starts on.
    Yearly,
}

/// When a repeating event stops.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ends {
    Never,
    /// After this many occurrences, the first among them.
    After(u32),
    /// With the last occurrence that starts by then.
    On(SystemTime),
}

impl Recurrence {
    /// Every `frequency`'s period, without end.
    pub fn new(frequency: Frequency) -> Self {
        Self {
            frequency,
            interval: 1,
            weekdays: Vec::new(),
            ends: Ends::Never,
        }
    }

    /// Every `interval` periods instead of each one.
    #[must_use]
    pub fn every(mut self, interval: u32) -> Self {
        self.interval = interval.max(1);
        self
    }

    /// On `weekdays`, for a weekly event.
    #[must_use]
    pub fn on(mut self, weekdays: &[Weekday]) -> Self {
        self.weekdays = weekdays.to_vec();
        self
    }

    #[must_use]
    pub fn ends(mut self, ends: Ends) -> Self {
        self.ends = ends;
        self
    }

    /// Its recurrence rule, without the `RRULE:` before it:
    /// `FREQ=WEEKLY;INTERVAL=2;BYDAY=MO,WE`.
    pub fn to_rule(&self) -> String {
        let mut rule = format!("FREQ={}", self.frequency.code());
        if self.interval > 1 {
            rule += &format!(";INTERVAL={}", self.interval);
        }
        match self.ends {
            Ends::Never => {}
            Ends::After(count) => rule += &format!(";COUNT={count}"),
            Ends::On(until) => rule += &format!(";UNTIL={}", utc_stamp(until)),
        }
        if !self.weekdays.is_empty() {
            let days: Vec<&str> = self.sorted_weekdays().iter().map(|d| d.code()).collect();
            rule += &format!(";BYDAY={}", days.join(","));
        }
        rule
    }

    /// The recurrence `rule` says, as far as this type says one: its
    /// frequency, interval, end and plain weekdays. `None` for a rule
    /// without a frequency it knows.
    pub fn from_rule(rule: &str) -> Option<Recurrence> {
        let rule = rule.trim();
        let rule = rule.strip_prefix("RRULE:").unwrap_or(rule);
        let mut recurrence = None;
        let mut interval = 1;
        let mut weekdays = Vec::new();
        let mut ends = Ends::Never;
        for part in rule.split(';') {
            let Some((key, value)) = part.split_once('=') else {
                continue;
            };
            match key.to_ascii_uppercase().as_str() {
                "FREQ" => recurrence = Frequency::from_code(&value.to_ascii_uppercase()),
                "INTERVAL" => interval = value.parse().ok().filter(|&n| n >= 1)?,
                "COUNT" => ends = Ends::After(value.parse().ok()?),
                "UNTIL" => ends = Ends::On(parse_stamp(value)?),
                "BYDAY" => {
                    // A day with a place in the month ("1MO") is no plain
                    // weekday.
                    weekdays = value
                        .split(',')
                        .filter_map(|d| Weekday::from_code(&d.to_ascii_uppercase()))
                        .collect();
                }
                _ => {}
            }
        }
        let mut recurrence = Recurrence::new(recurrence?).every(interval).ends(ends);
        recurrence.weekdays = weekdays;
        recurrence.weekdays = recurrence.sorted_weekdays();
        Some(recurrence)
    }

    /// Its weekdays, Monday first, each once.
    fn sorted_weekdays(&self) -> Vec<Weekday> {
        let mut days = self.weekdays.clone();
        days.sort();
        days.dedup();
        days
    }

    /// Whether it repeats as `other` does: the same rule, its weekdays in
    /// any order.
    pub(crate) fn same_as(&self, other: &Recurrence) -> bool {
        self.frequency == other.frequency
            && self.interval.max(1) == other.interval.max(1)
            && self.ends == other.ends
            && self.sorted_weekdays() == other.sorted_weekdays()
    }

    /// The starts of the occurrences of an event first starting at `start`
    /// that start before `before`, in order, counted in UTC.
    pub(crate) fn starts(&self, start: SystemTime, before: SystemTime) -> Vec<SystemTime> {
        let first = millis(start);
        let before = millis(before);
        let time_of_day = first.rem_euclid(DAY_MS);
        let first_day = Day::utc(start);
        let interval = i64::from(self.interval.max(1));
        let until = match self.ends {
            Ends::On(until) => millis(until),
            _ => i64::MAX,
        };
        let count = match self.ends {
            Ends::After(count) => count as usize,
            _ => usize::MAX,
        };
        let mut starts = Vec::new();
        let push = |day: Day, starts: &mut Vec<SystemTime>| -> bool {
            let at = day.epoch_days() * DAY_MS + time_of_day;
            if at < first {
                return true;
            }
            if at >= before || at > until || starts.len() >= count {
                return false;
            }
            starts.push(at_millis(at));
            true
        };
        // Periods are stepped until one passes the end; a period that
        // makes none (a 31st in a short month) is passed over.
        for period in 0.. {
            let more = match self.frequency {
                Frequency::Daily => push(first_day.add_days(period * interval), &mut starts),
                Frequency::Weekly => {
                    let week = first_day
                        .add_days(-(first_day.weekday().index() as i64))
                        .add_days(period * interval * 7);
                    let days = if self.weekdays.is_empty() {
                        vec![first_day.weekday()]
                    } else {
                        self.sorted_weekdays()
                    };
                    days.into_iter()
                        .all(|d| push(week.add_days(d.index() as i64), &mut starts))
                }
                Frequency::Monthly => {
                    let months = i64::from(first_day.month()) - 1 + period * interval;
                    let year = i64::from(first_day.year()) + months.div_euclid(12);
                    let Ok(year) = i32::try_from(year) else {
                        break;
                    };
                    let month = months.rem_euclid(12) as u32 + 1;
                    match Day::new(year, month, first_day.day()) {
                        Some(day) => push(day, &mut starts),
                        None => Day::new(year, month, 1)
                            .is_some_and(|d| d.epoch_days() * DAY_MS < before.min(until)),
                    }
                }
                Frequency::Yearly => {
                    let Ok(year) = i32::try_from(i64::from(first_day.year()) + period * interval)
                    else {
                        break;
                    };
                    match Day::new(year, first_day.month(), first_day.day()) {
                        Some(day) => push(day, &mut starts),
                        None => Day::new(year, 1, 1)
                            .is_some_and(|d| d.epoch_days() * DAY_MS < before.min(until)),
                    }
                }
            };
            if !more {
                break;
            }
        }
        starts
    }
}

impl Frequency {
    fn code(self) -> &'static str {
        match self {
            Frequency::Daily => "DAILY",
            Frequency::Weekly => "WEEKLY",
            Frequency::Monthly => "MONTHLY",
            Frequency::Yearly => "YEARLY",
        }
    }

    fn from_code(code: &str) -> Option<Frequency> {
        [
            Frequency::Daily,
            Frequency::Weekly,
            Frequency::Monthly,
            Frequency::Yearly,
        ]
        .into_iter()
        .find(|f| f.code() == code)
    }

    /// Its name in `.vs`: `daily`, `weekly`, `monthly`, `yearly`.
    pub fn as_str(self) -> &'static str {
        match self {
            Frequency::Daily => "daily",
            Frequency::Weekly => "weekly",
            Frequency::Monthly => "monthly",
            Frequency::Yearly => "yearly",
        }
    }

    pub fn from_name(name: &str) -> Option<Frequency> {
        Frequency::from_code(&name.to_ascii_uppercase())
    }
}

/// `time` as a rule's UTC date-time: `20261209T083000Z`.
fn utc_stamp(time: SystemTime) -> String {
    let ms = millis(time);
    let day = Day::from_epoch_days(ms.div_euclid(DAY_MS));
    let seconds = ms.rem_euclid(DAY_MS) / 1000;
    format!(
        "{:04}{:02}{:02}T{:02}{:02}{:02}Z",
        day.year(),
        day.month(),
        day.day(),
        seconds / 3600,
        seconds / 60 % 60,
        seconds % 60
    )
}

/// A rule's date (`20261209`, its day's end in UTC) or date-time
/// (`20261209T083000Z`; one without its `Z` read as UTC too).
fn parse_stamp(text: &str) -> Option<SystemTime> {
    let number = |range: std::ops::Range<usize>| -> Option<u32> { text.get(range)?.parse().ok() };
    let day = Day::new(
        i32::try_from(number(0..4)?).ok()?,
        number(4..6)?,
        number(6..8)?,
    )?;
    let start = day.epoch_days() * DAY_MS;
    if text.len() == 8 {
        return Some(at_millis(start + DAY_MS - 1000));
    }
    if text.as_bytes().get(8) != Some(&b'T') {
        return None;
    }
    let (hour, minute, second) = (number(9..11)?, number(11..13)?, number(13..15)?);
    if hour > 23 || minute > 59 || second > 60 {
        return None;
    }
    Some(at_millis(
        start + i64::from(hour * 3600 + minute * 60 + second) * 1000,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::day::Weekday::*;

    fn at(year: i32, month: u32, day: u32, hour: i64) -> SystemTime {
        at_millis(Day::new(year, month, day).unwrap().epoch_days() * DAY_MS + hour * 3_600_000)
    }

    #[test]
    fn rules_read_back_as_written() {
        let weekly = Recurrence::new(Frequency::Weekly)
            .every(2)
            .on(&[Wednesday, Monday])
            .ends(Ends::After(10));
        assert_eq!(
            weekly.to_rule(),
            "FREQ=WEEKLY;INTERVAL=2;COUNT=10;BYDAY=MO,WE"
        );
        let read = Recurrence::from_rule(&weekly.to_rule()).unwrap();
        assert_eq!(read.weekdays, [Monday, Wednesday]);
        assert!(read.same_as(&weekly));
        let until = Recurrence::new(Frequency::Daily).ends(Ends::On(at(2027, 1, 31, 9)));
        assert_eq!(until.to_rule(), "FREQ=DAILY;UNTIL=20270131T090000Z");
        assert_eq!(Recurrence::from_rule(&until.to_rule()), Some(until));
        // What it cannot say is left out; a date alone ends with its day.
        let monthly = Recurrence::from_rule("RRULE:FREQ=MONTHLY;BYDAY=1MO;UNTIL=20270131").unwrap();
        assert_eq!(monthly.frequency, Frequency::Monthly);
        assert!(monthly.weekdays.is_empty());
        assert_eq!(
            monthly.ends,
            Ends::On(at_millis(millis(at(2027, 2, 1, 0)) - 1000))
        );
        assert_eq!(Recurrence::from_rule("FREQ=HOURLY"), None);
        assert!(weekly.same_as(&weekly.clone().on(&[Monday, Wednesday, Monday])));
    }

    #[test]
    fn occurrences_follow_the_rule() {
        // Every other week on Monday and Wednesday, from Wednesday 2026-12-09.
        let start = at(2026, 12, 9, 9);
        let rule = Recurrence::new(Frequency::Weekly)
            .every(2)
            .on(&[Monday, Wednesday])
            .ends(Ends::After(4));
        assert_eq!(
            rule.starts(start, at(2028, 1, 1, 0)),
            [
                at(2026, 12, 9, 9),
                at(2026, 12, 21, 9),
                at(2026, 12, 23, 9),
                at(2027, 1, 4, 9)
            ]
        );
        // Monthly on the 31st passes over the months without one.
        let monthly = Recurrence::new(Frequency::Monthly).ends(Ends::On(at(2027, 5, 31, 23)));
        assert_eq!(
            monthly.starts(at(2027, 1, 31, 8), at(2030, 1, 1, 0)),
            [at(2027, 1, 31, 8), at(2027, 3, 31, 8), at(2027, 5, 31, 8)]
        );
        // A leap day repeats each fourth year; the window ends the list.
        let yearly = Recurrence::new(Frequency::Yearly);
        assert_eq!(
            yearly.starts(at(2024, 2, 29, 0), at(2029, 1, 1, 0)),
            [at(2024, 2, 29, 0), at(2028, 2, 29, 0)]
        );
        let daily = Recurrence::new(Frequency::Daily).every(3);
        assert_eq!(daily.starts(start, at(2026, 12, 15, 9)).len(), 2);
    }
}
