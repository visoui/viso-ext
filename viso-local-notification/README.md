# viso-local-notification

[![crates.io](https://img.shields.io/crates/v/viso-local-notification.svg)](https://crates.io/crates/viso-local-notification)
[![docs.rs](https://docs.rs/viso-local-notification/badge.svg)](https://docs.rs/viso-local-notification)
[![license](https://img.shields.io/crates/l/viso-local-notification.svg)](#license)

Local notifications for Viso apps on each platform's own API: show one,
replace it by its id, withdraw it, ask the user's leave to show them, and
hear what the user does with them.

```rust
use viso_local_notification::{Notification, Notifier, PermissionState};

let notifier = Notifier::new("Notes");
if notifier.request_permission().await? == PermissionState::Granted {
    notifier
        .notify(Notification::new("reminder", "Stand-up", "In five minutes"))
        .await?;
}
// The same id replaces the notification, or takes it away.
notifier.withdraw("reminder");
```

A notification may carry buttons and be urgent, as a call ringing is; what
the user does with it comes back as a `Response`:

```rust
use viso_local_notification::{Notification, Response};

let mut responses = notifier.responses();
let call = Notification::new("call", "Ada", "Incoming call")
    .foreground_action("answer", "Answer")
    .action("decline", "Decline")
    .urgent(true);
notifier.notify(call).await?;
match responses.next().await {
    Response::Action { action, .. } if action == "answer" => { /* answer */ }
    Response::Action { .. } => { /* declined */ }
    Response::Opened { .. } | Response::Dismissed { .. } => {}
}
```

## API

| Call | Answers |
|---|---|
| `Notifier::new(app: &str)` | the system's notifications for the app called `app` |
| `notify(Notification) -> Reply<()>` | once the system took the notification |
| `withdraw(&str)` | nothing; removes the notification with that id if it is still there |
| `permission() -> Reply<PermissionState>` | where the permission stands, asking no one |
| `request_permission() -> Reply<PermissionState>` | asks the user if undecided, then where it stands |
| `responses() -> Responses` | what the user does with the app's notifications, from now on and while no stream was held |
| `responses_with_prefix(&str) -> Responses` | the responses to the notifications whose ids start with the prefix alone |
| `Notifier::mock(&Mock)` | a notifier answering from a scripted mock, for tests |

A `Notification` has an id, a title and a body; `action(id, title)` adds a
button that leaves the app where it is, `foreground_action(id, title)` one
that brings the app forward as it is chosen (answering a call, say), in the
order added; `urgent(true)` marks it as needing the user now. A `Response`
is `Opened { id }` (the notification itself clicked), `Action { id,
action }` or `Dismissed { id }`.

`Responses` is a stream like `Reply`: `try_next()` without an executor, or
`next().await`. Every stream held gets every response it takes; a response
that comes while no stream taking it is held is kept for the next (the
newest 64), so the one that launched the app is not lost. A library that
shows notifications under ids of its own reads them with
`responses_with_prefix`, leaving the app's others waiting for it.

`PermissionState` (`Granted`, `Denied`, `Prompt`) is `viso-common`'s, the
one every `viso-*` crate that needs the user's leave answers with.
`Reply<T>` (from `viso-common`) is a one-shot future that needs no async
runtime: await it on any executor, or poll it with `Reply::try_take`. It
resolves to `ServiceResult<T>`, whose errors are `Unsupported` (no
notification service here), `Denied` (posting without the user's leave
where the system asks for it), `Cancelled` (the request was abandoned) and
`Failed(reason)`.

A `Notifier` belongs to the thread that made it, normally the UI thread;
its replies and response streams can be sent anywhere. Make one for the
app and keep it: it remembers the ids it showed.

## Platform behavior

| Platform | Shown through | Permission |
|---|---|---|
| macOS, iOS | `UNUserNotificationCenter` | asked (alert, sound, badge) |
| Android | `NotificationManager`, one channel (API 26+) | `POST_NOTIFICATIONS`, asked on API 33+ |
| Linux, BSDs | `org.freedesktop.Notifications` on the session bus | always granted |
| Windows | a tray icon's balloon, shown as a toast on Windows 10+ | always granted |
| Web | the Notification API | asked |

| Platform | Actions | Responses | Urgent |
|---|---|---|---|
| macOS, iOS | buttons | opened, action, dismissed | time-sensitive, with the system's sound |
| Linux, BSDs | buttons, where the server shows them | opened, action, dismissed or expired | critical |
| Windows | not shown | opened (the balloon clicked), dismissed (timed out or closed) | as any other |
| Web | not shown | opened (clicked), dismissed (closed) | kept up until the user acts |
| Android | not shown yet | none yet | as any other |

### macOS and iOS

UserNotifications works only in an app run from its bundle (one with a
bundle identifier). A bare executable, such as a binary started by
`cargo run`, would make the framework raise an exception, so there every
call answers `Unsupported` without touching the framework.

The center tells responses through its delegate. As the app loads, before
it finishes launching (so the response that launched it is heard), the
crate adds its response method to the class of the center's delegate at
run time, calling on to the implementation the class had, so a delegate
another library installed or hooked (`viso-push`'s) keeps working. A center
with no delegate gets the crate's, which also shows the app's notifications
as banners while it is frontmost. An app that sets a delegate of its own
after launch decides that, and hears the responses, itself.

Every notification goes under a category of the crate's, one per set of
actions, registered beside the app's own categories the first time it is
used (which delays that first notification by a round trip to the center);
the categories ask for dismissals, so those are told too. A foreground
action brings the app forward; the others are handled where the app is, in
the background too.

An urgent notification is time-sensitive, which breaks through a Focus only
for an app signed with the
`com.apple.developer.usernotifications.time-sensitive` entitlement, and
plays the system's sound; the others are silent.

### Android

The crate carries its own Java class, compiled into a dex by the build
script and loaded with `InMemoryDexClassLoader` under the app's class
loader, so the minimum API level is 26. The VM and the activity Viso's
Android backend shows come through `viso-android-env`; without them every
call answers `Unsupported`. Building for Android needs the Android SDK (for
`android.jar` and `d8`) and a JDK.

- Notifications go to one channel, "Notifications", at the default
  importance; tapping one brings the app's activity forward.
- The app's manifest must declare `android.permission.POST_NOTIFICATIONS`;
  in a Viso app, list `notifications` under `[package.permissions]` in
  `Viso.toml`.
- On API 33 and later the permission is asked through Viso's activity,
  which hands the crate the result. Under another framework's activity the
  request answers `Unsupported`.
- The system asks again after one refusal and then no more, so after a
  first "no" `permission()` answers `Prompt` until the second.
- Before API 33 there is no runtime permission: it stands granted unless
  the user turned the app's notifications off, which reads as `Denied`.
- Actions, urgency and responses are not there yet: a notification shows
  without its buttons, at the channel's default importance, and tells
  nothing back.

### Linux and the BSDs

Notifications go to the desktop's notification server under the name given
to `Notifier::new`, from a worker thread that owns the session-bus
connection. Without a notification server installed, posting answers
`Unsupported`. The `desktop` feature (on by default) brings in `zbus`; an
embedded build without a session bus turns it off, and posting then
answers `Unsupported`.

Actions go to the server as `actions`, with the server's `default` action,
which clicking the notification invokes (told as opened); a listener thread
hears `ActionInvoked` and `NotificationClosed` on the same connection. A
close after an action, or the app's own withdrawal, is not told as a
dismissal; one the user made, or an expiry, is. An urgent notification has
the `critical` urgency, which servers show through do-not-disturb and keep
up until the user acts.

### Windows

The notification is a balloon on a tray icon whose tooltip is the app's
name. One balloon shows at a time: a new notification replaces the one
showing whatever its id, and withdrawing the one showing removes the icon.

A balloon has no buttons, so a notification's actions are not shown:
clicking the balloon opens it, and its timing out or being closed dismisses
it. The tray tells the notifier's window through its thread's message loop,
so responses come only while that thread runs one, as a UI thread does.

### Web

Browsers show the permission prompt only while the page has transient user
activation, so request it from a click or key handler. Browsers that show
notifications only from a service worker (Chrome on Android) answer
`Unsupported`.

The crate shows the page's notifications, not a service worker's, and only
a service worker's have buttons: actions are not shown. Clicking a
notification opens it (closing it, the browser bringing the page forward);
its closing by the user or the browser dismisses it. An urgent notification
sets `requireInteraction`, staying up until the user acts, where the
browser has it.

## Testing

`Mock` records every call and answers from a script: the permission starts
`Prompt`, a request answers what `answer_request` set (granted unless set),
posting needs the permission granted, and `shown()` lists what is on screen
after replacements and withdrawals. It plays the user too: `open(id)`,
`choose(id, action)` and `dismiss(id)` send the response to the notifier's
streams and take the notification off the screen; one not shown, or an
action it does not have, is let be.

```rust
use viso_local_notification::{Mock, Notification, Notifier, PermissionState};

let mock = Mock::new();
mock.set_permission(PermissionState::Granted);
let notifier = Notifier::mock(&mock);
let _ = notifier.notify(Notification::new("a", "Title", "Body"));
assert_eq!(mock.shown().len(), 1);
```

`cargo run --example notify` asks the permission, shows a notification,
replaces it and withdraws it, printing each answer; with `actions` as its
argument it shows one with two actions instead and prints the responses
that come within a minute.

## Installation

```toml
[dependencies]
viso-local-notification = "0.1"
```

## License

Licensed under either of [Apache License, Version 2.0](LICENSE-APACHE) or
[MIT license](LICENSE-MIT) at your option.

Unless you explicitly state otherwise, any contribution intentionally submitted
for inclusion in this crate by you, as defined in the Apache-2.0 license, shall
be dual licensed as above, without any additional terms or conditions.
