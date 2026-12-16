# viso-background

[![crates.io](https://img.shields.io/crates/v/viso-background.svg)](https://crates.io/crates/viso-background)
[![docs.rs](https://docs.rs/viso-background/badge.svg)](https://docs.rs/viso-background)
[![license](https://img.shields.io/crates/l/viso-background.svg)](#license)

Background tasks for Viso apps: work the OS runs while the app is in the
background or closed, on each platform's own scheduler.

```rust
use std::time::Duration;
use viso_background::{Network, Request, Scheduler, Task};

fn sync(task: Task) {
    std::thread::spawn(move || {
        // … the work; `task.is_expired()` says the time is up.
        task.complete(true);
    });
}

// Registered before `main`, so the system finds the handler even when it
// starts the app for the task alone.
viso_background::tasks! {
    "com.example.notes.sync" => sync,
}

Scheduler::new()
    .schedule(
        &Request::new("com.example.notes.sync")
            .every(Duration::from_secs(3600))
            .network(Network::Any),
    )
    .await?;
```

A `Request` names a registered task and says when it may run: `after` a
delay, `every` an interval, with a `network` (any, unmetered) and
`charging`; `processing` asks iOS for a long processing task rather than an
app refresh. Scheduling again replaces the task's earlier request; `cancel`
and `cancel_all` withdraw them. The handler gets a `Task` and completes it
with whether it succeeded; a task dropped uncompleted failed, and a failed
one-off is retried by the system. `Scheduler::mock` records requests and
`Mock::run` starts a task as the system would, for tests.

| Platform | Through | Notes |
|---|---|---|
| iOS, tvOS, visionOS | `BGTaskScheduler` | app refresh or processing task; an interval is resubmitted after each run |
| Android 8+ | `JobScheduler`, the crate's `JobService` | runs with the app closed; periodic jobs every 15 minutes at least |
| macOS | `NSBackgroundActivityScheduler` | while the app runs, at moments the system picks |
| Web | Background Sync, Periodic Background Sync | through the page's service worker, in an open page |
| Windows, Linux, BSDs | unsupported | |

## What the app declares

Linking the crate declares what it needs: Viso's packager merges the crate's
`android/manifest.xml`, `ios/Info.plist` and `web/worker.js` into the app.
The app lists only its own task ids, in its own `ios/Info.plist` beside its
`Viso.toml`:

```xml
<plist version="1.0">
<dict>
    <key>BGTaskSchedulerPermittedIdentifiers</key>
    <array>
        <string>com.example.notes.sync</string>
    </array>
</dict>
</plist>
```

- **iOS**: `UIBackgroundModes` holds `fetch` (app refresh) and
  `processing` (processing tasks), from the crate; the ids are the app's.
  Ids must be registered before launch finishes: `tasks!` does it.
- **Android**: the crate's fragment declares the job service, the
  permission a network condition needs, and `RECEIVE_BOOT_COMPLETED`, which
  keeps requests across reboots:

  ```xml
  <uses-permission android:name="android.permission.ACCESS_NETWORK_STATE" />
  <uses-permission android:name="android.permission.RECEIVE_BOOT_COMPLETED" />
  <application>
      <service android:name="dev.viso.background.VisoJobService"
          android:permission="android.permission.BIND_JOB_SERVICE"
          android:exported="false" />
  </application>
  ```

  The service is Java under `android/java`, which Viso's packager compiles
  into the APK. With the app closed it loads the app's library and runs the
  task with no activity.
- **Web**: a Viso web bundle's service worker (`sw.js`, which its page
  registers) runs `SERVICE_WORKER`; elsewhere the page's worker
  `importScripts` it. The page makes a `Scheduler` as it starts, so it
  answers the worker. Periodic syncs need the
  `periodic-background-sync` permission (Chromium, installed apps); the
  delay and charging are ignored.

`cargo run --example schedule` (macOS) schedules a run and prints it;
`cargo run --example schedule every` prints three repeated runs.

## Installation

```toml
[dependencies]
viso-background = "0.2"
```

## License

Licensed under either of [Apache License, Version 2.0](LICENSE-APACHE) or
[MIT license](LICENSE-MIT) at your option.

Unless you explicitly state otherwise, any contribution intentionally submitted
for inclusion in this crate by you, as defined in the Apache-2.0 license, shall
be dual licensed as above, without any additional terms or conditions.
