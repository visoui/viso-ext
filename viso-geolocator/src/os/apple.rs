//! macOS and iOS: Core Location, every `CLLocationManager` living on one
//! thread of the crate's, which runs its own run loop: Core Location
//! answers a manager on the run loop of the thread that made it, and this
//! one waits on nothing else. Calls post a command to the thread and return
//! a reply at once; a manager's delegate answers it from the run loop.
//!
//! The permission asked for is "when in use", which on macOS is the one
//! there is. The app's bundle must name why it locates
//! (`NSLocationWhenInUseUsageDescription`, `NSLocationUsageDescription` on
//! macOS); a program without one gets no prompt, so a request it makes
//! answers [`ServiceError::Unsupported`] instead of waiting forever.

use std::cell::RefCell;
use std::collections::{HashMap, VecDeque};
use std::ffi::c_void;
use std::ptr;
use std::sync::{Mutex, OnceLock, mpsc};
use std::time::{Duration, Instant, SystemTime};

use objc2::rc::Retained;
use objc2::runtime::{NSObject, NSObjectProtocol, ProtocolObject};
use objc2::{AnyThread, DefinedClass, define_class, msg_send, sel};
use objc2_core_foundation::{
    CFRetained, CFRunLoop, CFRunLoopSource, CFRunLoopSourceContext, kCFRunLoopDefaultMode,
};
use objc2_core_location::{
    CLAuthorizationStatus, CLError, CLLocation, CLLocationManager, CLLocationManagerDelegate,
    kCLLocationAccuracyBest, kCLLocationAccuracyBestForNavigation,
    kCLLocationAccuracyHundredMeters, kCLLocationAccuracyKilometer,
    kCLLocationAccuracyNearestTenMeters, kCLLocationAccuracyThreeKilometers,
};
use objc2_foundation::{NSArray, NSBundle, NSError, NSString, NSURL};
use viso_common::{Completer, PermissionState, Reply, ServiceError, ServiceResult, reply};

use super::Settings;
use crate::watch::Sink;
use crate::{LocationAccuracy, LocationSettings, Position};

/// What the crate's thread is asked to do.
enum Command {
    Permission(Completer<PermissionState>),
    Request(Completer<PermissionState>),
    Enabled(Completer<bool>),
    Current {
        accuracy: LocationAccuracy,
        timeout: Duration,
        completer: Completer<Position>,
    },
    Last(Completer<Option<Position>>),
    Watch {
        id: u64,
        settings: LocationSettings,
        sink: Sink,
    },
    Unwatch(u64),
}

impl Command {
    /// Answer the command with `error`, as when the thread is not there.
    fn fail(self, error: ServiceError) {
        match self {
            Command::Permission(completer) | Command::Request(completer) => {
                completer.complete(Err(error))
            }
            Command::Enabled(completer) => completer.complete(Err(error)),
            Command::Current { completer, .. } => completer.complete(Err(error)),
            Command::Last(completer) => completer.complete(Err(error)),
            Command::Watch { sink, .. } => sink.end(error),
            Command::Unwatch(_) => {}
        }
    }
}

/// The crate's thread, as other threads reach it.
struct Worker {
    commands: Mutex<Vec<Command>>,
    run_loop: CFRetained<CFRunLoop>,
    source: CFRetained<CFRunLoopSource>,
}

// SAFETY: other threads only signal the source and wake the run loop,
// which Core Foundation allows from any thread; the commands are behind a
// lock.
unsafe impl Send for Worker {}
// SAFETY: as above.
unsafe impl Sync for Worker {}

/// The run loop and its command source, handed from the new thread.
struct Handles(CFRetained<CFRunLoop>, CFRetained<CFRunLoopSource>);

// SAFETY: as for `Worker`: both are only signalled and woken elsewhere.
unsafe impl Send for Handles {}

static WORKER: OnceLock<Option<Worker>> = OnceLock::new();

/// Post `command` to the crate's thread, starting it on first use.
fn send(command: Command) {
    let Some(worker) = WORKER.get_or_init(start) else {
        return command.fail(ServiceError::Failed(
            "the location thread could not start".into(),
        ));
    };
    worker
        .commands
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .push(command);
    worker.source.signal();
    worker.run_loop.wake_up();
}

/// Start the thread: a run loop with a source the commands signal, run
/// until the process ends, waking for each command and each deadline.
fn start() -> Option<Worker> {
    let (handles, handed) = mpsc::channel();
    std::thread::Builder::new()
        .name("viso-geolocator".into())
        .spawn(move || {
            let Some(run_loop) = CFRunLoop::current() else {
                return;
            };
            let mut context = CFRunLoopSourceContext {
                version: 0,
                info: ptr::null_mut(),
                retain: None,
                release: None,
                copyDescription: None,
                equal: None,
                hash: None,
                schedule: None,
                cancel: None,
                perform: Some(perform),
            };
            // SAFETY: a version 0 source context, copied by the call; the
            // source keeps no pointer into it.
            let Some(source) = (unsafe { CFRunLoopSource::new(None, 0, &mut context) }) else {
                return;
            };
            // SAFETY: Core Foundation's constant, alive for the program.
            let mode = unsafe { kCFRunLoopDefaultMode };
            run_loop.add_source(Some(&source), mode);
            if handles.send(Handles(run_loop, source)).is_err() {
                return;
            }
            loop {
                let wait = STATE.with(|state| state.borrow().wait(Instant::now()));
                CFRunLoop::run_in_mode(mode, wait.as_secs_f64(), false);
                STATE.with(|state| state.borrow_mut().expire(Instant::now()));
                pump();
            }
        })
        .ok()?;
    let Handles(run_loop, source) = handed.recv().ok()?;
    Some(Worker {
        commands: Mutex::new(Vec::new()),
        run_loop,
        source,
    })
}

/// The command source's callout, on the crate's thread: run what was
/// posted, then return from the run loop so the next deadline is waited
/// for.
unsafe extern "C-unwind" fn perform(_info: *mut c_void) {
    let commands = match WORKER.get() {
        Some(Some(worker)) => {
            std::mem::take(&mut *worker.commands.lock().unwrap_or_else(|e| e.into_inner()))
        }
        _ => return,
    };
    for command in commands {
        STATE.with(|state| state.borrow_mut().command(command));
        pump();
    }
    if let Some(run_loop) = CFRunLoop::current() {
        run_loop.stop();
    }
}

/// What a manager's delegate heard.
enum Event {
    Locations(u64, Vec<Position>),
    Failed(u64, ServiceError, bool),
    Authorization(u64, CLAuthorizationStatus),
}

thread_local! {
    /// The managers and who waits on them, on the crate's thread.
    static STATE: RefCell<State> = RefCell::new(State::default());
    /// What the delegates heard, until the state is free to take it: Core
    /// Location may call a delegate while a command is being run.
    static EVENTS: RefCell<VecDeque<Event>> = const { RefCell::new(VecDeque::new()) };
}

/// Hand the state what the delegates heard, unless it is in use, in which
/// case whoever uses it pumps after.
fn pump() {
    loop {
        let Some(event) = EVENTS.with(|events| events.borrow_mut().pop_front()) else {
            return;
        };
        let handled = STATE.with(|state| match state.try_borrow_mut() {
            Ok(mut state) => {
                state.event(event);
                None
            }
            Err(_) => Some(event),
        });
        if let Some(event) = handled {
            EVENTS.with(|events| events.borrow_mut().push_front(event));
            return;
        }
    }
}

/// Queue what a delegate heard and hand it on.
fn heard(event: Event) {
    EVENTS.with(|events| events.borrow_mut().push_back(event));
    pump();
}

/// A manager and the delegate it answers, which it holds weakly.
struct Managed {
    manager: Retained<CLLocationManager>,
    _delegate: Retained<Delegate>,
}

impl Managed {
    fn new(id: u64) -> Managed {
        // SAFETY: a new manager on this thread, whose run loop it answers
        // on.
        let manager = unsafe { CLLocationManager::new() };
        let delegate = Delegate::new(id);
        // SAFETY: the delegate lives as long as the manager, in this
        // value.
        unsafe { manager.setDelegate(Some(ProtocolObject::from_ref(&*delegate))) };
        Managed {
            manager,
            _delegate: delegate,
        }
    }
}

impl Drop for Managed {
    fn drop(&mut self) {
        // SAFETY: the manager's own methods, on its thread.
        unsafe {
            self.manager.stopUpdatingLocation();
            self.manager.setDelegate(None);
        }
    }
}

struct Shot {
    managed: Managed,
    completer: Completer<Position>,
    deadline: Instant,
}

struct Watching {
    _managed: Managed,
    sink: Sink,
}

#[derive(Default)]
struct State {
    next: u64,
    /// The manager the permission is being asked through, and its id.
    asking: Option<(u64, Managed)>,
    /// The requests waiting on the user's answer.
    waiting: Vec<Completer<PermissionState>>,
    shots: HashMap<u64, Shot>,
    watches: HashMap<u64, Watching>,
}

impl State {
    fn id(&mut self) -> u64 {
        self.next += 1;
        self.next
    }

    /// How long the run loop may sleep: until the nearest deadline.
    fn wait(&self, now: Instant) -> Duration {
        self.shots
            .values()
            .map(|shot| shot.deadline.saturating_duration_since(now))
            .min()
            .unwrap_or(Duration::from_secs(3600))
    }

    /// Fail the fixes whose time ran out.
    fn expire(&mut self, now: Instant) {
        let late: Vec<u64> = self
            .shots
            .iter()
            .filter(|(_, shot)| shot.deadline <= now)
            .map(|(id, _)| *id)
            .collect();
        for id in late {
            if let Some(shot) = self.shots.remove(&id) {
                shot.completer.complete(Err(ServiceError::TimedOut));
            }
        }
    }

    fn command(&mut self, command: Command) {
        match command {
            Command::Permission(completer) => completer.complete(Ok(state(status()))),
            Command::Request(completer) => self.request(completer),
            Command::Enabled(completer) => completer.complete(Ok(enabled())),
            Command::Current {
                accuracy,
                timeout,
                completer,
            } => {
                if let Err(error) = readable() {
                    return completer.complete(Err(error));
                }
                let id = self.id();
                let managed = Managed::new(id);
                // SAFETY: the manager's own methods, on its thread.
                unsafe {
                    managed.manager.setDesiredAccuracy(desired(accuracy));
                    managed.manager.requestLocation();
                }
                self.shots.insert(
                    id,
                    Shot {
                        managed,
                        completer,
                        deadline: Instant::now() + timeout,
                    },
                );
            }
            Command::Last(completer) => completer.complete(readable().map(|()| {
                // SAFETY: a transient manager's cached fix, read on its
                // thread.
                let location = unsafe { CLLocationManager::new().location() };
                location.map(|location| position(&location))
            })),
            Command::Watch { id, settings, sink } => {
                match readable() {
                    Err(ServiceError::Disabled) => sink.error(ServiceError::Disabled),
                    Err(error) => return sink.end(error),
                    Ok(()) => {}
                }
                let managed = Managed::new(id);
                // SAFETY: the manager's own methods, on its thread.
                unsafe {
                    managed
                        .manager
                        .setDesiredAccuracy(desired(settings.accuracy));
                    if settings.distance_filter > 0.0 {
                        managed.manager.setDistanceFilter(settings.distance_filter);
                    }
                    managed.manager.startUpdatingLocation();
                }
                self.watches.insert(
                    id,
                    Watching {
                        _managed: managed,
                        sink,
                    },
                );
            }
            Command::Unwatch(id) => {
                self.watches.remove(&id);
            }
        }
    }

    /// Ask the user, unless the permission is decided; one prompt answers
    /// every request made while it is up.
    fn request(&mut self, completer: Completer<PermissionState>) {
        let now = status();
        if now != CLAuthorizationStatus::NotDetermined {
            return completer.complete(Ok(state(now)));
        }
        if !explains_location() {
            return completer.complete(Err(ServiceError::Unsupported));
        }
        self.waiting.push(completer);
        if self.asking.is_none() {
            let id = self.id();
            let managed = Managed::new(id);
            // SAFETY: the manager's own method, on its thread.
            unsafe { managed.manager.requestWhenInUseAuthorization() };
            self.asking = Some((id, managed));
        }
    }

    fn event(&mut self, event: Event) {
        match event {
            Event::Authorization(id, status) => {
                if status == CLAuthorizationStatus::NotDetermined {
                    return;
                }
                if self
                    .asking
                    .as_ref()
                    .is_some_and(|(asking, _)| *asking == id)
                {
                    self.asking = None;
                    for completer in self.waiting.drain(..) {
                        completer.complete(Ok(state(status)));
                    }
                }
                if state(status) == PermissionState::Denied {
                    if let Some(watch) = self.watches.remove(&id) {
                        watch.sink.end(ServiceError::Denied);
                    }
                    if let Some(shot) = self.shots.remove(&id) {
                        shot.completer.complete(Err(ServiceError::Denied));
                    }
                }
            }
            Event::Locations(id, positions) => {
                if let Some(shot) = self.shots.remove(&id) {
                    match positions.last() {
                        Some(position) => shot.completer.complete(Ok(*position)),
                        None => {
                            self.shots.insert(id, shot);
                        }
                    }
                } else if let Some(watch) = self.watches.get(&id) {
                    for position in positions {
                        watch.sink.position(position);
                    }
                }
            }
            Event::Failed(id, error, unknown) => {
                if let Some(shot) = self.shots.remove(&id) {
                    drop(shot.managed);
                    shot.completer.complete(Err(error));
                } else if error == ServiceError::Denied {
                    if let Some(watch) = self.watches.remove(&id) {
                        watch.sink.end(error);
                    }
                } else if let Some(watch) = self.watches.get(&id)
                    && !unknown
                {
                    // A watch goes on through a fix it could not take yet.
                    watch.sink.error(error);
                }
            }
        }
    }
}

define_class!(
    // SAFETY: `NSObject` has no subclassing requirements, and the class has
    // no `Drop` of its own.
    #[unsafe(super(NSObject))]
    #[name = "VisoGeolocatorDelegate"]
    #[ivars = u64]
    struct Delegate;

    // SAFETY: `NSObjectProtocol` has no requirements of its own.
    unsafe impl NSObjectProtocol for Delegate {}

    // SAFETY: each method has the signature the protocol declares.
    unsafe impl CLLocationManagerDelegate for Delegate {
        #[unsafe(method(locationManager:didUpdateLocations:))]
        fn did_update(&self, _manager: &CLLocationManager, locations: &NSArray<CLLocation>) {
            let positions = locations
                .iter()
                .map(|location| position(&location))
                .collect();
            heard(Event::Locations(*self.ivars(), positions));
        }

        #[unsafe(method(locationManager:didFailWithError:))]
        fn did_fail(&self, _manager: &CLLocationManager, error: &NSError) {
            let code = CLError(error.code());
            let (error, unknown) = match code {
                CLError::Denied => (ServiceError::Denied, false),
                CLError::LocationUnknown => (
                    ServiceError::Failed("the location is not known yet".into()),
                    true,
                ),
                _ => (
                    ServiceError::Failed(error.localizedDescription().to_string()),
                    false,
                ),
            };
            heard(Event::Failed(*self.ivars(), error, unknown));
        }

        #[unsafe(method(locationManagerDidChangeAuthorization:))]
        fn did_change_authorization(&self, manager: &CLLocationManager) {
            // SAFETY: the manager's own property, read on its thread.
            let status = unsafe { manager.authorizationStatus() };
            heard(Event::Authorization(*self.ivars(), status));
        }

        // What systems before macOS 11 and iOS 14 call instead.
        #[unsafe(method(locationManager:didChangeAuthorizationStatus:))]
        fn did_change_authorization_status(
            &self,
            _manager: &CLLocationManager,
            status: CLAuthorizationStatus,
        ) {
            heard(Event::Authorization(*self.ivars(), status));
        }
    }
);

impl Delegate {
    fn new(id: u64) -> Retained<Delegate> {
        let this = Delegate::alloc().set_ivars(id);
        // SAFETY: `NSObject`'s `init` on the allocated instance.
        unsafe { msg_send![super(this), init] }
    }
}

/// The app's authorization, read through a transient manager.
fn status() -> CLAuthorizationStatus {
    // SAFETY: a new manager on this thread; the instance property where the
    // system has it, else the class method that came before it.
    unsafe {
        let manager = CLLocationManager::new();
        if manager.respondsToSelector(sel!(authorizationStatus)) {
            manager.authorizationStatus()
        } else {
            #[allow(deprecated)]
            CLLocationManager::authorizationStatus_class()
        }
    }
}

fn state(status: CLAuthorizationStatus) -> PermissionState {
    match status {
        CLAuthorizationStatus::NotDetermined => PermissionState::Prompt,
        CLAuthorizationStatus::AuthorizedAlways | CLAuthorizationStatus::AuthorizedWhenInUse => {
            PermissionState::Granted
        }
        _ => PermissionState::Denied,
    }
}

/// Whether the location services are on.
fn enabled() -> bool {
    // SAFETY: a class method reading the system's setting, off the main
    // thread, where Apple asks it be read.
    unsafe { CLLocationManager::locationServicesEnabled_class() }
}

/// Whether a fix may be taken now: the services on and the permission
/// granted.
fn readable() -> ServiceResult<()> {
    if !enabled() {
        return Err(ServiceError::Disabled);
    }
    match state(status()) {
        PermissionState::Granted => Ok(()),
        _ => Err(ServiceError::Denied),
    }
}

/// Whether the app's bundle names why it locates, without which the system
/// shows no prompt.
fn explains_location() -> bool {
    let bundle = NSBundle::mainBundle();
    let keys: &[&str] = if cfg!(target_os = "macos") {
        &[
            "NSLocationUsageDescription",
            "NSLocationWhenInUseUsageDescription",
        ]
    } else {
        &["NSLocationWhenInUseUsageDescription"]
    };
    keys.iter().any(|key| {
        bundle
            .objectForInfoDictionaryKey(&NSString::from_str(key))
            .is_some()
    })
}

/// Core Location's accuracy nearest `accuracy`.
fn desired(accuracy: LocationAccuracy) -> f64 {
    // SAFETY: Core Location's constants, alive for the program.
    unsafe {
        match accuracy {
            LocationAccuracy::Lowest => kCLLocationAccuracyThreeKilometers,
            LocationAccuracy::Low => kCLLocationAccuracyKilometer,
            LocationAccuracy::Medium => kCLLocationAccuracyHundredMeters,
            LocationAccuracy::High => kCLLocationAccuracyNearestTenMeters,
            LocationAccuracy::Best => kCLLocationAccuracyBest,
            LocationAccuracy::BestForNavigation => kCLLocationAccuracyBestForNavigation,
        }
    }
}

/// A fix as Core Location reports it, its negative values unknown.
fn position(location: &CLLocation) -> Position {
    let known = |value: f64| (value >= 0.0).then_some(value);
    // SAFETY: the location's own properties; `sourceInformation` only where
    // the system has it.
    unsafe {
        let coordinate = location.coordinate();
        let mut position = Position::new(coordinate.latitude, coordinate.longitude);
        position.accuracy = location.horizontalAccuracy().max(0.0);
        let vertical = location.verticalAccuracy();
        if vertical > 0.0 {
            position.altitude = Some(location.altitude());
            position.altitude_accuracy = Some(vertical);
        }
        position.heading = known(location.course());
        position.heading_accuracy = position.heading.and(known(location.courseAccuracy()));
        position.speed = known(location.speed());
        position.speed_accuracy = position.speed.and(known(location.speedAccuracy()));
        let seconds = location.timestamp().timeIntervalSince1970();
        if seconds.is_finite() && seconds > 0.0 {
            position.timestamp = SystemTime::UNIX_EPOCH + Duration::from_secs_f64(seconds);
        }
        if location.respondsToSelector(sel!(sourceInformation)) {
            position.is_mocked = location
                .sourceInformation()
                .is_some_and(|source| source.isSimulatedBySoftware());
        }
        position
    }
}

pub(crate) fn permission() -> Reply<PermissionState> {
    let (completer, reply) = reply();
    send(Command::Permission(completer));
    reply
}

pub(crate) fn request_permission() -> Reply<PermissionState> {
    let (completer, reply) = reply();
    send(Command::Request(completer));
    reply
}

pub(crate) fn service_enabled() -> Reply<bool> {
    let (completer, reply) = reply();
    send(Command::Enabled(completer));
    reply
}

pub(crate) fn current_position(accuracy: LocationAccuracy, timeout: Duration) -> Reply<Position> {
    let (completer, reply) = reply();
    send(Command::Current {
        accuracy,
        timeout,
        completer,
    });
    reply
}

pub(crate) fn last_known_position() -> Reply<Option<Position>> {
    let (completer, reply) = reply();
    send(Command::Last(completer));
    reply
}

pub(crate) fn watch(settings: LocationSettings, sink: Sink) -> impl FnOnce() + Send + 'static {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1 << 32);
    let id = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    send(Command::Watch { id, settings, sink });
    move || send(Command::Unwatch(id))
}

#[cfg(target_os = "macos")]
pub(crate) fn open_settings(settings: Settings) -> ServiceResult<()> {
    use objc2_app_kit::NSWorkspace;
    // The location privacy pane holds both the switch and each app's leave.
    let _ = settings;
    let url = NSURL::URLWithString(&NSString::from_str(
        "x-apple.systempreferences:com.apple.preference.security?Privacy_LocationServices",
    ))
    .ok_or_else(|| ServiceError::Failed("no settings URL".into()))?;
    if NSWorkspace::sharedWorkspace().openURL(&url) {
        Ok(())
    } else {
        Err(ServiceError::Failed("the settings did not open".into()))
    }
}

#[cfg(target_os = "ios")]
pub(crate) fn open_settings(settings: Settings) -> ServiceResult<()> {
    use objc2::MainThreadMarker;
    use objc2_foundation::NSDictionary;
    use objc2_ui_kit::{UIApplication, UIApplicationOpenSettingsURLString};
    // iOS links to no page of the location services: the app's own holds
    // its leave, and the way to the switch.
    let _ = settings;
    dispatch2::DispatchQueue::main().exec_async(|| {
        let Some(mtm) = MainThreadMarker::new() else {
            return;
        };
        // SAFETY: UIKit's constant, and an empty options dictionary of the
        // type the method takes.
        unsafe {
            let Some(url) = NSURL::URLWithString(UIApplicationOpenSettingsURLString) else {
                return;
            };
            UIApplication::sharedApplication(mtm).openURL_options_completionHandler(
                &url,
                &NSDictionary::new(),
                None,
            );
        }
    });
    Ok(())
}

#[cfg(not(any(target_os = "macos", target_os = "ios")))]
pub(crate) fn open_settings(_settings: Settings) -> ServiceResult<()> {
    Err(ServiceError::Unsupported)
}
