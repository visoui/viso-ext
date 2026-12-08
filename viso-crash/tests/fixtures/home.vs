// A pure `.vs` page offering the reports of earlier runs: it sends them,
// reads back what the server refused, and discards it.
import viso::crash::{CrashReport, breadcrumb, discard, reports, send, set_tag}

export component Home {
    state kept: List<CrashReport> = reports()
    state status = "waiting"

    task upload() -> Result<I64, String> {
        await send("https://crash.example.com/notes")
    }

    effect begin {
        breadcrumb("opened the page")
        set_tag("screen", "home")
        start upload() as uploading {
            success (n) {
                status = "sent {n}"
                kept = reports()
            }
            error (why) {
                let left = reports()
                status = "refused, {left.len()} kept"
                kept = left
                discard()
            }
        }
    }

    view {
        Column {
            Text(status)
            Text("left {kept.len()}")
            match kept.first() {
                Some(last) => { Text("last {last.kind}: {last.message} in {last.version}") }
                None => { Text("none left") }
            }
        }
    }
}
