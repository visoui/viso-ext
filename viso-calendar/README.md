# viso-calendar

[![crates.io](https://img.shields.io/crates/v/viso-calendar.svg)](https://crates.io/crates/viso-calendar)
[![docs.rs](https://docs.rs/viso-calendar/badge.svg)](https://docs.rs/viso-calendar)
[![license](https://img.shields.io/crates/l/viso-calendar.svg)](#license)

Calendars and reminders for Viso apps. Once the user allows it, an app can
read their events and reminders and add, change or remove them. Apple's
systems use EventKit. Android uses the calendar provider
(`CalendarContract`).

```rust
use std::time::{Duration, SystemTime};
use viso_calendar::{Alarm, Event, Frequency, Kind, Recurrence, Span, Store, Weekday, When};

let store = Store::new();
if store.request_permission(Kind::Events).await?.is_granted() {
    let now = SystemTime::now();
    let week = store.events(now, now + Duration::from_secs(7 * 86_400), &[] as &[&str]).await?;
    println!("{} events this week", week.len());

    let start = now + Duration::from_secs(3600);
    let mut event = Event::new("Standup", When::at(start, start + Duration::from_secs(900)));
    event.alarms.push(Alarm::minutes_before(10));
    event.recurrence = Some(Recurrence::new(Frequency::Weekly).on(&[Weekday::Monday, Weekday::Thursday]));
    let saved = store.save_event(&event, Span::Future).await?;
}
```

Every call answers a `Reply`, which any executor can await and code
without one can poll with `try_take`. The work runs off the calling thread.
`Store::mock` keeps the calendars in memory for tests.

## Events

An event's `When` is either a span between two instants, kept in a time
zone, or a run of whole `Day`s.

A repeating event is read as its occurrences. Each occurrence carries the
series' `id` and its own `occurrence`: when the series starts it. A change
or removal applies to that occurrence alone (`Span::This`) or to it and
every later one (`Span::Future`). From the first occurrence, `Span::Future`
takes the whole series.

`Recurrence` covers daily, weekly, monthly and yearly repeats, with an
interval, weekdays and an end. A rule it cannot express, such as "the first
Monday of each month", is kept as it is when an event is changed and its
recurrence is left alone. The same holds for alarms.

## Reminders

Apple's Reminders lists are read and written as `Reminder`s, filtered by
`Filter::Incomplete`, `Completed` or `All`. A reminder has a due day or
instant, a priority (1 is the highest, 9 the lowest, 0 is none), a
completion time and alarms. Android has no reminders store of its own.

## In `.vs`

With the `dsl` feature, views import `viso::calendar` and need no Rust of
the app's own:

```toml
[dependencies]
viso-calendar = { version = "0.2", features = ["dsl"] }
```

```vs
import viso::calendar::{Event, request_permission, events, save_event, new_event, set_alarms, now}

export component Agenda {
    state week: List<Event> = []
    state said = ""

    task load(from: I64) -> Result<List<Event>, String> {
        let asked = await request_permission("events")
        match asked {
            Ok(state) => if state == "granted" {
                await events(from, from + 7 * 86400000, [])
            } else {
                Err("no leave to read the calendar")
            },
            Err(why) => Err(why),
        }
    }

    task add(start: I64) -> Result<Event, String> {
        let event = new_event("Dentist", start, start + 1800000, false)
        await save_event(set_alarms(event, [30]), false)
    }

    effect begin {
        start load(now()) as loading {
            success (found) { week = found }
            error (why) { said = why }
        }
    }

    view {
        Column {
            for event in week key "{event.id} {event.start}" {
                Text(event.title)
            }
            Button("Add") {
                on click {
                    start add(now() + 3600000) as adding {
                        success (e) { said = "added {e.title}" }
                        error (why) { said = why }
                    }
                }
            }
            Text(said)
        }
    }
}
```

In `.vs`:
- Times are milliseconds since the Unix epoch.
- An all-day event runs from its first day's midnight in UTC to the midnight
  after its last day.
- An event's `alarms` are minutes before it starts.
- `.vs` cannot build native records itself, so the library builds them:
  - `new_event`, `edit_event`, `set_alarms`, `set_repeat`, `set_calendar` and `new_repeat` for events.
  - `new_reminder`, `edit_reminder` and `set_completed` for reminders.
- Saving a record read earlier keeps what the record cannot carry, such as
  an alarm at a fixed instant or a complex repeat rule.
- `now()` reads the wall clock. It is an action, so read it in an effect or
  a handler and pass it to a task.

The `example` directory is an app that lists the coming week's events and
the open reminders and adds one of each.

## Platforms

| Platform | Events | Reminders |
|---|---|---|
| macOS, iOS | EventKit | EventKit |
| Android | `CalendarContract` | none |
| Windows, Linux, the web | none | none |

- The app gives its reasons in `Viso.toml`:

  ```toml
  [package.permissions]
  calendars = "Adds your bookings to your calendar"
  reminders = "Keeps your to-dos in Reminders"
  ```

  On Apple's systems these become the full-access usage strings, plus the
  older ones, and the calendars entitlement. On Android `calendars` becomes
  `READ_CALENDAR` and `WRITE_CALENDAR`.
- **Apple.** The app asks for full access (iOS 17, macOS 14), or for access
  on older systems. Write-only access counts as undecided and asks again.
  One EventKit store serves every `Store`, on a thread of its own.
  EventKit reads at most four years of events per query.
- **Android.** The crate's Java (`android/java`), which Viso's packager
  compiles into the APK, queries the provider on a thread of its own. An
  event added without naming a calendar goes to the primary writable
  calendar. Alarms are minutes before the start, so an alarm set at an
  instant is kept as the minutes before the start it falls on. The provider
  keeps exceptions only to a series its account's server knows, so in a
  local calendar, or before a new event is synced, an occurrence changed
  alone leaves its series as an event of its own, and one removed alone is
  left out by the series' `EXDATE`.
- Where there are no calendars, the permission answers denied and every
  call fails with `ServiceError::Unsupported`.

## Installation

```toml
[dependencies]
viso-calendar = "0.2"
```

## License

Licensed under either of [Apache License, Version 2.0](LICENSE-APACHE) or
[MIT license](LICENSE-MIT) at your option.

Unless you explicitly state otherwise, any contribution intentionally submitted
for inclusion in this crate by you, as defined in the Apache-2.0 license, shall
be dual licensed as above, without any additional terms or conditions.
