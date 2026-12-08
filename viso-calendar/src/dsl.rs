//! `viso::calendar` for `.vs` views (the `dsl` feature): read the user's
//! calendars, events and reminders, and add, change and remove them, with
//! no Rust of the app's own.
//!
//! ```vs
//! import viso::calendar::{Event, request_permission, events, save_event, new_event, set_alarms, now}
//!
//! export component Agenda {
//!     state week: List<Event> = []
//!     state said = ""
//!
//!     task load(from: I64) -> Result<List<Event>, String> {
//!         let asked = await request_permission("events")
//!         match asked {
//!             Ok(state) => if state == "granted" {
//!                 await events(from, from + 7 * 86400000, [])
//!             } else {
//!                 Err("no leave to read the calendar")
//!             },
//!             Err(why) => Err(why),
//!         }
//!     }
//!
//!     task add(start: I64) -> Result<Event, String> {
//!         let event = new_event("Dentist", start, start + 1800000, false)
//!         await save_event(set_alarms(event, [30]), false)
//!     }
//!
//!     effect begin {
//!         start load(now()) as loading {
//!             success (found) { week = found }
//!             error (why) { said = why }
//!         }
//!     }
//!
//!     view {
//!         Column {
//!             for event in week key "{event.id} {event.start}" {
//!                 Text(event.title)
//!             }
//!             Button("Add") {
//!                 on click {
//!                     start add(now() + 3600000) as adding {
//!                         success (e) { said = "added {e.title}" }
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
//! Records come from the library: `new_event`, `edit_event`, `set_alarms`,
//! `set_repeat`, `set_calendar`, `new_repeat`, `new_reminder`,
//! `edit_reminder` and `set_completed` make them, as `.vs` builds no native
//! record itself.
//!
//! Times are milliseconds from the Unix epoch, as `now()` answers (an
//! action: read it in an effect or a handler, and hand it to a task). An
//! all-day event's `start` is its first day's midnight in UTC and its
//! `end` the midnight after its last day. `kind` is `"events"` or
//! `"reminders"`; leave is `"granted"`, `"denied"` or `"prompt"`. An
//! event's `alarms` are minutes before it starts; its `repeat`'s
//! `frequency` is `daily`, `weekly`, `monthly` or `yearly` and its
//! `weekdays` `monday` to `sunday`. `future: true` changes or removes an
//! occurrence of a repeating event and those after it, `false` the
//! occurrence alone.
//!
//! The library holds one [`Store`] for the process, made on first use, and
//! keeps what it last read of each event and reminder: saving a record it
//! read keeps what the record does not carry (an alarm at an instant, a
//! repeat rule it cannot say).

use std::cell::RefCell;
use std::collections::HashMap;
use std::time::{Duration, SystemTime};

use viso::native::{NativeData, NativeLibrary, native};
use viso_common::{PermissionState, Reply, ServiceResult};

use crate::day::{Day, Weekday, at_millis, millis};
use crate::{Alarm, Ends, Filter, Frequency, Kind, Recurrence, Span, Store, When};

/// The library `.vs` imports as `viso::calendar`.
pub static NATIVES: &[&NativeLibrary] = &[&CALENDAR];

// `edit_event` takes each field a view changes, as its `.vs` call does.
#[allow(clippy::too_many_arguments)]
static CALENDAR: NativeLibrary = NativeLibrary {
    path: "viso::calendar",
    version: 1,
    functions: &[
        // The wall clock, in milliseconds from the epoch.
        native!(action "now" |_cx| -> i64 { Ok(millis(SystemTime::now())) }),
        // Where the leave for `kind` stands.
        native!(action "permission" |_cx, kind: String| -> String {
            Ok(match kind_named(&kind) {
                Ok(kind) => state(with(|l| l.store.permission(kind))),
                Err(_) => "denied".into(),
            })
        }),
        // Asks the user for leave for `kind` while it is undecided.
        native!(task "request_permission" async |_cx, kind: String| -> Result<String, String> {
            let reply = kind_named(&kind).map(|kind| with(|l| l.store.request_permission(kind)));
            Ok(async move { Ok(answer(reply).await.map(state)) })
        }),
        // The user's calendars of `kind`.
        native!(task "calendars" async |_cx, kind: String| -> Result<Vec<Calendar>, String> {
            let reply = kind_named(&kind).map(|kind| with(|l| l.store.calendars(kind)));
            Ok(async move {
                Ok(answer(reply)
                    .await
                    .map(|calendars| calendars.iter().map(Calendar::from).collect()))
            })
        }),
        // The events between `from` and `to`, in `calendars` (every one when
        // empty).
        native!(task "events" async |_cx, from: i64, to: i64, calendars: Vec<String>| -> Result<Vec<Event>, String> {
            let reply = with(|l| l.store.events(at_millis(from), at_millis(to), &calendars));
            Ok(async move {
                Ok(answer(Ok(reply)).await.map(|events| with(|l| l.keep_events(events))))
            })
        }),
        // Adds `event` (an empty `id`) or changes it.
        native!(task "save_event" async |_cx, event: Event, future: bool| -> Result<Event, String> {
            let reply = with(|l| {
                let event = l.event(&event);
                event.map(|event| l.store.save_event(&event, span(future)))
            });
            Ok(async move {
                Ok(answer(reply).await.map(|saved| with(|l| l.keep_events(vec![saved]).remove(0))))
            })
        }),
        native!(task "remove_event" async |_cx, event: Event, future: bool| -> Result<(), String> {
            let reply = with(|l| {
                let event = l.event(&event);
                event.map(|event| l.store.remove_event(&event, span(future)))
            });
            Ok(async move { Ok(answer(reply).await) })
        }),
        // The reminders `filter` (`incomplete`, `completed` or `all`) takes,
        // in `calendars` (every list when empty).
        native!(task "reminders" async |_cx, filter: String, calendars: Vec<String>| -> Result<Vec<Reminder>, String> {
            let reply = filter_named(&filter).map(|filter| with(|l| l.store.reminders(filter, &calendars)));
            Ok(async move {
                Ok(answer(reply).await.map(|found| with(|l| l.keep_reminders(found))))
            })
        }),
        native!(task "save_reminder" async |_cx, reminder: Reminder| -> Result<Reminder, String> {
            let reply = with(|l| {
                let reminder = l.reminder(&reminder);
                reminder.map(|reminder| l.store.save_reminder(&reminder))
            });
            Ok(async move {
                Ok(answer(reply).await.map(|saved| with(|l| l.keep_reminders(vec![saved]).remove(0))))
            })
        }),
        native!(task "remove_reminder" async |_cx, reminder: Reminder| -> Result<(), String> {
            let reply = with(|l| {
                let reminder = l.reminder(&reminder);
                reminder.map(|reminder| l.store.remove_reminder(&reminder))
            });
            Ok(async move { Ok(answer(reply).await) })
        }),
        // A new event `title` from `start` to `end`, for the default calendar.
        native!(fn "new_event" |_cx, title: String, start: i64, end: i64, all_day: bool| -> Event {
            Ok(Event {
                title,
                start,
                end,
                all_day,
                ..Event::default()
            })
        })
        .pure(),
        // `event` with these fields instead of its own.
        native!(fn "edit_event" |_cx, event: Event, title: String, location: String, notes: String, start: i64, end: i64, all_day: bool| -> Event {
            Ok(Event {
                title,
                location,
                notes,
                start,
                end,
                all_day,
                ..event
            })
        })
        .pure(),
        // `event` alerting `minutes` before it starts.
        native!(fn "set_alarms" |_cx, event: Event, minutes: Vec<i64>| -> Event {
            Ok(Event {
                alarms: minutes,
                ..event
            })
        })
        .pure(),
        // `event` repeating as `repeat` says, or once.
        native!(fn "set_repeat" |_cx, event: Event, repeat: Option<Repeat>| -> Event {
            Ok(Event { repeat, ..event })
        })
        .pure(),
        // `event` in the calendar `calendar`; empty for the default one.
        native!(fn "set_calendar" |_cx, event: Event, calendar: String| -> Event {
            Ok(Event { calendar, ..event })
        })
        .pure(),
        // Every `interval` days, weeks, months or years, on `weekdays` for
        // a weekly event, `count` times or `until` then (neither for ever).
        native!(fn "new_repeat" |_cx, frequency: String, interval: i64, weekdays: Vec<String>, count: Option<i64>, until: Option<i64>| -> Repeat {
            Ok(Repeat {
                frequency,
                interval,
                weekdays,
                count,
                until,
            })
        })
        .pure(),
        // A new reminder `title`, for the default list.
        native!(fn "new_reminder" |_cx, title: String| -> Reminder {
            Ok(Reminder {
                title,
                ..Reminder::default()
            })
        })
        .pure(),
        // `reminder` with these fields instead of its own.
        native!(fn "edit_reminder" |_cx, reminder: Reminder, title: String, notes: String, due: Option<i64>, due_all_day: bool, priority: i64| -> Reminder {
            Ok(Reminder {
                title,
                notes,
                due,
                due_all_day,
                priority,
                ..reminder
            })
        })
        .pure(),
        // `reminder` done at `completed`, or not done.
        native!(fn "set_completed" |_cx, reminder: Reminder, completed: Option<i64>| -> Reminder {
            Ok(Reminder {
                completed,
                ..reminder
            })
        })
        .pure(),
    ],
    types: &[Calendar::TYPE, Event::TYPE, Repeat::TYPE, Reminder::TYPE],
    traits: &[],
    derives: &[],
    widgets: &[],
    session: None,
};

/// One of the user's calendars ([`crate::Calendar`]).
#[derive(Debug, Clone, PartialEq, Default, NativeData)]
#[native(path = "viso::calendar::Calendar")]
pub struct Calendar {
    pub id: String,
    pub title: String,
    /// `0xRRGGBB`.
    pub color: i64,
    pub account: String,
    pub writable: bool,
    pub default: bool,
}

/// An event, or an occurrence of a repeating one ([`crate::Event`]).
#[derive(Debug, Clone, PartialEq, Default, NativeData)]
#[native(path = "viso::calendar::Event")]
pub struct Event {
    /// Empty for one not yet saved.
    pub id: String,
    /// Empty for the default calendar.
    pub calendar: String,
    pub title: String,
    pub location: String,
    pub notes: String,
    pub start: i64,
    pub end: i64,
    pub all_day: bool,
    /// An IANA zone, `Europe/Paris`; empty for the device's.
    pub time_zone: String,
    /// Minutes before it starts.
    pub alarms: Vec<i64>,
    pub repeat: Option<Repeat>,
    /// For an occurrence of a repeating event, when the series starts it.
    pub occurrence: Option<i64>,
}

/// How an event repeats ([`Recurrence`]).
#[derive(Debug, Clone, PartialEq, Default, NativeData)]
#[native(path = "viso::calendar::Repeat")]
pub struct Repeat {
    /// `daily`, `weekly`, `monthly` or `yearly`.
    pub frequency: String,
    /// Every how many periods; 1 for each.
    pub interval: i64,
    /// `monday` to `sunday`, for a weekly event; none for its start's day.
    pub weekdays: Vec<String>,
    /// After how many occurrences it ends, if it counts them.
    pub count: Option<i64>,
    /// When it ends, if it ends at an instant.
    pub until: Option<i64>,
}

/// A reminder ([`crate::Reminder`]).
#[derive(Debug, Clone, PartialEq, Default, NativeData)]
#[native(path = "viso::calendar::Reminder")]
pub struct Reminder {
    pub id: String,
    pub calendar: String,
    pub title: String,
    pub notes: String,
    /// When it is due; with `due_all_day`, the day's midnight in UTC.
    pub due: Option<i64>,
    pub due_all_day: bool,
    /// 1, the highest, to 9; 0 for none.
    pub priority: i64,
    /// When it was done, if it is.
    pub completed: Option<i64>,
}

/// Have the library read and write `store` from now on: a
/// [`Store::mock`] in a test.
pub fn use_store(store: Store) {
    LIBRARY.with(|library| *library.borrow_mut() = Some(Library::new(store)));
}

thread_local! {
    /// The library's store and what it last read: views run on the UI
    /// thread.
    static LIBRARY: RefCell<Option<Library>> = const { RefCell::new(None) };
}

fn with<T>(f: impl FnOnce(&mut Library) -> T) -> T {
    LIBRARY.with(|library| {
        f(library
            .borrow_mut()
            .get_or_insert_with(|| Library::new(Store::new())))
    })
}

struct Library {
    store: Store,
    /// The last of each event read, by its id and occurrence.
    events: HashMap<(String, Option<i64>), crate::Event>,
    /// The last of each reminder read, by its id.
    reminders: HashMap<String, crate::Reminder>,
}

/// How many events or reminders are kept, at most, before the oldest
/// reads are let go.
const KEPT: usize = 4096;

impl Library {
    fn new(store: Store) -> Self {
        Self {
            store,
            events: HashMap::new(),
            reminders: HashMap::new(),
        }
    }

    /// `events` as views' records, each kept.
    fn keep_events(&mut self, events: Vec<crate::Event>) -> Vec<Event> {
        if self.events.len() + events.len() > KEPT {
            self.events.clear();
        }
        events
            .into_iter()
            .map(|event| {
                let shown = Event::from(&event);
                self.events
                    .insert((shown.id.clone(), shown.occurrence), event);
                shown
            })
            .collect()
    }

    fn keep_reminders(&mut self, reminders: Vec<crate::Reminder>) -> Vec<Reminder> {
        if self.reminders.len() + reminders.len() > KEPT {
            self.reminders.clear();
        }
        reminders
            .into_iter()
            .map(|reminder| {
                let shown = Reminder::from(&reminder);
                self.reminders.insert(shown.id.clone(), reminder);
                shown
            })
            .collect()
    }

    /// The crate's event `shown` stands for: as last read, with what the
    /// record changed.
    fn event(&self, shown: &Event) -> Result<crate::Event, String> {
        let known = self.events.get(&(shown.id.clone(), shown.occurrence));
        let when = if shown.all_day {
            let first = Day::utc(at_millis(shown.start));
            When::Days {
                first,
                last: Day::utc(at_millis(shown.end - 1)).max(first),
            }
        } else {
            When::At {
                start: at_millis(shown.start),
                end: at_millis(shown.end),
                time_zone: (!shown.time_zone.is_empty()).then(|| shown.time_zone.clone()),
            }
        };
        let alarms = match known {
            Some(known) if minutes(known) == shown.alarms => known.alarms.clone(),
            _ => shown
                .alarms
                .iter()
                .map(|&m| Alarm::Before(Duration::from_secs(m.max(0) as u64 * 60)))
                .collect(),
        };
        let recurrence = match (&shown.repeat, known.and_then(|k| k.recurrence.as_ref())) {
            (None, _) => None,
            (Some(repeat), known) => {
                let asked = recurrence(repeat)?;
                // A rule read back keeps what this record cannot say.
                Some(match known {
                    Some(known) if known.same_as(&asked) => known.clone(),
                    _ => asked,
                })
            }
        };
        Ok(crate::Event {
            id: shown.id.clone(),
            calendar: shown.calendar.clone(),
            title: shown.title.clone(),
            location: shown.location.clone(),
            notes: shown.notes.clone(),
            when,
            alarms,
            recurrence,
            occurrence: shown.occurrence.map(at_millis),
        })
    }

    fn reminder(&self, shown: &Reminder) -> Result<crate::Reminder, String> {
        let known = self.reminders.get(&shown.id);
        let priority = u8::try_from(shown.priority)
            .ok()
            .filter(|p| *p <= 9)
            .ok_or_else(|| format!("no priority {}", shown.priority))?;
        Ok(crate::Reminder {
            id: shown.id.clone(),
            calendar: shown.calendar.clone(),
            title: shown.title.clone(),
            notes: shown.notes.clone(),
            due: shown.due.map(|due| {
                if shown.due_all_day {
                    crate::Due::Day(Day::utc(at_millis(due)))
                } else {
                    crate::Due::At(at_millis(due))
                }
            }),
            priority,
            completed: shown.completed.map(at_millis),
            alarms: known.map_or_else(Vec::new, |k| k.alarms.clone()),
        })
    }
}

/// `event`'s alarms as minutes before it starts.
fn minutes(event: &crate::Event) -> Vec<i64> {
    let start = millis(event.start());
    event
        .alarms
        .iter()
        .map(|alarm| match alarm {
            Alarm::Before(before) => (before.as_secs() / 60) as i64,
            Alarm::At(at) => (start - millis(*at)) / 60_000,
        })
        .collect()
}

impl From<&crate::Calendar> for Calendar {
    fn from(calendar: &crate::Calendar) -> Self {
        Calendar {
            id: calendar.id.clone(),
            title: calendar.title.clone(),
            color: i64::from(calendar.color),
            account: calendar.account.clone(),
            writable: calendar.writable,
            default: calendar.default,
        }
    }
}

impl From<&crate::Event> for Event {
    fn from(event: &crate::Event) -> Self {
        let time_zone = match &event.when {
            When::At {
                time_zone: Some(zone),
                ..
            } => zone.clone(),
            _ => String::new(),
        };
        Event {
            id: event.id.clone(),
            calendar: event.calendar.clone(),
            title: event.title.clone(),
            location: event.location.clone(),
            notes: event.notes.clone(),
            start: millis(event.start()),
            end: millis(event.end()),
            all_day: event.when.is_all_day(),
            time_zone,
            alarms: minutes(event),
            repeat: event.recurrence.as_ref().map(Repeat::from),
            occurrence: event.occurrence.map(millis),
        }
    }
}

impl From<&Recurrence> for Repeat {
    fn from(recurrence: &Recurrence) -> Self {
        let mut weekdays = recurrence.weekdays.clone();
        weekdays.sort();
        weekdays.dedup();
        Repeat {
            frequency: recurrence.frequency.as_str().into(),
            interval: i64::from(recurrence.interval),
            weekdays: weekdays.iter().map(|d| weekday_name(*d).into()).collect(),
            count: match recurrence.ends {
                Ends::After(count) => Some(i64::from(count)),
                _ => None,
            },
            until: match recurrence.ends {
                Ends::On(until) => Some(millis(until)),
                _ => None,
            },
        }
    }
}

impl From<&crate::Reminder> for Reminder {
    fn from(reminder: &crate::Reminder) -> Self {
        let (due, due_all_day) = match reminder.due {
            Some(crate::Due::Day(day)) => (Some(millis(day.utc_start())), true),
            Some(crate::Due::At(at)) => (Some(millis(at)), false),
            None => (None, false),
        };
        Reminder {
            id: reminder.id.clone(),
            calendar: reminder.calendar.clone(),
            title: reminder.title.clone(),
            notes: reminder.notes.clone(),
            due,
            due_all_day,
            priority: i64::from(reminder.priority),
            completed: reminder.completed.map(millis),
        }
    }
}

/// The recurrence `repeat` says.
fn recurrence(repeat: &Repeat) -> Result<Recurrence, String> {
    let frequency = Frequency::from_name(&repeat.frequency)
        .ok_or_else(|| format!("no frequency {}", repeat.frequency))?;
    let weekdays = repeat
        .weekdays
        .iter()
        .map(|name| {
            Weekday::ALL
                .into_iter()
                .find(|d| weekday_name(*d) == name)
                .ok_or_else(|| format!("no weekday {name}"))
        })
        .collect::<Result<Vec<_>, _>>()?;
    let ends = match (repeat.count, repeat.until) {
        (Some(count), _) => Ends::After(u32::try_from(count.max(1)).unwrap_or(u32::MAX)),
        (None, Some(until)) => Ends::On(at_millis(until)),
        (None, None) => Ends::Never,
    };
    Ok(Recurrence::new(frequency)
        .every(u32::try_from(repeat.interval.max(1)).unwrap_or(u32::MAX))
        .on(&weekdays)
        .ends(ends))
}

fn weekday_name(day: Weekday) -> &'static str {
    [
        "monday",
        "tuesday",
        "wednesday",
        "thursday",
        "friday",
        "saturday",
        "sunday",
    ][day.index()]
}

fn kind_named(name: &str) -> Result<Kind, String> {
    match name {
        "events" => Ok(Kind::Events),
        "reminders" => Ok(Kind::Reminders),
        other => Err(format!("no kind {other}: `events` or `reminders`")),
    }
}

fn filter_named(name: &str) -> Result<Filter, String> {
    match name {
        "incomplete" => Ok(Filter::Incomplete),
        "completed" => Ok(Filter::Completed),
        "all" => Ok(Filter::All),
        other => Err(format!(
            "no filter {other}: `incomplete`, `completed` or `all`"
        )),
    }
}

fn span(future: bool) -> Span {
    if future { Span::Future } else { Span::This }
}

fn state(state: PermissionState) -> String {
    match state {
        PermissionState::Granted => "granted",
        PermissionState::Denied => "denied",
        PermissionState::Prompt => "prompt",
    }
    .into()
}

/// `reply`'s answer, its error as text; an error before it was asked
/// answers at once.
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
    fn records_keep_what_they_cannot_say() {
        use crate::Mock;
        let store = Store::mock(&Mock::new());
        let mut library = Library::new(store);
        let start = at_millis(1_765_270_800_000);
        let mut event =
            crate::Event::new("Call", When::at(start, start + Duration::from_secs(1800)));
        event.id = "e".into();
        event.alarms = vec![Alarm::At(start - Duration::from_secs(300))];
        event.recurrence = Some(
            Recurrence::new(Frequency::Weekly)
                .on(&[Weekday::Friday, Weekday::Monday])
                .ends(Ends::After(4)),
        );
        let shown = library.keep_events(vec![event.clone()]).remove(0);
        assert_eq!(shown.alarms, [5]);
        assert_eq!(
            shown.repeat.as_ref().unwrap().weekdays,
            ["monday", "friday"]
        );
        // Unchanged, it is the event read.
        assert_eq!(library.event(&shown), Ok(event.clone()));
        // Its alarms changed, they are minutes before.
        let mut changed = shown.clone();
        changed.alarms = vec![15];
        assert_eq!(
            library.event(&changed).unwrap().alarms,
            [Alarm::minutes_before(15)]
        );
        changed.repeat.as_mut().unwrap().frequency = "hourly".into();
        assert!(library.event(&changed).is_err());
        // An all-day record is its days.
        let day = Day::new(2026, 12, 24).unwrap();
        let all_day = Event::from(&crate::Event::new("Eve", When::day(day)));
        assert_eq!(library.event(&all_day).unwrap().when, When::day(day));
    }
}
