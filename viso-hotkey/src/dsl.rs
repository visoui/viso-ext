//! `viso::hotkey` for `.vs` views (the `dsl` feature): register global
//! hotkeys written as `KeyChord`s and hear their presses, with no Rust of
//! the app's own.
//!
//! ```vs
//! import viso::hotkey::{HotkeyPress, register, next_press}
//!
//! export component Launcher {
//!     state search: I64 = 0
//!     state shown = false
//!
//!     task bind() -> Result<I64, String> {
//!         await register(KeyChord { key: Key::space, primary: true, shift: true }, "Show the launcher")
//!     }
//!
//!     // The press after the one numbered `seen`, once it comes.
//!     task follow(seen: I64) -> HotkeyPress {
//!         await next_press(seen)
//!     }
//!
//!     action watch(seen: I64) {
//!         start follow(seen) as following {
//!             success (p) {
//!                 if p.id == search { shown = !shown }
//!                 watch(p.number)
//!             }
//!         }
//!     }
//!
//!     effect begin {
//!         transaction {
//!             watch(0)
//!             start bind() as binding {
//!                 success (id) { search = id }
//!                 // "taken", "invalid", "declined", "unsupported", or why it failed.
//!                 error (why) { search = 0 }
//!             }
//!         }
//!     }
//!
//!     view {
//!         Text(if shown { "Searching" } else { "Press ⇧⌘Space" })
//!     }
//! }
//! ```
//!
//! The library holds one [`Hotkeys`] for the process, made on first use,
//! and one stream of its presses, numbered from 1 as they come; the newest
//! 32 are kept, so each view reads every press from where it last saw.
//! [`use_hotkeys`] puts another in its place, a [`Hotkeys::mock`] in a
//! test.

use std::cell::RefCell;
use std::collections::VecDeque;
use std::future::{Future, poll_fn};
use std::pin::pin;
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll, Wake, Waker};

use viso::native::{KeyChord, NativeData, NativeLibrary, native};

use crate::{Hotkey, HotkeyError, HotkeyId, Hotkeys, Presses};

/// The library `.vs` imports as `viso::hotkey`.
pub static NATIVES: &[&NativeLibrary] = &[&HOTKEY];

static HOTKEY: NativeLibrary = NativeLibrary {
    path: "viso::hotkey",
    version: 1,
    functions: &[
        // Register `chord`, whatever program has the keyboard: its id, or
        // why not: "taken", "invalid", "declined", "unsupported", or the
        // OS's reason. `description` says what it does, which a desktop
        // that asks the user to bind it shows.
        native!(task "register" async |_cx, chord: KeyChord, description: String| -> Result<i64, String> {
            let registering = Hotkey::try_from(chord)
                .map(|hotkey| with(|inbox| inbox.hotkeys.register(hotkey, &description)));
            Ok(async move {
                Ok(match registering {
                    Ok(registering) => registering.await.map(|id| i64::from(id.get())).map_err(|e| reason(&e)),
                    Err(e) => Err(reason(&e)),
                })
            })
        }),
        // Let go of hotkey `id`.
        native!(action "unregister" |_cx, id: i64| -> () {
            if let Ok(id) = u32::try_from(id) {
                with(|inbox| inbox.hotkeys.unregister(HotkeyId(id)));
            }
            Ok(())
        }),
        // The first press numbered past `seen`, once there is one.
        native!(task "next_press" async |_cx, seen: i64| -> HotkeyPress {
            Ok(poll_fn(move |cx| with(|inbox| inbox.poll_after(seen, cx)).map(Ok)))
        }),
        // How the platform writes `chord`: `⇧⌘K` on Apple systems,
        // `Ctrl+Shift+K` elsewhere; empty for one that is no hotkey.
        native!(fn "text" |_cx, chord: KeyChord| -> String {
            Ok(Hotkey::try_from(chord).map(|h| h.to_string()).unwrap_or_default())
        })
        .pure(),
        // Whether hotkeys can be registered here.
        native!(fn "supported" |_cx| -> bool {
            Ok(with(|inbox| inbox.hotkeys.is_supported()))
        }),
    ],
    types: &[HotkeyPress::TYPE],
    traits: &[],
    derives: &[],
    widgets: &[],
    session: None,
};

/// A press of a registered hotkey, numbered from 1 in the order they came.
#[derive(Debug, Clone, PartialEq, Default, NativeData)]
#[native(path = "viso::hotkey::HotkeyPress")]
pub struct HotkeyPress {
    pub number: i64,
    /// The id `register` answered.
    pub id: i64,
}

/// What a view hears of why a hotkey was not registered.
fn reason(error: &HotkeyError) -> String {
    match error {
        HotkeyError::Taken => "taken".into(),
        HotkeyError::Invalid => "invalid".into(),
        HotkeyError::Declined => "declined".into(),
        HotkeyError::Unsupported => "unsupported".into(),
        other => other.to_string(),
    }
}

/// Have the library register and hear through `hotkeys` from now on, its
/// presses numbered from 1 again: a [`Hotkeys::mock`] in a test.
pub fn use_hotkeys(hotkeys: Hotkeys) {
    INBOX.with(|inbox| *inbox.borrow_mut() = Some(Inbox::new(hotkeys)));
}

/// How many presses are kept for views to read.
const KEPT: usize = 32;

thread_local! {
    /// The library's hotkeys and the presses they have had: views run on
    /// the UI thread.
    static INBOX: RefCell<Option<Inbox>> = const { RefCell::new(None) };
}

fn with<T>(f: impl FnOnce(&mut Inbox) -> T) -> T {
    INBOX.with(|inbox| {
        f(inbox
            .borrow_mut()
            .get_or_insert_with(|| Inbox::new(Hotkeys::new())))
    })
}

struct Inbox {
    hotkeys: Hotkeys,
    presses: Presses,
    /// The newest [`KEPT`] presses, oldest first.
    kept: VecDeque<HotkeyPress>,
    /// The number of the last press taken.
    count: i64,
    /// Wakes every view waiting when the stream has a press.
    waiting: Arc<Waiting>,
}

impl Inbox {
    fn new(hotkeys: Hotkeys) -> Inbox {
        Inbox {
            presses: hotkeys.presses(),
            hotkeys,
            kept: VecDeque::new(),
            count: 0,
            waiting: Arc::default(),
        }
    }

    /// The first press numbered past `seen`, taking what the stream has;
    /// else `cx` is woken when it has more.
    fn poll_after(&mut self, seen: i64, cx: &mut Context<'_>) -> Poll<HotkeyPress> {
        loop {
            if let Some(press) = self.kept.iter().find(|p| p.number > seen) {
                return Poll::Ready(press.clone());
            }
            self.waiting.add(cx.waker());
            let waker = Waker::from(self.waiting.clone());
            let polled = {
                let next = pin!(self.presses.next());
                next.poll(&mut Context::from_waker(&waker))
            };
            match polled {
                Poll::Ready(id) => self.take(id),
                Poll::Pending => return Poll::Pending,
            }
        }
    }

    fn take(&mut self, id: HotkeyId) {
        self.count += 1;
        if self.kept.len() == KEPT {
            self.kept.pop_front();
        }
        self.kept.push_back(HotkeyPress {
            number: self.count,
            id: i64::from(id.get()),
        });
    }
}

/// The wakers of the views waiting for a press.
#[derive(Default)]
struct Waiting(Mutex<Vec<Waker>>);

impl Waiting {
    fn add(&self, waker: &Waker) {
        let mut wakers = self.0.lock().unwrap_or_else(|e| e.into_inner());
        if !wakers.iter().any(|w| w.will_wake(waker)) {
            wakers.push(waker.clone());
        }
    }
}

impl Wake for Waiting {
    fn wake(self: Arc<Self>) {
        let wakers = std::mem::take(&mut *self.0.lock().unwrap_or_else(|e| e.into_inner()));
        for waker in wakers {
            waker.wake();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Key, Mock};

    #[test]
    fn schema() {
        viso::native::check(NATIVES, "natives.json");
    }

    #[test]
    fn each_waiting_view_reads_every_press_past_what_it_saw() {
        let mock = Mock::new();
        use_hotkeys(Hotkeys::mock(&mock));
        let woken = Arc::new(Waiting::default());
        let waker = Waker::from(woken.clone());
        let mut cx = Context::from_waker(&waker);
        let hotkey = Hotkey::primary(Key::Char('k'));
        let id = with(|inbox| inbox.hotkeys.register(hotkey, "Search").try_take())
            .unwrap()
            .unwrap();
        assert!(with(|inbox| inbox.poll_after(0, &mut cx)).is_pending());
        assert!(mock.press(hotkey) && mock.press(hotkey));
        let first = match with(|inbox| inbox.poll_after(0, &mut cx)) {
            Poll::Ready(p) => p,
            Poll::Pending => panic!("the first press is there"),
        };
        assert_eq!((first.number, first.id), (1, i64::from(id.get())));
        assert!(
            matches!(with(|inbox| inbox.poll_after(1, &mut cx)), Poll::Ready(ref p) if p.number == 2)
        );
        assert!(with(|inbox| inbox.poll_after(2, &mut cx)).is_pending());
    }
}
