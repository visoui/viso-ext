//! Windows: `RegisterHotKey` on a thread of the crate's own, which owns the
//! hot keys and reads their `WM_HOTKEY` messages from its queue. Requests
//! reach it as thread messages; one another program holds is refused with
//! `ERROR_HOTKEY_ALREADY_REGISTERED`.

use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Mutex, MutexGuard, OnceLock};

use viso_common::Completer;
use windows::Win32::Foundation::{ERROR_HOTKEY_ALREADY_REGISTERED, GetLastError, LPARAM, WPARAM};
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    HOT_KEY_MODIFIERS, MOD_ALT, MOD_CONTROL, MOD_NOREPEAT, MOD_SHIFT, MOD_WIN, RegisterHotKey,
    UnregisterHotKey, VkKeyScanW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    DispatchMessageW, GetMessageW, MSG, PM_NOREMOVE, PeekMessageW, PostThreadMessageW,
    TranslateMessage, WM_APP, WM_HOTKEY, WM_USER,
};

use crate::feed::SYSTEM;
use crate::{Hotkey, HotkeyError, HotkeyId, Key};

/// What the hot-key thread is asked to do.
enum Request {
    Register {
        id: HotkeyId,
        modifiers: HOT_KEY_MODIFIERS,
        key: u32,
        done: Completer<Result<(), HotkeyError>>,
    },
    Unregister(HotkeyId),
}

/// The message telling the thread a request is waiting.
const REQUEST: u32 = WM_APP + 1;

struct Thread {
    id: u32,
    requests: Sender<Request>,
}

static THREAD: OnceLock<Option<Mutex<Thread>>> = OnceLock::new();

fn thread() -> Option<MutexGuard<'static, Thread>> {
    THREAD
        .get_or_init(start)
        .as_ref()
        .map(|t| t.lock().unwrap_or_else(|e| e.into_inner()))
}

/// Start the hot-key thread, once its queue exists.
fn start() -> Option<Mutex<Thread>> {
    let (requests, inbox) = mpsc::channel();
    let (ready, started) = mpsc::channel();
    std::thread::Builder::new()
        .name("viso-hotkey".into())
        .spawn(move || run(inbox, ready))
        .ok()?;
    let id = started.recv().ok()?;
    Some(Mutex::new(Thread { id, requests }))
}

fn run(inbox: Receiver<Request>, ready: Sender<u32>) {
    let mut msg = MSG::default();
    // SAFETY: a peek makes the thread's message queue, so thread messages
    // posted from now on reach it; `msg` is written only.
    unsafe {
        let _ = PeekMessageW(&mut msg, None, WM_USER, WM_USER, PM_NOREMOVE);
    }
    // SAFETY: no preconditions.
    let _ = ready.send(unsafe { GetCurrentThreadId() });
    // SAFETY: the message loop of this thread, `msg` written by each call.
    while unsafe { GetMessageW(&mut msg, None, 0, 0) }.as_bool() {
        match msg.message {
            WM_HOTKEY => SYSTEM.deliver(HotkeyId(msg.wParam.0 as u32)),
            REQUEST => {
                while let Ok(request) = inbox.try_recv() {
                    serve(request);
                }
            }
            _ => {
                // SAFETY: `msg` is the message just read.
                unsafe {
                    let _ = TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
            }
        }
    }
}

fn serve(request: Request) {
    match request {
        Request::Register {
            id,
            modifiers,
            key,
            done,
        } => {
            // SAFETY: hot keys of this thread, which reads their messages.
            let taken = unsafe { RegisterHotKey(None, id.0 as i32, modifiers | MOD_NOREPEAT, key) };
            done.complete(Ok(match taken {
                Ok(()) => Ok(()),
                // SAFETY: no preconditions.
                Err(_) if unsafe { GetLastError() } == ERROR_HOTKEY_ALREADY_REGISTERED => {
                    Err(HotkeyError::Taken)
                }
                Err(error) => Err(HotkeyError::Failed(error.to_string())),
            }));
        }
        Request::Unregister(id) => {
            // SAFETY: as above; one not registered fails harmlessly.
            let _ = unsafe { UnregisterHotKey(None, id.0 as i32) };
        }
    }
}

fn send(request: Request) {
    let Some(thread) = thread() else {
        if let Request::Register { done, .. } = request {
            done.complete(Ok(Err(HotkeyError::Failed(
                "the hotkey thread did not start".into(),
            ))));
        }
        return;
    };
    if thread.requests.send(request).is_ok() {
        // SAFETY: a message to the crate's thread, which has a queue.
        let _ = unsafe { PostThreadMessageW(thread.id, REQUEST, WPARAM(0), LPARAM(0)) };
    }
}

pub(crate) fn supported() -> bool {
    true
}

pub(crate) fn register(
    id: HotkeyId,
    hotkey: Hotkey,
    _description: String,
    done: Completer<Result<(), HotkeyError>>,
) {
    let Some(key) = virtual_key(hotkey.key) else {
        done.complete(Ok(Err(HotkeyError::Invalid)));
        return;
    };
    let m = hotkey.modifiers;
    let modifiers = [
        (m.alt, MOD_ALT),
        (m.control, MOD_CONTROL),
        (m.shift, MOD_SHIFT),
        (m.logo, MOD_WIN),
    ]
    .into_iter()
    .filter(|(held, _)| *held)
    .fold(HOT_KEY_MODIFIERS(0), |bits, (_, bit)| bits | bit);
    send(Request::Register {
        id,
        modifiers,
        key,
        done,
    });
}

pub(crate) fn unregister(id: HotkeyId) {
    send(Request::Unregister(id));
}

/// The virtual key of `key`; a symbol's is the current layout's key that
/// types it.
fn virtual_key(key: Key) -> Option<u32> {
    Some(match key {
        Key::Char(c @ ('a'..='z' | '0'..='9')) => u32::from(c.to_ascii_uppercase()),
        Key::Char(c) => {
            // SAFETY: no preconditions.
            let scan = unsafe { VkKeyScanW(c as u16) };
            if scan == -1 {
                return None;
            }
            u32::from(scan as u16 & 0xFF)
        }
        Key::F(n @ 1..=24) => 0x6F + u32::from(n),
        Key::F(_) => return None,
        Key::Enter => 0x0D,
        Key::Escape => 0x1B,
        Key::Tab => 0x09,
        Key::Backspace => 0x08,
        Key::Delete => 0x2E,
        Key::Insert => 0x2D,
        Key::Space => 0x20,
        Key::Up => 0x26,
        Key::Down => 0x28,
        Key::Left => 0x25,
        Key::Right => 0x27,
        Key::Home => 0x24,
        Key::End => 0x23,
        Key::PageUp => 0x21,
        Key::PageDown => 0x22,
    })
}
