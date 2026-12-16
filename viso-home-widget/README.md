# viso-home-widget

[![crates.io](https://img.shields.io/crates/v/viso-home-widget.svg)](https://crates.io/crates/viso-home-widget)
[![docs.rs](https://docs.rs/viso-home-widget/badge.svg)](https://docs.rs/viso-home-widget)
[![license](https://img.shields.io/crates/l/viso-home-widget.svg)](#license)

Home-screen widgets and Live Activities for Viso apps, with no Swift or
Kotlin of the app's own. The app says what its widget shows and when. It
can also start something under way, such as a delivery or a run, that the
user follows from the Lock Screen, the Dynamic Island or the notification
shade. iOS uses WidgetKit and ActivityKit. Android uses an app widget and
an ongoing notification.

```rust
use std::time::{Duration, SystemTime};
use viso_home_widget::{Activities, ActivityState, Color, Content, Dismissal, Timeline, Widgets, TEMPLATE};

let widgets = Widgets::new();
widgets
    .show(
        &Content::new()
            .title("Steps")
            .value("8 214")
            .subtitle("82% of today's goal")
            .background(Color::rgb(0x1E, 0x88, 0xE5))
            .foreground(Color::rgb(255, 255, 255))
            .link("steps://today"),
    )
    .await?;

// What it shows at midnight, while the app is not running.
let midnight = SystemTime::now() + Duration::from_secs(3 * 3600);
let timeline = Timeline::now(Content::new().title("Steps").value("8 214"))
    .then(midnight, Content::new().title("Steps").value("0"));
widgets.set_timeline(TEMPLATE, &timeline).await?;

let activities = Activities::new();
let ends = SystemTime::now() + Duration::from_secs(20 * 60);
let id = activities
    .start("Order 1042", &ActivityState::new("Out for delivery").value("3 stops").progress(0.6).ends(ends))
    .await?;
activities.update(&id, &ActivityState::new("Around the corner").progress(0.9)).await?;
activities.end(&id, Some(&ActivityState::new("Delivered")), Dismissal::Default).await?;
```

Every call answers a `Reply`, which any executor can await and code
without one can poll with `try_take`. `Widgets::mock` and
`Activities::mock` keep everything in a `Mock` for tests.

## The widget

The crate's widget draws a `Content`:

- a title over a large value, with a line under it;
- on a color, or on a picture: any PNG as large as the widget, such as a
  chart, a view the app drew or a photo;
- with the text in its own color;
- opening the app with a link when tapped.

It comes in the home screen's small, medium and large sizes. On iOS it
also comes in the Lock Screen's inline, circular and rectangular sizes. On
Android the user resizes it.

A `Timeline` says what the widget shows from when. The system moves from
one entry to the next on time without waking the app. `show` sets a
timeline of one entry. `clear` empties it, so the widget shows its
placeholder. `placed` lists the widgets the user has put on a home screen.
`request_pin` asks Android's launcher to place one; elsewhere it fails with
`ServiceError::Unsupported`.

The gallery names the widget after the app. On iOS,
`VisoWidgetDescription` in the app's `ios/Info.plist` describes it. On
Android the `viso_widget_description` string does: the app's own
`android/res/values/strings.xml` replaces the crate's.

## Live Activities

An `ActivityState` has:

- a title, a value and a line;
- a progress from 0 to 1, or an instant it `ends` at, which a clock counts
  down to;
- a tint;
- a link.

`end` leaves the last state up for a while (`Dismissal::Default`, up to
four hours), takes it down at once (`Immediately`), or keeps it until an
instant (`At`). `running` lists the ids still up.

- **iOS** shows it on the Lock Screen and in the Dynamic Island. If the
  user turned Live Activities off for the app, `start` fails with
  `ServiceError::Denied`.
- **Android** shows it as an ongoing notification with a bar or a
  chronometer. From Android 16 QPR1 the system can promote it to a chip in
  the status bar. The notification needs the user's leave to notify, which
  `viso-local-notification` asks for. Without it, `start` fails with
  `ServiceError::Denied`.

## In `.vs`

With the `dsl` feature, views import `viso::home_widget`. Colors are
`#RRGGBB` or `#RRGGBBAA`. Times are milliseconds since the Unix epoch, and
`0` means none.

```vs
import viso::home_widget::{show_widget, start_activity, now}

export component Steps {
    state count = 8214
    state trip = ""
    state said = ""

    task publish(steps: I64) -> Result<(), String> {
        await show_widget("Steps", "{steps}", "today", "steps://today", "#1E88E5", "#FFFFFF")
    }

    task begin(at: I64) -> Result<String, String> {
        await start_activity("Morning run", "Running", "5 km", "", 0.2, at + 1800000)
    }

    effect shown when (count) {
        start publish(count) as publishing {
            error (why) { said = why }
        }
    }

    view {
        Column {
            Text("{count} steps")
            Button("Start run") {
                on click {
                    start begin(now()) as beginning {
                        success (id) { trip = id }
                        error (why) { said = why }
                    }
                }
            }
            Text(said)
        }
    }
}
```

The library has:

- `show_widget`, `clear_widget`, `placed_widgets` and `pin_widget` for the
  widget;
- `start_activity`, `update_activity`, `end_activity` and
  `running_activities` for Live Activities;
- `now()`, which reads the wall clock. It is an action, so read it in a
  handler or an effect and pass it to a task.

The `example` directory is an app that shows a day's steps in the widget
and runs a Live Activity.

## A widget of the app's own

An app that wants a different widget turns the crate's off and draws its
own, but still sets timelines with this crate. `reload` has the system
draw the app's widgets again.

- **iOS:** depend on the crate with `default-features = false`. The app
  then carries no `VisoWidget` extension, and carries its own instead.
  That extension reads the app group named by `VisoAppGroup` in its
  Info.plist:
  - The entries of each kind are under `viso.widget.<kind>` in the group's
    defaults, as JSON: `[{"at": ms, "title", "value", "subtitle", "image",
    "background", "foreground", "link"}]`.
  - `image` names a file in the group's `VisoWidget/` directory.
  - `placed` reports the extension's own widget kinds.
- **Android:** set the bool resource `viso_widget_enabled` to `false` in
  the app's `android/res/values`. That turns off the crate's provider, and
  the app declares its own:
  - The entries of each kind are under that kind in the shared preferences
    `dev.viso.homewidget`, in the same JSON.
  - Pictures are files in the app's `files/viso-home-widget/`.
  - `reload` broadcasts `APPWIDGET_UPDATE` to every provider of the app.
  - `placed` names a provider by its class name.

## Platforms

| Platform | Widget | Live Activity |
|---|---|---|
| iOS 16.2+ | WidgetKit | ActivityKit |
| Android 8+ | an app widget | an ongoing notification |
| macOS, Windows, Linux, the web | none | none |

- **iOS.** The app carries the `VisoWidget` extension, which Viso's
  packager compiles from the crate's `ios/extensions/VisoWidget`. The
  extension comes with the `template` feature, which is on by default. The
  app and the extension share an app group, which Viso names and signs
  both with. A device build signs the extension with the provisioning
  profile in `[package.ios] extension_profiles` that covers
  `<app id>.VisoWidget`:

  ```toml
  [package.ios]
  extension_profiles = ["profiles/steps-widget.mobileprovision"]
  ```

  The profile's App ID must allow the group. The app's Info.plist gets
  `NSSupportsLiveActivities`.
- **Android.** The crate's manifest declares the widget's provider. Its
  resources (`android/res`) lay it out, and the crate's Java (`android/java`)
  draws it and posts the notifications. Viso's packager links both into
  the APK.
- Elsewhere every call fails with `ServiceError::Unsupported`.

## Installation

```toml
[dependencies]
viso-home-widget = "0.2"
```

## License

Licensed under either of [Apache License, Version 2.0](LICENSE-APACHE) or
[MIT license](LICENSE-MIT) at your option.

Unless you explicitly state otherwise, any contribution intentionally submitted
for inclusion in this crate by you, as defined in the Apache-2.0 license, shall
be dual licensed as above, without any additional terms or conditions.
