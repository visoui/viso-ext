# viso-local-notification

[![crates.io](https://img.shields.io/crates/v/viso-local-notification.svg)](https://crates.io/crates/viso-local-notification)
[![docs.rs](https://docs.rs/viso-local-notification/badge.svg)](https://docs.rs/viso-local-notification)
[![license](https://img.shields.io/crates/l/viso-local-notification.svg)](#license)

Local notifications for Viso apps on each platform's own API: show one,
replace it by its id, withdraw it, and ask the user's leave to show them.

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

## API

| Call | Answers |
|---|---|
| `Notifier::new(app: &str)` | the system's notifications for the app called `app` |
| `notify(Notification) -> Reply<()>` | once the system took the notification |
| `withdraw(&str)` | nothing; removes the notification with that id if it is still there |
| `permission() -> Reply<PermissionState>` | where the permission stands, asking no one |
| `request_permission() -> Reply<PermissionState>` | asks the user if undecided, then where it stands |
| `Notifier::mock(&Mock)` | a notifier answering from a scripted mock, for tests |

`PermissionState` (`Granted`, `Denied`, `Prompt`) is `viso-common`'s, the
one every `viso-*` crate that needs the user's leave answers with.
`Reply<T>` (from `viso-common`) is a one-shot future that needs no async
runtime: await it on any executor, or poll it with `Reply::try_take`. It
resolves to `ServiceResult<T>`, whose errors are `Unsupported` (no
notification service here), `Denied` (posting without the user's leave
where the system asks for it), `Cancelled` (the request was abandoned) and
`Failed(reason)`.

A `Notifier` belongs to the thread that made it, normally the UI thread;
its replies can be sent anywhere. Make one for the app and keep it: it
remembers the ids it showed.

## Platform behavior

| Platform | Shown through | Permission |
|---|---|---|
| macOS, iOS | `UNUserNotificationCenter` | asked (alert, sound, badge) |
| Android | `NotificationManager`, one channel (API 26+) | `POST_NOTIFICATIONS`, asked on API 33+ |
| Linux, BSDs | `org.freedesktop.Notifications` on the session bus | always granted |
| Windows | a tray icon's balloon, shown as a toast on Windows 10+ | always granted |
| Web | the Notification API | asked |

### macOS and iOS

UserNotifications works only in an app run from its bundle (one with a
bundle identifier). A bare executable, such as a binary started by
`cargo run`, would make the framework raise an exception, so there every
call answers `Unsupported` without touching the framework. While the app is
frontmost its notifications show as banners too, unless the app installed
its own `UNUserNotificationCenter` delegate first.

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

### Linux and the BSDs

Notifications go to the desktop's notification server under the name given
to `Notifier::new`, from a worker thread that owns the session-bus
connection. Without a notification server installed, posting answers
`Unsupported`. The `desktop` feature (on by default) brings in `zbus`; an
embedded build without a session bus turns it off, and posting then
answers `Unsupported`.

### Windows

The notification is a balloon on a tray icon whose tooltip is the app's
name. One balloon shows at a time: a new notification replaces the one
showing whatever its id, and withdrawing the one showing removes the icon.

### Web

Browsers show the permission prompt only while the page has transient user
activation, so request it from a click or key handler. Browsers that show
notifications only from a service worker (Chrome on Android) answer
`Unsupported`.

## Testing

`Mock` records every call and answers from a script: the permission starts
`Prompt`, a request answers what `answer_request` set (granted unless set),
posting needs the permission granted, and `shown()` lists what is on screen
after replacements and withdrawals.

```rust
use viso_local_notification::{Mock, Notification, Notifier, PermissionState};

let mock = Mock::new();
mock.set_permission(PermissionState::Granted);
let notifier = Notifier::mock(&mock);
let _ = notifier.notify(Notification::new("a", "Title", "Body"));
assert_eq!(mock.shown().len(), 1);
```

`cargo run --example notify` asks the permission, shows a notification,
replaces it and withdraws it, printing each answer.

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
