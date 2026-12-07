//! Calls the user places from the system's call log or a contact: the app
//! opens, or launches, with a user activity carrying the call's intent.
//! UIKit hands it to the application's delegate or, where the app has
//! scenes, to the scene's delegate, on launch with the options the scene
//! connects with.
//!
//! The crate adds its methods to those delegates' classes at run time,
//! calling on to any implementation a class had, before UIKit asks them:
//! the application's delegate as the application is given it, through the
//! application's `setDelegate:`; a scene's delegate as UIKit reads its class
//! from the scene's configuration, which it does for every scene it
//! connects, new or restored. Both hooks are the crate's from the moment the
//! app loads; a delegate given before, the application's or a scene's
//! connected already, is reached as the app makes its
//! [`Calls`](crate::Calls).

use std::cell::RefCell;
use std::ffi::CStr;
use std::ptr;
use std::sync::{Mutex, MutexGuard, OnceLock};

use objc2::rc::Retained;
use objc2::runtime::{AnyClass, AnyObject, Bool, Imp, Sel};
use objc2::{ClassType, ffi, msg_send, sel};
use objc2_foundation::{NSArray, NSSet, NSString};
use objc2_ui_kit::{UIApplication, UISceneConfiguration, UIWindowSceneSessionRoleApplication};

use super::{guarded, on_main};
use crate::ledger::SYSTEM;
use crate::{CallEvent, Handle, HandleKind};

// The intents a call from the call log carries.
#[link(name = "Intents", kind = "framework")]
unsafe extern "C" {}

/// `setDelegate:`.
type SetDelegate = unsafe extern "C-unwind" fn(*mut AnyObject, Sel, *mut AnyObject);
/// `delegateClass`.
type DelegateClass = unsafe extern "C-unwind" fn(*mut AnyObject, Sel) -> *const AnyClass;
/// `application:continueUserActivity:restorationHandler:`.
type AppContinue = unsafe extern "C-unwind" fn(
    *mut AnyObject,
    Sel,
    *mut AnyObject,
    *mut AnyObject,
    *mut AnyObject,
) -> Bool;
/// `scene:willConnectToSession:options:`.
type SceneConnect = unsafe extern "C-unwind" fn(
    *mut AnyObject,
    Sel,
    *mut AnyObject,
    *mut AnyObject,
    *mut AnyObject,
);
/// `scene:continueUserActivity:`.
type SceneContinue =
    unsafe extern "C-unwind" fn(*mut AnyObject, Sel, *mut AnyObject, *mut AnyObject);

/// The implementations the crate's methods call on to: the application's
/// `setDelegate:`, a scene configuration's `delegateClass`, the
/// application delegate's.
static APP_SET_DELEGATE: OnceLock<Option<Imp>> = OnceLock::new();
static DELEGATE_CLASS: OnceLock<Option<Imp>> = OnceLock::new();
static CONTINUED: OnceLock<Option<Imp>> = OnceLock::new();

/// What a class given one of the crate's methods had for it before.
#[derive(Clone, Copy)]
enum Had {
    /// An implementation, its own or one it inherited.
    Imp(Imp),
    /// None.
    Nothing,
    /// The crate's, inherited from a class above given it first: that
    /// class's says what came before.
    Ours,
}

impl Had {
    fn of(previous: Option<Imp>, ours: Imp) -> Had {
        match previous {
            Some(imp) if imp as usize == ours as usize => Had::Ours,
            Some(imp) => Had::Imp(imp),
            None => Had::Nothing,
        }
    }
}

/// A scene delegate's class given the crate's methods, with the
/// implementations it had.
struct SceneClass {
    class: &'static AnyClass,
    connected: Had,
    continued: Had,
}

thread_local! {
    /// The scene delegate methods the crate's are calling on, innermost
    /// last: the object, the selector, and the class whose implementation
    /// runs.
    static CALLING: RefCell<Vec<(usize, Sel, &'static AnyClass)>> =
        const { RefCell::new(Vec::new()) };
}

/// A call on to a class's implementation, in [`CALLING`] while it runs.
struct Calling;

impl Calling {
    fn enter(this: &AnyObject, cmd: Sel, class: &'static AnyClass) -> Calling {
        CALLING.with(|calling| {
            calling
                .borrow_mut()
                .push((ptr::from_ref(this) as usize, cmd, class))
        });
        Calling
    }
}

impl Drop for Calling {
    fn drop(&mut self) {
        CALLING.with(|calling| calling.borrow_mut().pop());
    }
}

static SCENES: Mutex<Vec<SceneClass>> = Mutex::new(Vec::new());

fn scenes() -> MutexGuard<'static, Vec<SceneClass>> {
    SCENES.lock().unwrap_or_else(|e| e.into_inner())
}

fn as_imp<F: Copy>(f: F) -> Imp {
    // SAFETY: `F` is one of the method pointer types above, the size of
    // any function pointer.
    unsafe { std::mem::transmute_copy(&f) }
}

/// Gives the application its `setDelegate:` and scene configurations their
/// `delegateClass` as the app loads.
#[used]
#[unsafe(link_section = "__DATA,__mod_init_func")]
static AT_LOAD: extern "C" fn() = at_load;

extern "C" fn at_load() {
    guarded(|| {
        // SAFETY: each implementation has the signature the type encoding
        // gives, the selector's.
        let (app, scene) = unsafe {
            (
                hook(
                    UIApplication::class(),
                    sel!(setDelegate:),
                    as_imp(app_set_delegate as SetDelegate),
                    c"v@:@",
                ),
                hook(
                    UISceneConfiguration::class(),
                    sel!(delegateClass),
                    as_imp(delegate_class as DelegateClass),
                    c"#@:",
                ),
            )
        };
        let _ = APP_SET_DELEGATE.set(app);
        let _ = DELEGATE_CLASS.set(scene);
    });
}

/// Gives the delegates set before the app loaded the crate's methods, on
/// the main thread: the application's, and those of the scenes connected.
pub(super) fn install() {
    on_main(|_| guarded(install_now));
}

fn install_now() {
    // SAFETY: the shared application, on the main thread, where it is.
    let app: *mut AnyObject = unsafe { msg_send![UIApplication::class(), sharedApplication] };
    let Some(app) = (unsafe { app.as_ref() }) else {
        return;
    };
    // SAFETY: the application's delegate, or nil.
    let delegate: Option<Retained<AnyObject>> = unsafe { msg_send![app, delegate] };
    if let Some(delegate) = delegate
        && hook_application(delegate.class())
    {
        // The application checks what its delegate responds to as it is
        // set: set it again. The property does not retain, and UIKit lets
        // go of the delegate it made once another is set: it is kept alive
        // for the process, as it was.
        let _ = Retained::into_raw(delegate.clone());
        let none: *mut AnyObject = ptr::null_mut();
        // SAFETY: the shared application, on the main thread.
        unsafe {
            let _: () = msg_send![app, setDelegate: none];
            let _: () = msg_send![app, setDelegate: &*delegate];
        }
    }
    // SAFETY: the application's scenes, each with its delegate.
    let scenes: Option<Retained<NSSet<AnyObject>>> = unsafe { msg_send![app, connectedScenes] };
    for scene in scenes
        .iter()
        .flat_map(|scenes| scenes.allObjects().to_vec())
    {
        // SAFETY: a scene's delegate, or nil.
        let delegate: Option<Retained<AnyObject>> = unsafe { msg_send![&*scene, delegate] };
        if let Some(delegate) = delegate {
            hook_scene(delegate.class());
        }
    }
}

/// Gives the application delegate's class the crate's method, once;
/// whether that added one the class had not, which the application sees
/// only as its delegate is set.
fn hook_application(class: &'static AnyClass) -> bool {
    static HOOKED: Mutex<bool> = Mutex::new(false);
    let mut hooked = HOOKED.lock().unwrap_or_else(|e| e.into_inner());
    if std::mem::replace(&mut *hooked, true) {
        return false;
    }
    let selector = sel!(application:continueUserActivity:restorationHandler:);
    let had = class.responds_to(selector);
    // SAFETY: the implementation has the signature the type encoding
    // gives, the selector's.
    let previous = unsafe {
        hook(
            class,
            selector,
            as_imp(app_continue as AppContinue),
            c"B@:@@@?",
        )
    };
    let _ = CONTINUED.set(previous);
    !had
}

/// Gives a scene delegate's class the crate's methods, once.
fn hook_scene(class: &'static AnyClass) {
    let connect = (
        sel!(scene:willConnectToSession:options:),
        as_imp(scene_connect as SceneConnect),
    );
    let resume = (
        sel!(scene:continueUserActivity:),
        as_imp(scene_continue as SceneContinue),
    );
    let mut scenes = scenes();
    if scenes.iter().any(|known| ptr::eq(known.class, class)) {
        return;
    }
    // A class under one given the methods has them already.
    if class
        .instance_method(resume.0)
        .is_some_and(|method| method.implementation() as usize == resume.1 as usize)
    {
        return;
    }
    // SAFETY: each implementation has the signature the type encoding
    // gives, the selector's.
    let (connected, continued) = unsafe {
        (
            hook(class, connect.0, connect.1, c"v@:@@@"),
            hook(class, resume.0, resume.1, c"v@:@@"),
        )
    };
    scenes.push(SceneClass {
        class,
        connected: Had::of(connected, connect.1),
        continued: Had::of(continued, resume.1),
    });
}

/// Gives `class` the method `sel` as `imp`, and answers the implementation
/// it replaces, its own or the one it inherited.
///
/// # Safety
///
/// `imp` has the signature `types` encodes, which is the selector's.
unsafe fn hook(class: &AnyClass, sel: Sel, imp: Imp, types: &CStr) -> Option<Imp> {
    let previous = class.instance_method(sel).map(|m| m.implementation());
    let class = ptr::from_ref(class).cast_mut();
    // SAFETY: the caller's contract; adding fails only where the class has
    // the method itself, which is then replaced.
    unsafe {
        if !ffi::class_addMethod(class, sel, imp, types.as_ptr()).as_bool() {
            ffi::class_replaceMethod(class, sel, imp, types.as_ptr());
        }
    }
    previous
}

/// The implementation `slot` holds, as the method type `F`.
///
/// # Safety
///
/// `F` is the type of the method whose implementation the slot holds.
unsafe fn previous<F: Copy>(slot: &OnceLock<Option<Imp>>) -> Option<F> {
    let imp = slot.get().copied().flatten()?;
    // SAFETY: the caller's contract; `F` is a function pointer.
    Some(unsafe { std::mem::transmute_copy(&imp) })
}

/// What the crate's method `cmd` calls on to for `this`: the
/// implementation the nearest class given the crate's methods had before,
/// as `which` picks it, with that class. Where the call is one such an
/// implementation made back into the crate's (a call to its superclass's
/// method), the search starts above the class whose implementation made
/// it; the second answer says so, and the crate's part is done once.
///
/// # Safety
///
/// `F` is the type of the method `which` picks.
unsafe fn scene_previous<F: Copy>(
    this: &AnyObject,
    cmd: Sel,
    which: impl Fn(&SceneClass) -> Had,
) -> (Option<(F, &'static AnyClass)>, bool) {
    let object = ptr::from_ref(this) as usize;
    let within = CALLING.with(|calling| {
        calling
            .borrow()
            .iter()
            .rev()
            .find(|(at, sel, _)| *at == object && *sel == cmd)
            .map(|(_, _, class)| *class)
    });
    let mut class = match within {
        Some(class) => class.superclass(),
        None => Some(this.class()),
    };
    let scenes = scenes();
    while let Some(at) = class {
        if let Some(known) = scenes.iter().find(|known| ptr::eq(known.class, at)) {
            match which(known) {
                Had::Imp(imp) => {
                    // SAFETY: the caller's contract; `F` is a function
                    // pointer.
                    let imp: F = unsafe { std::mem::transmute_copy(&imp) };
                    return (Some((imp, at)), within.is_some());
                }
                Had::Nothing => break,
                Had::Ours => {}
            }
        }
        class = at.superclass();
    }
    (None, within.is_some())
}

/// The application is given a delegate: its class is given the crate's
/// method before the application sees what it responds to.
unsafe extern "C-unwind" fn app_set_delegate(
    this: *mut AnyObject,
    cmd: Sel,
    delegate: *mut AnyObject,
) {
    // SAFETY: UIKit passes the delegate, or nil.
    if let Some(delegate) = unsafe { delegate.as_ref() } {
        guarded(|| {
            hook_application(delegate.class());
        });
    }
    // SAFETY: the slot holds what the selector had, called on with the
    // arguments received.
    if let Some(previous) = unsafe { previous::<SetDelegate>(&APP_SET_DELEGATE) } {
        unsafe { previous(this, cmd, delegate) };
    }
}

unsafe extern "C-unwind" fn app_continue(
    this: *mut AnyObject,
    cmd: Sel,
    app: *mut AnyObject,
    activity: *mut AnyObject,
    restore: *mut AnyObject,
) -> Bool {
    let mut dialed = false;
    // SAFETY: UIKit passes the activity.
    if let Some(activity) = unsafe { activity.as_ref() } {
        guarded(|| dialed = dial(activity));
    }
    // SAFETY: the slot holds what the selector had, called on with the
    // arguments received.
    let theirs = unsafe { previous::<AppContinue>(&CONTINUED) }
        .is_some_and(|previous| unsafe { previous(this, cmd, app, activity, restore) }.as_bool());
    Bool::new(dialed || theirs)
}

/// UIKit reads the class of a scene's delegate, to make one: where the
/// scene is one of the application's own, the class is given the crate's
/// methods before the scene connects.
unsafe extern "C-unwind" fn delegate_class(this: *mut AnyObject, cmd: Sel) -> *const AnyClass {
    // SAFETY: the slot holds what the selector had, called on with the
    // arguments received.
    let class = unsafe { previous::<DelegateClass>(&DELEGATE_CLASS) }
        .map_or(ptr::null(), |previous| unsafe { previous(this, cmd) });
    // SAFETY: UIKit calls the getter on a configuration; the class it
    // answers is registered for the process, or nil.
    if let (Some(configuration), Some(class)) = unsafe { (this.as_ref(), class.as_ref()) } {
        guarded(|| {
            let configuration = configuration.downcast_ref::<UISceneConfiguration>();
            // SAFETY: a configuration's role; the role it is compared with
            // is a framework constant.
            let ours = configuration
                .map(UISceneConfiguration::role)
                .is_some_and(|role| unsafe {
                    role.isEqualToString(UIWindowSceneSessionRoleApplication)
                });
            if ours {
                hook_scene(class);
            }
        });
    }
    class
}

/// A scene connects, with the activities the app was launched for.
unsafe extern "C-unwind" fn scene_connect(
    this: *mut AnyObject,
    cmd: Sel,
    scene: *mut AnyObject,
    session: *mut AnyObject,
    options: *mut AnyObject,
) {
    // SAFETY: UIKit calls the method on the delegate.
    let Some(delegate) = (unsafe { this.as_ref() }) else {
        return;
    };
    // SAFETY: the method's type is the one `connected` holds.
    let (previous, within) =
        unsafe { scene_previous::<SceneConnect>(delegate, cmd, |known| known.connected) };
    if !within {
        guarded(|| {
            // SAFETY: UIKit passes the connection options, whose
            // activities are nil on a plain launch.
            let activities: Option<Retained<NSSet<AnyObject>>> = unsafe { options.as_ref() }
                .and_then(|options| unsafe { msg_send![options, userActivities] });
            for activity in activities.iter().flat_map(|set| set.allObjects().to_vec()) {
                dial(&activity);
            }
        });
    }
    if let Some((previous, class)) = previous {
        let _calling = Calling::enter(delegate, cmd, class);
        // SAFETY: what the class had, called on with the arguments
        // received.
        unsafe { previous(this, cmd, scene, session, options) };
    }
}

unsafe extern "C-unwind" fn scene_continue(
    this: *mut AnyObject,
    cmd: Sel,
    scene: *mut AnyObject,
    activity: *mut AnyObject,
) {
    // SAFETY: UIKit calls the method on the delegate.
    let Some(delegate) = (unsafe { this.as_ref() }) else {
        return;
    };
    // SAFETY: the method's type is the one `continued` holds.
    let (previous, within) =
        unsafe { scene_previous::<SceneContinue>(delegate, cmd, |known| known.continued) };
    // SAFETY: UIKit passes the activity.
    if let Some(activity) = unsafe { activity.as_ref() }
        && !within
    {
        guarded(|| {
            dial(activity);
        });
    }
    if let Some((previous, class)) = previous {
        let _calling = Calling::enter(delegate, cmd, class);
        // SAFETY: what the class had, called on with the arguments
        // received.
        unsafe { previous(this, cmd, scene, activity) };
    }
}

/// Tells the app of the call `activity` asks for, if it asks for one.
fn dial(activity: &AnyObject) -> bool {
    match call(activity) {
        Some((handle, video)) => {
            SYSTEM.deliver(CallEvent::Dial { handle, video });
            true
        }
        None => false,
    }
}

/// Whether `object` is of the class named `name`, or one under it.
fn is(object: &AnyObject, name: &CStr) -> bool {
    // SAFETY: every object answers whether it is of a class.
    AnyClass::get(name).is_some_and(|class| unsafe { msg_send![object, isKindOfClass: class] })
}

/// The handle an activity's call intent calls, its first contact's, and
/// whether it asks for video.
fn call(activity: &AnyObject) -> Option<(Handle, bool)> {
    // SAFETY: the activity's interaction (Intents adds it to every
    // activity), its intent, and each call intent's contacts, read as the
    // framework declares them, each perhaps nil.
    unsafe {
        let has: bool = msg_send![activity, respondsToSelector: sel!(interaction)];
        if !has {
            return None;
        }
        let interaction: Option<Retained<AnyObject>> = msg_send![activity, interaction];
        let intent: Option<Retained<AnyObject>> = msg_send![&*interaction?, intent];
        let intent = intent?;
        let video = if is(&intent, c"INStartVideoCallIntent") {
            true
        } else if is(&intent, c"INStartAudioCallIntent") {
            false
        } else if is(&intent, c"INStartCallIntent") {
            // `INCallCapabilityVideoCall`.
            let capability: isize = msg_send![&*intent, callCapability];
            capability == 2
        } else {
            return None;
        };
        let contacts: Option<Retained<NSArray<AnyObject>>> = msg_send![&*intent, contacts];
        let person = contacts?.firstObject()?;
        let handle: Option<Retained<AnyObject>> = msg_send![&*person, personHandle];
        let handle = handle?;
        let value: Option<Retained<NSString>> = msg_send![&*handle, value];
        let kind: isize = msg_send![&*handle, type];
        let kind = match kind {
            // `INPersonHandleTypeEmailAddress`, `…PhoneNumber`.
            1 => HandleKind::Email,
            2 => HandleKind::Phone,
            _ => HandleKind::Generic,
        };
        let value = value?.to_string();
        Some((Handle { kind, value }, video))
    }
}
