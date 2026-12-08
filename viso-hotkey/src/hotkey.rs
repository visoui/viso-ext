//! What a hotkey is: a key with modifiers, as a keyboard with a US layout
//! has it.

use std::fmt;

/// A key a hotkey presses, named by where it is on a US layout.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Key {
    /// A letter, digit or symbol key: `'a'..='z'`, `'0'..='9'`, or one of
    /// `` ` - = [ ] \ ; ' , . / ``. A letter is held in lower case.
    Char(char),
    /// The function key of this number, `F(1)` to `F(24)`.
    F(u8),
    Enter,
    Escape,
    Tab,
    Backspace,
    Delete,
    Insert,
    Space,
    Up,
    Down,
    Left,
    Right,
    Home,
    End,
    PageUp,
    PageDown,
}

/// The symbol keys of a US layout, unshifted.
pub(crate) const SYMBOLS: &str = "`-=[]\\;',./";

impl Key {
    /// The key that types `c` unshifted on a US layout: a letter in either
    /// case, a digit, a symbol of [`Key::Char`]. `None` for anything else.
    pub fn char(c: char) -> Option<Key> {
        let c = c.to_ascii_lowercase();
        (c.is_ascii_lowercase() || c.is_ascii_digit() || SYMBOLS.contains(c))
            .then_some(Key::Char(c))
    }

    /// Whether this names a key there is: a [`Key::Char`] of a letter,
    /// digit or symbol in lower case, a function key of 1 to 24.
    pub fn is_valid(self) -> bool {
        match self {
            Key::Char(c) => Key::char(c) == Some(Key::Char(c)),
            Key::F(n) => (1..=24).contains(&n),
            _ => true,
        }
    }

    fn name(self) -> Option<&'static str> {
        Some(match self {
            Key::Char(_) | Key::F(_) => return None,
            Key::Enter => "Enter",
            Key::Escape => "Esc",
            Key::Tab => "Tab",
            Key::Backspace => "Backspace",
            Key::Delete => "Delete",
            Key::Insert => "Insert",
            Key::Space => "Space",
            Key::Up => "Up",
            Key::Down => "Down",
            Key::Left => "Left",
            Key::Right => "Right",
            Key::Home => "Home",
            Key::End => "End",
            Key::PageUp => "PageUp",
            Key::PageDown => "PageDown",
        })
    }
}

impl fmt::Display for Key {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match *self {
            Key::Char(c) => write!(f, "{}", c.to_ascii_uppercase()),
            Key::F(n) => write!(f, "F{n}"),
            other => f.write_str(other.name().unwrap_or_default()),
        }
    }
}

/// The modifiers held with the key. `logo` is Command on Apple systems,
/// the Windows key on Windows and Super on Linux.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct Modifiers {
    pub shift: bool,
    pub control: bool,
    pub alt: bool,
    pub logo: bool,
}

impl Modifiers {
    /// Whether no modifier is held.
    pub fn is_empty(self) -> bool {
        self == Modifiers::default()
    }
}

/// A key with modifiers that the app hears from anywhere, while another
/// program has the keyboard too.
///
/// ```
/// use viso_hotkey::{Hotkey, Key};
///
/// let palette = Hotkey::primary(Key::Space).shift();
/// assert_eq!(Hotkey::parse("Primary+Shift+Space"), Some(palette));
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Hotkey {
    pub key: Key,
    pub modifiers: Modifiers,
}

impl Hotkey {
    /// `key` with no modifier: a function key alone, say.
    pub fn new(key: Key) -> Hotkey {
        Hotkey {
            key,
            modifiers: Modifiers::default(),
        }
    }

    /// `key` with the platform's accelerator: Command on Apple systems,
    /// Control elsewhere.
    pub fn primary(key: Key) -> Hotkey {
        let mut hotkey = Hotkey::new(key);
        if cfg!(target_vendor = "apple") {
            hotkey.modifiers.logo = true;
        } else {
            hotkey.modifiers.control = true;
        }
        hotkey
    }

    /// This with Shift held as well.
    pub fn shift(mut self) -> Hotkey {
        self.modifiers.shift = true;
        self
    }

    /// This with Control held as well.
    pub fn control(mut self) -> Hotkey {
        self.modifiers.control = true;
        self
    }

    /// This with Alt (Option) held as well.
    pub fn alt(mut self) -> Hotkey {
        self.modifiers.alt = true;
        self
    }

    /// This with the logo key (Command, Windows, Super) held as well.
    pub fn logo(mut self) -> Hotkey {
        self.modifiers.logo = true;
        self
    }

    /// A hotkey from text such as `Ctrl+Shift+K`, `Cmd+Alt+F5` or
    /// `Primary+Space`: modifiers then the key, joined by `+`, in any case.
    /// The modifiers are `Shift`, `Ctrl` (`Control`), `Alt` (`Option`),
    /// `Cmd` (`Command`, `Super`, `Win`, `Logo`) and `Primary`; the key is
    /// a letter, digit or symbol, `F1` to `F24`, or one of `Enter`, `Esc`,
    /// `Tab`, `Backspace`, `Delete`, `Insert`, `Space`, `Up`, `Down`,
    /// `Left`, `Right`, `Home`, `End`, `PageUp`, `PageDown`.
    pub fn parse(text: &str) -> Option<Hotkey> {
        let mut parts: Vec<&str> = text.split('+').map(str::trim).collect();
        // `Ctrl++` is Control with the `=`-key's shifted `+`: no such key.
        let key = parts.pop().filter(|k| !k.is_empty())?;
        let mut hotkey = Hotkey::new(parse_key(key)?);
        for part in parts {
            hotkey = match part.to_ascii_lowercase().as_str() {
                "shift" => hotkey.shift(),
                "ctrl" | "control" => hotkey.control(),
                "alt" | "option" | "opt" => hotkey.alt(),
                "cmd" | "command" | "super" | "win" | "logo" | "meta" => hotkey.logo(),
                "primary" => {
                    let primary = Hotkey::primary(hotkey.key);
                    Hotkey {
                        key: hotkey.key,
                        modifiers: Modifiers {
                            control: hotkey.modifiers.control || primary.modifiers.control,
                            logo: hotkey.modifiers.logo || primary.modifiers.logo,
                            ..hotkey.modifiers
                        },
                    }
                }
                _ => return None,
            };
        }
        Some(hotkey)
    }

    /// Why the platforms would not take this as a hotkey, if they would
    /// not: a key there is not, or a key that types text held with no
    /// modifier but Shift, which would take that text from every program.
    pub fn check(&self) -> Result<(), crate::HotkeyError> {
        if !self.key.is_valid() {
            return Err(crate::HotkeyError::Invalid);
        }
        let m = self.modifiers;
        let types_text = !matches!(self.key, Key::F(_));
        if types_text && !(m.control || m.alt || m.logo) {
            return Err(crate::HotkeyError::Invalid);
        }
        Ok(())
    }
}

fn parse_key(text: &str) -> Option<Key> {
    let mut chars = text.chars();
    if let (Some(c), None) = (chars.next(), chars.next()) {
        return Key::char(c);
    }
    let lower = text.to_ascii_lowercase();
    if let Some(n) = lower.strip_prefix('f').and_then(|n| n.parse::<u8>().ok()) {
        return Some(Key::F(n)).filter(|k| k.is_valid());
    }
    Some(match lower.as_str() {
        "enter" | "return" => Key::Enter,
        "esc" | "escape" => Key::Escape,
        "tab" => Key::Tab,
        "backspace" => Key::Backspace,
        "delete" | "del" => Key::Delete,
        "insert" | "ins" => Key::Insert,
        "space" => Key::Space,
        "up" => Key::Up,
        "down" => Key::Down,
        "left" => Key::Left,
        "right" => Key::Right,
        "home" => Key::Home,
        "end" => Key::End,
        "pageup" | "pgup" => Key::PageUp,
        "pagedown" | "pgdn" => Key::PageDown,
        _ => return None,
    })
}

/// How the platform writes the hotkey: `⌃⌥⇧⌘K` on Apple systems,
/// `Ctrl+Alt+Shift+Win+K` elsewhere.
impl fmt::Display for Hotkey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let m = self.modifiers;
        if cfg!(target_vendor = "apple") {
            for (held, sign) in [
                (m.control, "⌃"),
                (m.alt, "⌥"),
                (m.shift, "⇧"),
                (m.logo, "⌘"),
            ] {
                if held {
                    f.write_str(sign)?;
                }
            }
            return write!(f, "{}", self.key);
        }
        let logo = if cfg!(windows) { "Win" } else { "Super" };
        for (held, name) in [
            (m.control, "Ctrl"),
            (m.alt, "Alt"),
            (m.shift, "Shift"),
            (m.logo, logo),
        ] {
            if held {
                write!(f, "{name}+")?;
            }
        }
        write!(f, "{}", self.key)
    }
}

/// A hotkey the app registered, until it unregisters it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct HotkeyId(pub(crate) u32);

impl HotkeyId {
    /// The number the process gave it, from 1.
    pub fn get(self) -> u32 {
        self.0
    }
}

/// Why a hotkey was not registered.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum HotkeyError {
    /// Another program, or the system, holds it.
    Taken,
    /// Not a hotkey: see [`Hotkey::check`].
    Invalid,
    /// The user did not bind it when the desktop asked (Wayland).
    Declined,
    /// There are no global hotkeys here: a phone, the web, a Wayland
    /// desktop without the global shortcuts portal.
    Unsupported,
    /// The OS reported an error.
    Failed(String),
}

impl fmt::Display for HotkeyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            HotkeyError::Taken => f.write_str("another program holds the hotkey"),
            HotkeyError::Invalid => f.write_str("not a hotkey"),
            HotkeyError::Declined => f.write_str("the hotkey was not bound"),
            HotkeyError::Unsupported => f.write_str("global hotkeys are not supported here"),
            HotkeyError::Failed(why) => f.write_str(why),
        }
    }
}

impl std::error::Error for HotkeyError {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_hotkey_reads_back_from_its_text() {
        let k = Hotkey::parse("ctrl+Shift+k").unwrap();
        assert_eq!(k, Hotkey::new(Key::Char('k')).control().shift());
        assert_eq!(
            Hotkey::parse("Cmd+Alt+F5"),
            Some(Hotkey::new(Key::F(5)).logo().alt())
        );
        assert_eq!(
            Hotkey::parse("Primary+;"),
            Some(Hotkey::primary(Key::Char(';')))
        );
        assert_eq!(
            Hotkey::parse("Super+PageDown"),
            Some(Hotkey::new(Key::PageDown).logo())
        );
        for bad in [
            "", "Ctrl+", "Ctrl++", "Hyper+K", "Ctrl+F25", "Ctrl+é", "Ctrl+KK",
        ] {
            assert_eq!(Hotkey::parse(bad), None, "{bad}");
        }
    }

    #[test]
    fn a_hotkey_typing_text_needs_a_modifier_beyond_shift() {
        assert!(Hotkey::new(Key::F(9)).check().is_ok());
        assert!(Hotkey::primary(Key::Char('k')).check().is_ok());
        assert_eq!(
            Hotkey::new(Key::Char('k')).shift().check(),
            Err(HotkeyError::Invalid)
        );
        assert_eq!(Hotkey::new(Key::Space).check(), Err(HotkeyError::Invalid));
        assert_eq!(
            Hotkey::new(Key::Char('K')).alt().check(),
            Err(HotkeyError::Invalid)
        );
        assert_eq!(Hotkey::new(Key::F(0)).check(), Err(HotkeyError::Invalid));
    }

    #[test]
    fn a_hotkey_is_written_the_platform_s_way() {
        let k = Hotkey::new(Key::Char('k')).control().shift().alt();
        let text = k.to_string();
        if cfg!(target_vendor = "apple") {
            assert_eq!(text, "⌃⌥⇧K");
        } else {
            assert_eq!(text, "Ctrl+Alt+Shift+K");
        }
        assert_eq!(
            Hotkey::parse(
                &Hotkey::new(Key::PageUp)
                    .alt()
                    .to_string()
                    .replace('⌥', "Alt+")
            ),
            Some(Hotkey::new(Key::PageUp).alt())
        );
    }
}
