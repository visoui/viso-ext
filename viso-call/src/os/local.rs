//! Calls with no system integration: what the app asks is done at once and
//! told back, the app showing the call itself. The mock's calls work so
//! too.

use viso_common::{Reply, ServiceError};

use super::{Action, Done, Update};
use crate::ledger::{Ledger, SYSTEM};
use crate::{CallEvent, CallId, CallState, Config, IncomingCall, OutgoingCall};

/// Carries out the app's requests on `ledger` at once.
pub(crate) fn act(ledger: &Ledger, id: &CallId, action: Action, done: Done<()>) {
    let active_before = active(ledger, None);
    match action {
        Action::Answer => ledger.deliver(CallEvent::Answered(id.clone())),
        Action::HangUp => ledger.deliver(CallEvent::Ended(id.clone())),
        Action::Mute(muted) => ledger.deliver(CallEvent::Muted(id.clone(), muted)),
        Action::Hold(held) => ledger.deliver(CallEvent::Held(id.clone(), held)),
    }
    sound(ledger, active_before);
    done(Ok(()));
}

/// Lets the call placed go ahead at once.
pub(crate) fn start(ledger: &Ledger, call: &OutgoingCall, done: Done<()>) {
    // The call itself was not going before it was let.
    let active_before = active(ledger, Some(&call.id));
    ledger.deliver(CallEvent::Started(call.id.clone()));
    sound(ledger, active_before);
    done(Ok(()));
}

/// Takes what the app tells of a call.
pub(crate) fn update(ledger: &Ledger, id: &CallId, update: Update) {
    let active_before = active(ledger, None);
    match update {
        Update::Connecting => ledger.advance(id, CallState::Connecting),
        Update::Connected => ledger.advance(id, CallState::Connected),
        Update::Ended(_) => {
            ledger.end(id);
        }
    }
    sound(ledger, active_before);
}

/// Whether a call but `except` is answered or placed: one whose sound
/// goes.
fn active(ledger: &Ledger, except: Option<&CallId>) -> bool {
    ledger
        .calls()
        .iter()
        .filter(|c| Some(&c.id) != except)
        .any(|c| !c.incoming || c.state != CallState::Ringing)
}

/// Tells the sound starting as the first call goes, and stopping as the
/// last ends.
fn sound(ledger: &Ledger, before: bool) {
    match (before, active(ledger, None)) {
        (false, true) => ledger.deliver(CallEvent::AudioStarted),
        (true, false) => ledger.deliver(CallEvent::AudioStopped),
        _ => {}
    }
}

/// The system's calls, where it has no integration of its own: the
/// fallback of the platforms that have one.
#[cfg_attr(not(any(target_os = "ios", target_os = "android")), allow(dead_code))]
pub(crate) struct System;

#[cfg_attr(not(any(target_os = "ios", target_os = "android")), allow(dead_code))]
impl System {
    pub(crate) fn new(_config: &Config) -> System {
        System
    }

    pub(crate) fn report_incoming(&self, _call: &IncomingCall, done: Done<()>) {
        done(Ok(()));
    }

    pub(crate) fn start_outgoing(&self, call: &OutgoingCall, done: Done<()>) {
        start(&SYSTEM, call, done);
    }

    pub(crate) fn act(&self, id: &CallId, action: Action, done: Done<()>) {
        act(&SYSTEM, id, action, done);
    }

    pub(crate) fn update(&self, id: &CallId, update: Update) {
        self::update(&SYSTEM, id, update);
    }

    pub(crate) fn push_token(&self) -> Reply<String> {
        Reply::err(ServiceError::Unsupported)
    }

    pub(crate) fn screen_off_at_ear(&self, _on: bool) {}
}
