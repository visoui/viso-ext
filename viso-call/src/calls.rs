//! The handle the app tells the system of its calls through, and hears
//! what the user does to them.

use std::fmt;

use viso_common::{Reply, ServiceResult, reply};

use crate::ledger::{Ask, CallEvents, Ledger, SYSTEM};
use crate::mock::Mock;
use crate::os::{self, Action, Update};
use crate::{CallId, CallInfo, CallState, Config, EndReason, IncomingCall, OutgoingCall};

/// The system's call integration: the calls it rings and shows as the
/// device's own, and what the user does to them there.
///
/// Make one as the app starts, before its launch finishes where a push
/// may have launched it to ring a call (iOS, Android): in the app's `new`,
/// say. Its replies may be awaited anywhere, or taken without an executor
/// through [`Reply::try_take`]; events come through [`Calls::events`].
pub struct Calls {
    backend: Backend,
}

enum Backend {
    System(os::System),
    Mock(Mock),
}

impl Calls {
    /// The system's calls, shown as `config` says.
    pub fn new(config: Config) -> Calls {
        Calls {
            backend: Backend::System(os::System::new(&config)),
        }
    }

    /// Calls that a [`Mock`] carries out and records, for tests.
    pub fn mock(mock: &Mock) -> Calls {
        Calls {
            backend: Backend::Mock(mock.clone()),
        }
    }

    fn ledger(&self) -> &Ledger {
        match &self.backend {
            Backend::System(_) => &SYSTEM,
            Backend::Mock(mock) => mock.ledger(),
        }
    }

    /// What the user and the system do to the calls from now on, and what
    /// came before while the app held no stream: a call a push rang before
    /// the app was up, say.
    pub fn events(&self) -> CallEvents {
        self.ledger().stream()
    }

    /// The calls under way, oldest first.
    pub fn calls(&self) -> Vec<CallInfo> {
        self.ledger().calls()
    }

    /// The call `id`, where it is under way.
    pub fn call(&self, id: &CallId) -> Option<CallInfo> {
        self.ledger().call(id)
    }

    /// Has the system ring `call`: its call screen, on the lock screen too,
    /// where it has one (iOS, Android), else a notification. The user's
    /// answer comes as [`CallEvent::Answered`](crate::CallEvent::Answered)
    /// or [`CallEvent::Declined`](crate::CallEvent::Declined). Fails where
    /// the system refuses it: do-not-disturb, a call id known already.
    pub fn report_incoming(&self, call: IncomingCall) -> Reply<()> {
        if let Err(error) = self.ledger().incoming(&call) {
            return Reply::err(error);
        }
        let (done, reply) = self.reported(call.id.clone());
        match &self.backend {
            Backend::System(system) => system.report_incoming(&call, done),
            Backend::Mock(mock) => mock.report_incoming(&call, done),
        }
        reply
    }

    /// Tells the system of `call`, placed by this side: it shows in the
    /// system's call screen and log, and other apps' sound gives way.
    /// [`CallEvent::Started`](crate::CallEvent::Started) says it may go
    /// ahead.
    pub fn start_outgoing(&self, call: OutgoingCall) -> Reply<()> {
        if let Err(error) = self.ledger().outgoing(&call) {
            return Reply::err(error);
        }
        let (done, reply) = self.reported(call.id.clone());
        match &self.backend {
            Backend::System(system) => system.start_outgoing(&call, done),
            Backend::Mock(mock) => mock.start_outgoing(&call, done),
        }
        reply
    }

    /// A call placed is reaching the other side.
    pub fn connecting(&self, id: &CallId) -> ServiceResult<()> {
        self.ledger().check(id, Ask::Connecting)?;
        self.ledger().advance(id, CallState::Connecting);
        self.update(id, Update::Connecting);
        Ok(())
    }

    /// The call's media is up: the system's call screen counts its time
    /// from now.
    pub fn connected(&self, id: &CallId) -> ServiceResult<()> {
        self.ledger().check(id, Ask::Connected)?;
        self.ledger().advance(id, CallState::Connected);
        self.update(id, Update::Connected);
        Ok(())
    }

    /// The call ended without this side's user ending it, for `reason`:
    /// the system's call screen goes. Nothing is told back.
    pub fn end(&self, id: &CallId, reason: EndReason) {
        if self.ledger().call(id).is_some() {
            self.update(id, Update::Ended(reason));
            self.ledger().end(id);
        }
    }

    /// Answers the call ringing, as the app's own screen asks:
    /// [`CallEvent::Answered`](crate::CallEvent::Answered) follows, as from
    /// the system's.
    pub fn answer(&self, id: &CallId) -> Reply<()> {
        self.act(id, Ask::Answer, Action::Answer)
    }

    /// Ends the call, or declines it ringing, as the app's own screen
    /// asks: [`CallEvent::Ended`](crate::CallEvent::Ended) or
    /// [`CallEvent::Declined`](crate::CallEvent::Declined) follows.
    pub fn hang_up(&self, id: &CallId) -> Reply<()> {
        self.act(id, Ask::HangUp, Action::HangUp)
    }

    /// Mutes the call's microphone or not, the system's call screen showing
    /// it: [`CallEvent::Muted`](crate::CallEvent::Muted) follows.
    pub fn set_muted(&self, id: &CallId, muted: bool) -> Reply<()> {
        self.act(id, Ask::Mute, Action::Mute(muted))
    }

    /// Holds the call or takes it back, once it is answered or reached:
    /// [`CallEvent::Held`](crate::CallEvent::Held) follows.
    pub fn set_held(&self, id: &CallId, held: bool) -> Reply<()> {
        self.act(id, Ask::Hold, Action::Hold(held))
    }

    /// The token the app's server pushes calls to: PushKit's VoIP token on
    /// iOS, in hex. Elsewhere calls come by the app's ordinary pushes
    /// (`viso-push`'s token), and this answers unsupported.
    pub fn push_token(&self) -> Reply<String> {
        match &self.backend {
            Backend::System(system) => system.push_token(),
            Backend::Mock(mock) => mock.push_token(),
        }
    }

    /// Has the proximity sensor turn the screen off while the phone is
    /// held to the ear, or not: on for a voice call on the earpiece, off
    /// for video or the speaker. Only phones have the sensor.
    pub fn screen_off_at_ear(&self, on: bool) {
        match &self.backend {
            Backend::System(system) => system.screen_off_at_ear(on),
            Backend::Mock(mock) => mock.screen_off_at_ear(on),
        }
    }

    fn act(&self, id: &CallId, ask: Ask, action: Action) -> Reply<()> {
        if let Err(error) = self.ledger().check(id, ask) {
            return Reply::err(error);
        }
        let (completer, reply) = reply();
        let done = Box::new(move |result| completer.complete(result));
        match &self.backend {
            Backend::System(system) => system.act(id, action, done),
            Backend::Mock(mock) => mock.act(id, action, done),
        }
        reply
    }

    fn update(&self, id: &CallId, update: Update) {
        match &self.backend {
            Backend::System(system) => system.update(id, update),
            Backend::Mock(mock) => mock.update(id, update),
        }
    }

    /// Where a backend answers a call reported, and the reply it
    /// answers: the call forgotten where the system refused it.
    fn reported(&self, id: CallId) -> (os::Done<()>, Reply<()>) {
        let (completer, reply) = reply();
        let owner = match &self.backend {
            Backend::System(_) => Owner::System,
            Backend::Mock(mock) => Owner::Mock(mock.clone()),
        };
        let done: os::Done<()> = Box::new(move |result| {
            if result.is_err() {
                owner.ledger().forget(&id);
            }
            completer.complete(result);
        });
        (done, reply)
    }
}

/// Whose ledger a backend's answer goes to.
enum Owner {
    System,
    Mock(Mock),
}

impl Owner {
    fn ledger(&self) -> &Ledger {
        match self {
            Owner::System => &SYSTEM,
            Owner::Mock(mock) => mock.ledger(),
        }
    }
}

impl fmt::Debug for Calls {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let backend = match self.backend {
            Backend::System(_) => "system",
            Backend::Mock(_) => "mock",
        };
        f.debug_struct("Calls").field("backend", &backend).finish()
    }
}
