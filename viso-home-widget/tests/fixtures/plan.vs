// Every call of the library, in turn, against mocks: the widget shown and
// cleared, where it is placed, a request to place it, and an activity
// started, updated and ended.
import viso::home_widget::{show_widget, clear_widget, placed_widgets, pin_widget, start_activity, update_activity, end_activity, running_activities}

export component Plan {
    state said = ""
    state placed = ""
    state activity = ""

    task widget() -> Result<String, String> {
        await show_widget("Inbox", "3", "unread", "mail://inbox", "", "")?
        let pinned = await pin_widget()?
        let kinds = await placed_widgets()?
        await clear_widget()?
        Ok("pinned {pinned}, {kinds.len()} placed")
    }

    task run() -> Result<String, String> {
        let id = await start_activity("Order 7", "Packing", "2 items", "", 0.5, 0)?
        await update_activity(id, "Out for delivery", "", "3 stops", 0.8, 0)?
        let before = await running_activities()?
        await end_activity(id, false)?
        let after = await running_activities()?
        Ok("{id}: {before.len()} then {after.len()}")
    }

    effect begin {
        start widget() as showing {
            success (text) { placed = text }
            error (why) { said = why }
        }
        start run() as running {
            success (text) { activity = text }
            error (why) { said = why }
        }
    }

    view {
        Column {
            Text(placed)
            Text(activity)
            Text(said)
        }
    }
}
