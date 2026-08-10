//! What the app's sound is to the platform, which decides how it mixes
//! with other apps', what silences it, and what takes it away: a call, an
//! alarm, another app's music. The crate owns the platform's session — the
//! audio session's category on iOS, audio focus on Android — set up as the
//! first stream opens and given up as the last one closes.

use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::mpsc::{self, Sender};
use std::sync::{Mutex, OnceLock};

use crate::{Result, Subscription};

/// What the app's sound is, for the platform to treat it so.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Session {
    /// Sound that goes with what the app shows — a game's, an interface's:
    /// it mixes with what other apps play, takes nothing from them, and on
    /// iOS is silenced by the ringer switch and stopped by a call.
    #[default]
    Ambient,
    /// Sound the app is for — music, a podcast, a film: it plays through
    /// the ringer switch, and other apps' sound stops for it as theirs
    /// stops it.
    Playback,
    /// Short spoken sound over what other apps play, which is lowered —
    /// spoken audio paused on iOS — while a stream is open: directions, an
    /// assistant's answer. A stream opened for each prompt and let go after
    /// gives the others back their sound.
    Prompt,
    /// Two-way talk: the input and outputs are tuned for voice, with the
    /// platform's echo cancellation, played on the speaker unless a
    /// headset is in. The app declares the microphone
    /// (`[package.permissions] microphone`), which on Android also lets it
    /// put the device in its call mode.
    Call,
}

static SESSION: AtomicU8 = AtomicU8::new(0);

impl Session {
    const ALL: [Session; 4] = [
        Session::Ambient,
        Session::Playback,
        Session::Prompt,
        Session::Call,
    ];
}

/// Tells the platform what the app's sound is. Streams open take it up at
/// once on iOS and Android; elsewhere, as the role streams are tagged with,
/// those opened after.
pub fn set_session(session: Session) -> Result<()> {
    let was = SESSION.swap(session as u8, Ordering::Relaxed);
    if was == session as u8 {
        return Ok(());
    }
    crate::imp::apply_session(session)
}

/// What the app's sound was last said to be.
pub fn session() -> Session {
    Session::ALL[usize::from(SESSION.load(Ordering::Relaxed)) % Session::ALL.len()]
}

/// What happens to the app's sound.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SessionEvent {
    /// Something took it — a call, an alarm, another app's playback: every
    /// stream is held, silent, without the app pausing it.
    Interrupted,
    /// It was given back: the streams the app has not paused play again.
    Resumed,
}

/// Asks for the sound back after [`SessionEvent::Interrupted`], as the
/// user asks to play: an interruption the platform ends without giving it
/// back — the user played music elsewhere — leaves the streams held until
/// then. Opening a stream asks too, and one opened while refused waits
/// held. An error while the platform keeps it, as during a call.
pub fn resume_session() -> Result<()> {
    crate::imp::resume_session()
}

type Watcher = Box<dyn FnMut(SessionEvent) + Send>;

/// The watchers by key. They are taken out while called, so one may watch
/// or stop watching from within; those stopped meanwhile are noted.
struct Watchers {
    next: u64,
    all: Vec<(u64, Watcher)>,
    calling: bool,
    stopped: Vec<u64>,
}

static WATCHERS: Mutex<Watchers> = Mutex::new(Watchers {
    next: 0,
    all: Vec::new(),
    calling: false,
    stopped: Vec::new(),
});

/// Calls `on_event` on a background thread with what happens to the app's
/// sound. Dropping the [`Subscription`] stops the watch.
pub fn watch_session(on_event: impl FnMut(SessionEvent) + Send + 'static) -> Result<Subscription> {
    let mut watchers = WATCHERS.lock().unwrap_or_else(|e| e.into_inner());
    let key = watchers.next;
    watchers.next += 1;
    watchers.all.push((key, Box::new(on_event)));
    Ok(Subscription::new(move || {
        let mut watchers = WATCHERS.lock().unwrap_or_else(|e| e.into_inner());
        let before = watchers.all.len();
        watchers.all.retain(|(k, _)| *k != key);
        if watchers.all.len() == before && watchers.calling {
            watchers.stopped.push(key);
        }
    }))
}

/// Tells the watchers of `event`, on the thread they are called on, so
/// the platform's thread that saw it never waits on them.
#[cfg_attr(not(any(target_os = "ios", target_os = "android")), allow(dead_code))]
pub(crate) fn tell(event: SessionEvent) {
    static TELLER: OnceLock<Option<Mutex<Sender<SessionEvent>>>> = OnceLock::new();
    let teller = TELLER.get_or_init(|| {
        let (sender, events) = mpsc::channel::<SessionEvent>();
        std::thread::Builder::new()
            .name("viso-audio session".into())
            .spawn(move || {
                let lock = || WATCHERS.lock().unwrap_or_else(|e| e.into_inner());
                for event in events {
                    let mut called = {
                        let mut watchers = lock();
                        watchers.calling = true;
                        std::mem::take(&mut watchers.all)
                    };
                    for (_, watcher) in &mut called {
                        watcher(event);
                    }
                    let mut watchers = lock();
                    let stopped = std::mem::take(&mut watchers.stopped);
                    called.retain(|(k, _)| !stopped.contains(k));
                    called.append(&mut watchers.all);
                    watchers.all = called;
                    watchers.calling = false;
                }
            })
            .ok()
            .map(|_| Mutex::new(sender))
    });
    if let Some(sender) = teller {
        let _ = sender.lock().unwrap_or_else(|e| e.into_inner()).send(event);
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;

    #[test]
    fn a_session_is_kept_and_told_of() {
        let (sender, told) = mpsc::channel();
        let watch = watch_session(move |event| {
            let _ = sender.send(event);
        })
        .unwrap();
        tell(SessionEvent::Interrupted);
        tell(SessionEvent::Resumed);
        let wait = std::time::Duration::from_secs(5);
        assert_eq!(told.recv_timeout(wait), Ok(SessionEvent::Interrupted));
        assert_eq!(told.recv_timeout(wait), Ok(SessionEvent::Resumed));
        drop(watch);
        // One that stops its own watch from within is called once.
        let (sender, once) = mpsc::channel();
        let own: Arc<Mutex<Option<Subscription>>> = Arc::default();
        let inner = own.clone();
        *own.lock().unwrap() = Some(
            watch_session(move |event| {
                let _ = sender.send(event);
                inner.lock().unwrap().take();
            })
            .unwrap(),
        );
        tell(SessionEvent::Interrupted);
        tell(SessionEvent::Resumed);
        assert_eq!(once.recv_timeout(wait), Ok(SessionEvent::Interrupted));
        let quiet = std::time::Duration::from_millis(200);
        assert!(once.recv_timeout(quiet).is_err());
        assert!(told.try_recv().is_err(), "a dropped watch is not called");
        for session in Session::ALL {
            SESSION.store(session as u8, Ordering::Relaxed);
            assert_eq!(super::session(), session);
        }
        SESSION.store(0, Ordering::Relaxed);
    }
}
