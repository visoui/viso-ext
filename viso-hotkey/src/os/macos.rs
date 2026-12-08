//! macOS: Carbon's hot keys, which need no permission. Each is registered
//! exclusively, so one another program holds is refused; their presses come
//! to a handler on the application's event target, on the main thread's run
//! loop the app runs. Calls from another thread go to the main queue.

use std::ffi::c_void;
use std::ptr;
use std::sync::{Mutex, MutexGuard};

use objc2::MainThreadMarker;
use viso_common::Completer;

use crate::feed::SYSTEM;
use crate::{Hotkey, HotkeyError, HotkeyId, Key};

type OSStatus = i32;

#[repr(C)]
struct EventTypeSpec {
    class: u32,
    kind: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct EventHotKeyID {
    signature: u32,
    id: u32,
}

type Handler = unsafe extern "C" fn(*mut c_void, *mut c_void, *mut c_void) -> OSStatus;

#[link(name = "Carbon", kind = "framework")]
unsafe extern "C" {
    fn GetApplicationEventTarget() -> *mut c_void;
    fn InstallEventHandler(
        target: *mut c_void,
        handler: Handler,
        count: u32,
        types: *const EventTypeSpec,
        data: *mut c_void,
        out: *mut *mut c_void,
    ) -> OSStatus;
    fn RegisterEventHotKey(
        code: u32,
        modifiers: u32,
        id: EventHotKeyID,
        target: *mut c_void,
        options: u32,
        out: *mut *mut c_void,
    ) -> OSStatus;
    fn UnregisterEventHotKey(hotkey: *mut c_void) -> OSStatus;
    fn GetEventParameter(
        event: *mut c_void,
        name: u32,
        desired: u32,
        actual: *mut u32,
        size: usize,
        actual_size: *mut usize,
        data: *mut c_void,
    ) -> OSStatus;
}

const fn code(text: &[u8; 4]) -> u32 {
    u32::from_be_bytes(*text)
}

const KEYBOARD: u32 = code(b"keyb");
const HOT_KEY_PRESSED: u32 = 5;
const DIRECT_OBJECT: u32 = code(b"----");
const HOT_KEY_ID: u32 = code(b"hkid");
/// The signature the app's hot keys carry.
const SIGNATURE: u32 = code(b"viso");
/// `kEventHotKeyExclusive`: refused if another program holds it.
const EXCLUSIVE: u32 = 1;
const HOT_KEY_EXISTS: OSStatus = -9878;
const HOT_KEY_INVALID: OSStatus = -9879;

const CMD: u32 = 1 << 8;
const SHIFT: u32 = 1 << 9;
const OPTION: u32 = 1 << 11;
const CONTROL: u32 = 1 << 12;

/// The registered hot keys (each id with its `EventHotKeyRef`), and
/// whether the handler is installed.
struct Registry {
    held: Vec<(u32, usize)>,
    handler: bool,
}

static REGISTRY: Mutex<Registry> = Mutex::new(Registry {
    held: Vec::new(),
    handler: false,
});

fn lock() -> MutexGuard<'static, Registry> {
    REGISTRY.lock().unwrap_or_else(|e| e.into_inner())
}

pub(crate) fn supported() -> bool {
    true
}

/// Run `f` on the main thread: now if this is it, else from the main queue.
fn on_main(f: impl FnOnce(MainThreadMarker) + Send + 'static) {
    match MainThreadMarker::new() {
        Some(mtm) => f(mtm),
        None => dispatch2::DispatchQueue::main().exec_async(move || {
            if let Some(mtm) = MainThreadMarker::new() {
                f(mtm);
            }
        }),
    }
}

pub(crate) fn register(
    id: HotkeyId,
    hotkey: Hotkey,
    _description: String,
    done: Completer<Result<(), HotkeyError>>,
) {
    let Some(key) = key_code(hotkey.key) else {
        done.complete(Ok(Err(HotkeyError::Invalid)));
        return;
    };
    on_main(move |_| done.complete(Ok(register_on_main(id, key, modifiers(&hotkey)))));
}

fn register_on_main(id: HotkeyId, key: u32, modifiers: u32) -> Result<(), HotkeyError> {
    let mut registry = lock();
    // SAFETY: on the main thread, as Carbon's event calls need; the target
    // is the application's, which lives for the process, and the handler a
    // function of the same.
    unsafe {
        let target = GetApplicationEventTarget();
        if !registry.handler {
            let pressed = EventTypeSpec {
                class: KEYBOARD,
                kind: HOT_KEY_PRESSED,
            };
            let status = InstallEventHandler(
                target,
                pressed_hot_key,
                1,
                &pressed,
                ptr::null_mut(),
                ptr::null_mut(),
            );
            if status != 0 {
                return Err(HotkeyError::Failed(format!(
                    "InstallEventHandler failed ({status})"
                )));
            }
            registry.handler = true;
        }
        let mut hot_key = ptr::null_mut();
        let carbon_id = EventHotKeyID {
            signature: SIGNATURE,
            id: id.0,
        };
        match RegisterEventHotKey(key, modifiers, carbon_id, target, EXCLUSIVE, &mut hot_key) {
            0 => {
                registry.held.push((id.0, hot_key as usize));
                Ok(())
            }
            HOT_KEY_EXISTS => Err(HotkeyError::Taken),
            HOT_KEY_INVALID => Err(HotkeyError::Invalid),
            status => Err(HotkeyError::Failed(format!(
                "RegisterEventHotKey failed ({status})"
            ))),
        }
    }
}

pub(crate) fn unregister(id: HotkeyId) {
    on_main(move |_| {
        let mut registry = lock();
        if let Some(i) = registry.held.iter().position(|held| held.0 == id.0) {
            let (_, hot_key) = registry.held.remove(i);
            // SAFETY: a hot key this module registered and has not let go,
            // on the main thread.
            unsafe { UnregisterEventHotKey(hot_key as *mut c_void) };
        }
    });
}

/// The handler of the application's hot-key presses.
///
/// # Safety
/// Called by Carbon with a live hot-key event.
unsafe extern "C" fn pressed_hot_key(
    _call: *mut c_void,
    event: *mut c_void,
    _data: *mut c_void,
) -> OSStatus {
    let mut pressed = EventHotKeyID {
        signature: 0,
        id: 0,
    };
    // SAFETY: `event` is live for the call; the parameter is written into
    // `pressed`, which is the size given.
    let status = unsafe {
        GetEventParameter(
            event,
            DIRECT_OBJECT,
            HOT_KEY_ID,
            ptr::null_mut(),
            size_of::<EventHotKeyID>(),
            ptr::null_mut(),
            (&raw mut pressed).cast(),
        )
    };
    if status == 0
        && pressed.signature == SIGNATURE
        && lock().held.iter().any(|held| held.0 == pressed.id)
    {
        SYSTEM.deliver(HotkeyId(pressed.id));
    }
    0
}

fn modifiers(hotkey: &Hotkey) -> u32 {
    let m = hotkey.modifiers;
    [
        (m.logo, CMD),
        (m.shift, SHIFT),
        (m.alt, OPTION),
        (m.control, CONTROL),
    ]
    .into_iter()
    .filter(|(held, _)| *held)
    .fold(0, |bits, (_, bit)| bits | bit)
}

/// The virtual key code of `key`, where an ANSI keyboard has it.
fn key_code(key: Key) -> Option<u32> {
    Some(match key {
        Key::Char(c) => {
            const LETTERS: [u32; 26] = [
                0x00, 0x0B, 0x08, 0x02, 0x0E, 0x03, 0x05, 0x04, 0x22, 0x26, 0x28, 0x25, 0x2E, 0x2D,
                0x1F, 0x23, 0x0C, 0x0F, 0x01, 0x11, 0x20, 0x09, 0x0D, 0x07, 0x10, 0x06,
            ];
            const DIGITS: [u32; 10] = [0x1D, 0x12, 0x13, 0x14, 0x15, 0x17, 0x16, 0x1A, 0x1C, 0x19];
            match c {
                'a'..='z' => LETTERS[c as usize - 'a' as usize],
                '0'..='9' => DIGITS[c as usize - '0' as usize],
                '`' => 0x32,
                '-' => 0x1B,
                '=' => 0x18,
                '[' => 0x21,
                ']' => 0x1E,
                '\\' => 0x2A,
                ';' => 0x29,
                '\'' => 0x27,
                ',' => 0x2B,
                '.' => 0x2F,
                '/' => 0x2C,
                _ => return None,
            }
        }
        Key::F(n) => {
            const F: [u32; 20] = [
                0x7A, 0x78, 0x63, 0x76, 0x60, 0x61, 0x62, 0x64, 0x65, 0x6D, 0x67, 0x6F, 0x69, 0x6B,
                0x71, 0x6A, 0x40, 0x4F, 0x50, 0x5A,
            ];
            *F.get(usize::from(n).checked_sub(1)?)?
        }
        Key::Enter => 0x24,
        Key::Escape => 0x35,
        Key::Tab => 0x30,
        Key::Backspace => 0x33,
        Key::Delete => 0x75,
        Key::Insert => 0x72,
        Key::Space => 0x31,
        Key::Up => 0x7E,
        Key::Down => 0x7D,
        Key::Left => 0x7B,
        Key::Right => 0x7C,
        Key::Home => 0x73,
        Key::End => 0x77,
        Key::PageUp => 0x74,
        Key::PageDown => 0x79,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_are_where_an_ansi_keyboard_has_them() {
        assert_eq!(key_code(Key::Char('k')), Some(0x28));
        assert_eq!(key_code(Key::Char('5')), Some(0x17));
        assert_eq!(key_code(Key::F(12)), Some(0x6F));
        assert_eq!(key_code(Key::F(21)), None);
        let hotkey = Hotkey::new(Key::Space).logo().shift();
        assert_eq!(modifiers(&hotkey), CMD | SHIFT);
    }
}
