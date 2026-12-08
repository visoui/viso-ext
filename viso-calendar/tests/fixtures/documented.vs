// The example `viso::calendar`'s docs give, as they give it.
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
