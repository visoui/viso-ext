//! A store kept in memory, for headless tests.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, SystemTime};

use viso_common::{PermissionState, Reply, ServiceError, ServiceResult};

use crate::day::{Day, at_millis, millis};
use crate::{Calendar, Ends, Event, Filter, Kind, Reminder, Span, When};

/// A store in memory, repeating events as the system's do: it starts with
/// an events calendar `mock-calendar` and a reminders list `mock-reminders`,
/// both the default and writable, and leave for both granted.
///
/// A change to one occurrence of a repeating event is kept beside the
/// series; a change from a later occurrence on ends the series before it
/// and starts another, as the platforms do. Occurrences are counted in UTC.
#[derive(Clone)]
pub struct Mock {
    state: Arc<Mutex<State>>,
}

struct State {
    calendars: Vec<Calendar>,
    series: Vec<Series>,
    reminders: Vec<Reminder>,
    events_permission: PermissionState,
    reminders_permission: PermissionState,
    /// What a request answers while the leave is undecided.
    answer: PermissionState,
    next: u64,
}

/// An event as saved, and what was changed of its occurrences alone.
struct Series {
    event: Event,
    /// By the start the series gives an occurrence: the occurrence as
    /// changed, or `None` for one removed.
    exceptions: BTreeMap<i64, Option<Event>>,
}

impl Default for Mock {
    fn default() -> Self {
        Self::new()
    }
}

impl Mock {
    pub fn new() -> Self {
        let calendar = |id: &str, title: &str, kind| Calendar {
            id: id.into(),
            title: title.into(),
            color: 0x1e88e5,
            account: "Mock".into(),
            writable: true,
            default: true,
            kind,
        };
        Self {
            state: Arc::new(Mutex::new(State {
                calendars: vec![
                    calendar("mock-calendar", "Calendar", Kind::Events),
                    calendar("mock-reminders", "Reminders", Kind::Reminders),
                ],
                series: Vec::new(),
                reminders: Vec::new(),
                events_permission: PermissionState::Granted,
                reminders_permission: PermissionState::Granted,
                answer: PermissionState::Granted,
                next: 0,
            })),
        }
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Sets where the leave for `kind` stands.
    pub fn set_permission(&self, kind: Kind, state: PermissionState) {
        *self.state().permission(kind) = state;
    }

    /// What a request for undecided leave answers, granted until set.
    pub fn answer_requests(&self, state: PermissionState) {
        self.state().answer = state;
    }

    /// Adds `calendar`, or replaces the one with its id.
    pub fn add_calendar(&self, calendar: Calendar) {
        let mut state = self.state();
        state.calendars.retain(|c| c.id != calendar.id);
        state.calendars.push(calendar);
    }

    pub(crate) fn permission(&self, kind: Kind) -> PermissionState {
        *self.state().permission(kind)
    }

    pub(crate) fn request_permission(&self, kind: Kind) -> Reply<PermissionState> {
        let mut state = self.state();
        let answer = state.answer;
        let permission = state.permission(kind);
        if *permission == PermissionState::Prompt {
            *permission = answer;
        }
        Reply::ready(Ok(*permission))
    }

    pub(crate) fn calendars(&self, kind: Kind) -> Reply<Vec<Calendar>> {
        let state = self.state();
        Reply::ready(state.granted(kind).map(|()| {
            state
                .calendars
                .iter()
                .filter(|c| c.kind == kind)
                .cloned()
                .collect()
        }))
    }

    pub(crate) fn events(
        &self,
        from: SystemTime,
        to: SystemTime,
        calendars: &[String],
    ) -> Reply<Vec<Event>> {
        let state = self.state();
        Reply::ready(state.granted(Kind::Events).map(|()| {
            let mut events: Vec<Event> = state
                .series
                .iter()
                .filter(|s| calendars.is_empty() || calendars.contains(&s.event.calendar))
                .flat_map(|s| s.occurrences(to))
                .filter(|e| overlaps(e, from, to))
                .collect();
            events.sort_by_key(Event::start);
            events
        }))
    }

    pub(crate) fn save_event(&self, event: &Event, span: Span) -> Reply<Event> {
        Reply::ready(self.state().save_event(event, span))
    }

    pub(crate) fn remove_event(&self, event: &Event, span: Span) -> Reply<()> {
        Reply::ready(self.state().remove_event(event, span))
    }

    pub(crate) fn reminders(&self, filter: Filter, calendars: &[String]) -> Reply<Vec<Reminder>> {
        let state = self.state();
        Reply::ready(state.granted(Kind::Reminders).map(|()| {
            state
                .reminders
                .iter()
                .filter(|r| calendars.is_empty() || calendars.contains(&r.calendar))
                .filter(|r| match filter {
                    Filter::Incomplete => r.completed.is_none(),
                    Filter::Completed => r.completed.is_some(),
                    Filter::All => true,
                })
                .cloned()
                .collect()
        }))
    }

    pub(crate) fn save_reminder(&self, reminder: &Reminder) -> Reply<Reminder> {
        let mut state = self.state();
        let saved = state.granted(Kind::Reminders).and_then(|()| {
            let mut reminder = reminder.clone();
            reminder.calendar = state.calendar(&reminder.calendar, Kind::Reminders)?;
            if reminder.id.is_empty() {
                reminder.id = state.id("reminder");
                state.reminders.push(reminder.clone());
            } else {
                let kept = state
                    .reminders
                    .iter_mut()
                    .find(|r| r.id == reminder.id)
                    .ok_or_else(|| missing("reminder"))?;
                *kept = reminder.clone();
            }
            Ok(reminder)
        });
        Reply::ready(saved)
    }

    pub(crate) fn remove_reminder(&self, reminder: &Reminder) -> Reply<()> {
        let mut state = self.state();
        let removed = state.granted(Kind::Reminders).and_then(|()| {
            let before = state.reminders.len();
            state.reminders.retain(|r| r.id != reminder.id);
            if state.reminders.len() == before {
                Err(missing("reminder"))
            } else {
                Ok(())
            }
        });
        Reply::ready(removed)
    }
}

impl State {
    fn permission(&mut self, kind: Kind) -> &mut PermissionState {
        match kind {
            Kind::Events => &mut self.events_permission,
            Kind::Reminders => &mut self.reminders_permission,
        }
    }

    fn granted(&self, kind: Kind) -> ServiceResult<()> {
        let state = match kind {
            Kind::Events => self.events_permission,
            Kind::Reminders => self.reminders_permission,
        };
        if state.is_granted() {
            Ok(())
        } else {
            Err(ServiceError::Denied)
        }
    }

    fn id(&mut self, what: &str) -> String {
        self.next += 1;
        format!("mock-{what}-{}", self.next)
    }

    /// The writable calendar of `kind` `id` names, or the default one for
    /// none.
    fn calendar(&self, id: &str, kind: Kind) -> ServiceResult<String> {
        let calendar = self
            .calendars
            .iter()
            .filter(|c| c.kind == kind)
            .find(|c| if id.is_empty() { c.default } else { c.id == id })
            .ok_or_else(|| missing("calendar"))?;
        if !calendar.writable {
            return Err(ServiceError::Failed(format!(
                "{} is read-only",
                calendar.title
            )));
        }
        Ok(calendar.id.clone())
    }

    fn series(&mut self, id: &str) -> ServiceResult<usize> {
        self.series
            .iter()
            .position(|s| s.event.id == id)
            .ok_or_else(|| missing("event"))
    }

    fn save_event(&mut self, event: &Event, span: Span) -> ServiceResult<Event> {
        self.granted(Kind::Events)?;
        let mut event = event.clone();
        event.calendar = self.calendar(&event.calendar, Kind::Events)?;
        if event.id.is_empty() {
            event.id = self.id("event");
            event.occurrence = None;
            self.series.push(Series {
                event: event.clone(),
                exceptions: BTreeMap::new(),
            });
            return Ok(event);
        }
        let at = self.series(&event.id)?;
        let series = &mut self.series[at];
        let occurrence = event
            .occurrence
            .filter(|_| series.event.recurrence.is_some());
        match (occurrence, span) {
            // The event, or its whole series.
            (None, _) => {
                series.event = Event {
                    occurrence: None,
                    ..event.clone()
                };
                series.exceptions.clear();
                Ok(series.event.clone())
            }
            (Some(occurrence), Span::This) => {
                event.recurrence = None;
                series
                    .exceptions
                    .insert(millis(occurrence), Some(event.clone()));
                Ok(event)
            }
            (Some(occurrence), Span::Future) if occurrence <= series.event.start() => {
                series.event = Event {
                    occurrence: None,
                    ..event.clone()
                };
                series.exceptions.clear();
                Ok(series.event.clone())
            }
            (Some(occurrence), Span::Future) => {
                let old = series.event.recurrence.clone();
                let before = series.end_before(occurrence);
                // The same rule goes on with what is left of its count.
                if let Some(recurrence) = event.recurrence.as_mut()
                    && let Ends::After(count) = recurrence.ends
                    && old.is_some_and(|old| old.same_as(recurrence))
                {
                    recurrence.ends = Ends::After(count.saturating_sub(before).max(1));
                }
                event.id = self.id("event");
                event.occurrence = None;
                self.series.push(Series {
                    event: event.clone(),
                    exceptions: BTreeMap::new(),
                });
                Ok(event)
            }
        }
    }

    fn remove_event(&mut self, event: &Event, span: Span) -> ServiceResult<()> {
        self.granted(Kind::Events)?;
        let at = self.series(&event.id)?;
        let series = &mut self.series[at];
        let occurrence = event
            .occurrence
            .filter(|_| series.event.recurrence.is_some());
        match (occurrence, span) {
            (Some(occurrence), Span::This) => {
                series.exceptions.insert(millis(occurrence), None);
            }
            (Some(occurrence), Span::Future) if occurrence > series.event.start() => {
                series.end_before(occurrence);
            }
            _ => {
                self.series.remove(at);
            }
        }
        Ok(())
    }
}

impl Series {
    /// Its occurrences that start before `before`, as changed.
    fn occurrences(&self, before: SystemTime) -> Vec<Event> {
        let Some(recurrence) = &self.event.recurrence else {
            return vec![self.event.clone()];
        };
        let start = self.event.start();
        let length = self.event.end().duration_since(start).unwrap_or_default();
        let mut events: Vec<Event> = recurrence
            .starts(start, before)
            .into_iter()
            .filter(|s| !self.exceptions.contains_key(&millis(*s)))
            .map(|s| {
                let mut event = self.event.clone();
                event.when = moved(&self.event.when, s, length);
                event.occurrence = Some(s);
                event
            })
            .collect();
        events.extend(self.exceptions.iter().filter_map(|(&at, changed)| {
            changed.clone().map(|mut event| {
                event.occurrence = Some(at_millis(at));
                event
            })
        }));
        events
    }

    /// Ends it before `occurrence`; the occurrences it keeps.
    fn end_before(&mut self, occurrence: SystemTime) -> u32 {
        let before = self
            .event
            .recurrence
            .as_ref()
            .map_or(0, |r| r.starts(self.event.start(), occurrence).len());
        if let Some(recurrence) = &mut self.event.recurrence {
            recurrence.ends = Ends::On(at_millis(millis(occurrence) - 1));
        }
        self.exceptions.retain(|&at, _| at < millis(occurrence));
        u32::try_from(before).unwrap_or(u32::MAX)
    }
}

/// `when` moved to start at `start`, as long as it was.
fn moved(when: &When, start: SystemTime, length: Duration) -> When {
    match when {
        When::At { time_zone, .. } => When::At {
            start,
            end: start + length,
            time_zone: time_zone.clone(),
        },
        When::Days { first, last } => {
            let day = Day::utc(start);
            When::Days {
                first: day,
                last: day.add_days(last.epoch_days() - first.epoch_days()),
            }
        }
    }
}

/// Whether `event` takes place between `from` and `to`; one that lasts no
/// time, if it starts there.
fn overlaps(event: &Event, from: SystemTime, to: SystemTime) -> bool {
    let (start, end) = (event.start(), event.end());
    if start == end {
        start >= from && start < to
    } else {
        start < to && end > from
    }
}

fn missing(what: &str) -> ServiceError {
    ServiceError::Failed(format!("no such {what}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::day::DAY_MS;
    use crate::{Frequency, Recurrence, Store};

    fn take<T>(mut reply: Reply<T>) -> ServiceResult<T> {
        reply.try_take().expect("the mock answers at once")
    }

    fn at(day: Day, hour: i64) -> SystemTime {
        at_millis(day.epoch_days() * DAY_MS + hour * 3_600_000)
    }

    #[test]
    fn events_are_added_read_changed_and_removed() {
        let store = Store::mock(&Mock::new());
        let day = Day::new(2026, 12, 9).unwrap();
        let mut event = Event::new("Standup", When::at(at(day, 9), at(day, 10)));
        event.alarms.push(crate::Alarm::minutes_before(10));
        let saved = take(store.save_event(&event, Span::This)).unwrap();
        assert_eq!(saved.id, "mock-event-1");
        assert_eq!(saved.calendar, "mock-calendar");
        let all_day =
            take(store.save_event(&Event::new("Holiday", When::day(day)), Span::This)).unwrap();
        let read = take(store.events(at(day, 0), at(day, 24), &[] as &[&str])).unwrap();
        assert_eq!(read, [all_day.clone(), saved.clone()]);
        let mut changed = saved.clone();
        changed.title = "Planning".into();
        take(store.save_event(&changed, Span::This)).unwrap();
        take(store.remove_event(&all_day, Span::This)).unwrap();
        let read = take(store.events(at(day, 0), at(day, 24), &["mock-calendar"])).unwrap();
        assert_eq!(read, [changed]);
        // Outside the range, or in another calendar, it is not read.
        assert!(
            take(store.events(at(day, 10), at(day, 12), &[] as &[&str]))
                .unwrap()
                .is_empty()
        );
        assert!(
            take(store.events(at(day, 0), at(day, 24), &["other"]))
                .unwrap()
                .is_empty()
        );
        let mut wrong = Event::new("Backwards", When::at(at(day, 10), at(day, 9)));
        assert!(take(store.save_event(&wrong, Span::This)).is_err());
        wrong.when = When::at(at(day, 9), at(day, 10));
        wrong.calendar = "missing".into();
        assert!(take(store.save_event(&wrong, Span::This)).is_err());
    }

    #[test]
    fn a_repeating_event_changes_one_occurrence_or_those_after() {
        let store = Store::mock(&Mock::new());
        let first = Day::new(2026, 12, 7).unwrap();
        let mut event = Event::new("Gym", When::at(at(first, 18), at(first, 19)));
        event.recurrence = Some(Recurrence::new(Frequency::Daily).ends(Ends::After(5)));
        let series = take(store.save_event(&event, Span::Future)).unwrap();
        let week = |store: &Store| {
            take(store.events(at(first, 0), at(first.add_days(7), 0), &[] as &[&str])).unwrap()
        };
        let days = week(&store);
        assert_eq!(days.len(), 5);
        assert_eq!(days[2].occurrence, Some(at(first.add_days(2), 18)));
        // The third moves an hour on, alone.
        let mut third = days[2].clone();
        third.when = When::at(at(first.add_days(2), 19), at(first.add_days(2), 20));
        take(store.save_event(&third, Span::This)).unwrap();
        // The fourth is removed alone.
        take(store.remove_event(&days[3], Span::This)).unwrap();
        let days = week(&store);
        assert_eq!(days.len(), 4);
        assert_eq!(days[2].start(), at(first.add_days(2), 19));
        assert_eq!(days[2].occurrence, Some(at(first.add_days(2), 18)));
        // From the second on, it is renamed: the first keeps its name, and
        // what is left of the count goes on.
        let mut second = days[1].clone();
        second.title = "Run".into();
        let rest = take(store.save_event(&second, Span::Future)).unwrap();
        assert_ne!(rest.id, series.id);
        let days = week(&store);
        let titles: Vec<&str> = days.iter().map(|e| e.title.as_str()).collect();
        assert_eq!(titles, ["Gym", "Run", "Run", "Run", "Run"]);
        // Removed from the third on, two are left.
        take(store.remove_event(&days[2], Span::Future)).unwrap();
        assert_eq!(week(&store).len(), 2);
    }

    #[test]
    fn reminders_and_leave() {
        let mock = Mock::new();
        let store = Store::mock(&mock);
        let mut reminder = Reminder::new("Buy milk");
        reminder.due = Some(crate::Due::Day(Day::new(2026, 12, 10).unwrap()));
        let saved = take(store.save_reminder(&reminder)).unwrap();
        assert_eq!(saved.calendar, "mock-reminders");
        let mut done = saved.clone();
        done.completed = Some(SystemTime::UNIX_EPOCH);
        take(store.save_reminder(&done)).unwrap();
        assert!(
            take(store.reminders(Filter::Incomplete, &[] as &[&str]))
                .unwrap()
                .is_empty()
        );
        assert_eq!(
            take(store.reminders(Filter::Completed, &[] as &[&str])).unwrap(),
            [done.clone()]
        );
        take(store.remove_reminder(&done)).unwrap();
        assert!(
            take(store.reminders(Filter::All, &[] as &[&str]))
                .unwrap()
                .is_empty()
        );

        mock.set_permission(Kind::Events, PermissionState::Prompt);
        mock.answer_requests(PermissionState::Denied);
        assert_eq!(store.permission(Kind::Events), PermissionState::Prompt);
        assert!(matches!(
            take(store.calendars(Kind::Events)),
            Err(ServiceError::Denied)
        ));
        assert_eq!(
            take(store.request_permission(Kind::Events)).unwrap(),
            PermissionState::Denied
        );
        assert_eq!(store.permission(Kind::Reminders), PermissionState::Granted);
    }
}
