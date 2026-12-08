// A pure `.vs` planner: it adds an event that repeats three days, moves
// the second day's alone, removes the third's, and keeps a reminder done.
import viso::calendar::{Event, Reminder, calendars, events, save_event, remove_event, reminders, save_reminder, new_event, edit_event, set_alarms, set_repeat, new_repeat, new_reminder, edit_reminder, set_completed, permission}

export component Plan {
    state leave = "unknown"
    state listed = "no calendars"
    state added = "nothing added"
    state read = "nothing read"
    state done = "nothing done"

    // 2026-12-07 09:00 UTC, an hour long, each day three times.
    task add() -> Result<List<Event>, String> {
        let start = 1796634000000
        let daily = new_repeat("daily", 1, [], Some(3), None)
        let event = set_alarms(set_repeat(new_event("Standup", start, start + 3600000, false), Some(daily)), [10])
        let saved = await save_event(event, true)
        match saved {
            Ok(_) => await events(start, start + 7 * 86400000, []),
            Err(why) => Err(why),
        }
    }

    task change(days: List<Event>) -> Result<List<Event>, String> {
        match days.get(1) {
            Some(second) => {
                let moved = await save_event(edit_event(second, "Moved", second.location, second.notes, second.start, second.end, second.all_day), false)
                match moved {
                    Ok(_) => match days.get(2) {
                        Some(third) => {
                            let removed = await remove_event(third, false)
                            match removed {
                                Ok(_) => await events(second.start - 86400000, second.start + 7 * 86400000, []),
                                Err(why) => Err(why),
                            }
                        }
                        None => Err("no third day"),
                    },
                    Err(why) => Err(why),
                }
            }
            None => Err("no second day"),
        }
    }

    task tick() -> Result<List<Reminder>, String> {
        let saved = await save_reminder(edit_reminder(new_reminder("Buy milk"), "Buy milk", "", None, false, 1))
        match saved {
            Ok(r) => {
                let finished = await save_reminder(set_completed(r, Some(1796634000000)))
                match finished {
                    Ok(_) => await reminders("completed", []),
                    Err(why) => Err(why),
                }
            }
            Err(why) => Err(why),
        }
    }

    task list() -> Result<String, String> {
        let found = await calendars("events")
        match found {
            Ok(list) => match list.first() {
                Some(c) => Ok("{list.len()} calendars, {c.title}"),
                None => Ok("no calendars"),
            },
            Err(why) => Err(why),
        }
    }

    effect begin {
        transaction {
            leave = permission("events")
        }
        start list() as listing {
            success (s) { listed = s }
            error (why) { listed = "failed: {why}" }
        }
        start add() as adding {
            success (days) {
                added = "{days.len()} days"
                start change(days) as changing {
                    success (left) {
                        match left.get(1) {
                            Some(e) => { read = "{left.len()} left, then {e.title} {e.alarms.len()}" }
                            None => { read = "{left.len()} left" }
                        }
                    }
                    error (why) { read = "failed: {why}" }
                }
            }
            error (why) { added = "failed: {why}" }
        }
        start tick() as ticking {
            success (list) {
                match list.first() {
                    Some(r) => { done = "{list.len()} done: {r.title} {r.priority}" }
                    None => { done = "none done" }
                }
            }
            error (why) { done = "failed: {why}" }
        }
    }

    view {
        Column {
            width: 300dp
            height: 100dp
            Text(leave) { width: 300dp; height: 20dp }
            Text(listed) { width: 300dp; height: 20dp }
            Text(added) { width: 300dp; height: 20dp }
            Text(read) { width: 300dp; height: 20dp }
            Text(done) { width: 300dp; height: 20dp }
        }
    }
}
