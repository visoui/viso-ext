# viso-call

[![crates.io](https://img.shields.io/crates/v/viso-call.svg)](https://crates.io/crates/viso-call)
[![docs.rs](https://docs.rs/viso-call/badge.svg)](https://docs.rs/viso-call)
[![license](https://img.shields.io/crates/l/viso-call.svg)](#license)

The system's call integration for Viso apps: an app's calls ring and show
as the device's own, on the lock screen too, and what the user does to
them there comes back to the app.

```rust
use viso_call::{CallEvent, CallId, Calls, Config, EndReason, Handle, IncomingCall};

// As the app starts (in its `new`), so a call a push rang is heard.
let calls = Calls::new(Config::new("Chat"));
let mut events = calls.events();

// The app's signaling says a call comes in: the system rings it.
let id = CallId::new();
calls
    .report_incoming(IncomingCall::new(id.clone(), Handle::generic("ada")).name("Ada"))
    .await?;
match events.next().await {
    CallEvent::Answered(id) => { /* connect the call, then */ calls.connected(&id)?; }
    CallEvent::Declined(_) => {}
    _ => {}
}
// Later, the other side hung up.
calls.end(&id, EndReason::RemoteEnded);
```

The app tells the system what it knows of its calls: one coming in, one it
places, one connecting or connected, one the other side ended. What the
user does, on the system's call screen or the app's own (answer, decline,
hang up, mute, hold, the keypad), comes back as a `CallEvent`, once and in
an order that makes sense. The app starts the call's sound on
`CallEvent::AudioStarted` and stops it on `CallEvent::AudioStopped`.

A call may come by a push while the app is not running: the system rings
it as the push comes, and `CallEvent::Pushed` tells the app once it is up.
The push carries the call under `viso_call` (`id`, `handle`, `kind`,
`name`, `video`).

`Calls::mock` carries out the app's requests at once and plays the user,
for tests.

## Platforms

| Platform | Rings with | Pushes |
|---|---|---|
| iOS | CallKit: the system's call screen, on the lock screen too, and Recents | PushKit VoIP pushes |
| Android | Telecom (self-managed calls), a full-screen call notification with Answer and Decline | FCM data messages, through `viso-push` |
| macOS, Linux | an urgent notification with Answer and Decline, through `viso-local-notification` | the app's |
| Windows, web | an urgent notification; the app rings the call on its own screen | the app's |

- **iOS**: CallKit activates the audio session as a call's sound may start;
  `viso-audio`'s streams wait for `CallEvent::AudioStarted`. A call back
  from Recents or a contact comes as `CallEvent::Dial`. A VoIP push is
  reported to CallKit as it comes, before the app is up, as iOS requires.
- **Android**: a foreground service keeps the app, its microphone and
  camera going while a call is under way; answering opens the app over the
  lock screen. A pushed call rings a minute at most while the app is not up
  to end it, then is `CallEvent::Missed`.
- **macOS, Windows, Linux, web**: the app shows the call itself; the
  notification only rings it, and is withdrawn once the call stops ringing.
  Ask the user's leave to notify with `viso-local-notification`'s
  `request_permission`.
- **The iOS simulator** has no screen to host a call, and its CallKit ends
  every call at once: there the app shows its calls itself, its requests
  done at once and told back.

The crate declares what it needs itself: the VoIP and audio background
modes and the push entitlement on iOS, the Telecom permissions and services
on Android. The app names `microphone` (and `camera`, for video calls)
under `[package.permissions]` in `Viso.toml`:

```toml
[package.permissions]
microphone = "Talks to the people you call"
camera = "Shows you in video calls"
```

## Installation

```toml
[dependencies]
viso-call = "0.2"
```

## License

Licensed under either of [Apache License, Version 2.0](LICENSE-APACHE) or
[MIT license](LICENSE-MIT) at your option.

Unless you explicitly state otherwise, any contribution intentionally submitted
for inclusion in this crate by you, as defined in the Apache-2.0 license, shall
be dual licensed as above, without any additional terms or conditions.
