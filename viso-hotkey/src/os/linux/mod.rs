//! Linux and the BSDs: on Wayland the desktop portal's global shortcuts,
//! which the user binds when the app asks; on X11 a grab of the key on the
//! root window. A Wayland session without the portal has none: an X11 grab
//! through XWayland hears keys only while one of its windows has the focus.

use viso_common::Completer;

use crate::{Hotkey, HotkeyError, HotkeyId};

#[cfg(feature = "portal")]
mod portal;
#[cfg(feature = "x11")]
mod x11;

/// Whether the session is Wayland's.
fn wayland() -> bool {
    std::env::var_os("WAYLAND_DISPLAY").is_some_and(|d| !d.is_empty())
}

pub(crate) fn supported() -> bool {
    if wayland() {
        cfg!(feature = "portal")
    } else {
        #[cfg(feature = "x11")]
        return x11::supported();
        #[cfg(not(feature = "x11"))]
        return false;
    }
}

pub(crate) fn register(
    id: HotkeyId,
    hotkey: Hotkey,
    description: String,
    done: Completer<Result<(), HotkeyError>>,
) {
    #[cfg(not(all(feature = "x11", feature = "portal")))]
    let _ = (id, hotkey);
    if wayland() {
        #[cfg(feature = "portal")]
        portal::register(id, hotkey, description, done);
        #[cfg(not(feature = "portal"))]
        done.complete(Ok(Err(HotkeyError::Unsupported)));
    } else {
        let _ = description;
        #[cfg(feature = "x11")]
        done.complete(Ok(x11::register(id, hotkey)));
        #[cfg(not(feature = "x11"))]
        done.complete(Ok(Err(HotkeyError::Unsupported)));
    }
}

pub(crate) fn unregister(id: HotkeyId) {
    #[cfg(feature = "portal")]
    portal::unregister(id);
    #[cfg(feature = "x11")]
    x11::unregister(id);
    let _ = id;
}

/// The XKB name of `key`'s keysym, which the portal's triggers use.
#[cfg_attr(not(feature = "portal"), allow(dead_code))]
fn keysym_name(key: crate::Key) -> Option<String> {
    use crate::Key;
    Some(match key {
        Key::Char(c) if c.is_ascii_alphanumeric() => c.to_string(),
        Key::Char(c) => match c {
            '`' => "grave",
            '-' => "minus",
            '=' => "equal",
            '[' => "bracketleft",
            ']' => "bracketright",
            '\\' => "backslash",
            ';' => "semicolon",
            '\'' => "apostrophe",
            ',' => "comma",
            '.' => "period",
            '/' => "slash",
            _ => return None,
        }
        .to_owned(),
        Key::F(n @ 1..=24) => format!("F{n}"),
        Key::F(_) => return None,
        Key::Enter => "Return".to_owned(),
        Key::Escape => "Escape".to_owned(),
        Key::Tab => "Tab".to_owned(),
        Key::Backspace => "BackSpace".to_owned(),
        Key::Delete => "Delete".to_owned(),
        Key::Insert => "Insert".to_owned(),
        Key::Space => "space".to_owned(),
        Key::Up => "Up".to_owned(),
        Key::Down => "Down".to_owned(),
        Key::Left => "Left".to_owned(),
        Key::Right => "Right".to_owned(),
        Key::Home => "Home".to_owned(),
        Key::End => "End".to_owned(),
        Key::PageUp => "Page_Up".to_owned(),
        Key::PageDown => "Page_Down".to_owned(),
    })
}

/// `hotkey` as the trigger the shortcuts specification writes, such as
/// `CTRL+SHIFT+k`.
#[cfg_attr(not(feature = "portal"), allow(dead_code))]
fn trigger(hotkey: &Hotkey) -> Option<String> {
    let m = hotkey.modifiers;
    let mut text = String::new();
    for (held, name) in [
        (m.control, "CTRL"),
        (m.alt, "ALT"),
        (m.shift, "SHIFT"),
        (m.logo, "LOGO"),
    ] {
        if held {
            text.push_str(name);
            text.push('+');
        }
    }
    text.push_str(&keysym_name(hotkey.key)?);
    Some(text)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Key;

    #[test]
    fn a_trigger_is_written_as_the_shortcuts_specification_has_it() {
        let k = Hotkey::new(Key::Char('k')).control().shift();
        assert_eq!(trigger(&k).as_deref(), Some("CTRL+SHIFT+k"));
        let k = Hotkey::new(Key::PageDown).logo().alt();
        assert_eq!(trigger(&k).as_deref(), Some("ALT+LOGO+Page_Down"));
        assert_eq!(
            trigger(&Hotkey::new(Key::Char(';')).alt()).as_deref(),
            Some("ALT+semicolon")
        );
    }

    #[cfg(feature = "x11")]
    #[test]
    fn keysyms_are_x11_s() {
        assert_eq!(x11::keysym(Key::Char('k')), Some(0x6B));
        assert_eq!(x11::keysym(Key::F(1)), Some(0xFFBE));
        assert_eq!(x11::keysym(Key::PageUp), Some(0xFF55));
    }
}
