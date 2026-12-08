# viso-push

[![crates.io](https://img.shields.io/crates/v/viso-push.svg)](https://crates.io/crates/viso-push)
[![docs.rs](https://docs.rs/viso-push/badge.svg)](https://docs.rs/viso-push)
[![license](https://img.shields.io/crates/l/viso-push.svg)](#license)

Push notifications for Viso apps: register the device with its platform's
push service, hand the token to the app's server, and receive what it
pushes.

```rust
use viso_push::{Config, Firebase, Push};

// As the app starts (in its `new`), so the message that launched it is heard.
let push = Push::new();
let mut messages = push.messages();

let config = Config::new()
    .firebase(Firebase {
        project_id: "notes-1234".into(),
        app_id: "1:123456789012:android:0123456789abcdef".into(),
        api_key: "AIza…".into(),
        sender_id: "123456789012".into(),
    })
    .vapid_key("BN4GvZtEZiZuqFJiLNpT1Bc…");
let token = push.register(&config).await?;
// … send `token` to the server.

let message = messages.next().await;
println!("{:?} {:?} {:?}", message.title(), message.body(), message.get("chat"));
if message.is_opened() {
    // The user tapped its notification.
}
```

`register` answers the token: APNs' device token in hex, the FCM
registration token, or the Web Push subscription as JSON. Register at every
launch and send the server the token answered. `Messages` gets every
message pushed while the app is in the foreground, and the one the user
opens from its notification; it starts with those that came before the app
asked. `Push::mock` answers from a script and delivers what a test pushes.

## Links

A message whose data has a `link` (`myapp://chat/42`, or a universal link
of a host the app declares) opens the app with it when the user taps its
notification: the link reaches `Application::on_open_url`, and `on
open_url` in `.vs`, like any other link the app opens, on a cold launch
and while it runs. So pushes, web links and other apps share one router.
The message still comes to `messages()`, opened. Messages without a link
behave as before.

```json
{"aps": {"alert": {"title": "Ann", "body": "Lunch?"}}, "link": "myapp://chat/42"}
```

On Android the link goes in the FCM message's `data`. On the web the
page goes to the link when it has the app's origin: a link that differs
from the page's URL only after `#` reaches the running app as a link, and
any other link loads that page.

Showing notifications needs the user's permission, which
`viso-local-notification` asks for (the web asks when subscribing).

| Platform | Service | Notes |
|---|---|---|
| iOS, macOS, tvOS, visionOS | APNs | `aps-environment` entitlement |
| Android 8+ | FCM through Google Play services | no Firebase SDK; the Firebase project in `Config` |
| Web | Push API | the bundle's service worker runs `SERVICE_WORKER`; the server's VAPID key |
| Windows | unsupported | WNS needs a packaged app registered in the Partner Center |
| Linux, BSDs | unsupported | |

## What the app declares

Nothing: linking the crate declares what it needs. Viso's packager merges
the crate's `android/manifest.xml`, `ios/Info.plist`,
`ios/entitlements.plist`, `macos/entitlements.plist` and `web/worker.js`
into the app.

- **Apple**: the `aps-environment` entitlement
  (`com.apple.developer.aps-environment` on macOS), and for background
  (`content-available`) pushes `remote-notification` under
  `UIBackgroundModes` in Info.plist. A simulator app is signed with
  `development`; a device app with its provisioning profile's own value,
  so the profile must have Push Notifications enabled. A macOS package
  embeds no provisioning profile yet, so it is signed without the
  entitlement and cannot register. The crate adds its methods to the app
  delegate's class and to the notification center's delegate at run time,
  calling on to theirs.
- **Android**: the receiver and the permissions; the crate's Java under
  `android/java` is compiled into the APK by Viso's packager:

  ```xml
  <uses-permission android:name="android.permission.INTERNET" />
  <uses-permission android:name="com.google.android.c2dm.permission.RECEIVE" />
  <uses-permission android:name="android.permission.POST_NOTIFICATIONS" />
  <application>
      <receiver android:name="dev.viso.push.VisoPushReceiver"
          android:exported="true"
          android:permission="com.google.android.c2dm.permission.SEND">
          <intent-filter>
              <action android:name="com.google.android.c2dm.intent.RECEIVE" />
          </intent-filter>
      </receiver>
  </application>
  ```

  While the app is not in the foreground, the receiver shows a message's
  notification itself (on the message's channel, or a "Notifications" one),
  and keeps data-only messages, the newest 32, for the app's next stream.
- **Web**: a Viso web bundle's service worker (`sw.js`, which its page
  registers) runs `SERVICE_WORKER`; elsewhere the page's worker
  `importScripts` a file holding it. Pushes carry JSON:
  `{"notification": {"title": "…", "body": "…"}, "data": {"key": "value"}}`.

## Installation

```toml
[dependencies]
viso-push = "0.1"
```

## License

Licensed under either of [Apache License, Version 2.0](LICENSE-APACHE) or
[MIT license](LICENSE-MIT) at your option.

Unless you explicitly state otherwise, any contribution intentionally submitted
for inclusion in this crate by you, as defined in the Apache-2.0 license, shall
be dual licensed as above, without any additional terms or conditions.
