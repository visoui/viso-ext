//! Days on the calendar, the days of the week, and instants as the
//! platforms pass them: milliseconds from the Unix epoch.

use std::fmt;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// A day on the Gregorian calendar, wherever it is: an all-day event's,
/// a reminder's due date.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Day {
    year: i32,
    month: u8,
    day: u8,
}

impl Day {
    /// The day `day` of `month` (1 to 12) in `year`, if there is one.
    pub fn new(year: i32, month: u32, day: u32) -> Option<Day> {
        let month = u8::try_from(month).ok().filter(|m| (1..=12).contains(m))?;
        let day = u8::try_from(day)
            .ok()
            .filter(|&d| d >= 1 && u32::from(d) <= days_in_month(year, month))?;
        Some(Day { year, month, day })
    }

    pub fn year(self) -> i32 {
        self.year
    }

    /// From 1, January, to 12.
    pub fn month(self) -> u32 {
        u32::from(self.month)
    }

    /// From 1.
    pub fn day(self) -> u32 {
        u32::from(self.day)
    }

    /// The day `days` after 1970-01-01, or before it when negative.
    pub fn from_epoch_days(days: i64) -> Day {
        // Howard Hinnant's days-to-civil.
        let z = days + 719_468;
        let era = z.div_euclid(146_097);
        let doe = z.rem_euclid(146_097);
        let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
        let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
        let mp = (5 * doy + 2) / 153;
        let day = (doy - (153 * mp + 2) / 5 + 1) as u8;
        let month = if mp < 10 { mp + 3 } else { mp - 9 } as u8;
        let year = yoe + era * 400 + i64::from(month <= 2);
        Day {
            year: year.clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32,
            month,
            day,
        }
    }

    /// The days from 1970-01-01 to it, negative before.
    pub fn epoch_days(self) -> i64 {
        let year = i64::from(self.year) - i64::from(self.month <= 2);
        let era = year.div_euclid(400);
        let yoe = year.rem_euclid(400);
        let month = i64::from(self.month);
        let doy = (153 * (if month > 2 { month - 3 } else { month + 9 }) + 2) / 5
            + i64::from(self.day)
            - 1;
        let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
        era * 146_097 + doe - 719_468
    }

    /// The day `days` after it, or before it when negative.
    #[must_use]
    pub fn add_days(self, days: i64) -> Day {
        Day::from_epoch_days(self.epoch_days() + days)
    }

    pub fn weekday(self) -> Weekday {
        // 1970-01-01 was a Thursday.
        Weekday::ALL[(self.epoch_days() + 3).rem_euclid(7) as usize]
    }

    /// `YYYY-MM-DD`.
    pub fn parse(text: &str) -> Option<Day> {
        let mut parts = text.splitn(3, '-');
        let year = parts.next()?.parse().ok()?;
        let month = parts.next()?;
        let day = parts.next()?;
        if month.len() != 2 || day.len() != 2 {
            return None;
        }
        Day::new(year, month.parse().ok()?, day.parse().ok()?)
    }

    /// The UTC day `time` falls in.
    pub(crate) fn utc(time: SystemTime) -> Day {
        Day::from_epoch_days(millis(time).div_euclid(DAY_MS))
    }

    /// Its start, midnight in UTC.
    pub(crate) fn utc_start(self) -> SystemTime {
        at_millis(self.epoch_days() * DAY_MS)
    }
}

impl fmt::Display for Day {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:04}-{:02}-{:02}", self.year, self.month, self.day)
    }
}

/// The days in `month` of `year`.
fn days_in_month(year: i32, month: u8) -> u32 {
    match month {
        4 | 6 | 9 | 11 => 30,
        2 if year % 4 == 0 && (year % 100 != 0 || year % 400 == 0) => 29,
        2 => 28,
        _ => 31,
    }
}

/// A day of the week.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Weekday {
    Monday,
    Tuesday,
    Wednesday,
    Thursday,
    Friday,
    Saturday,
    Sunday,
}

impl Weekday {
    /// Monday to Sunday.
    pub const ALL: [Weekday; 7] = [
        Weekday::Monday,
        Weekday::Tuesday,
        Weekday::Wednesday,
        Weekday::Thursday,
        Weekday::Friday,
        Weekday::Saturday,
        Weekday::Sunday,
    ];

    /// Its place from Monday, 0, to Sunday, 6.
    pub fn index(self) -> usize {
        self as usize
    }

    /// Its two letters in a recurrence rule (RFC 5545): `MO`, `TU`…
    pub(crate) fn code(self) -> &'static str {
        ["MO", "TU", "WE", "TH", "FR", "SA", "SU"][self.index()]
    }

    pub(crate) fn from_code(code: &str) -> Option<Weekday> {
        Weekday::ALL.into_iter().find(|d| d.code() == code)
    }
}

/// A day's milliseconds.
pub(crate) const DAY_MS: i64 = 86_400_000;

/// `time` in milliseconds from the Unix epoch, negative before it.
pub(crate) fn millis(time: SystemTime) -> i64 {
    match time.duration_since(UNIX_EPOCH) {
        Ok(after) => i64::try_from(after.as_millis()).unwrap_or(i64::MAX),
        Err(before) => i64::try_from(before.duration().as_millis()).map_or(i64::MIN, |ms| -ms),
    }
}

/// The instant `ms` milliseconds from the Unix epoch.
pub(crate) fn at_millis(ms: i64) -> SystemTime {
    let span = Duration::from_millis(ms.unsigned_abs());
    if ms >= 0 {
        UNIX_EPOCH + span
    } else {
        UNIX_EPOCH - span
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn days_count_from_the_epoch_both_ways() {
        let epoch = Day::new(1970, 1, 1).unwrap();
        assert_eq!(epoch.epoch_days(), 0);
        assert_eq!(epoch.weekday(), Weekday::Thursday);
        for days in [-800_000, -1, 0, 59, 365, 11_016, 20_431, 2_000_000] {
            assert_eq!(Day::from_epoch_days(days).epoch_days(), days);
        }
        let leap = Day::new(2024, 2, 29).unwrap();
        assert_eq!(leap.add_days(1), Day::new(2024, 3, 1).unwrap());
        assert_eq!(leap.weekday(), Weekday::Thursday);
        assert_eq!(Day::new(2023, 2, 29), None);
        assert_eq!(Day::new(2026, 13, 1), None);
        assert_eq!(Day::parse("2026-12-09"), Day::new(2026, 12, 9));
        assert_eq!(Day::parse("2026-2-09"), None);
        assert_eq!(Day::new(2026, 12, 9).unwrap().to_string(), "2026-12-09");
    }

    #[test]
    fn instants_go_by_milliseconds() {
        for ms in [-86_400_001, -1, 0, 1, 1_765_000_000_000] {
            assert_eq!(millis(at_millis(ms)), ms);
        }
        let day = Day::new(2026, 12, 9).unwrap();
        assert_eq!(Day::utc(day.utc_start()), day);
        assert_eq!(
            Day::utc(at_millis(millis(day.utc_start()) - 1)),
            day.add_days(-1)
        );
    }
}
