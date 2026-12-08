// A pure `.vs` inbox: it registers, and shows each message pushed as it
// comes, with the chat its data names.
import viso::push::{PushMessage, register, next_message, field}

export component Inbox {
    state token = "no token"
    state shown = "no messages"

    task signup() -> Result<String, String> {
        await register(Some("key"), None)
    }

    task follow(seen: I64) -> PushMessage {
        await next_message(seen)
    }

    action watch(seen: I64) {
        start follow(seen) as following {
            success (m) {
                let chat = field(m, "chat") ?? "-"
                shown = "#{m.number} {m.title ?? "untitled"} chat {chat} opened {m.opened}"
                watch(m.number)
            }
        }
    }

    effect begin {
        transaction {
            watch(0)
            start signup() as signing {
                success (t) { token = t }
                error (e) { token = "failed: {e}" }
            }
        }
    }

    view {
        Column {
            width: 300dp
            height: 100dp
            Text(token) { width: 300dp; height: 20dp }
            Text(shown) { width: 300dp; height: 20dp }
        }
    }
}
