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

## Installation

```toml
[dependencies]
viso-call = "0.1"
```

## License

Licensed under either of [Apache License, Version 2.0](LICENSE-APACHE) or
[MIT license](LICENSE-MIT) at your option.

Unless you explicitly state otherwise, any contribution intentionally submitted
for inclusion in this crate by you, as defined in the Apache-2.0 license, shall
be dual licensed as above, without any additional terms or conditions.
