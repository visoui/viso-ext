//! The audio focus: asked for as the first stream opens, as the app's
//! [`Session`] holds it — for good while it plays, for a while for a call,
//! letting others play lower for a prompt, not at all for ambient sound —
//! and abandoned as the last one closes. Taken away, every stream is held:
//! for a while, until it is given back; for good, until the app plays
//! again. A call also puts the device in its communication mode, on a
//! headset where one is in, else the speaker.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, Weak};

use jni_sys::{JNIEnv, jclass, jint, jlong};

use super::aaudio::Shared;
use crate::session::{SessionEvent, tell};
use crate::{Error, Result, Session};

/// The focus as asked for and told of.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Focus {
    /// Not asked for: no stream is open, the session needs none, or there
    /// is no app to ask through.
    None,
    Held,
    /// Taken for a while, or not given yet: given back on its own.
    Waiting,
    /// Taken for good, or refused: asked for again as the app plays.
    Lost,
}

struct State {
    focus: Focus,
    /// What the focus's changes are told under: a new key for each request
    /// after one abandoned, so a change still on its way is not taken for
    /// the new one's.
    key: i64,
    streams: Vec<Weak<Shared>>,
}

static STATE: Mutex<State> = Mutex::new(State {
    focus: Focus::None,
    key: 1,
    streams: Vec::new(),
});

/// Whether the focus's loss holds the streams: read as a stream starts,
/// with its lock held, so apart from `STATE`.
static HELD: AtomicBool = AtomicBool::new(false);

// `AudioAttributes` usages and content types.
const USAGE_MEDIA: i32 = 1;
const USAGE_VOICE_COMMUNICATION: i32 = 2;
const USAGE_ASSISTANCE_NAVIGATION_GUIDANCE: i32 = 12;
const USAGE_GAME: i32 = 14;
const CONTENT_TYPE_SPEECH: i32 = 1;
const CONTENT_TYPE_MUSIC: i32 = 2;
const CONTENT_TYPE_SONIFICATION: i32 = 4;

// `AudioManager` focus gains, changes and request results.
const GAIN: i32 = 1;
const GAIN_TRANSIENT: i32 = 2;
const GAIN_TRANSIENT_MAY_DUCK: i32 = 3;
const LOSS: i32 = -1;
const LOSS_TRANSIENT: i32 = -2;
const REQUEST_GRANTED: i32 = 1;
const REQUEST_DELAYED: i32 = 2;

fn state() -> MutexGuard<'static, State> {
    STATE.lock().unwrap_or_else(|e| e.into_inner())
}

/// Whether the focus's loss holds the streams.
pub(crate) fn held() -> bool {
    HELD.load(Ordering::Acquire)
}

/// The usage and content type an output plays as in `session`.
pub(crate) fn attributes(session: Session) -> (i32, i32) {
    match session {
        Session::Ambient => (USAGE_GAME, CONTENT_TYPE_SONIFICATION),
        Session::Playback => (USAGE_MEDIA, CONTENT_TYPE_MUSIC),
        Session::Prompt => (USAGE_ASSISTANCE_NAVIGATION_GUIDANCE, CONTENT_TYPE_SPEECH),
        Session::Call => (USAGE_VOICE_COMMUNICATION, CONTENT_TYPE_SPEECH),
    }
}

/// How `session` holds the focus, where it asks for it.
fn gain(session: Session) -> Option<i32> {
    match session {
        Session::Ambient => None,
        Session::Playback => Some(GAIN),
        Session::Prompt => Some(GAIN_TRANSIENT_MAY_DUCK),
        Session::Call => Some(GAIN_TRANSIENT),
    }
}

fn live(state: &State) -> Vec<Arc<Shared>> {
    state.streams.iter().filter_map(Weak::upgrade).collect()
}

/// The focus is not had: every stream stops, once.
fn hold(state: &mut State, focus: Focus) {
    state.focus = focus;
    if !HELD.swap(true, Ordering::AcqRel) {
        for shared in live(state) {
            shared.hold();
        }
        tell(SessionEvent::Interrupted);
    }
}

/// The focus is had, or not needed: the streams the app has not paused
/// start again.
fn release(state: &mut State, focus: Focus) {
    state.focus = focus;
    if HELD.swap(false, Ordering::AcqRel) {
        for shared in live(state) {
            shared.release();
        }
        tell(SessionEvent::Resumed);
    }
}

/// Gives the focus up, its changes from now on not told.
fn abandon(state: &mut State) {
    if state.focus != Focus::None {
        super::abandon_focus();
        state.key += 1;
    }
}

/// Asks for the focus as `session` holds it.
fn ask(state: &mut State, session: Session) {
    let Some(gain) = gain(session) else {
        abandon(state);
        return release(state, Focus::None);
    };
    let (usage, content) = attributes(session);
    let call = session == Session::Call;
    match super::request_focus(usage, content, gain, call, state.key) {
        Some(REQUEST_GRANTED) => release(state, Focus::Held),
        Some(REQUEST_DELAYED) => hold(state, Focus::Waiting),
        Some(_) => hold(state, Focus::Lost),
        None => release(state, Focus::None),
    }
}

/// Takes in a stream about to open, asking for the focus first where it
/// is not had or coming, so the stream opens held while it is not.
pub(crate) fn opened(shared: &Arc<Shared>) {
    let mut state = state();
    state.streams.retain(|other| other.strong_count() > 0);
    state.streams.push(Arc::downgrade(shared));
    if matches!(state.focus, Focus::None | Focus::Lost) {
        ask(&mut state, crate::session());
    }
}

/// Lets go of a closed stream; after the last, of the focus.
pub(crate) fn closed(shared: &Arc<Shared>) {
    let mut state = state();
    let gone = Arc::downgrade(shared);
    state
        .streams
        .retain(|other| !other.ptr_eq(&gone) && other.strong_count() > 0);
    if state.streams.is_empty() {
        abandon(&mut state);
        state.focus = Focus::None;
        HELD.store(false, Ordering::Release);
    }
}

/// Opens the streams again as the new session tags them, and asks for the
/// focus as it holds it.
pub(crate) fn apply_session(session: Session) -> Result<()> {
    let mut state = state();
    let streams = live(&state);
    if streams.is_empty() {
        return Ok(());
    }
    for shared in streams {
        shared.retag();
    }
    ask(&mut state, session);
    Ok(())
}

pub(crate) fn resume_session() -> Result<()> {
    let mut state = state();
    if state.streams.is_empty() || !held() {
        return Ok(());
    }
    ask(&mut state, crate::session());
    if held() {
        return Err(Error::Interrupted);
    }
    Ok(())
}

/// `VisoAudio.nativeFocus`: the focus asked for under `key` changed.
pub(crate) extern "system" fn native_focus(
    _env: *mut JNIEnv,
    _class: jclass,
    key: jlong,
    change: jint,
) {
    let mut state = state();
    if key != state.key || state.focus == Focus::None {
        return;
    }
    match change {
        LOSS => hold(&mut state, Focus::Lost),
        LOSS_TRANSIENT => hold(&mut state, Focus::Waiting),
        GAIN | GAIN_TRANSIENT | GAIN_TRANSIENT_MAY_DUCK => release(&mut state, Focus::Held),
        // Asked to play lower under another's prompt: it plays on.
        _ => {}
    }
}
