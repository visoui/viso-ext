// The coming week's events and the open reminders, each read once leave is
// granted, and buttons that add one of each and read again.
import viso::calendar::{Event, Reminder, Calendar, request_permission, calendars, events, reminders, save_event, save_reminder, new_event, set_alarms, new_reminder, edit_reminder, now}

export component Agenda {
    state week: List<Event> = []
    state open: List<Reminder> = []
    state shown = "Asking for the calendars"
    state listed = ""
    state reminded = ""
    state said = ""

    task load(from: I64) -> Result<List<Event>, String> {
        let asked = await request_permission("events")
        match asked {
            Ok(state) => if state == "granted" {
                await events(from, from + 7 * 86400000, [])
            } else {
                Err("calendars: {state}")
            },
            Err(why) => Err(why),
        }
    }

    task load_reminders() -> Result<List<Reminder>, String> {
        let asked = await request_permission("reminders")
        match asked {
            Ok(state) => if state == "granted" {
                await reminders("incomplete", [])
            } else {
                Err("reminders: {state}")
            },
            Err(why) => Err(why),
        }
    }

    task list() -> Result<List<Calendar>, String> {
        await calendars("events")
    }

    task add(start: I64) -> Result<Event, String> {
        await save_event(set_alarms(new_event("Viso check", start, start + 1800000, false), [10]), false)
    }

    task remind(due: I64) -> Result<Reminder, String> {
        await save_reminder(edit_reminder(new_reminder("Viso reminder"), "Viso reminder", "", Some(due), false, 1))
    }

    action read(from: I64) {
        start load(from) as loading {
            success (found) {
                week = found
                shown = "{found.len()} events this week"
                start list() as listing {
                    success (all) { listed = "{all.len()} calendars" }
                    error (why) { listed = why }
                }
            }
            error (why) { shown = why }
        }
        start load_reminders() as reading {
            success (found) {
                open = found
                reminded = "{found.len()} open reminders"
            }
            error (why) { reminded = why }
        }
    }

    effect begin {
        transaction {
            read(now())
        }
    }

    view {
        Column {
            gap: 8dp
            padding: 24dp
            Text(shown)
            Text(listed)
            for event in week key "{event.id} {event.start}" {
                Text("{event.title} ({event.alarms.len()} alarms)")
            }
            Text(reminded)
            for reminder in open key reminder.id {
                Text(reminder.title)
            }
            Row {
                gap: 8dp
                Button("Add event") {
                    on click {
                        let from = now()
                        start add(from + 3600000) as adding {
                            success (e) {
                                said = "added {e.title}"
                                read(from)
                            }
                            error (why) { said = why }
                        }
                    }
                }
                Button("Add reminder") {
                    on click {
                        let from = now()
                        start remind(from + 86400000) as reminding {
                            success (r) {
                                said = "added {r.title}"
                                read(from)
                            }
                            error (why) { said = why }
                        }
                    }
                }
            }
            Text(said)
        }
    }
}
