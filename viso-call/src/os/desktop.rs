//! macOS, Windows, Linux and the web: no call integration of the system's,
//! so a call coming in rings as a notification, through
//! `viso-local-notification`, and the app shows the call itself.
//!
//! An incoming call's notification is titled with the caller's name (the
//! handle's value where none), says an incoming call or video call, is
//! urgent (time-sensitive on Apple's systems, critical on Linux, kept up
//! on the web), and carries two actions, Answer (bringing the app
//! forward) and Decline, where the system shows buttons: Apple's systems
//! and Linux. Its id is the call's, after `viso-call.`.
//!
//! - **Answer** delivers [`CallEvent::Answered`](crate::CallEvent::Answered)
//!   (and `AudioStarted` with the first call going), as
//!   [`Calls::answer`](crate::Calls::answer) does; **Decline** delivers
//!   `Declined`, as [`Calls::hang_up`](crate::Calls::hang_up) does on a
//!   call ringing. An action on a call no longer ringing does nothing.
//! - **Opening** the notification itself (clicking it; on Windows and the
//!   web, which show no buttons, the only response there is) tells
//!   nothing: the app is brought forward (on Windows, which does not, the
//!   user switches to it), and its own screen shows the call ringing. A **dismissal** tells nothing either: the call rings on in
//!   the app until answered, declined or ended.
//! - The notification is withdrawn as soon as the call stops ringing:
//!   answered or declined, from it or the app's screen, hung up, or ended
//!   by the other side.
//!
//! A report is done once the notifier answered, and always succeeds: a
//! call whose notification could not show (no notification service, the
//! user's leave not given, a bare executable on macOS) rings in the app
//! alone. The app asks the user's leave to notify itself, with
//! `viso-local-notification`'s `request_permission`, not as a call comes
//! in. The notifications' texts are English.
//!
//! A notifier belongs to the thread that made it, while the app's calls may
//! be reported and ended from any thread. One notifier serves the process,
//! on a home every request is handed to in order: where the app has
//! threads, a thread of its own, made with the first call rung (on Windows
//! it runs the message loop the tray's clicks come through); on the web,
//! which has one thread, the page's, there and then. What the user does
//! comes back on the system's thread and is applied to the ledger there,
//! the withdrawal handed home.

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
mod thread;

#[cfg(any(all(target_arch = "wasm32", target_os = "unknown"), test))]
use std::cell::{Cell, RefCell};
#[cfg(any(all(target_arch = "wasm32", target_os = "unknown"), test))]
use std::collections::VecDeque;
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, TryLockError, Weak};
use std::task::{Context, Poll, Wake, Waker};

use viso_common::{Reply, ServiceError, ServiceResult};
use viso_local_notification::{Notification, Notifier, Response, Responses};

use super::{Action, Done, Update, local};
use crate::ledger::{Ledger, SYSTEM};
use crate::{CallId, CallState, Config, IncomingCall, OutgoingCall};

/// What the ids of the calls' notifications start with.
const PREFIX: &str = "viso-call.";
/// The actions' ids.
const ANSWER: &str = "answer";
const DECLINE: &str = "decline";

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

/// The system's calls, rung as notifications.
pub(crate) struct System {
    home: &'static Home,
}

impl System {
    pub(crate) fn new(config: &Config) -> System {
        static HOME: OnceLock<Home> = OnceLock::new();
        System {
            home: HOME.get_or_init(|| Home::new(&config.name, &SYSTEM, Place::system())),
        }
    }

    pub(crate) fn report_incoming(&self, call: &IncomingCall, done: Done<()>) {
        let home = self.home;
        lock(&home.rung).push(call.id.clone());
        let call = call.clone();
        home.run(Box::new(move |ringer| match ringer {
            Some(ringer) => ringer.ring(&call, home, done),
            None => done(Ok(())),
        }));
    }

    pub(crate) fn start_outgoing(&self, call: &OutgoingCall, done: Done<()>) {
        local::start(self.home.ledger, call, done);
    }

    pub(crate) fn act(&self, id: &CallId, action: Action, done: Done<()>) {
        local::act(self.home.ledger, id, action, done);
        if matches!(action, Action::Answer | Action::HangUp) {
            self.home.withdraw(id);
        }
    }

    pub(crate) fn update(&self, id: &CallId, update: Update) {
        local::update(self.home.ledger, id, update);
        if matches!(update, Update::Ended(_)) {
            self.home.withdraw(id);
        }
    }

    pub(crate) fn push_token(&self) -> Reply<String> {
        Reply::err(ServiceError::Unsupported)
    }

    pub(crate) fn screen_off_at_ear(&self, _on: bool) {}
}

/// The notification ringing `call`.
fn notification(call: &IncomingCall) -> Notification {
    let title = call.name.as_deref().unwrap_or(&call.handle.value);
    let body = if call.video {
        "Incoming video call"
    } else {
        "Incoming call"
    };
    Notification::new(notification_id(&call.id), title, body)
        .foreground_action(ANSWER, "Answer")
        .action(DECLINE, "Decline")
        .urgent(true)
}

fn notification_id(id: &CallId) -> String {
    format!("{PREFIX}{id}")
}

/// The call a notification rings, by its id.
fn call_of(notification: &str) -> Option<CallId> {
    CallId::parse(notification.strip_prefix(PREFIX)?)
}

/// Applies what the user did with a call's notification to `ledger`; the
/// call whose notification goes, if any.
fn respond(ledger: &Ledger, response: &Response) -> Option<CallId> {
    // Opened, the app is up and shows the call; dismissed, it rings on
    // there.
    let Response::Action { id, action } = response else {
        return None;
    };
    let call = call_of(id)?;
    let action = match action.as_str() {
        ANSWER => Action::Answer,
        DECLINE => Action::HangUp,
        _ => return None,
    };
    // A notification left from a call no longer ringing answers nothing.
    if ledger
        .call(&call)
        .is_some_and(|c| c.state == CallState::Ringing)
    {
        local::act(ledger, &call, action, Box::new(|_| {}));
    }
    Some(call)
}

/// A request for the notifier, run at home: with the notifier there, or
/// `None` where it could not be had.
type Job = Box<dyn FnOnce(Option<&mut Ringer>) + Send>;

/// Where the notifier lives, and the calls its notifications ring.
struct Home {
    /// The app's name, which notifications show under.
    name: String,
    ledger: &'static Ledger,
    place: Place,
    /// The calls rung whose notification was not withdrawn yet.
    rung: Mutex<Vec<CallId>>,
}

/// Where a home's requests run.
enum Place {
    /// On a thread of its own, made with the first request.
    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    Thread(OnceLock<Option<thread::Courier>>),
    /// On the calling thread, there and then: the web's one thread; a
    /// test's.
    #[cfg(any(all(target_arch = "wasm32", target_os = "unknown"), test))]
    Here,
}

impl Place {
    fn system() -> Place {
        #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
        {
            Place::Thread(OnceLock::new())
        }
        #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
        {
            Place::Here
        }
    }
}

impl Home {
    fn new(name: &str, ledger: &'static Ledger, place: Place) -> Home {
        Home {
            name: name.to_owned(),
            ledger,
            place,
            rung: Mutex::new(Vec::new()),
        }
    }

    /// Runs `job` at home, after those handed before.
    fn run(&'static self, job: Job) {
        match &self.place {
            #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
            Place::Thread(courier) => match courier.get_or_init(|| thread::spawn(self)) {
                Some(courier) => courier.send(job),
                None => job(None),
            },
            #[cfg(any(all(target_arch = "wasm32", target_os = "unknown"), test))]
            Place::Here => here(self, job),
        }
    }

    /// Takes the call's notification away, if it rang.
    fn withdraw(&'static self, id: &CallId) {
        let rung = {
            let mut rung = lock(&self.rung);
            let before = rung.len();
            rung.retain(|c| c != id);
            rung.len() != before
        };
        if rung {
            let id = id.clone();
            self.run(Box::new(move |ringer| {
                if let Some(ringer) = ringer {
                    ringer.withdraw(&id);
                }
            }));
        }
    }

    fn ringing(&self, id: &CallId) -> bool {
        self.ledger
            .call(id)
            .is_some_and(|c| c.state == CallState::Ringing)
    }
}

#[cfg(any(all(target_arch = "wasm32", target_os = "unknown"), test))]
thread_local! {
    /// The notifier of the homes that run here.
    static HERE: RefCell<Option<Ringer>> = const { RefCell::new(None) };
    /// The requests waiting for the one running here.
    static QUEUE: RefCell<VecDeque<Job>> = const { RefCell::new(VecDeque::new()) };
    static RUNNING: Cell<bool> = const { Cell::new(false) };
}

/// Runs `job` on this thread now, or, asked from inside a request running
/// here, once that one is done.
#[cfg(any(all(target_arch = "wasm32", target_os = "unknown"), test))]
fn here(home: &'static Home, job: Job) {
    /// Lets the next request run, whatever this one did.
    struct Running;
    impl Drop for Running {
        fn drop(&mut self) {
            RUNNING.set(false);
        }
    }
    QUEUE.with(|queue| queue.borrow_mut().push_back(job));
    if RUNNING.replace(true) {
        return;
    }
    let _running = Running;
    while let Some(job) = QUEUE.with(|queue| queue.borrow_mut().pop_front()) {
        HERE.with(|ringer| {
            let mut ringer = ringer.borrow_mut();
            let ringer = ringer.get_or_insert_with(|| Ringer::new(Notifier::new(&home.name), home));
            job(Some(ringer));
        });
    }
}

/// The notifier, at home, and what hears the user's responses to it.
struct Ringer {
    notifier: Notifier,
    /// Hears the responses while the ringer lives.
    _listener: Arc<Listener>,
}

impl Ringer {
    fn new(notifier: Notifier, home: &'static Home) -> Ringer {
        let listener = Listener::start(notifier.responses_with_prefix(PREFIX), home);
        Ringer {
            notifier,
            _listener: listener,
        }
    }

    fn ring(&mut self, call: &IncomingCall, home: &'static Home, done: Done<()>) {
        // Ended before its turn came: nothing to show.
        if !home.ringing(&call.id) {
            done(Ok(()));
            return;
        }
        let id = call.id.clone();
        when_ready(self.notifier.notify(notification(call)), move |_| {
            // Shown or not, the call rings: in the app where nothing shows.
            done(Ok(()));
            // One that stopped ringing while it was being shown goes now.
            home.run(Box::new(move |ringer| {
                if let Some(ringer) = ringer
                    && !home.ringing(&id)
                {
                    ringer.withdraw(&id);
                }
            }));
        });
    }

    fn withdraw(&self, id: &CallId) {
        self.notifier.withdraw(&notification_id(id));
    }
}

/// Reads the responses to the calls' notifications as they come, on the
/// thread that delivers them: no executor needed.
struct Listener {
    responses: Mutex<Responses>,
    /// Whether responses may have come since the stream was last read.
    again: AtomicBool,
    home: &'static Home,
    /// Wakes the listener without keeping it alive.
    waker: Waker,
}

struct Wakeup(Weak<Listener>);

impl Wake for Wakeup {
    fn wake(self: Arc<Self>) {
        if let Some(listener) = self.0.upgrade() {
            listener.hear();
        }
    }
}

impl Listener {
    fn start(responses: Responses, home: &'static Home) -> Arc<Listener> {
        let listener = Arc::new_cyclic(|this| Listener {
            responses: Mutex::new(responses),
            again: AtomicBool::new(false),
            home,
            waker: Waker::from(Arc::new(Wakeup(this.clone()))),
        });
        listener.hear();
        listener
    }

    /// Takes every response come, until the stream waits; one reading it
    /// already, on this thread or another, reads again instead.
    fn hear(&self) {
        self.again.store(true, Ordering::SeqCst);
        loop {
            let mut responses = match self.responses.try_lock() {
                Ok(responses) => responses,
                Err(TryLockError::Poisoned(poisoned)) => poisoned.into_inner(),
                Err(TryLockError::WouldBlock) => return,
            };
            if !self.again.swap(false, Ordering::SeqCst) {
                return;
            }
            let mut cx = Context::from_waker(&self.waker);
            while let Poll::Ready(response) = Pin::new(&mut responses.next()).poll(&mut cx) {
                if let Some(call) = respond(self.home.ledger, &response) {
                    self.home.withdraw(&call);
                }
            }
            drop(responses);
            if !self.again.load(Ordering::SeqCst) {
                return;
            }
        }
    }
}

/// Calls `then` with `reply`'s answer once it comes, on the thread it
/// comes on.
fn when_ready<T: Send + 'static>(
    reply: Reply<T>,
    then: impl FnOnce(ServiceResult<T>) + Send + 'static,
) {
    type Then<T> = Box<dyn FnOnce(ServiceResult<T>) + Send>;

    struct Task<T>(Mutex<Option<(Reply<T>, Then<T>)>>);

    impl<T: Send + 'static> Task<T> {
        fn poll(self: &Arc<Self>) {
            let waker = Waker::from(self.clone());
            let mut state = lock(&self.0);
            let Some((reply, _)) = state.as_mut() else {
                return;
            };
            if let Poll::Ready(result) = Pin::new(reply).poll(&mut Context::from_waker(&waker))
                && let Some((_, then)) = state.take()
            {
                drop(state);
                then(result);
            }
        }
    }

    impl<T: Send + 'static> Wake for Task<T> {
        fn wake(self: Arc<Self>) {
            self.poll();
        }
    }

    Arc::new(Task(Mutex::new(Some((reply, Box::new(then) as Then<T>))))).poll();
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{CallEvent, EndReason, Handle};
    use viso_common::PermissionState;
    use viso_local_notification::{Call, Mock};

    /// A system whose notifications go to `mock`, its calls to a ledger of
    /// its own, its requests run on the test's thread.
    fn system(mock: &Mock) -> (System, &'static Ledger) {
        let ledger: &'static Ledger = Box::leak(Box::default());
        let home: &'static Home = Box::leak(Box::new(Home::new("Chat", ledger, Place::Here)));
        HERE.with(|here| *here.borrow_mut() = Some(Ringer::new(Notifier::mock(mock), home)));
        (System { home }, ledger)
    }

    fn granted() -> Mock {
        let mock = Mock::new();
        mock.set_permission(PermissionState::Granted);
        mock
    }

    /// Reports `call` as `Calls::report_incoming` does; its answer.
    fn report(system: &System, ledger: &Ledger, call: &IncomingCall) -> ServiceResult<()> {
        ledger.incoming(call).unwrap();
        let (completer, mut reply) = viso_common::reply();
        system.report_incoming(call, Box::new(move |result| completer.complete(result)));
        reply.try_take().expect("the mock answers at once")
    }

    fn ada() -> IncomingCall {
        IncomingCall::new(CallId::new(), Handle::generic("ada")).name("Ada")
    }

    fn withdrawals(mock: &Mock) -> Vec<String> {
        mock.calls()
            .into_iter()
            .filter_map(|call| match call {
                Call::Withdraw(id) => Some(id),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn a_call_rings_as_a_notification_to_answer_or_decline() {
        let mock = granted();
        let (system, ledger) = system(&mock);
        let call = ada();
        assert_eq!(report(&system, ledger, &call), Ok(()));
        let shown = mock.shown();
        assert_eq!(shown.len(), 1);
        let shown = &shown[0];
        assert_eq!(shown.id, format!("viso-call.{}", call.id));
        assert_eq!(
            (shown.title.as_str(), shown.body.as_str()),
            ("Ada", "Incoming call")
        );
        assert!(shown.urgent);
        let actions: Vec<_> = shown
            .actions
            .iter()
            .map(|a| (a.id.as_str(), a.title.as_str(), a.foreground))
            .collect();
        assert_eq!(
            actions,
            [("answer", "Answer", true), ("decline", "Decline", false)]
        );
        // Unnamed, the handle shows; a video call says so.
        let bob = IncomingCall::new(CallId::new(), Handle::phone("+15550100")).video(true);
        assert_eq!(report(&system, ledger, &bob), Ok(()));
        let shown = mock.shown();
        assert_eq!(
            (shown[1].title.as_str(), shown[1].body.as_str()),
            ("+15550100", "Incoming video call")
        );
    }

    #[test]
    fn answering_the_notification_answers_the_call_and_withdraws_it() {
        let mock = granted();
        let (system, ledger) = system(&mock);
        let mut events = ledger.stream();
        let call = ada();
        report(&system, ledger, &call).unwrap();
        let id = notification_id(&call.id);
        mock.choose(&id, "answer");
        assert_eq!(
            events.try_next(),
            Some(CallEvent::Answered(call.id.clone()))
        );
        assert_eq!(events.try_next(), Some(CallEvent::AudioStarted));
        assert_eq!(events.try_next(), None);
        assert_eq!(ledger.call(&call.id).unwrap().state, CallState::Connecting);
        assert_eq!(withdrawals(&mock), std::slice::from_ref(&id));
        // Hung up later, there is nothing more to withdraw.
        system.act(&call.id, Action::HangUp, Box::new(|_| {}));
        assert_eq!(events.try_next(), Some(CallEvent::Ended(call.id.clone())));
        assert_eq!(events.try_next(), Some(CallEvent::AudioStopped));
        assert_eq!(withdrawals(&mock), [id]);
    }

    #[test]
    fn declining_the_notification_declines_the_call() {
        let mock = granted();
        let (system, ledger) = system(&mock);
        let mut events = ledger.stream();
        let call = ada();
        report(&system, ledger, &call).unwrap();
        let id = notification_id(&call.id);
        mock.choose(&id, "decline");
        assert_eq!(
            events.try_next(),
            Some(CallEvent::Declined(call.id.clone()))
        );
        assert_eq!(events.try_next(), None);
        assert!(ledger.calls().is_empty());
        assert_eq!(withdrawals(&mock), [id]);
    }

    #[test]
    fn an_end_withdraws_the_notification() {
        let mock = granted();
        let (system, ledger) = system(&mock);
        let mut events = ledger.stream();
        let call = ada();
        report(&system, ledger, &call).unwrap();
        system.update(&call.id, Update::Ended(EndReason::RemoteEnded));
        assert!(mock.shown().is_empty());
        assert_eq!(withdrawals(&mock), [notification_id(&call.id)]);
        assert_eq!(events.try_next(), None);
        // Declined from the app's own screen, likewise.
        let other = ada();
        report(&system, ledger, &other).unwrap();
        system.act(&other.id, Action::HangUp, Box::new(|_| {}));
        assert_eq!(
            events.try_next(),
            Some(CallEvent::Declined(other.id.clone()))
        );
        assert!(mock.shown().is_empty());
    }

    #[test]
    fn answering_in_the_app_withdraws_the_notification() {
        let mock = granted();
        let (system, ledger) = system(&mock);
        let mut events = ledger.stream();
        let call = ada();
        report(&system, ledger, &call).unwrap();
        system.act(&call.id, Action::Answer, Box::new(|_| {}));
        assert_eq!(
            events.try_next(),
            Some(CallEvent::Answered(call.id.clone()))
        );
        assert_eq!(events.try_next(), Some(CallEvent::AudioStarted));
        assert!(mock.shown().is_empty());
        // A Decline left from a call answered ends nothing.
        assert_eq!(
            respond(
                ledger,
                &Response::Action {
                    id: notification_id(&call.id),
                    action: DECLINE.into()
                }
            ),
            Some(call.id.clone())
        );
        assert_eq!(events.try_next(), None);
        assert_eq!(ledger.call(&call.id).unwrap().state, CallState::Connecting);
    }

    #[test]
    fn opening_or_dismissing_the_notification_leaves_the_call_ringing() {
        let mock = granted();
        let (system, ledger) = system(&mock);
        let mut events = ledger.stream();
        let (first, second) = (ada(), ada());
        report(&system, ledger, &first).unwrap();
        report(&system, ledger, &second).unwrap();
        mock.open(&notification_id(&first.id));
        mock.dismiss(&notification_id(&second.id));
        assert_eq!(events.try_next(), None);
        assert_eq!(ledger.call(&first.id).unwrap().state, CallState::Ringing);
        assert_eq!(ledger.call(&second.id).unwrap().state, CallState::Ringing);
        assert!(withdrawals(&mock).is_empty());
    }

    #[test]
    fn a_call_rings_in_the_app_where_no_notification_shows() {
        let mock = Mock::new();
        mock.set_permission(PermissionState::Denied);
        let (system, ledger) = system(&mock);
        let call = ada();
        assert_eq!(report(&system, ledger, &call), Ok(()));
        assert!(mock.shown().is_empty());
        assert_eq!(ledger.call(&call.id).unwrap().state, CallState::Ringing);
    }

    #[test]
    fn responses_to_other_notifications_are_let_be() {
        let ledger = Ledger::default();
        let call = ada();
        ledger.incoming(&call).unwrap();
        let answer = |id: String| Response::Action {
            id,
            action: ANSWER.into(),
        };
        assert_eq!(respond(&ledger, &answer(call.id.to_string())), None);
        assert_eq!(respond(&ledger, &answer("viso-call.42".into())), None);
        let mute = Response::Action {
            id: notification_id(&call.id),
            action: "mute".into(),
        };
        assert_eq!(respond(&ledger, &mute), None);
        assert_eq!(ledger.call(&call.id).unwrap().state, CallState::Ringing);
    }

    #[test]
    fn a_reply_is_heard_when_it_comes_from_another_thread() {
        let (completer, reply) = viso_common::reply::<u32>();
        let (sender, receiver) = std::sync::mpsc::channel();
        when_ready(reply, move |result| sender.send(result).unwrap());
        assert!(receiver.try_recv().is_err());
        std::thread::spawn(move || completer.complete(Ok(7)))
            .join()
            .unwrap();
        assert_eq!(receiver.recv().unwrap(), Ok(7));
    }
}
