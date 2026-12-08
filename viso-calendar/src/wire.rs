//! What Rust and the Java half pass each other, as JSON: requests, and the
//! answers' calendars and events. Times are milliseconds from the epoch; an
//! all-day event's are its first day's midnight in UTC and the one after
//! its last day, as the calendar provider keeps them.

// Off Android, only the tests use it.
#![cfg_attr(not(target_os = "android"), allow(dead_code))]

use std::time::Duration;

use serde_json::{Value, json};
use viso_common::{ServiceError, ServiceResult};

use crate::day::{DAY_MS, Day, at_millis, millis};
use crate::{Alarm, Calendar, Event, Kind, Recurrence, When};

/// The kinds of answer.
pub(crate) const OK: i32 = 0;
pub(crate) const UNSUPPORTED: i32 = 1;
pub(crate) const DENIED: i32 = 2;
pub(crate) const FAILED: i32 = 3;

/// The answer of `kind` with `text`, read by `read` when it succeeded.
pub(crate) fn answer<T>(kind: i32, text: &str, read: fn(&Value) -> Option<T>) -> ServiceResult<T> {
    match kind {
        OK => {
            let value: Value = serde_json::from_str(text).unwrap_or(Value::Null);
            read(&value).ok_or_else(|| ServiceError::Failed(format!("unreadable answer: {text}")))
        }
        UNSUPPORTED => Err(ServiceError::Unsupported),
        DENIED => Err(ServiceError::Denied),
        _ => Err(ServiceError::Failed(text.to_owned())),
    }
}

pub(crate) fn calendars(value: &Value) -> Option<Vec<Calendar>> {
    value
        .as_array()?
        .iter()
        .map(|c| {
            Some(Calendar {
                id: string(c, "id")?,
                title: string(c, "title").unwrap_or_default(),
                // ARGB, the alpha dropped.
                color: c["color"].as_i64().map_or(0, |c| (c & 0xff_ffff) as u32),
                account: string(c, "account").unwrap_or_default(),
                writable: c["writable"].as_bool().unwrap_or(false),
                default: c["default"].as_bool().unwrap_or(false),
                kind: Kind::Events,
            })
        })
        .collect()
}

pub(crate) fn events(value: &Value) -> Option<Vec<Event>> {
    value.as_array()?.iter().map(event).collect()
}

pub(crate) fn event(value: &Value) -> Option<Event> {
    let start = value["start"].as_i64()?;
    let end = value["end"].as_i64().unwrap_or(start);
    let when = if value["allDay"].as_bool().unwrap_or(false) {
        let first = Day::from_epoch_days(start.div_euclid(DAY_MS));
        // The day before the midnight it ends at, or its first.
        let last = Day::from_epoch_days((end - 1).div_euclid(DAY_MS)).max(first);
        When::Days { first, last }
    } else {
        When::At {
            start: at_millis(start),
            end: at_millis(end.max(start)),
            time_zone: string(value, "timeZone").filter(|z| !z.is_empty()),
        }
    };
    Some(Event {
        id: string(value, "id")?,
        calendar: string(value, "calendar").unwrap_or_default(),
        title: string(value, "title").unwrap_or_default(),
        location: string(value, "location").unwrap_or_default(),
        notes: string(value, "notes").unwrap_or_default(),
        when,
        alarms: value["alarms"].as_array().map_or_else(Vec::new, |alarms| {
            alarms
                .iter()
                .filter_map(Value::as_u64)
                .map(|minutes| Alarm::Before(Duration::from_secs(minutes * 60)))
                .collect()
        }),
        recurrence: value["rule"].as_str().and_then(Recurrence::from_rule),
        occurrence: value["occurrence"].as_i64().map(at_millis),
    })
}

/// What saving `event` asks of the Java half: its fields, and whether to
/// set its rule and its alarms or leave them as they are.
pub(crate) fn save(event: &Event, future: bool, set_rule: bool, set_alarms: bool) -> String {
    let (start, end, all_day, time_zone) = match &event.when {
        When::At {
            start,
            end,
            time_zone,
        } => (millis(*start), millis(*end), false, time_zone.clone()),
        When::Days { first, last } => (
            first.epoch_days() * DAY_MS,
            last.add_days(1).epoch_days() * DAY_MS,
            true,
            Some("UTC".to_owned()),
        ),
    };
    let start_ms = start;
    // Android alerts by minutes before the start.
    let alarms: Vec<i64> = event
        .alarms
        .iter()
        .map(|alarm| match alarm {
            Alarm::Before(before) => (before.as_secs() / 60) as i64,
            Alarm::At(at) => ((start_ms - millis(*at)) / 60_000).max(0),
        })
        .collect();
    json!({
        "id": event.id,
        "calendar": event.calendar,
        "title": event.title,
        "location": event.location,
        "notes": event.notes,
        "start": start,
        "end": end,
        "allDay": all_day,
        "timeZone": time_zone,
        "alarms": alarms,
        "rule": event.recurrence.as_ref().map(Recurrence::to_rule),
        "setRule": set_rule,
        "setAlarms": set_alarms,
        "occurrence": event.occurrence.map(millis),
        "future": future,
    })
    .to_string()
}

fn string(value: &Value, key: &str) -> Option<String> {
    match &value[key] {
        Value::String(s) => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Ends, Frequency};

    #[test]
    fn events_go_to_java_and_back() {
        let day = Day::new(2026, 12, 9).unwrap();
        let mut all_day = Event::new(
            "Trip",
            When::Days {
                first: day,
                last: day.add_days(2),
            },
        );
        all_day.id = "41".into();
        all_day.alarms.push(Alarm::minutes_before(60));
        all_day.recurrence = Some(Recurrence::new(Frequency::Yearly).ends(Ends::After(3)));
        let sent: Value = serde_json::from_str(&save(&all_day, false, true, true)).unwrap();
        assert_eq!(sent["start"], day.epoch_days() * DAY_MS);
        assert_eq!(sent["end"], day.add_days(3).epoch_days() * DAY_MS);
        assert_eq!(sent["timeZone"], "UTC");
        assert_eq!(sent["alarms"], json!([60]));
        assert_eq!(sent["rule"], "FREQ=YEARLY;COUNT=3");
        assert_eq!(event(&sent), Some(all_day));

        let start = at_millis(1_765_270_800_000);
        let mut timed = Event::new("Call", When::at(start, start + Duration::from_secs(1800)));
        timed.id = "7".into();
        timed
            .alarms
            .push(Alarm::At(start - Duration::from_secs(600)));
        let sent: Value = serde_json::from_str(&save(&timed, false, false, true)).unwrap();
        assert_eq!(sent["alarms"], json!([10]));
        assert_eq!(sent["timeZone"], Value::Null);
        let mut back = event(&sent).unwrap();
        assert_eq!(back.alarms, [Alarm::minutes_before(10)]);
        back.alarms = timed.alarms.clone();
        assert_eq!(back, timed);
        // Ids come as numbers or text.
        assert_eq!(event(&json!({"id": 3, "start": 0})).unwrap().id, "3");
        assert_eq!(
            answer(DENIED, "", events).map(|_| ()),
            Err(ServiceError::Denied)
        );
    }
}
