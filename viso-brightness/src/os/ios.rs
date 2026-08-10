//! iOS: `UIScreen.brightness`, the one level the screen has, and
//! `UIApplication.idleTimerDisabled`, all on the main thread.
//!
//! The app's level is set over the level found when it was set, kept here;
//! when the app resigns active (the background, Control Center) the level
//! found is set back, and when it is active again the level the user left is
//! taken as found and the app's is set over it once more. While the app's
//! level shows, the system's is the one found, and the screen's own notice
//! is the app's setting, not the system's, so the watch passes it over.

use std::cell::Cell;
use std::ptr::NonNull;

use block2::RcBlock;
use dispatch2::run_on_main;
use objc2::MainThreadMarker;
use objc2::rc::Retained;
use objc2::runtime::ProtocolObject;
use objc2_foundation::{NSNotification, NSNotificationCenter, NSObjectProtocol};
use objc2_ui_kit::{
    UIApplication, UIApplicationDidBecomeActiveNotification, UIApplicationState,
    UIApplicationWillResignActiveNotification, UIScreen, UIScreenBrightnessDidChangeNotification,
};
use viso_common::Reply;

use crate::watch::{self, Watch};

/// What the app set, on the main thread.
struct State {
    /// The level found when the app's was set, while the app's shows.
    found: Cell<Option<f64>>,
    /// The app's level, while it has one.
    app: Cell<Option<f64>>,
    /// Whether the observers that take the app's level down and up again
    /// are in.
    hooked: Cell<bool>,
}

thread_local! {
    static STATE: State = const {
        State {
            found: Cell::new(None),
            app: Cell::new(None),
            hooked: Cell::new(false),
        }
    };
}

#[allow(deprecated)] // The app's one screen; a scene's is the same one.
fn screen(mtm: MainThreadMarker) -> Retained<UIScreen> {
    UIScreen::mainScreen(mtm)
}

fn brightness(mtm: MainThreadMarker) -> f64 {
    screen(mtm).brightness()
}

fn set_brightness(mtm: MainThreadMarker, level: f64) {
    screen(mtm).setBrightness(level as _);
}

fn on_main<T: Send>(f: impl FnOnce(MainThreadMarker) -> T + Send) -> Reply<T> {
    Reply::ready(Ok(run_on_main(f)))
}

pub(crate) fn system() -> Reply<f32> {
    on_main(|mtm| {
        let found = STATE.with(|state| state.found.get());
        found.unwrap_or_else(|| brightness(mtm)) as f32
    })
}

pub(crate) fn set_system(level: f32) -> Reply<()> {
    on_main(move |mtm| {
        let level = f64::from(level);
        // Under the app's level, the one set back.
        let found = STATE.with(|state| state.found.get());
        if found.is_some() {
            STATE.with(|state| state.found.set(Some(level)));
        } else {
            set_brightness(mtm, level);
        }
    })
}

pub(crate) fn application() -> Reply<f32> {
    on_main(|mtm| {
        let app = STATE.with(|state| state.app.get());
        app.unwrap_or_else(|| brightness(mtm)) as f32
    })
}

pub(crate) fn set_application(level: f32) -> Reply<()> {
    on_main(move |mtm| {
        hook();
        let level = f64::from(level);
        STATE.with(|state| state.app.set(Some(level)));
        if UIApplication::sharedApplication(mtm).applicationState() == UIApplicationState::Active {
            show(mtm, level);
        }
    })
}

pub(crate) fn reset_application() -> Reply<()> {
    on_main(|mtm| {
        STATE.with(|state| state.app.set(None));
        hide(mtm);
    })
}

pub(crate) fn keep_awake(on: bool) -> Reply<()> {
    on_main(move |mtm| UIApplication::sharedApplication(mtm).setIdleTimerDisabled(on))
}

/// Shows the app's `level`, taking the screen's as found the first time.
fn show(mtm: MainThreadMarker, level: f64) {
    let found = STATE.with(|state| state.found.get());
    if found.is_none() {
        let now = brightness(mtm);
        STATE.with(|state| state.found.set(Some(now)));
    }
    set_brightness(mtm, level);
}

/// Sets back the level found, if the app's shows.
fn hide(mtm: MainThreadMarker) {
    if let Some(found) = STATE.with(|state| state.found.take()) {
        set_brightness(mtm, found);
    }
}

/// Puts in, once, the observers that take the app's level down when the
/// app resigns active and up again when it is back.
fn hook() {
    if STATE.with(|state| state.hooked.replace(true)) {
        return;
    }
    let resigned = RcBlock::new(|_note: NonNull<NSNotification>| {
        if let Some(mtm) = MainThreadMarker::new() {
            hide(mtm);
        }
    });
    let back = RcBlock::new(|_note: NonNull<NSNotification>| {
        if let Some(mtm) = MainThreadMarker::new()
            && let Some(level) = STATE.with(|state| state.app.get())
        {
            show(mtm, level);
        }
    });
    let center = NSNotificationCenter::defaultCenter();
    // SAFETY: the names are framework constants; the blocks are copied by
    // the calls. The center keeps each observer for as long as the process
    // runs: they are never removed.
    unsafe {
        for (name, block) in [
            (UIApplicationWillResignActiveNotification, &resigned),
            (UIApplicationDidBecomeActiveNotification, &back),
        ] {
            let _ =
                center.addObserverForName_object_queue_usingBlock(Some(name), None, None, block);
        }
    }
}

/// An observer token, moved to whichever thread drops the watch.
struct Token(Retained<ProtocolObject<dyn NSObjectProtocol>>);

// SAFETY: the token is only handed back to the notification center, which
// may be called from any thread.
unsafe impl Send for Token {}

pub(crate) fn watch_system() -> Watch {
    let (sink, watch) = watch::watch();
    let token = run_on_main(move |mtm| {
        let report = sink.clone();
        let block = RcBlock::new(move |_note: NonNull<NSNotification>| {
            let showing = STATE.with(|state| state.found.get()).is_some();
            if !showing && let Some(mtm) = MainThreadMarker::new() {
                report.level(brightness(mtm) as f32);
            }
        });
        let level = STATE.with(|state| state.found.get());
        sink.level(level.unwrap_or_else(|| brightness(mtm)) as f32);
        // SAFETY: the name is a framework constant and the block is copied
        // by the call; the observer is removed once, when the watch drops.
        let token = unsafe {
            NSNotificationCenter::defaultCenter().addObserverForName_object_queue_usingBlock(
                Some(UIScreenBrightnessDidChangeNotification),
                None,
                None,
                &block,
            )
        };
        Token(token)
    });
    watch.on_drop(move || {
        let token = token;
        // SAFETY: the observer this watch put in, removed once.
        unsafe { NSNotificationCenter::defaultCenter().removeObserver((*token.0).as_ref()) };
    })
}
