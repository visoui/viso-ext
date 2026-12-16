# viso-hotkey

[![crates.io](https://img.shields.io/crates/v/viso-hotkey.svg)](https://crates.io/crates/viso-hotkey)
[![docs.rs](https://docs.rs/viso-hotkey/badge.svg)](https://docs.rs/viso-hotkey)
[![license](https://img.shields.io/crates/l/viso-hotkey.svg)](#license)

Global hotkeys for Viso apps: a key with modifiers the app hears whatever
program has the keyboard, such as a launcher's ⇧⌘Space.

```rust
use viso_hotkey::{Hotkey, Hotkeys, Key};

let hotkeys = Hotkeys::new();
let mut presses = hotkeys.presses();
let show = hotkeys
    .register(Hotkey::primary(Key::Space).shift(), "Show the launcher")
    .await?;   // HotkeyError::Taken if another program holds it
loop {
    if presses.next().await == show {
        // bring the window forward
    }
}
```

`Hotkey::primary` is Command on Apple systems and Control elsewhere;
`Hotkey::parse("Ctrl+Shift+K")` reads one from text, and its `Display` is
the platform's spelling (`⇧⌘K`, `Ctrl+Shift+K`). With the `viso` feature
the chord a `HotkeyEditor` recorded converts to a hotkey:
`Hotkey::try_from(shortcut)`. `Hotkeys::mock` registers with a `Mock` a
test presses.

| Platform | How | Another program holds it |
|---|---|---|
| macOS | Carbon's `RegisterEventHotKey`, exclusive; no permission needed | `Taken` |
| Windows | `RegisterHotKey`, on a thread of the crate's own | `Taken` |
| Linux, X11 | a grab of the key on the root window (`x11` feature) | `Taken` |
| Linux, Wayland | the desktop portal's global shortcuts (`portal` feature): the desktop may ask the user, who can bind another key or none (`Declined`) | the user decides |
| iOS, Android, web | unsupported | |

## In `.vs`

With the `dsl` feature, views import `viso::hotkey`; a hotkey is the
prelude `KeyChord`:

```toml
[dependencies]
viso-hotkey = { version = "0.2", features = ["dsl"] }
```

```vs
import viso::hotkey::{HotkeyPress, register, next_press}

export component Launcher {
    state search: I64 = 0
    state shown = false

    task bind() -> Result<I64, String> {
        await register(KeyChord { key: Key::space, primary: true, shift: true }, "Show the launcher")
    }

    task follow(seen: I64) -> HotkeyPress {
        await next_press(seen)
    }

    action watch(seen: I64) {
        start follow(seen) as following {
            success (p) {
                if p.id == search { shown = !shown }
                watch(p.number)
            }
        }
    }

    effect begin {
        transaction {
            watch(0)
            start bind() as binding {
                success (id) { search = id }
                error (why) { search = 0 }   // "taken", "invalid", "declined", "unsupported"
            }
        }
    }

    view {
        Text(if shown { "Searching" } else { "Press ⇧⌘Space" })
    }
}
```

`text(chord)` is how the platform writes a chord, and `unregister(id)`
lets one go.

## Installation

```toml
[dependencies]
viso-hotkey = "0.2"
```

## License

Licensed under either of [Apache License, Version 2.0](LICENSE-APACHE) or
[MIT license](LICENSE-MIT) at your option.

Unless you explicitly state otherwise, any contribution intentionally submitted
for inclusion in this crate by you, as defined in the Apache-2.0 license, shall
be dual licensed as above, without any additional terms or conditions.
