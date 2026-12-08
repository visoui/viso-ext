//! Apple platforms: APNs, through `registerForRemoteNotifications`.
//!
//! UIKit and AppKit answer a registration, and hand over background
//! pushes, through the application's delegate, which the app (Viso) owns;
//! the notification center hands over pushes shown in the foreground and
//! the ones the user opens through its own delegate. The crate adds its
//! methods to both delegates' classes at run time, calling on to any
//! implementation the class had, and reassigns each delegate so its owner
//! sees the new methods. A center with no delegate gets one of the
//! crate's, which shows notifications in the foreground too.
//!
//! The delegates are reached on the main thread: from the caller's when
//! it is the main one, else on the main queue.

use std::ffi::CStr;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::{Mutex, MutexGuard, Once, OnceLock};

use block2::DynBlock;
use objc2::rc::Retained;
use objc2::runtime::{AnyClass, AnyObject, Imp, NSObject, NSObjectProtocol, ProtocolObject, Sel};
use objc2::{AnyThread, ClassType, MainThreadMarker, define_class, ffi, msg_send, sel};
use objc2_foundation::{NSArray, NSBundle, NSData, NSDictionary, NSError, NSString, NSURL};
use objc2_user_notifications::{
    UNNotification, UNNotificationDismissActionIdentifier, UNNotificationPresentationOptions,
    UNNotificationResponse, UNPushNotificationTrigger, UNUserNotificationCenter,
    UNUserNotificationCenterDelegate,
};
use viso_common::{Completer, Reply, ServiceError, reply};

use crate::feed::SYSTEM;
use crate::{Config, Message};

/// The registrations waiting for the system's answer.
static WAITING: Mutex<Vec<Completer<String>>> = Mutex::new(Vec::new());

fn waiting() -> MutexGuard<'static, Vec<Completer<String>>> {
    WAITING.lock().unwrap_or_else(|e| e.into_inner())
}

/// Whether the application's delegate took the crate's methods, or why
/// not.
static INSTALLED: OnceLock<Result<(), String>> = OnceLock::new();

/// The implementations the crate's methods call on to, one per method.
static REGISTERED: OnceLock<Option<Imp>> = OnceLock::new();
static FAILED: OnceLock<Option<Imp>> = OnceLock::new();
static RECEIVED: OnceLock<Option<Imp>> = OnceLock::new();
static PRESENTING: OnceLock<Option<Imp>> = OnceLock::new();
static RESPONDED: OnceLock<Option<Imp>> = OnceLock::new();

/// The shared application, AppKit's or UIKit's; `None` in a process that
/// links neither framework, or has made none. On the main thread.
fn application() -> Option<*mut AnyObject> {
    #[cfg(target_os = "macos")]
    let name = c"NSApplication";
    #[cfg(not(target_os = "macos"))]
    let name = c"UIApplication";
    let class = AnyClass::get(name)?;
    // SAFETY: the class's own accessor, on the main thread.
    let app: *mut AnyObject = unsafe { msg_send![class, sharedApplication] };
    (!app.is_null()).then_some(app)
}

/// The background push method of the application's delegate, and its
/// type encoding.
fn receive_method() -> (Sel, &'static CStr) {
    #[cfg(target_os = "macos")]
    {
        (sel!(application:didReceiveRemoteNotification:), c"v@:@@")
    }
    #[cfg(not(target_os = "macos"))]
    {
        (
            sel!(application:didReceiveRemoteNotification:fetchCompletionHandler:),
            c"v@:@@@?",
        )
    }
}

pub(crate) struct System;

impl System {
    pub(crate) fn new() -> Self {
        on_main(|_| install());
        Self
    }

    pub(crate) fn register(&self, _config: &Config) -> Reply<String> {
        if !in_bundle() {
            return Reply::err(ServiceError::Failed(
                "APNs registers only an app bundle, signed with the aps-environment entitlement"
                    .into(),
            ));
        }
        let (completer, reply) = reply();
        waiting().push(completer);
        on_main(|_| {
            install();
            if let Some(Err(reason)) = INSTALLED.get() {
                answer(Err(ServiceError::Failed(reason.clone())));
                return;
            }
            let Some(app) = application() else {
                answer(Err(ServiceError::Failed(
                    "the process has no application to register".into(),
                )));
                return;
            };
            // SAFETY: the shared application, on the main thread.
            unsafe {
                let _: () = msg_send![app, registerForRemoteNotifications];
            }
        });
        reply
    }

    pub(crate) fn unregister(&self) -> Reply<()> {
        on_main(|_| {
            if let Some(app) = application() {
                // SAFETY: the shared application, on the main thread.
                unsafe {
                    let _: () = msg_send![app, unregisterForRemoteNotifications];
                }
            }
        });
        Reply::ready(Ok(()))
    }

    pub(crate) fn listen(&self) {}
}

/// Run `f` on the main thread: now when this is it, else on the main
/// queue.
fn on_main(f: impl FnOnce(MainThreadMarker) + Send + 'static) {
    match MainThreadMarker::new() {
        Some(mtm) => f(mtm),
        None => dispatch2::DispatchQueue::main().exec_async(move || {
            if let Some(mtm) = MainThreadMarker::new() {
                f(mtm);
            }
        }),
    }
}

/// Add the crate's methods to both delegates, once.
fn install() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        // A framework that refuses (raises) leaves the crate without the
        // application's callbacks, not the app without its launch.
        let installed = match objc2::exception::catch(AssertUnwindSafe(install_application)) {
            Ok(true) => Ok(()),
            Ok(false) => Err("the app has no application delegate to hear the token on".into()),
            Err(exception) => Err(format!(
                "the application delegate refused the crate's methods: {exception:?}"
            )),
        };
        let _ = INSTALLED.set(installed);
        install_center();
    });
}

/// Give the notification center the crate's methods as the app loads,
/// before it finishes launching, so the response that launched the app
/// (the user opening a notification) reaches the crate.
#[used]
#[unsafe(link_section = "__DATA,__mod_init_func")]
static AT_LOAD: extern "C" fn() = at_load;

extern "C" fn at_load() {
    guarded(install_center);
}

fn install_application() -> bool {
    let Some(app) = application() else {
        return false;
    };
    // SAFETY: the shared application's delegate, on the main thread.
    let delegate: Option<Retained<AnyObject>> = unsafe { msg_send![app, delegate] };
    let Some(delegate) = delegate else {
        return false;
    };
    let class = delegate.class();
    // SAFETY: each implementation has the signature its selector's type
    // encoding gives.
    unsafe {
        let _ = REGISTERED.set(hook(
            class,
            sel!(application:didRegisterForRemoteNotificationsWithDeviceToken:),
            as_imp(did_register as Hook2),
            c"v@:@@",
        ));
        let _ = FAILED.set(hook(
            class,
            sel!(application:didFailToRegisterForRemoteNotificationsWithError:),
            as_imp(did_fail as Hook2),
            c"v@:@@",
        ));
        #[cfg(target_os = "macos")]
        let receive = as_imp(did_receive as Hook2);
        #[cfg(not(target_os = "macos"))]
        let receive = as_imp(did_receive as Hook3);
        let (selector, types) = receive_method();
        let _ = RECEIVED.set(hook(class, selector, receive, types));
        // The application may have checked what its delegate responds to
        // when it was set: set it again. UIKit's `UIApplicationMain` owns
        // the delegate it made, and lets it go when another is set, while
        // the property itself does not retain: keep the delegate alive for
        // the process, as it was before, so the application never holds a
        // freed one.
        let _ = Retained::into_raw(delegate.clone());
        let none: *mut AnyObject = std::ptr::null_mut();
        let _: () = msg_send![app, setDelegate: none];
        let _: () = msg_send![app, setDelegate: &*delegate];
    }
    true
}

fn install_center() {
    static ONCE: Once = Once::new();
    let mut first = false;
    ONCE.call_once(|| first = true);
    // The center exists only for an app bundle.
    if !first || !in_bundle() {
        return;
    }
    let center = UNUserNotificationCenter::currentNotificationCenter();
    let delegate: Retained<AnyObject> = match center.delegate() {
        Some(delegate) => {
            // SAFETY: a protocol object is an object.
            unsafe { Retained::cast_unchecked(delegate) }
        }
        None => {
            let own = CenterDelegate::new();
            // The center holds its delegate weakly; this one lives as long
            // as the process.
            let object: Retained<AnyObject> = Retained::into_super(Retained::into_super(own));
            std::mem::forget(object.clone());
            object
        }
    };
    // SAFETY: each implementation has the signature its selector's type
    // encoding gives.
    unsafe {
        let _ = PRESENTING.set(hook(
            delegate.class(),
            sel!(userNotificationCenter:willPresentNotification:withCompletionHandler:),
            as_imp(will_present as Hook3),
            c"v@:@@@?",
        ));
        let _ = RESPONDED.set(hook(
            delegate.class(),
            sel!(userNotificationCenter:didReceiveNotificationResponse:withCompletionHandler:),
            as_imp(did_respond as Hook3),
            c"v@:@@@?",
        ));
        // The center may have checked what its delegate responds to when
        // it was set: set it again.
        let delegate: &ProtocolObject<dyn UNUserNotificationCenterDelegate> =
            &*(Retained::as_ptr(&delegate).cast());
        center.setDelegate(Some(delegate));
    }
}

/// Whether the app runs from a bundle, with an identifier.
fn in_bundle() -> bool {
    NSBundle::mainBundle().bundleIdentifier().is_some()
}

/// A method taking two objects, and one taking three.
type Hook2 = unsafe extern "C-unwind" fn(*mut AnyObject, Sel, *mut AnyObject, *mut AnyObject);
type Hook3 = unsafe extern "C-unwind" fn(
    *mut AnyObject,
    Sel,
    *mut AnyObject,
    *mut AnyObject,
    *mut AnyObject,
);

fn as_imp<F: Copy>(f: F) -> Imp {
    // SAFETY: `F` is one of the method pointer types above, the size of
    // any function pointer.
    unsafe { std::mem::transmute_copy(&f) }
}

/// Give `class` the method `sel` as `imp`, and answer the implementation
/// it replaces, its own or the one it inherited.
///
/// # Safety
///
/// `imp` has the signature `types` encodes, which is the selector's.
unsafe fn hook(class: &AnyClass, sel: Sel, imp: Imp, types: &CStr) -> Option<Imp> {
    let previous = class.instance_method(sel).map(|m| m.implementation());
    let class = std::ptr::from_ref(class).cast_mut();
    // SAFETY: the caller's contract; adding fails only where the class has
    // the method itself, which is then replaced.
    unsafe {
        if !ffi::class_addMethod(class, sel, imp, types.as_ptr()).as_bool() {
            ffi::class_replaceMethod(class, sel, imp, types.as_ptr());
        }
    }
    previous
}

/// The implementation `slot` holds, as a method taking two objects.
fn previous2(slot: &OnceLock<Option<Imp>>) -> Option<Hook2> {
    // SAFETY: the slot holds what the selector had, of the same signature.
    slot.get()
        .copied()
        .flatten()
        .map(|imp| unsafe { std::mem::transmute::<Imp, Hook2>(imp) })
}

fn previous3(slot: &OnceLock<Option<Imp>>) -> Option<Hook3> {
    // SAFETY: as in `previous2`.
    slot.get()
        .copied()
        .flatten()
        .map(|imp| unsafe { std::mem::transmute::<Imp, Hook3>(imp) })
}

/// Run `f`, keeping a panic from unwinding into the framework.
fn guarded(f: impl FnOnce()) {
    let _ = catch_unwind(AssertUnwindSafe(f));
}

/// Answer every registration waiting.
fn answer(result: Result<String, ServiceError>) {
    let completers = std::mem::take(&mut *waiting());
    for completer in completers {
        completer.complete(result.clone());
    }
}

unsafe extern "C-unwind" fn did_register(
    this: *mut AnyObject,
    cmd: Sel,
    app: *mut AnyObject,
    token: *mut AnyObject,
) {
    guarded(|| {
        // SAFETY: the system passes the token as data.
        let token = unsafe { token.cast::<NSData>().as_ref() };
        let hex = token.map(|t| {
            t.to_vec().iter().fold(String::new(), |mut hex, byte| {
                hex.push_str(&format!("{byte:02x}"));
                hex
            })
        });
        answer(hex.ok_or_else(|| ServiceError::Failed("APNs answered no token".into())));
    });
    if let Some(previous) = previous2(&REGISTERED) {
        // SAFETY: calling on with the arguments received.
        unsafe { previous(this, cmd, app, token) };
    }
}

unsafe extern "C-unwind" fn did_fail(
    this: *mut AnyObject,
    cmd: Sel,
    app: *mut AnyObject,
    error: *mut AnyObject,
) {
    guarded(|| {
        // SAFETY: the system passes an error.
        let error = unsafe { error.cast::<NSError>().as_ref() };
        answer(Err(error.map_or_else(
            || ServiceError::Failed("APNs refused the registration".into()),
            failure,
        )));
    });
    if let Some(previous) = previous2(&FAILED) {
        // SAFETY: calling on with the arguments received.
        unsafe { previous(this, cmd, app, error) };
    }
}

/// A registration error as a service error.
fn failure(error: &NSError) -> ServiceError {
    // Cocoa's "remote notifications are not supported in the simulator".
    if error.code() == 3010 {
        return ServiceError::Unsupported;
    }
    let text = error.localizedDescription().to_string();
    if text.contains("aps-environment") {
        return ServiceError::Failed(format!(
            "{text}: sign the app with the aps-environment entitlement \
             (com.apple.developer.aps-environment on macOS)"
        ));
    }
    ServiceError::Failed(text)
}

/// A push while the app runs: delivered here when it shows no alert,
/// which the notification center hands over instead.
#[cfg(target_os = "macos")]
unsafe extern "C-unwind" fn did_receive(
    this: *mut AnyObject,
    cmd: Sel,
    app: *mut AnyObject,
    info: *mut AnyObject,
) {
    guarded(|| {
        // SAFETY: the system passes the push's dictionary.
        if let Some(info) = unsafe { info.cast::<NSDictionary>().as_ref() } {
            deliver_silent(info);
        }
    });
    if let Some(previous) = previous2(&RECEIVED) {
        // SAFETY: calling on with the arguments received.
        unsafe { previous(this, cmd, app, info) };
    }
}

#[cfg(not(target_os = "macos"))]
unsafe extern "C-unwind" fn did_receive(
    this: *mut AnyObject,
    cmd: Sel,
    app: *mut AnyObject,
    info: *mut AnyObject,
    completion: *mut AnyObject,
) {
    guarded(|| {
        // SAFETY: the system passes the push's dictionary.
        if let Some(info) = unsafe { info.cast::<NSDictionary>().as_ref() } {
            deliver_silent(info);
        }
    });
    match previous3(&RECEIVED) {
        // SAFETY: calling on with the arguments received.
        Some(previous) => unsafe { previous(this, cmd, app, info, completion) },
        None => {
            // SAFETY: the system passes a completion block taking a fetch
            // result, called once; 0 is "new data".
            if let Some(completion) =
                unsafe { completion.cast::<DynBlock<dyn Fn(usize)>>().as_ref() }
            {
                completion.call((0,));
            }
        }
    }
}

fn deliver_silent(info: &NSDictionary) {
    let message = message(info, false);
    if !message.has_notification() {
        SYSTEM.deliver(message);
    }
}

/// A notification about to show while the app is in the foreground.
unsafe extern "C-unwind" fn will_present(
    this: *mut AnyObject,
    cmd: Sel,
    center: *mut AnyObject,
    notification: *mut AnyObject,
    completion: *mut AnyObject,
) {
    guarded(|| {
        // SAFETY: the center passes the notification.
        if let Some(notification) = unsafe { notification.cast::<UNNotification>().as_ref() }
            && is_push(notification)
        {
            let info = notification.request().content().userInfo();
            SYSTEM.deliver(message(&info, false));
        }
    });
    match previous3(&PRESENTING) {
        // SAFETY: calling on with the arguments received.
        Some(previous) => unsafe { previous(this, cmd, center, notification, completion) },
        None => {
            // SAFETY: the center passes a completion block taking the
            // presentation options, called once.
            if let Some(completion) = unsafe {
                completion
                    .cast::<DynBlock<dyn Fn(UNNotificationPresentationOptions)>>()
                    .as_ref()
            } {
                completion.call((UNNotificationPresentationOptions::Banner
                    | UNNotificationPresentationOptions::List
                    | UNNotificationPresentationOptions::Sound,));
            }
        }
    }
}

/// The user acted on a notification: opened it, or chose one of its
/// actions.
unsafe extern "C-unwind" fn did_respond(
    this: *mut AnyObject,
    cmd: Sel,
    center: *mut AnyObject,
    response: *mut AnyObject,
    completion: *mut AnyObject,
) {
    guarded(|| {
        // SAFETY: the center passes the response.
        let Some(response) = (unsafe { response.cast::<UNNotificationResponse>().as_ref() }) else {
            return;
        };
        // SAFETY: an immutable framework constant.
        let dismissed =
            *response.actionIdentifier() == *unsafe { UNNotificationDismissActionIdentifier };
        let notification = response.notification();
        if !dismissed && is_push(&notification) {
            let info = notification.request().content().userInfo();
            let message = message(&info, true);
            let link = message.link().map(str::to_owned);
            SYSTEM.deliver(message);
            if let Some(link) = link {
                open_link(&link);
            }
        }
    });
    match previous3(&RESPONDED) {
        // SAFETY: calling on with the arguments received.
        Some(previous) => unsafe { previous(this, cmd, center, response, completion) },
        None => {
            // SAFETY: the center passes a completion block, called once.
            if let Some(completion) = unsafe { completion.cast::<DynBlock<dyn Fn()>>().as_ref() } {
                completion.call(());
            }
        }
    }
}

/// Open the app with `link`, as the system opens it with a link of a scheme
/// or host it declares: through the application delegate's method for one
/// (`application:openURLs:` in AppKit, `application:openURL:options:` in
/// UIKit), which Viso's delegate hands on as the app's link. A delegate
/// without the method takes no links, and is left alone. On the main
/// thread.
fn open_link(link: &str) {
    let Some(app) = application() else {
        return;
    };
    let Some(url) = NSURL::URLWithString(&NSString::from_str(link)) else {
        return;
    };
    // SAFETY: the application's own accessor, on the main thread.
    let delegate: *mut AnyObject = unsafe { msg_send![app, delegate] };
    // SAFETY: the application's delegate, alive while the application is.
    let Some(delegate) = (unsafe { delegate.as_ref() }) else {
        return;
    };
    #[cfg(target_os = "macos")]
    let method = sel!(application:openURLs:);
    #[cfg(not(target_os = "macos"))]
    let method = sel!(application:openURL:options:);
    // SAFETY: NSObject's query, which every delegate answers.
    let takes: bool = unsafe { msg_send![delegate, respondsToSelector: method] };
    if !takes {
        return;
    }
    #[cfg(target_os = "macos")]
    {
        let urls = NSArray::from_retained_slice(&[url]);
        // SAFETY: NSApplicationDelegate's method, with the application and
        // the URLs it takes.
        let _: () = unsafe { msg_send![delegate, application: app, openURLs: &*urls] };
    }
    #[cfg(not(target_os = "macos"))]
    {
        let options = NSDictionary::<NSString, AnyObject>::new();
        // SAFETY: UIApplicationDelegate's method, with the application, the
        // URL and its (empty) options.
        let _: bool =
            unsafe { msg_send![delegate, application: app, openURL: &*url, options: &*options] };
    }
}

/// Whether a notification came by push, not from the app.
fn is_push(notification: &UNNotification) -> bool {
    notification
        .request()
        .trigger()
        .is_some_and(|trigger| trigger.isKindOfClass(UNPushNotificationTrigger::class()))
}

/// A push's dictionary as a message: `aps.alert` as its notification, the
/// other keys as its data.
fn message(info: &NSDictionary, opened: bool) -> Message {
    let mut message = Message::new().opened(opened);
    // SAFETY: a dictionary's keys, and its object for each.
    let keys: Retained<NSArray> = unsafe { msg_send![info, allKeys] };
    for index in 0..keys.count() {
        let key = keys.objectAtIndex(index);
        // SAFETY: as above.
        let value: Option<Retained<AnyObject>> = unsafe { msg_send![info, objectForKey: &*key] };
        let Some(value) = value else { continue };
        let key = text(&key);
        if key == "aps" {
            if let Some(alert) = value
                .downcast_ref::<NSDictionary>()
                .and_then(|aps| entry(aps, "alert"))
            {
                match alert.downcast_ref::<NSDictionary>() {
                    Some(alert) => {
                        message.set_title(entry(alert, "title").map(|t| text(&t)));
                        message.set_body(entry(alert, "body").map(|b| text(&b)));
                    }
                    None => message.set_body(Some(text(&alert))),
                }
            }
        } else {
            message.insert(key, text(&value));
        }
    }
    message
}

/// The object a dictionary holds under `key`.
fn entry(dictionary: &NSDictionary, key: &str) -> Option<Retained<AnyObject>> {
    let key = NSString::from_str(key);
    // SAFETY: a dictionary's object for a string key.
    unsafe { msg_send![dictionary, objectForKey: &*key] }
}

/// An object's text: a string's own, any other's description.
fn text(object: &AnyObject) -> String {
    match object.downcast_ref::<NSString>() {
        Some(string) => string.to_string(),
        None => {
            // SAFETY: every object answers `description` with a string.
            let description: Retained<NSString> = unsafe { msg_send![object, description] };
            description.to_string()
        }
    }
}

define_class!(
    // SAFETY: NSObject has no subclassing requirements, and the delegate
    // has no ivars and no `Drop` impl; its methods are added at run time.
    #[unsafe(super(NSObject))]
    #[name = "VisoPushCenterDelegate"]
    struct CenterDelegate;

    // SAFETY: NSObject conforms to the protocol, which needs nothing more.
    unsafe impl NSObjectProtocol for CenterDelegate {}

    // SAFETY: every method of the protocol is optional.
    unsafe impl UNUserNotificationCenterDelegate for CenterDelegate {}
);

impl CenterDelegate {
    fn new() -> Retained<Self> {
        // SAFETY: `init` is NSObject's designated initializer.
        unsafe { msg_send![Self::alloc(), init] }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use objc2_foundation::NSMutableDictionary;

    #[test]
    fn a_push_dictionary_is_a_message() {
        let aps = NSMutableDictionary::<NSString, AnyObject>::new();
        let alert = NSMutableDictionary::<NSString, AnyObject>::new();
        // SAFETY: string keys and objects.
        unsafe {
            alert.setObject_forKey(
                &*NSString::from_str("Ann"),
                ns(&NSString::from_str("title")),
            );
            alert.setObject_forKey(&*NSString::from_str("Hi!"), ns(&NSString::from_str("body")));
            aps.setObject_forKey(&*alert, ns(&NSString::from_str("alert")));
            let info = NSMutableDictionary::<NSString, AnyObject>::new();
            info.setObject_forKey(&*aps, ns(&NSString::from_str("aps")));
            info.setObject_forKey(&*NSString::from_str("42"), ns(&NSString::from_str("chat")));
            let info: &NSDictionary = &*(std::ptr::from_ref(&*info).cast());
            let message = message(info, true);
            assert_eq!(message.title(), Some("Ann"));
            assert_eq!(message.body(), Some("Hi!"));
            assert_eq!(message.data(), [("chat".to_owned(), "42".to_owned())]);
            assert!(message.is_opened());
        }
    }

    fn ns(key: &NSString) -> &ProtocolObject<dyn objc2_foundation::NSCopying> {
        ProtocolObject::from_ref(key)
    }
}
