//! X11: a passive grab of each hotkey's key on the root window, on a
//! connection of the crate's own, whose events a thread reads. A key another
//! client grabbed answers `BadAccess`. The grab is repeated with Caps Lock
//! and Num Lock, which would otherwise make it miss; a key held down
//! repeats as a release and a press at one time, which is not a new press.

use std::sync::{Arc, Mutex, MutexGuard, OnceLock};

use x11rb::connection::Connection;
use x11rb::errors::ReplyError;
use x11rb::protocol::ErrorKind;
use x11rb::protocol::Event;
use x11rb::protocol::xproto::{ConnectionExt, GrabMode, Keycode, ModMask, Window};
use x11rb::rust_connection::RustConnection;

use crate::feed::SYSTEM;
use crate::{Hotkey, HotkeyError, HotkeyId, Key};

/// The modifiers a hotkey names, as X11 masks them.
const HELD: u16 = 1 | 4 | 8 | 64;
/// Caps Lock and Num Lock, which a grab ignores by grabbing with each.
const LOCKS: [u16; 4] = [0, 2, 16, 2 | 16];

struct Grab {
    id: HotkeyId,
    key: Keycode,
    modifiers: u16,
}

struct Display {
    connection: RustConnection,
    root: Window,
    first_keycode: Keycode,
    keysyms_per_keycode: usize,
    keysyms: Vec<u32>,
    grabs: Mutex<Vec<Grab>>,
}

static DISPLAY: OnceLock<Option<Arc<Display>>> = OnceLock::new();

fn display() -> Option<Arc<Display>> {
    DISPLAY.get_or_init(|| connect().ok()).clone()
}

fn connect() -> Result<Arc<Display>, Box<dyn std::error::Error>> {
    let (connection, screen) = RustConnection::connect(None)?;
    let setup = connection.setup();
    let root = setup.roots.get(screen).ok_or("no such screen")?.root;
    let (first, last) = (setup.min_keycode, setup.max_keycode);
    let mapping = connection
        .get_keyboard_mapping(first, last - first + 1)?
        .reply()?;
    let display = Arc::new(Display {
        root,
        first_keycode: first,
        keysyms_per_keycode: usize::from(mapping.keysyms_per_keycode.max(1)),
        keysyms: mapping.keysyms,
        grabs: Mutex::new(Vec::new()),
        connection,
    });
    let listening = display.clone();
    std::thread::Builder::new()
        .name("viso-hotkey".into())
        .spawn(move || listen(&listening))?;
    Ok(display)
}

impl Display {
    fn grabs(&self) -> MutexGuard<'_, Vec<Grab>> {
        self.grabs.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The keycode of the key `keysym` is on, unshifted or shifted.
    fn keycode(&self, keysym: u32) -> Option<Keycode> {
        let per = self.keysyms_per_keycode;
        (0..per.min(2)).find_map(|column| {
            self.keysyms
                .chunks(per)
                .position(|syms| syms.get(column) == Some(&keysym))
                .and_then(|i| u8::try_from(i).ok())
                .map(|i| self.first_keycode + i)
        })
    }

    fn ungrab(&self, key: Keycode, modifiers: u16) {
        for lock in LOCKS {
            let _ = self
                .connection
                .ungrab_key(key, self.root, ModMask::from(modifiers | lock));
        }
        let _ = self.connection.flush();
    }
}

fn listen(display: &Display) {
    // The key and time of the last release, to tell a repeat.
    let mut released: Option<(Keycode, u32)> = None;
    while let Ok(event) = display.connection.wait_for_event() {
        match event {
            Event::KeyRelease(e) => released = Some((e.detail, e.time)),
            Event::KeyPress(e) => {
                if released == Some((e.detail, e.time)) {
                    continue;
                }
                let held = u16::from(e.state) & HELD;
                let id = display
                    .grabs()
                    .iter()
                    .find(|g| g.key == e.detail && g.modifiers == held)
                    .map(|g| g.id);
                if let Some(id) = id {
                    SYSTEM.deliver(id);
                }
            }
            _ => {}
        }
    }
}

pub(crate) fn supported() -> bool {
    display().is_some()
}

pub(crate) fn register(id: HotkeyId, hotkey: Hotkey) -> Result<(), HotkeyError> {
    let display = display().ok_or(HotkeyError::Unsupported)?;
    let key = keysym(hotkey.key)
        .and_then(|sym| display.keycode(sym))
        .ok_or(HotkeyError::Invalid)?;
    let m = hotkey.modifiers;
    let modifiers = [(m.shift, 1), (m.control, 4), (m.alt, 8), (m.logo, 64)]
        .into_iter()
        .filter(|(held, _)| *held)
        .fold(0, |bits, (_, bit)| bits | bit);
    // The app's own grab would be taken over silently.
    if display
        .grabs()
        .iter()
        .any(|g| g.key == key && g.modifiers == modifiers)
    {
        return Err(HotkeyError::Taken);
    }
    for lock in LOCKS {
        let grabbed = display
            .connection
            .grab_key(
                false,
                display.root,
                ModMask::from(modifiers | lock),
                key,
                GrabMode::ASYNC,
                GrabMode::ASYNC,
            )
            .map_err(|e| HotkeyError::Failed(e.to_string()))
            .and_then(|cookie| {
                cookie.check().map_err(|e| match e {
                    ReplyError::X11Error(e) if e.error_kind == ErrorKind::Access => {
                        HotkeyError::Taken
                    }
                    e => HotkeyError::Failed(e.to_string()),
                })
            });
        if let Err(error) = grabbed {
            display.ungrab(key, modifiers);
            return Err(error);
        }
    }
    display.grabs().push(Grab { id, key, modifiers });
    Ok(())
}

pub(crate) fn unregister(id: HotkeyId) {
    let Some(display) = DISPLAY.get().cloned().flatten() else {
        return;
    };
    let gone = {
        let mut grabs = display.grabs();
        grabs
            .iter()
            .position(|g| g.id == id)
            .map(|i| grabs.remove(i))
    };
    if let Some(grab) = gone {
        // Another hotkey of the app on the same key and modifiers keeps it.
        if !display
            .grabs()
            .iter()
            .any(|g| g.key == grab.key && g.modifiers == grab.modifiers)
        {
            display.ungrab(grab.key, grab.modifiers);
        }
    }
}

/// The keysym of `key`.
pub(super) fn keysym(key: Key) -> Option<u32> {
    Some(match key {
        Key::Char(c) => u32::from(c),
        Key::F(n @ 1..=24) => 0xFFBE + u32::from(n) - 1,
        Key::F(_) => return None,
        Key::Enter => 0xFF0D,
        Key::Escape => 0xFF1B,
        Key::Tab => 0xFF09,
        Key::Backspace => 0xFF08,
        Key::Delete => 0xFFFF,
        Key::Insert => 0xFF63,
        Key::Space => 0x20,
        Key::Up => 0xFF52,
        Key::Down => 0xFF54,
        Key::Left => 0xFF51,
        Key::Right => 0xFF53,
        Key::Home => 0xFF50,
        Key::End => 0xFF57,
        Key::PageUp => 0xFF55,
        Key::PageDown => 0xFF56,
    })
}
