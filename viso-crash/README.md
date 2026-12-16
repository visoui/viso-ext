# viso-crash

[![crates.io](https://img.shields.io/crates/v/viso-crash.svg)](https://crates.io/crates/viso-crash)
[![docs.rs](https://docs.rs/viso-crash/badge.svg)](https://docs.rs/viso-crash)
[![license](https://img.shields.io/crates/l/viso-crash.svg)](#license)

Crash reports for Viso apps. Call `install` first in `main` and every
crash after it leaves a report in the app's data folder: a Rust panic, a
native crash, an Objective-C or Java exception no one caught, and the
hangs the system records. A later launch sends the reports to a server the
app names, or hands them to the app.

```rust
fn main() {
    viso_crash::install(
        viso_crash::Config::new().send_to("https://crash.example.com/notes"),
    );
    viso::run::<App>();
}
```

## What a report holds

- **A Rust panic**: its message, `file:line:column`, thread and backtrace.
  Where native crashes are caught, it also gets a minidump of the moment.
- **A native crash** (a bad access, an abort, an illegal instruction): on a
  desktop, a minidump, the state of every thread. On iOS and Android, what
  the system recorded of it: the crashed thread's frames, and MetricKit's
  diagnostic or Android's tombstone as the report's attachment. The
  program's debug symbols turn the frames into a backtrace.
- **An exception no one caught**: an Objective-C one on macOS and iOS, a
  Java one on Android, with its name, reason and stack.
- **A hang**: an Android ANR, with its traces, or a hang MetricKit tells of.
- With each: the app's version (`package.version`), the last 50 lines it
  kept with `breadcrumb` (or logged through the `log` crate, with the `log`
  feature and `viso_crash::Logger`), and the tags it set with `set_tag`.

A panic that aborts the app leaves one report: the native crash of the
abort is the end the panic's report already tells of.

```rust
viso_crash::set_tag("channel", "beta");
viso_crash::breadcrumb("opened a note");
```

## Sending

A report goes as a multipart form: the minidump as `upload_file_minidump`,
the field Breakpad, Crashpad and Sentry servers read, what the system
recorded as `attachment`, and the report itself as `report.json`. Fields
`product`, `version`, `kind` and `message` come with them.

- `Config::send_to(url)` sends the reports of earlier runs as the app
  starts, on a thread of its own, and deletes each once the server takes
  it.
- `Crashes::send_all(url)` (or `send_all_with(client, url)`, for a server
  that asks for a key) sends them when the app chooses, for example after
  the user agrees.
- `Crashes::reports()` lists them, for an app that sends them its own way.

At most 20 reports are kept (`Config::keep`), the oldest deleted first.

## Platforms

- **macOS**, **Windows** and **Linux**: a native crash is written by a
  monitor, the app's own program started a second time. A process whose
  heap or stack is broken cannot be trusted to write its own dump. That is
  why `install` must come first in `main`: in the monitor's process it
  never returns. `Config::native(false)` catches panics alone.
- **iOS**: MetricKit tells of a crash or a hang at a later launch,
  usually the next. Before iOS 17 its diagnostic names no process, so an
  abort it tells of is matched to the last panic's or exception's report
  by being an abort.
- **Android** 11 and later: the system's record of each native crash and
  ANR is read at the next launch. Earlier versions record none.
- On iOS and Android the lines and tags of a run are kept in a small file
  the app maps into memory, which the system writes out even when the app
  dies, so the system's later report carries them too.
- The **web** keeps no files, so no report is kept there.

## `.vs` views

With the `dsl` feature, the `viso::crash` library lets a view offer the
reports to the user: `reports`, `send`, `discard`, `breadcrumb` and
`set_tag`. See the `dsl` module.

## Installation

```toml
[dependencies]
viso-crash = "0.2"
```

## License

Licensed under either of [Apache License, Version 2.0](LICENSE-APACHE) or
[MIT license](LICENSE-MIT) at your option.

Unless you explicitly state otherwise, any contribution intentionally submitted
for inclusion in this crate by you, as defined in the Apache-2.0 license, shall
be dual licensed as above, without any additional terms or conditions.
