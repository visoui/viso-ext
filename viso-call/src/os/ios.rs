//! iOS: CallKit rings the calls and shows them, PushKit brings the calls
//! pushed while the app is not running, and the app's delegates hear of
//! the calls the user places from the system's call log ([`activity`]).
//!
//! The provider, the call controller and the push registry answer on one
//! serial queue of the crate's, where every request to them is made too,
//! so what the app asks and what the system tells are taken in the order
//! they came. What the user does to a call, on the system's call screen or
//! asked by the app through the controller, comes back as one of the
//! provider's actions, which the crate fulfills and delivers.
//!
//! A process that is no app bundle, a test's, gets no calls from CallKit,
//! and neither does an app on the simulator, where the system has no
//! screen to host a call and ends each the moment it is reported or
//! placed: their calls are the app's own to show, as where the system has
//! no call integration.
//!
//! The audio session is handed to CallKit while calls are under way: the
//! session is set up for a call before one is reported or placed, CallKit
//! activates it as the call's sound may start and deactivates it as it
//! ends, and `viso-audio`'s streams wait for it. It is taken back once no
//! call is left and CallKit let go of it.

mod activity;
mod push;

use std::cell::Cell;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::{Mutex, MutexGuard, OnceLock};

use block2::{DynBlock, RcBlock};
use dispatch2::{DispatchQueue, DispatchRetained};
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, NSObject, NSObjectProtocol, ProtocolObject};
use objc2::{AllocAnyThread, MainThreadMarker, define_class, msg_send};
use objc2_call_kit::{
    CXAction, CXAnswerCallAction, CXCallController, CXCallEndedReason, CXCallUpdate,
    CXEndCallAction, CXErrorDomainIncomingCall, CXErrorDomainRequestTransaction, CXHandle,
    CXHandleType, CXPlayDTMFCallAction, CXProvider, CXProviderConfiguration, CXProviderDelegate,
    CXSetHeldCallAction, CXSetMutedCallAction, CXStartCallAction,
};
use objc2_foundation::{NSBundle, NSData, NSError, NSNumber, NSSet, NSString, NSUUID};
use objc2_push_kit::{PKPushCredentials, PKPushPayload, PKPushRegistry, PKPushRegistryDelegate};
use objc2_ui_kit::UIDevice;
use viso_common::{Reply, ServiceError};

use super::{Action, Done, Update, local};
use crate::ledger::SYSTEM;
use crate::{CallEvent, CallId, Config, EndReason, Handle, HandleKind, IncomingCall, OutgoingCall};

/// The queue CallKit and PushKit answer on, and are asked on.
fn queue() -> &'static DispatchQueue {
    static QUEUE: OnceLock<DispatchRetained<DispatchQueue>> = OnceLock::new();
    QUEUE.get_or_init(|| DispatchQueue::new("dev.viso.call", None))
}

/// Runs `f` on the queue, after what was asked of it before; a panic in
/// it ends there.
fn on_queue(f: impl FnOnce() + Send + 'static) {
    queue().exec_async(move || guarded(f));
}

/// CallKit's and PushKit's objects, made once for the process.
struct Kit {
    provider: Retained<CXProvider>,
    controller: Retained<CXCallController>,
    /// Held here: the provider and the registry hold it weakly.
    _delegate: Retained<Delegate>,
    _registry: Retained<PKPushRegistry>,
    /// The app's name, for a pushed call that tells no caller.
    name: Mutex<String>,
}

/// The kit, touched only on the queue.
struct OnQueue(Kit);

// SAFETY: the kit is made on the queue and touched only by blocks run on
// it, one at a time; nothing in it is used from any other thread.
unsafe impl Send for OnQueue {}
// SAFETY: as above.
unsafe impl Sync for OnQueue {}

static KIT: OnceLock<OnQueue> = OnceLock::new();

/// The kit, from a block on the queue.
fn kit() -> Option<&'static Kit> {
    KIT.get().map(|kit| &kit.0)
}

/// The calls CallKit was told of, and whether it has the audio session
/// active for them: when the session may be taken back.
struct Book {
    /// Each call's id, and whether this side placed it.
    calls: Vec<(CallId, bool)>,
    audio: bool,
}

static BOOK: Mutex<Book> = Mutex::new(Book {
    calls: Vec::new(),
    audio: false,
});

fn book() -> MutexGuard<'static, Book> {
    BOOK.lock().unwrap_or_else(|e| e.into_inner())
}

/// Notes the call `id`, about to be reported or placed, the audio session
/// set up and handed to CallKit for it.
fn begin(id: &CallId, outgoing: bool) {
    let mut book = book();
    if !book.calls.iter().any(|(known, _)| known == id) {
        book.calls.push((id.clone(), outgoing));
    }
    viso_audio::hand_session_to_system(true);
}

/// Lets go of the call `id`, ended or refused.
fn forget(id: &CallId) {
    let mut book = book();
    book.calls.retain(|(known, _)| known != id);
    settle(&book);
}

/// Takes the audio session back once no call is left and CallKit has
/// deactivated it, or never activated it.
fn settle(book: &Book) {
    if book.calls.is_empty() && !book.audio {
        viso_audio::hand_session_to_system(false);
    }
}

pub(crate) enum System {
    /// CallKit's.
    Kit,
    /// The app's own screen, for a process whose calls CallKit does not
    /// take: one that is no app bundle (a test's), or on the simulator.
    Local(local::System),
}

impl System {
    pub(crate) fn new(config: &Config) -> System {
        if cfg!(target_abi = "sim") || NSBundle::mainBundle().bundleIdentifier().is_none() {
            return System::Local(local::System::new(config));
        }
        let config = config.clone();
        // Made at once, so a push that launched the app finds the provider
        // to ring its call.
        queue().exec_sync(move || {
            guarded(|| match kit() {
                Some(kit) => {
                    *kit.name.lock().unwrap_or_else(|e| e.into_inner()) = config.name.clone();
                    // SAFETY: a configuration for the provider, on its queue.
                    unsafe { kit.provider.setConfiguration(&configuration(&config)) };
                }
                None => {
                    let _ = KIT.set(OnQueue(Kit::new(&config)));
                }
            });
        });
        activity::install();
        System::Kit
    }

    pub(crate) fn report_incoming(&self, call: &IncomingCall, done: Done<()>) {
        if let System::Local(local) = self {
            return local.report_incoming(call, done);
        }
        let call = call.clone();
        on_queue(move || {
            let Some(kit) = kit() else {
                return done(Err(ServiceError::Unsupported));
            };
            begin(&call.id, false);
            let id = call.id.clone();
            report(kit, &call, move |error| match error {
                None => done(Ok(())),
                // A push of it rang it first.
                Some(error) if known_call(error) => done(Ok(())),
                Some(error) => {
                    forget(&id);
                    done(Err(failure(error)));
                }
            });
        });
    }

    pub(crate) fn start_outgoing(&self, call: &OutgoingCall, done: Done<()>) {
        if let System::Local(local) = self {
            return local.start_outgoing(call, done);
        }
        let call = call.clone();
        on_queue(move || {
            let Some(kit) = kit() else {
                return done(Err(ServiceError::Unsupported));
            };
            begin(&call.id, true);
            // SAFETY: an action made of a fresh id and handle.
            let action = unsafe {
                let action = CXStartCallAction::initWithCallUUID_handle(
                    CXStartCallAction::alloc(),
                    &uuid(&call.id),
                    &cx_handle(&call.handle),
                );
                action.setVideo(call.video);
                Retained::into_super(Retained::into_super(action))
            };
            let id = call.id.clone();
            request(kit, &action, move |error| match error {
                None => done(Ok(())),
                Some(error) => {
                    forget(&id);
                    done(Err(failure(error)));
                }
            });
        });
    }

    pub(crate) fn act(&self, id: &CallId, action: Action, done: Done<()>) {
        if let System::Local(local) = self {
            return local.act(id, action, done);
        }
        let id = id.clone();
        on_queue(move || {
            let Some(kit) = kit() else {
                return done(Err(ServiceError::Unsupported));
            };
            let uuid = uuid(&id);
            // SAFETY: each action is made of the call's id and what it
            // asks.
            let request_action: Retained<CXAction> = unsafe {
                match action {
                    Action::Answer => Retained::into_super(Retained::into_super(
                        CXAnswerCallAction::initWithCallUUID(CXAnswerCallAction::alloc(), &uuid),
                    )),
                    Action::HangUp => Retained::into_super(Retained::into_super(
                        CXEndCallAction::initWithCallUUID(CXEndCallAction::alloc(), &uuid),
                    )),
                    Action::Mute(muted) => Retained::into_super(Retained::into_super(
                        CXSetMutedCallAction::initWithCallUUID_muted(
                            CXSetMutedCallAction::alloc(),
                            &uuid,
                            muted,
                        ),
                    )),
                    Action::Hold(held) => Retained::into_super(Retained::into_super(
                        CXSetHeldCallAction::initWithCallUUID_onHold(
                            CXSetHeldCallAction::alloc(),
                            &uuid,
                            held,
                        ),
                    )),
                }
            };
            request(kit, &request_action, move |error| match error {
                None => done(Ok(())),
                // A call CallKit no longer knows is over all the same.
                Some(error) if action == Action::HangUp && unknown_call(error) => {
                    forget(&id);
                    SYSTEM.deliver(CallEvent::Ended(id));
                    done(Ok(()));
                }
                Some(error) => done(Err(failure(error))),
            });
        });
    }

    pub(crate) fn update(&self, id: &CallId, update: Update) {
        if let System::Local(local) = self {
            return local.update(id, update);
        }
        let id = id.clone();
        on_queue(move || {
            let Some(kit) = kit() else { return };
            let uuid = uuid(&id);
            let outgoing = book().calls.iter().any(|(known, out)| *known == id && *out);
            // SAFETY: reports of a call the provider was told of; a nil
            // date is now.
            unsafe {
                match update {
                    Update::Connecting if outgoing => kit
                        .provider
                        .reportOutgoingCallWithUUID_startedConnectingAtDate(&uuid, None),
                    Update::Connected if outgoing => kit
                        .provider
                        .reportOutgoingCallWithUUID_connectedAtDate(&uuid, None),
                    // A call that came in counts its time from the answer.
                    Update::Connecting | Update::Connected => {}
                    Update::Ended(reason) => {
                        kit.provider.reportCallWithUUID_endedAtDate_reason(
                            &uuid,
                            None,
                            ended_reason(reason),
                        );
                        forget(&id);
                    }
                }
            }
        });
    }

    pub(crate) fn push_token(&self) -> Reply<String> {
        match self {
            System::Kit => push::token(),
            System::Local(local) => local.push_token(),
        }
    }

    pub(crate) fn screen_off_at_ear(&self, on: bool) {
        if let System::Local(local) = self {
            return local.screen_off_at_ear(on);
        }
        on_main(move |mtm| UIDevice::currentDevice(mtm).setProximityMonitoringEnabled(on));
    }
}

impl Kit {
    fn new(config: &Config) -> Kit {
        let delegate = Delegate::new();
        // SAFETY: the provider, the controller and the registry made on
        // the queue they answer on, with the crate's delegate, which the
        // kit keeps alive.
        unsafe {
            let provider =
                CXProvider::initWithConfiguration(CXProvider::alloc(), &configuration(config));
            provider.setDelegate_queue(Some(ProtocolObject::from_ref(&*delegate)), Some(queue()));
            let controller = CXCallController::initWithQueue(CXCallController::alloc(), queue());
            let registry = push::registry(ProtocolObject::from_ref(&*delegate), queue());
            Kit {
                provider,
                controller,
                _delegate: delegate,
                _registry: registry,
                name: Mutex::new(config.name.clone()),
            }
        }
    }
}

/// The provider's configuration of `config`: the app's name is the
/// bundle's, which the system shows.
fn configuration(config: &Config) -> Retained<CXProviderConfiguration> {
    // SAFETY: a fresh configuration, set up before the provider takes it.
    unsafe {
        let configuration = CXProviderConfiguration::new();
        configuration.setSupportsVideo(config.video);
        configuration.setIncludesCallsInRecents(config.recents);
        configuration.setMaximumCallsPerCallGroup(1);
        let kinds = [
            CXHandleType::Generic,
            CXHandleType::PhoneNumber,
            CXHandleType::EmailAddress,
        ]
        .map(|kind| NSNumber::new_isize(kind.0));
        configuration.setSupportedHandleTypes(&NSSet::from_retained_slice(&kinds));
        if let Some(icon) = &config.icon {
            configuration.setIconTemplateImageData(Some(&NSData::with_bytes(icon)));
        }
        if let Some(ringtone) = &config.ringtone {
            configuration.setRingtoneSound(Some(&NSString::from_str(ringtone)));
        }
        configuration
    }
}

// By their text: the bytes' methods take the bytes in an encoding that
// differs from one Foundation to another.
fn uuid(id: &CallId) -> Retained<NSUUID> {
    NSUUID::from_string(&NSString::from_str(id.as_str())).unwrap_or_default()
}

fn call_id(uuid: &NSUUID) -> CallId {
    CallId::parse(&uuid.UUIDString().to_string()).unwrap_or_else(|| CallId::from_bytes([0; 16]))
}

fn cx_handle(handle: &Handle) -> Retained<CXHandle> {
    let kind = match handle.kind {
        HandleKind::Generic => CXHandleType::Generic,
        HandleKind::Phone => CXHandleType::PhoneNumber,
        HandleKind::Email => CXHandleType::EmailAddress,
    };
    // SAFETY: a handle of a kind and a string.
    unsafe {
        CXHandle::initWithType_value(CXHandle::alloc(), kind, &NSString::from_str(&handle.value))
    }
}

/// What the system's call screen shows of a call: one at a time, which
/// may be held and take the keypad's digits.
fn call_update(handle: &Handle, name: Option<&str>, video: bool) -> Retained<CXCallUpdate> {
    // SAFETY: a fresh update, set up before it is reported.
    unsafe {
        let update = CXCallUpdate::new();
        update.setRemoteHandle(Some(&cx_handle(handle)));
        update.setLocalizedCallerName(name.map(NSString::from_str).as_deref());
        update.setHasVideo(video);
        update.setSupportsHolding(true);
        update.setSupportsDTMF(true);
        update.setSupportsGrouping(false);
        update.setSupportsUngrouping(false);
        update
    }
}

fn ended_reason(reason: EndReason) -> CXCallEndedReason {
    match reason {
        EndReason::RemoteEnded => CXCallEndedReason::RemoteEnded,
        EndReason::Unanswered => CXCallEndedReason::Unanswered,
        EndReason::Failed => CXCallEndedReason::Failed,
        EndReason::AnsweredElsewhere => CXCallEndedReason::AnsweredElsewhere,
        EndReason::DeclinedElsewhere => CXCallEndedReason::DeclinedElsewhere,
    }
}

/// A completion block that hands `done` CallKit's error, if any, once.
fn completion(done: impl FnOnce(Option<&NSError>) + 'static) -> RcBlock<dyn Fn(*mut NSError)> {
    let done = Cell::new(Some(done));
    RcBlock::new(move |error: *mut NSError| {
        if let Some(done) = done.take() {
            // SAFETY: CallKit passes nil or an error, alive for the call.
            guarded(|| done(unsafe { error.as_ref() }));
        }
    })
}

/// Has the provider ring `call`, `done` told whether it does.
fn report(kit: &Kit, call: &IncomingCall, done: impl FnOnce(Option<&NSError>) + 'static) {
    let update = call_update(&call.handle, call.name.as_deref(), call.video);
    let block = completion(done);
    // SAFETY: a new call's id and update; CallKit copies the block.
    unsafe {
        kit.provider
            .reportNewIncomingCallWithUUID_update_completion(&uuid(&call.id), &update, &block);
    }
}

/// Asks the system for `action`, `done` told whether it takes it.
fn request(kit: &Kit, action: &CXAction, done: impl FnOnce(Option<&NSError>) + 'static) {
    let block = completion(done);
    // SAFETY: an action of the app's call; CallKit copies the block.
    unsafe {
        kit.controller
            .requestTransactionWithAction_completion(action, &block)
    };
}

/// Whether CallKit refused a call's action for not knowing the call.
fn unknown_call(error: &NSError) -> bool {
    // SAFETY: an immutable framework constant.
    let domain = unsafe { CXErrorDomainRequestTransaction };
    error.domain().isEqualToString(domain) && error.code() == 4
}

/// Whether CallKit refused a call for being reported already.
fn known_call(error: &NSError) -> bool {
    // SAFETY: an immutable framework constant.
    let domain = unsafe { CXErrorDomainIncomingCall };
    error.domain().isEqualToString(domain) && error.code() == 2
}

/// CallKit's refusal as a service error, told as its code means.
fn failure(error: &NSError) -> ServiceError {
    // SAFETY: immutable framework constants.
    let (incoming, transaction) =
        unsafe { (CXErrorDomainIncomingCall, CXErrorDomainRequestTransaction) };
    let domain = error.domain();
    let reason = if domain.isEqualToString(incoming) {
        match error.code() {
            1 => Some("the app is not entitled to report calls"),
            2 => Some("a call of this id is reported already"),
            3 => Some("do-not-disturb holds calls back"),
            4 => Some("the caller is blocked"),
            5 => Some("calls are held back while the screen is shared"),
            _ => None,
        }
    } else if domain.isEqualToString(transaction) {
        match error.code() {
            1 => Some("the app is not entitled to place calls"),
            4 => Some("the system knows no such call"),
            5 => Some("a call of this id is under way already"),
            6 => Some("the call cannot do that now"),
            7 => Some("too many calls are under way"),
            _ => None,
        }
    } else {
        None
    };
    ServiceError::Failed(match reason {
        Some(reason) => reason.to_owned(),
        None => error.localizedDescription().to_string(),
    })
}

/// Rings a call pushed while the app may not be running, at once, as iOS
/// requires of every VoIP push, and tells the app of it; `completion`, the
/// push's, is called once CallKit answered.
fn ring_pushed(kit: &Kit, call: IncomingCall, data: String, completion: RcBlock<dyn Fn()>) {
    // A call the app reported already, through its own signaling, is not
    // told again; CallKit refuses it as known.
    let known = SYSTEM.call(&call.id).is_some();
    begin(&call.id, false);
    let id = call.id.clone();
    report(kit, &call, move |error| {
        // The call did not ring: do-not-disturb, a blocked caller.
        if !known && error.is_some_and(|error| !known_call(error)) {
            forget(&id);
            SYSTEM.deliver(CallEvent::Missed(id));
        }
        completion.call(());
    });
    SYSTEM.deliver(CallEvent::Pushed { call, data });
}

/// Rings a pushed call that could not be read, as iOS requires, and ends
/// it at once as failed; `completion`, the push's, is called after.
fn ring_unreadable(kit: &Kit, completion: RcBlock<dyn Fn()>) {
    let name = kit.name.lock().unwrap_or_else(|e| e.into_inner()).clone();
    let call = IncomingCall::new(CallId::new(), Handle::generic(name.clone())).name(name);
    let uuid = uuid(&call.id);
    let provider = kit.provider.clone();
    let ended = move |_error: Option<&NSError>| {
        // SAFETY: the end of the call just reported, now.
        unsafe {
            provider.reportCallWithUUID_endedAtDate_reason(&uuid, None, CXCallEndedReason::Failed)
        };
        completion.call(());
    };
    report(kit, &call, ended);
}

/// The provider was reset: every call is over, and its sound. One still
/// ringing was missed, not declined.
fn reset() {
    for call in SYSTEM.calls() {
        SYSTEM.deliver(CallEvent::Missed(call.id));
    }
    let had_audio = {
        let mut book = book();
        book.calls.clear();
        std::mem::take(&mut book.audio)
    };
    if had_audio {
        viso_audio::system_session_active(false);
        SYSTEM.deliver(CallEvent::AudioStopped);
    }
    settle(&book());
}

/// CallKit activated the audio session for the calls, or deactivated it.
fn audio(active: bool) {
    book().audio = active;
    viso_audio::system_session_active(active);
    SYSTEM.deliver(if active {
        CallEvent::AudioStarted
    } else {
        CallEvent::AudioStopped
    });
    settle(&book());
}

/// Fulfills `action` and tells the app `event`, for a call the app knows;
/// fails it for one it does not.
fn perform(action: &CXAction, id: &CallId, event: CallEvent) {
    // SAFETY: the action the provider handed over, answered once.
    unsafe {
        if SYSTEM.call(id).is_some() {
            action.fulfill();
            SYSTEM.deliver(event);
        } else {
            action.fail();
        }
    }
}

/// Runs `f`, keeping a panic from unwinding into the framework.
fn guarded(f: impl FnOnce()) {
    let _ = catch_unwind(AssertUnwindSafe(f));
}

/// Runs `f` on the main thread: now when this is it, else on the main
/// queue.
fn on_main(f: impl FnOnce(MainThreadMarker) + Send + 'static) {
    match MainThreadMarker::new() {
        Some(mtm) => f(mtm),
        None => DispatchQueue::main().exec_async(move || {
            if let Some(mtm) = MainThreadMarker::new() {
                f(mtm);
            }
        }),
    }
}

define_class!(
    // SAFETY: NSObject has no subclassing requirements, and the delegate
    // has no ivars and no `Drop` impl.
    #[unsafe(super(NSObject))]
    #[name = "VisoCallDelegate"]
    struct Delegate;

    // SAFETY: NSObject conforms to the protocol, which needs nothing more.
    unsafe impl NSObjectProtocol for Delegate {}

    // SAFETY: each method has the signature its selector has in the
    // protocol; the audio session's is taken as any object.
    unsafe impl CXProviderDelegate for Delegate {
        #[unsafe(method(providerDidReset:))]
        fn did_reset(&self, _provider: &CXProvider) {
            guarded(reset);
        }

        #[unsafe(method(provider:performStartCallAction:))]
        fn perform_start(&self, provider: &CXProvider, action: &CXStartCallAction) {
            guarded(|| {
                // SAFETY: plain reads of the action the provider handed over.
                let uuid = unsafe { action.callUUID() };
                let id = call_id(&uuid);
                perform(action, &id, CallEvent::Started(id.clone()));
                // The call screen shows the name the app gave the call.
                if let Some(call) = SYSTEM.call(&id) {
                    let update = call_update(&call.handle, call.name.as_deref(), call.video);
                    // SAFETY: an update of the call just started.
                    unsafe { provider.reportCallWithUUID_updated(&uuid, &update) };
                }
            });
        }

        #[unsafe(method(provider:performAnswerCallAction:))]
        fn perform_answer(&self, _provider: &CXProvider, action: &CXAnswerCallAction) {
            guarded(|| {
                // SAFETY: a plain read of the action.
                let id = call_id(&*unsafe { action.callUUID() });
                perform(action, &id, CallEvent::Answered(id.clone()));
            });
        }

        #[unsafe(method(provider:performEndCallAction:))]
        fn perform_end(&self, _provider: &CXProvider, action: &CXEndCallAction) {
            guarded(|| {
                // SAFETY: a plain read of the action, then its answer.
                let id = call_id(&*unsafe { action.callUUID() });
                // SAFETY: the action the provider handed over, answered
                // once: a call ends whether or not the app knew it.
                unsafe { action.fulfill() };
                forget(&id);
                SYSTEM.deliver(CallEvent::Ended(id));
            });
        }

        #[unsafe(method(provider:performSetHeldCallAction:))]
        fn perform_held(&self, _provider: &CXProvider, action: &CXSetHeldCallAction) {
            guarded(|| {
                // SAFETY: plain reads of the action.
                let (id, held) = unsafe { (call_id(&action.callUUID()), action.isOnHold()) };
                perform(action, &id, CallEvent::Held(id.clone(), held));
            });
        }

        #[unsafe(method(provider:performSetMutedCallAction:))]
        fn perform_muted(&self, _provider: &CXProvider, action: &CXSetMutedCallAction) {
            guarded(|| {
                // SAFETY: plain reads of the action.
                let (id, muted) = unsafe { (call_id(&action.callUUID()), action.isMuted()) };
                perform(action, &id, CallEvent::Muted(id.clone(), muted));
            });
        }

        #[unsafe(method(provider:performPlayDTMFCallAction:))]
        fn perform_digits(&self, _provider: &CXProvider, action: &CXPlayDTMFCallAction) {
            guarded(|| {
                // SAFETY: plain reads of the action.
                let (id, digits) =
                    unsafe { (call_id(&action.callUUID()), action.digits().to_string()) };
                perform(action, &id, CallEvent::Digits(id.clone(), digits));
            });
        }

        #[unsafe(method(provider:didActivateAudioSession:))]
        fn did_activate(&self, _provider: &CXProvider, _session: &AnyObject) {
            guarded(|| audio(true));
        }

        #[unsafe(method(provider:didDeactivateAudioSession:))]
        fn did_deactivate(&self, _provider: &CXProvider, _session: &AnyObject) {
            guarded(|| audio(false));
        }
    }

    // SAFETY: each method has the signature its selector has in the
    // protocol.
    unsafe impl PKPushRegistryDelegate for Delegate {
        #[unsafe(method(pushRegistry:didUpdatePushCredentials:forType:))]
        fn did_update(
            &self,
            _registry: &PKPushRegistry,
            credentials: &PKPushCredentials,
            _kind: &NSString,
        ) {
            guarded(|| push::credentials(credentials));
        }

        #[unsafe(method(pushRegistry:didInvalidatePushTokenForType:))]
        fn did_invalidate(&self, _registry: &PKPushRegistry, _kind: &NSString) {
            guarded(push::invalidated);
        }

        #[unsafe(method(pushRegistry:didReceiveIncomingPushWithPayload:forType:withCompletionHandler:))]
        fn did_receive(
            &self,
            _registry: &PKPushRegistry,
            payload: &PKPushPayload,
            _kind: &NSString,
            completion: &DynBlock<dyn Fn()>,
        ) {
            let completion = completion.copy();
            let unanswered = completion.clone();
            let rang = catch_unwind(AssertUnwindSafe(|| {
                let Some(kit) = kit() else {
                    return false;
                };
                match push::pushed(payload) {
                    (Some(call), data) => ring_pushed(kit, call, data, completion),
                    (None, _) => ring_unreadable(kit, completion),
                }
                true
            }));
            if !matches!(rang, Ok(true)) {
                unanswered.call(());
            }
        }
    }
);

impl Delegate {
    fn new() -> Retained<Self> {
        // SAFETY: `init` is NSObject's designated initializer.
        unsafe { msg_send![Self::alloc(), init] }
    }
}
