//! Hotkeys from what Viso records and writes: the chord a `HotkeyEditor`
//! records (the `viso` feature) and the `KeyChord` a `.vs` view writes.

use viso::native::{ChordKey, KeyChord};
use viso::ui::Key as ViewKey;
use viso::widgets::Shortcut;

use crate::{Hotkey, Key, Modifiers};

impl TryFrom<Shortcut> for Hotkey {
    type Error = crate::HotkeyError;

    /// The hotkey of the chord a `HotkeyEditor` recorded; `Invalid` for a
    /// key a hotkey cannot press, such as a modifier alone.
    fn try_from(shortcut: Shortcut) -> Result<Hotkey, Self::Error> {
        let m = shortcut.modifiers;
        Ok(Hotkey {
            key: key(shortcut.key).ok_or(crate::HotkeyError::Invalid)?,
            modifiers: Modifiers {
                shift: m.shift,
                control: m.control,
                alt: m.alt,
                logo: m.logo,
            },
        })
    }
}

impl TryFrom<KeyChord> for Hotkey {
    type Error = crate::HotkeyError;

    /// The hotkey of a view's `KeyChord`, its `primary` the platform's
    /// accelerator; `Invalid` for a key a hotkey cannot press.
    fn try_from(chord: KeyChord) -> Result<Hotkey, Self::Error> {
        let key = match chord.key {
            ChordKey::Char(c) => Key::char(c),
            ChordKey::Function(n) => Some(Key::F(n)).filter(|k| k.is_valid()),
            ChordKey::Enter => Some(Key::Enter),
            ChordKey::Escape => Some(Key::Escape),
            ChordKey::Tab => Some(Key::Tab),
            ChordKey::Backspace => Some(Key::Backspace),
            ChordKey::Delete => Some(Key::Delete),
            ChordKey::Space => Some(Key::Space),
            ChordKey::ArrowUp => Some(Key::Up),
            ChordKey::ArrowDown => Some(Key::Down),
            ChordKey::ArrowLeft => Some(Key::Left),
            ChordKey::ArrowRight => Some(Key::Right),
            ChordKey::Home => Some(Key::Home),
            ChordKey::End => Some(Key::End),
            ChordKey::PageUp => Some(Key::PageUp),
            ChordKey::PageDown => Some(Key::PageDown),
            ChordKey::Unidentified => None,
        }
        .ok_or(crate::HotkeyError::Invalid)?;
        let mut hotkey = if chord.primary {
            Hotkey::primary(key)
        } else {
            Hotkey::new(key)
        };
        hotkey.modifiers.shift |= chord.shift;
        hotkey.modifiers.alt |= chord.alt;
        hotkey.modifiers.control |= chord.control;
        Ok(hotkey)
    }
}

/// The hotkey key of a physical key.
fn key(key: ViewKey) -> Option<Key> {
    use ViewKey as K;
    const LETTERS: [ViewKey; 26] = [
        K::A,
        K::B,
        K::C,
        K::D,
        K::E,
        K::F,
        K::G,
        K::H,
        K::I,
        K::J,
        K::K,
        K::L,
        K::M,
        K::N,
        K::O,
        K::P,
        K::Q,
        K::R,
        K::S,
        K::T,
        K::U,
        K::V,
        K::W,
        K::X,
        K::Y,
        K::Z,
    ];
    const DIGITS: [ViewKey; 10] = [
        K::Digit0,
        K::Digit1,
        K::Digit2,
        K::Digit3,
        K::Digit4,
        K::Digit5,
        K::Digit6,
        K::Digit7,
        K::Digit8,
        K::Digit9,
    ];
    const FUNCTIONS: [ViewKey; 24] = [
        K::F1,
        K::F2,
        K::F3,
        K::F4,
        K::F5,
        K::F6,
        K::F7,
        K::F8,
        K::F9,
        K::F10,
        K::F11,
        K::F12,
        K::F13,
        K::F14,
        K::F15,
        K::F16,
        K::F17,
        K::F18,
        K::F19,
        K::F20,
        K::F21,
        K::F22,
        K::F23,
        K::F24,
    ];
    if let Some(i) = LETTERS.iter().position(|k| *k == key) {
        return Some(Key::Char((b'a' + i as u8) as char));
    }
    if let Some(i) = DIGITS.iter().position(|k| *k == key) {
        return Some(Key::Char((b'0' + i as u8) as char));
    }
    if let Some(i) = FUNCTIONS.iter().position(|k| *k == key) {
        return Some(Key::F(i as u8 + 1));
    }
    Some(match key {
        K::Backquote => Key::Char('`'),
        K::Minus => Key::Char('-'),
        K::Equal => Key::Char('='),
        K::BracketLeft => Key::Char('['),
        K::BracketRight => Key::Char(']'),
        K::Backslash => Key::Char('\\'),
        K::Semicolon => Key::Char(';'),
        K::Quote => Key::Char('\''),
        K::Comma => Key::Char(','),
        K::Period => Key::Char('.'),
        K::Slash => Key::Char('/'),
        K::Enter => Key::Enter,
        K::Escape => Key::Escape,
        K::Tab => Key::Tab,
        K::Backspace => Key::Backspace,
        K::Delete => Key::Delete,
        K::Insert => Key::Insert,
        K::Space => Key::Space,
        K::Up => Key::Up,
        K::Down => Key::Down,
        K::Left => Key::Left,
        K::Right => Key::Right,
        K::Home => Key::Home,
        K::End => Key::End,
        K::PageUp => Key::PageUp,
        K::PageDown => Key::PageDown,
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_recorded_chord_and_a_view_s_chord_are_hotkeys() {
        let recorded = Shortcut::primary(ViewKey::K).shift();
        assert_eq!(
            Hotkey::try_from(recorded),
            Ok(Hotkey::primary(Key::Char('k')).shift())
        );
        let alone = Shortcut::new(ViewKey::ShiftLeft, viso::ui::Modifiers::default());
        assert_eq!(Hotkey::try_from(alone), Err(crate::HotkeyError::Invalid));
        let written = KeyChord {
            key: ChordKey::Char('K'),
            primary: true,
            shift: false,
            alt: true,
            control: false,
        };
        assert_eq!(
            Hotkey::try_from(written),
            Ok(Hotkey::primary(Key::Char('k')).alt())
        );
        let f = KeyChord {
            key: ChordKey::Function(25),
            primary: false,
            shift: false,
            alt: false,
            control: false,
        };
        assert_eq!(Hotkey::try_from(f), Err(crate::HotkeyError::Invalid));
    }
}
