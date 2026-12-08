// Buttons that show today's count in the widget, ask to place the widget,
// and start, move on and end a run's Live Activity.
import viso::home_widget::{show_widget, pin_widget, placed_widgets, start_activity, update_activity, end_activity, now}

export component Steps {
    state count = 8214
    state run = ""
    state said = "ready"

    task publish(steps: I64) -> Result<(), String> {
        await show_widget("Today", "{steps}", "steps", "steps://today", "#1E88E5", "#FFFFFF")
    }

    task place() -> Result<String, String> {
        let asked = await pin_widget()?
        let kinds = await placed_widgets()?
        Ok("asked {asked}, {kinds.len()} placed")
    }

    task begin(at: I64) -> Result<String, String> {
        await start_activity("Morning run", "Running", "5 km", "Riverside loop", 0.25, at + 1800000)
    }

    task halfway(id: String) -> Result<(), String> {
        await update_activity(id, "Halfway", "2.5 km", "Riverside loop", 0.5, 0)
    }

    task finish(id: String) -> Result<(), String> {
        await end_activity(id, false)
    }

    view {
        Column {
            gap: 12dp
            padding: 24dp
            Text("{count} steps")
            Button("Show steps") {
                on click {
                    count = count + 100
                    start publish(count) as publishing {
                        success (_) { said = "shown {count}" }
                        error (why) { said = why }
                    }
                }
            }
            Button("Place widget") {
                on click {
                    start place() as placing {
                        success (text) { said = text }
                        error (why) { said = why }
                    }
                }
            }
            Button("Start run") {
                on click {
                    start begin(now()) as beginning {
                        success (id) { run = id; said = "running" }
                        error (why) { said = why }
                    }
                }
            }
            Button("Halfway") {
                on click {
                    start halfway(run) as moving {
                        success (_) { said = "halfway" }
                        error (why) { said = why }
                    }
                }
            }
            Button("Finish run") {
                on click {
                    start finish(run) as finishing {
                        success (_) { said = "finished" }
                        error (why) { said = why }
                    }
                }
            }
            Text(said)
        }
    }
}
