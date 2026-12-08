// A pure `.vs` launcher: it registers two hotkeys written as `KeyChord`s,
// one another program holds, and counts the presses of the one it got.
import viso::hotkey::{HotkeyPress, register, next_press, text}

export component Launcher {
    state search: I64 = 0
    state status = "binding"
    state other = "binding"
    state presses = 0

    task bind_search() -> Result<I64, String> {
        await register(KeyChord { key: Key::char('K'), primary: true, shift: true }, "Search")
    }

    task bind_other() -> Result<I64, String> {
        await register(KeyChord { key: Key::space, primary: true }, "Taken by another program")
    }

    task follow(seen: I64) -> HotkeyPress {
        await next_press(seen)
    }

    action watch(seen: I64) {
        start follow(seen) as following {
            success (p) {
                if p.id == search {
                    presses += 1
                }
                watch(p.number)
            }
        }
    }

    effect begin {
        transaction {
            watch(0)
            start bind_search() as binding {
                success (id) {
                    search = id
                    status = "bound {text(KeyChord { key: Key::char('k'), primary: true, shift: true })}"
                }
                error (why) { status = "failed: {why}" }
            }
            start bind_other() as other_binding {
                success (id) { other = "bound" }
                error (why) { other = "other {why}" }
            }
        }
    }

    view {
        Column {
            width: 300dp
            height: 100dp
            Text(status) { width: 300dp; height: 20dp }
            Text(other) { width: 300dp; height: 20dp }
            Text("pressed {presses}") { width: 300dp; height: 20dp }
        }
    }
}
