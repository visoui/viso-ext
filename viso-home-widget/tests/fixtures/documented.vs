import viso::home_widget::{show_widget, start_activity, now}

export component Steps {
    state count = 8214
    state trip = ""
    state said = ""

    task publish(steps: I64) -> Result<(), String> {
        await show_widget("Steps", "{steps}", "today", "steps://today", "#1E88E5", "#FFFFFF")
    }

    task begin(at: I64) -> Result<String, String> {
        await start_activity("Morning run", "Running", "5 km", "", 0.2, at + 1800000)
    }

    effect shown when (count) {
        start publish(count) as publishing {
            error (why) { said = why }
        }
    }

    view {
        Column {
            Text("{count} steps")
            Button("Start run") {
                on click {
                    start begin(now()) as beginning {
                        success (id) { trip = id }
                        error (why) { said = why }
                    }
                }
            }
            Text(said)
        }
    }
}
