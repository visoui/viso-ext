// A pure `.vs` About page: it checks the feed, then installs what it
// offers, following the download.
import viso::updater::{UpdateInfo, UpdateProgress, check, install, next_progress, supported, version}

export component About {
    state offered = "checking"
    state status = "idle"
    state reports = 0

    task look() -> Result<UpdateInfo, String> {
        await check()
    }

    task fetch() -> Result<String, String> {
        await install()
    }

    task follow(seen: I64) -> UpdateProgress {
        await next_progress(seen)
    }

    action watch(seen: I64) {
        start follow(seen) as following {
            success (p) {
                reports = p.number
                watch(p.number)
            }
        }
    }

    action update() {
        transaction {
            watch(0)
            start fetch() as fetching {
                success (v) { status = "installed " + v }
                error (why) { status = "failed " + why }
            }
        }
    }

    effect begin {
        start look() as looking {
            success (u) {
                if u.available {
                    offered = "offered " + u.version
                    update()
                } else {
                    offered = "current"
                }
            }
            error (why) { offered = "failed " + why }
        }
    }

    view {
        Column {
            Text("version " + version())
            Text(if supported() { "updates itself" } else { "updated by its store" })
            Text(offered)
            Text(status)
            Text(if reports > 0 { "reported" } else { "silent" })
        }
    }
}
