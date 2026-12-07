//! iOS: the audio session's route. Its outputs are what plays now, its
//! inputs what can capture; RemoteIO follows the route as it changes.
//!
//! The session's category follows the app's [`Session`] and how far the
//! open streams need it: playback for outputs, play-and-record once an
//! input opens (voice chat when echo is cancelled or in a call, which turns
//! on the system's echo cancellation). It is activated as the first stream
//! opens, never set back down while one is open, so a recording app's
//! playback keeps its route, and deactivated as the last one closes, which
//! lets other apps' sound go on. Asking for a microphone only when one is
//! opened keeps a playback-only app from prompting for it.
//!
//! An interruption — a call, an alarm, another app's playback — stops
//! every stream's unit; they start again as it ends, where the system says
//! to resume, or as the app asks.
//!
//! The session may be handed to the system's call integration, which
//! activates it as a call's sound starts and deactivates it as the call
//! ends. While it is handed the session is set up for the call, never
//! activated or deactivated here, and the streams run only while the
//! system has it active; those still open as it is taken back are held as
//! after an interruption, until the app asks for the sound back.

use std::ptr::NonNull;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, Once, Weak};

use block2::RcBlock;
use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2_avf_audio::{
    AVAudioSession, AVAudioSessionCategoryAmbient, AVAudioSessionCategoryOptions,
    AVAudioSessionCategoryPlayAndRecord, AVAudioSessionCategoryPlayback,
    AVAudioSessionInterruptionNotification, AVAudioSessionInterruptionOptionKey,
    AVAudioSessionInterruptionOptions, AVAudioSessionInterruptionType,
    AVAudioSessionInterruptionTypeKey, AVAudioSessionMediaServicesWereResetNotification,
    AVAudioSessionModeDefault, AVAudioSessionModeVoiceChat, AVAudioSessionModeVoicePrompt,
    AVAudioSessionPortDescription, AVAudioSessionRouteChangeNotification,
    AVAudioSessionSetActiveOptions,
};
use objc2_foundation::{NSError, NSNotification, NSNotificationCenter, NSNumber, NSString};

use super::{AudioUnit, Shared, Target};
use crate::session::{SessionEvent, tell};
use crate::{Config, Device, DeviceId, Direction, Error, Result, Session, Subscription};

/// How far the open streams need the session.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Level {
    None,
    Playback,
    Record,
    VoiceChat,
}

/// The session as the crate set it up, and the streams open on it.
struct State {
    level: Level,
    active: bool,
    streams: Vec<Weak<Shared>>,
    /// Whether the system's call integration activates the session.
    handed: bool,
    /// Whether a call's sound goes to the receiver rather than the speaker
    /// where no headset takes it.
    receiver: bool,
}

static STATE: Mutex<State> = Mutex::new(State {
    level: Level::None,
    active: false,
    streams: Vec::new(),
    handed: false,
    receiver: false,
});

/// Whether an interruption holds the streams: read as a unit starts, with
/// its stream's lock held, so apart from `STATE`.
static INTERRUPTED: AtomicBool = AtomicBool::new(false);

/// Whether the streams wait for the system to activate the session handed
/// to it: `handed` and not `active`, kept apart from `STATE` as above.
static AWAITING: AtomicBool = AtomicBool::new(false);

fn state() -> MutexGuard<'static, State> {
    STATE.lock().unwrap_or_else(|e| e.into_inner())
}

pub(super) fn session() -> Retained<AVAudioSession> {
    // SAFETY: the process's one session.
    unsafe { AVAudioSession::sharedInstance() }
}

pub(super) fn platform(error: Retained<NSError>) -> Error {
    Error::Platform(error.localizedDescription().to_string())
}

/// Notes whether the streams wait for the system's activation.
fn mark(state: &State) {
    AWAITING.store(state.handed && !state.active, Ordering::Release);
}

/// Sets the session's category up for `level` in `session`, a call's
/// sound on the receiver where `receiver`.
fn configure(level: Level, app: Session, receiver: bool) -> Result<()> {
    type Options = AVAudioSessionCategoryOptions;
    let prompt = Options::DuckOthers | Options::InterruptSpokenAudioAndMixWithOthers;
    // SAFETY: the categories and modes are framework constants, each with
    // the options valid in it.
    let result = unsafe {
        let (category, mode, options) = match (level, app) {
            (Level::None, _) => return Ok(()),
            (Level::Playback, Session::Ambient) => (
                AVAudioSessionCategoryAmbient,
                AVAudioSessionModeDefault,
                Options::empty(),
            ),
            (Level::Playback, Session::Playback | Session::Call) => (
                AVAudioSessionCategoryPlayback,
                AVAudioSessionModeDefault,
                Options::empty(),
            ),
            (Level::Playback, Session::Prompt) => (
                AVAudioSessionCategoryPlayback,
                AVAudioSessionModeVoicePrompt,
                prompt,
            ),
            (Level::Record | Level::VoiceChat, _) => (
                AVAudioSessionCategoryPlayAndRecord,
                if level == Level::VoiceChat || app == Session::Call {
                    AVAudioSessionModeVoiceChat
                } else {
                    AVAudioSessionModeDefault
                },
                if receiver {
                    Options::empty()
                } else {
                    Options::DefaultToSpeaker
                } | Options::AllowBluetoothHFP
                    | match app {
                        Session::Ambient => Options::MixWithOthers,
                        Session::Prompt => prompt,
                        Session::Playback | Session::Call => Options::empty(),
                    },
            ),
        };
        let (Some(category), Some(mode)) = (category, mode) else {
            return Err(Error::Unsupported);
        };
        session().setCategory_mode_options_error(category, mode, options)
    };
    result.map_err(platform)
}

/// Sets the session up for the call it is handed for.
fn configure_call(state: &State) -> Result<()> {
    configure(Level::VoiceChat, Session::Call, state.receiver)
}

/// Whether an interruption holds the streams, or the system's activation
/// of the session handed to it.
pub(crate) fn held() -> bool {
    INTERRUPTED.load(Ordering::Acquire) || AWAITING.load(Ordering::Acquire)
}

/// The streams still open.
fn live(state: &State) -> Vec<Arc<Shared>> {
    state.streams.iter().filter_map(Weak::upgrade).collect()
}

/// Starts every stream's unit that is not paused or held, or stops them
/// all.
fn run_all(state: &State, run: bool) {
    for shared in live(state) {
        let mut control = shared.control.lock().unwrap_or_else(|e| e.into_inner());
        if run {
            shared.start(&mut control);
        } else {
            shared.stop(&mut control);
        }
    }
}

/// Takes the session back from an interruption: active again, its streams
/// started. A session handed to the system is left for it to activate,
/// the streams waiting for that.
fn reclaim(state: &mut State) -> Result<()> {
    if !state.handed {
        // SAFETY: activating the process's session.
        unsafe { session().setActive_error(true) }.map_err(|_| Error::Interrupted)?;
        state.active = true;
        mark(state);
    }
    if INTERRUPTED.swap(false, Ordering::AcqRel) {
        run_all(state, true);
        tell(SessionEvent::Resumed);
    }
    Ok(())
}

/// The system took the session: every unit stops.
fn interrupted() {
    let mut state = state();
    state.active = false;
    mark(&state);
    if !INTERRUPTED.swap(true, Ordering::AcqRel) {
        run_all(&state, false);
        tell(SessionEvent::Interrupted);
    }
}

/// The media services restarted: every unit is gone, and the session is
/// set up again as streams open anew, or for the call it is handed for.
fn reset() {
    let mut state = state();
    state.level = Level::None;
    state.active = false;
    mark(&state);
    INTERRUPTED.store(false, Ordering::Release);
    if state.handed {
        let _ = configure_call(&state);
    }
    for shared in live(&state) {
        let mut control = shared.control.lock().unwrap_or_else(|e| e.into_inner());
        shared.stop(&mut control);
        shared.fail(Error::DeviceLost);
    }
}

/// The number under `key` in a notification's details.
fn detail(note: &NSNotification, key: Option<&NSString>) -> Option<usize> {
    let key: &AnyObject = key?.as_ref();
    let number = note
        .userInfo()?
        .objectForKey(key)?
        .downcast::<NSNumber>()
        .ok()?;
    Some(number.unsignedIntegerValue())
}

/// Watches the session's interruptions and resets, from the first stream
/// on, for as long as the process runs.
fn observe() {
    static OBSERVED: Once = Once::new();
    OBSERVED.call_once(|| {
        let interruption = RcBlock::new(|note: NonNull<NSNotification>| {
            // SAFETY: the notification the center hands the block, alive
            // for the call.
            let note = unsafe { note.as_ref() };
            // SAFETY: the keys are framework constants.
            let (kind, options) = unsafe {
                (
                    detail(note, AVAudioSessionInterruptionTypeKey),
                    detail(note, AVAudioSessionInterruptionOptionKey),
                )
            };
            match kind {
                Some(kind) if kind == AVAudioSessionInterruptionType::Began.0 => interrupted(),
                Some(kind) if kind == AVAudioSessionInterruptionType::Ended.0 => {
                    let resume = AVAudioSessionInterruptionOptions::ShouldResume.bits();
                    if options.unwrap_or(0) & resume != 0 {
                        let _ = reclaim(&mut state());
                    }
                }
                _ => {}
            }
        });
        let reset = RcBlock::new(|_note: NonNull<NSNotification>| reset());
        let center = NSNotificationCenter::defaultCenter();
        // SAFETY: the names are framework constants; the blocks are copied
        // by the calls. The center keeps each observer until it is removed,
        // which it never is.
        unsafe {
            for (name, block) in [
                (AVAudioSessionInterruptionNotification, &interruption),
                (AVAudioSessionMediaServicesWereResetNotification, &reset),
            ] {
                let _ = center.addObserverForName_object_queue_usingBlock(name, None, None, block);
            }
        }
    });
}

pub(crate) fn apply_session(app: Session) -> Result<()> {
    let state = state();
    if state.handed {
        return Ok(());
    }
    configure(state.level, app, state.receiver)
}

pub(crate) fn hand_session_to_system(handed: bool) {
    let mut state = state();
    if state.handed == handed {
        return;
    }
    state.handed = handed;
    if handed {
        let _ = configure_call(&state);
    } else {
        let _ = configure(state.level, crate::session(), state.receiver);
        if state.streams.is_empty() {
            if state.active {
                // SAFETY: deactivating the process's session, which no
                // stream uses; other apps are told they may play again.
                let _ = unsafe {
                    session().setActive_withOptions_error(
                        false,
                        AVAudioSessionSetActiveOptions::NotifyOthersOnDeactivation,
                    )
                };
                state.active = false;
            }
        } else if !state.active && !INTERRUPTED.swap(true, Ordering::AcqRel) {
            // The system deactivated the session under the streams still
            // open: held until the app asks for the sound back.
            tell(SessionEvent::Interrupted);
        }
    }
    mark(&state);
}

pub(crate) fn system_session_active(active: bool) {
    let mut state = state();
    state.active = active;
    mark(&state);
    // The system's activation gives the sound back, whether or not an
    // interruption's end was told.
    let resumed = active && INTERRUPTED.swap(false, Ordering::AcqRel);
    if state.handed {
        run_all(&state, active);
    }
    if resumed {
        tell(SessionEvent::Resumed);
    }
}

/// Sends a call's sound to the receiver rather than the speaker where no
/// headset takes it, or not, setting the session up again where it is set
/// up for a call.
pub(super) fn prefer_receiver(receiver: bool) -> Result<()> {
    let mut state = state();
    if state.receiver == receiver {
        return Ok(());
    }
    state.receiver = receiver;
    if state.handed {
        configure_call(&state)
    } else if state.level >= Level::Record {
        configure(state.level, crate::session(), receiver)
    } else {
        Ok(())
    }
}

pub(crate) fn resume_session() -> Result<()> {
    let mut state = state();
    if !held() || state.streams.is_empty() {
        return Ok(());
    }
    reclaim(&mut state)
}

fn port_device(
    port: &AVAudioSessionPortDescription,
    direction: Direction,
    default: bool,
) -> Device {
    let session = session();
    // SAFETY: plain reads of a port description and the session.
    unsafe {
        let channels = port
            .channels()
            .map_or(0, |channels| channels.count())
            .try_into()
            .unwrap_or(u16::MAX);
        Device {
            id: DeviceId(port.UID().to_string()),
            name: port.portName().to_string(),
            direction,
            is_default: default,
            channels: if channels > 0 { channels } else { 1 },
            sample_rate: session.sampleRate() as u32,
        }
    }
}

pub(crate) fn devices() -> Vec<Device> {
    let session = session();
    let mut out = Vec::new();
    // SAFETY: plain reads of the session's route.
    unsafe {
        let route = session.currentRoute();
        for port in route.outputs().iter() {
            out.push(port_device(&port, Direction::Output, true));
        }
        let current: Vec<String> = route.inputs().iter().map(|p| p.UID().to_string()).collect();
        for port in session
            .availableInputs()
            .into_iter()
            .flat_map(|a| a.to_vec())
        {
            let default = current.contains(&port.UID().to_string());
            out.push(port_device(&port, Direction::Input, default));
        }
    }
    out
}

pub(crate) fn watch_devices(on_change: Box<dyn FnMut() + Send>) -> Result<Subscription> {
    let on_change = Mutex::new(on_change);
    let block = RcBlock::new(move |_note: NonNull<NSNotification>| {
        if let Ok(mut on_change) = on_change.lock() {
            on_change();
        }
    });
    // SAFETY: the notification name is a framework constant; the observer
    // token is removed once, when the subscription is dropped, and the block
    // is copied by the call.
    unsafe {
        let center = NSNotificationCenter::defaultCenter();
        let token = center.addObserverForName_object_queue_usingBlock(
            AVAudioSessionRouteChangeNotification,
            None,
            None,
            &block,
        );
        let token = SendToken(token);
        Ok(Subscription::new(move || {
            let token = token;
            NSNotificationCenter::defaultCenter().removeObserver((*token.0).as_ref());
        }))
    }
}

/// An observer token, moved to whichever thread drops the subscription.
struct SendToken(Retained<objc2::runtime::ProtocolObject<dyn objc2_foundation::NSObjectProtocol>>);

// SAFETY: the token is only handed back to the notification center, which
// may be called from any thread.
unsafe impl Send for SendToken {}

/// The input port named `uid`, among those the session can capture from.
fn input_port(uid: &str) -> Option<Retained<AVAudioSessionPortDescription>> {
    // SAFETY: a plain read of the session.
    unsafe {
        session()
            .availableInputs()?
            .iter()
            .find(|port| port.UID().to_string() == uid)
    }
}

/// Sets the session up for the stream, activates it unless interrupted —
/// asking for it back then, the stream held where refused — or handed to
/// the system, which activates it, and prefers its input port and block
/// size.
pub(crate) fn prepare(direction: Direction, config: &Config) -> Result<()> {
    let wanted = match direction {
        Direction::Output => Level::Playback,
        Direction::Input if config.echo_cancellation => Level::VoiceChat,
        Direction::Input => Level::Record,
    };
    {
        let mut state = state();
        if wanted > state.level {
            // A session handed to the system is set up for the call.
            if !state.handed {
                configure(wanted, crate::session(), state.receiver)?;
            }
            state.level = wanted;
        }
        if held() {
            let _ = reclaim(&mut state);
        } else if !state.active && !state.handed {
            // SAFETY: activating the process's session.
            unsafe { session().setActive_error(true) }.map_err(platform)?;
            state.active = true;
        }
    }
    let session = session();
    // SAFETY: preferences the session takes as hints.
    unsafe {
        if let Some(rate) = config.sample_rate {
            let _ = session.setPreferredSampleRate_error(f64::from(rate));
        }
        if let Some(frames) = config.buffer_frames {
            let rate = session.sampleRate().max(8000.0);
            let _ = session.setPreferredIOBufferDuration_error(f64::from(frames) / rate);
        }
        if direction == Direction::Input
            && let Some(id) = &config.device
        {
            let port = input_port(&id.0).ok_or(Error::NoDevice)?;
            session
                .setPreferredInput_error(Some(&port))
                .map_err(|e| Error::Platform(e.localizedDescription().to_string()))?;
        }
    }
    Ok(())
}

/// The route's rate and channels; RemoteIO converts to the rate asked.
pub(crate) fn target(direction: Direction, config: &Config) -> Result<Target> {
    let session = session();
    // SAFETY: plain reads of the session.
    let (rate, channels) = unsafe {
        let channels = match direction {
            Direction::Output => session.outputNumberOfChannels(),
            Direction::Input => session.inputNumberOfChannels(),
        };
        (session.sampleRate(), channels)
    };
    if direction == Direction::Input && channels <= 0 {
        return Err(Error::NoDevice);
    }
    Ok(Target {
        device: 0,
        sample_rate: config.sample_rate.unwrap_or(rate.max(8000.0) as u32),
        channels: crate::channels_for(config, channels.clamp(1, 64) as u16),
    })
}

/// Nothing to bind: RemoteIO plays and captures through the route.
///
/// # Safety
///
/// `unit` is a live, uninitialized I/O unit.
pub(crate) unsafe fn bind(
    _unit: AudioUnit,
    _direction: Direction,
    _config: &Config,
    _target: &Target,
) -> Result<()> {
    Ok(())
}

/// Keeps the stream among the session's until the subscription goes, the
/// session deactivated after the last. A stream on a chosen input fails
/// once the port is no longer there; one on the route follows it on its
/// own.
pub(crate) fn follow(
    direction: Direction,
    config: &Config,
    shared: Weak<Shared>,
) -> Result<Option<Subscription>> {
    let pinned = match config
        .device
        .clone()
        .filter(|_| direction == Direction::Input)
    {
        Some(id) => {
            let shared = shared.clone();
            Some(watch_devices(Box::new(move || {
                if input_port(&id.0).is_none()
                    && let Some(shared) = shared.upgrade()
                {
                    let mut control = shared.control.lock().unwrap_or_else(|e| e.into_inner());
                    shared.stop(&mut control);
                    shared.fail(Error::DeviceLost);
                }
            }))?)
        }
        None => None,
    };
    observe();
    state().streams.push(shared.clone());
    Ok(Some(Subscription::new(move || {
        drop(pinned);
        closed(&shared);
    })))
}

/// Lets go of a stream, its unit gone; after the last, of the session.
fn closed(shared: &Weak<Shared>) {
    let mut state = state();
    state
        .streams
        .retain(|other| !other.ptr_eq(shared) && other.strong_count() > 0);
    if !state.streams.is_empty() {
        return;
    }
    // A session handed to the system stays as the system has it.
    if state.active && !state.handed {
        // SAFETY: deactivating the process's session, its I/O stopped;
        // other apps are told they may play again.
        let _ = unsafe {
            session().setActive_withOptions_error(
                false,
                AVAudioSessionSetActiveOptions::NotifyOthersOnDeactivation,
            )
        };
        state.active = false;
    }
    state.level = Level::None;
}
