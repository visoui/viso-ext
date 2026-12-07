//! macOS and iOS: UserNotifications.
//!
//! The notification center exists only for an app run from its bundle:
//! outside one the framework raises an exception, so without a bundle
//! identifier every call answers [`ServiceError::Unsupported`] and nothing
//! is asked of the framework.
//!
//! Every notification goes under a category of the crate's, one per set of
//! actions, registered with the center beside the app's own before the
//! first notification of it is posted. Each category asks for dismissals,
//! so a dismissal is told too, and the crate's prefix tells its
//! notifications from others' when the user responds.
//!
//! The center tells responses through its delegate. As the app loads,
//! before it finishes launching (so the response that launched it is
//! heard), the crate adds its response method to the class of the
//! center's delegate at run time, calling on to the implementation the
//! class had: a delegate another library installed or hooked keeps
//! working. A center with no delegate gets the crate's, which shows
//! notifications posted while the app is frontmost as banners too (the
//! system hides them by default). An app that sets a delegate of its own
//! after launch decides that, and hears the responses, itself.

use std::ffi::CStr;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::ptr::NonNull;
use std::sync::{Mutex, MutexGuard, Once, OnceLock};

use block2::{DynBlock, RcBlock};
use objc2::rc::Retained;
use objc2::runtime::{
    AnyClass, AnyObject, Bool, Imp, NSObject, NSObjectProtocol, ProtocolObject, Sel,
};
use objc2::{AnyThread, define_class, ffi, msg_send, sel};
use objc2_foundation::{NSArray, NSBundle, NSError, NSSet, NSString};
use objc2_user_notifications::{
    UNAuthorizationOptions, UNAuthorizationStatus, UNErrorCode, UNErrorDomain,
    UNMutableNotificationContent, UNNotification, UNNotificationAction,
    UNNotificationActionOptions, UNNotificationCategory, UNNotificationCategoryOptions,
    UNNotificationDefaultActionIdentifier, UNNotificationDismissActionIdentifier,
    UNNotificationInterruptionLevel, UNNotificationPresentationOptions, UNNotificationRequest,
    UNNotificationResponse, UNNotificationSettings, UNNotificationSound, UNUserNotificationCenter,
    UNUserNotificationCenterDelegate,
};
use viso_common::{Completer, OnceCompleter, Reply, ServiceError, reply};

use crate::feed::SYSTEM;
use crate::{Action, Notification, PermissionState, Response};

/// The category of a notification without actions, and the prefix of the
/// others'.
const CATEGORY: &str = "viso-local-notification";

pub(crate) struct System;

impl System {
    pub(crate) fn new(_app: &str) -> Self {
        Self
    }

    pub(crate) fn notify(&self, notification: Notification) -> Reply<()> {
        let Some(center) = center() else {
            return Reply::err(ServiceError::Unsupported);
        };
        let (completer, reply) = reply();
        let category = category_id(&notification.actions);
        let mut categories = categories();
        match categories.iter_mut().find(|c| c.id == category) {
            Some(Category {
                waiting: Some(waiting),
                ..
            }) => waiting.push((notification, completer)),
            Some(_) => {
                drop(categories);
                post(&center, notification, &category, completer);
            }
            None => {
                categories.push(Category {
                    id: category,
                    actions: notification.actions.clone(),
                    waiting: Some(vec![(notification, completer)]),
                });
                drop(categories);
                register(&center);
            }
        }
        reply
    }

    pub(crate) fn withdraw(&self, id: &str) {
        let Some(center) = center() else { return };
        // One still waiting for its category is never posted: its reply
        // answers cancelled.
        for category in categories().iter_mut() {
            if let Some(waiting) = &mut category.waiting {
                waiting.retain(|(notification, _)| notification.id != id);
            }
        }
        let ids = NSArray::from_retained_slice(&[NSString::from_str(id)]);
        center.removePendingNotificationRequestsWithIdentifiers(&ids);
        center.removeDeliveredNotificationsWithIdentifiers(&ids);
    }

    pub(crate) fn permission(&self) -> Reply<PermissionState> {
        let Some(center) = center() else {
            return Reply::err(ServiceError::Unsupported);
        };
        let (completer, reply) = reply();
        let slot = OnceCompleter::new(completer);
        let block = RcBlock::new(move |settings: NonNull<UNNotificationSettings>| {
            // SAFETY: the center passes valid settings.
            slot.complete(Ok(state(unsafe { settings.as_ref() })));
        });
        center.getNotificationSettingsWithCompletionHandler(&block);
        reply
    }

    pub(crate) fn request_permission(&self) -> Reply<PermissionState> {
        let Some(center) = center() else {
            return Reply::err(ServiceError::Unsupported);
        };
        let (completer, reply) = reply();
        let slot = OnceCompleter::new(completer);
        let block = RcBlock::new(move |granted: Bool, error: *mut NSError| {
            // SAFETY: the center passes a valid error or nil.
            let result = match unsafe { error.as_ref() } {
                Some(error) if !granted.as_bool() => Err(failure(error)),
                _ if granted.as_bool() => Ok(PermissionState::Granted),
                _ => Ok(PermissionState::Denied),
            };
            slot.complete(result);
        });
        let options = UNAuthorizationOptions::Alert
            | UNAuthorizationOptions::Sound
            | UNAuthorizationOptions::Badge;
        center.requestAuthorizationWithOptions_completionHandler(options, &block);
        reply
    }
}

/// The center, or `None` outside an app bundle.
fn center() -> Option<Retained<UNUserNotificationCenter>> {
    NSBundle::mainBundle().bundleIdentifier()?;
    install();
    Some(UNUserNotificationCenter::currentNotificationCenter())
}

/// Post `notification` under its category, now registered.
fn post(
    center: &UNUserNotificationCenter,
    notification: Notification,
    category: &str,
    completer: Completer<()>,
) {
    let content = UNMutableNotificationContent::new();
    content.setTitle(&NSString::from_str(&notification.title));
    content.setBody(&NSString::from_str(&notification.body));
    content.setCategoryIdentifier(&NSString::from_str(category));
    if notification.urgent {
        content.setSound(Some(&UNNotificationSound::defaultSound()));
        // Interruption levels came with macOS 12 and iOS 15.
        if content.respondsToSelector(sel!(setInterruptionLevel:)) {
            content.setInterruptionLevel(UNNotificationInterruptionLevel::TimeSensitive);
        }
    }
    let request = UNNotificationRequest::requestWithIdentifier_content_trigger(
        &NSString::from_str(&notification.id),
        &content,
        None,
    );
    let slot = OnceCompleter::new(completer);
    let block = RcBlock::new(move |error: *mut NSError| {
        // SAFETY: the center passes a valid error or nil.
        let result = match unsafe { error.as_ref() } {
            None => Ok(()),
            Some(error) => Err(failure(error)),
        };
        slot.complete(result);
    });
    center.addNotificationRequest_withCompletionHandler(&request, Some(&block));
}

/// A set of actions the crate gave the center a category for.
struct Category {
    id: String,
    actions: Vec<Action>,
    /// The notifications waiting for it to be registered; `None` once it
    /// is.
    waiting: Option<Vec<(Notification, Completer<()>)>>,
}

/// The crate's categories, in the order first used.
static CATEGORIES: Mutex<Vec<Category>> = Mutex::new(Vec::new());

fn categories() -> MutexGuard<'static, Vec<Category>> {
    CATEGORIES.lock().unwrap_or_else(|e| e.into_inner())
}

/// The id of the category of `actions`: the same buttons get the same one,
/// from one launch to the next.
fn category_id(actions: &[Action]) -> String {
    if actions.is_empty() {
        return CATEGORY.to_owned();
    }
    // FNV-1a over each action's fields, with separators between them.
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for action in actions {
        let flag = [u8::from(action.foreground)];
        for part in [
            action.id.as_bytes(),
            &[0x1f],
            action.title.as_bytes(),
            &[0x1f],
            &flag,
            &[0x1e],
        ] {
            for &byte in part {
                hash ^= u64::from(byte);
                hash = hash.wrapping_mul(0x0100_0000_01b3);
            }
        }
    }
    format!("{CATEGORY}.{hash:016x}")
}

/// Whether a category is the crate's.
fn is_ours(category: &str) -> bool {
    category
        .strip_prefix(CATEGORY)
        .is_some_and(|rest| rest.is_empty() || rest.starts_with('.'))
}

/// Whether categories are being registered, and whether another round is
/// wanted once they are: rounds run one at a time, so an older set never
/// replaces a newer.
static REGISTERING: Mutex<(bool, bool)> = Mutex::new((false, false));

/// Give the center every category of the crate's beside the others it
/// has, then post the notifications that waited for theirs.
fn register(center: &UNUserNotificationCenter) {
    {
        let mut registering = REGISTERING.lock().unwrap_or_else(|e| e.into_inner());
        if registering.0 {
            registering.1 = true;
            return;
        }
        registering.0 = true;
    }
    let block = RcBlock::new(|existing: NonNull<NSSet<UNNotificationCategory>>| {
        // SAFETY: the center passes a valid set.
        let existing = unsafe { existing.as_ref() };
        let center = UNUserNotificationCenter::currentNotificationCenter();
        let mut all: Vec<Retained<UNNotificationCategory>> = existing
            .allObjects()
            .to_vec()
            .into_iter()
            .filter(|c| !is_ours(&c.identifier().to_string()))
            .collect();
        let registering: Vec<String> = {
            let categories = categories();
            all.extend(categories.iter().map(|c| category(&c.id, &c.actions)));
            categories
                .iter()
                .filter(|c| c.waiting.is_some())
                .map(|c| c.id.clone())
                .collect()
        };
        center.setNotificationCategories(&NSSet::from_retained_slice(&all));
        // Reading the categories back waits for the new ones to apply.
        let posted = RcBlock::new(move |_: NonNull<NSSet<UNNotificationCategory>>| {
            let mut ready = Vec::new();
            for category in categories().iter_mut() {
                if registering.contains(&category.id)
                    && let Some(waiting) = category.waiting.take()
                {
                    ready.extend(waiting.into_iter().map(|w| (category.id.clone(), w)));
                }
            }
            let center = UNUserNotificationCenter::currentNotificationCenter();
            for (category, (notification, completer)) in ready {
                post(&center, notification, &category, completer);
            }
            // Categories added meanwhile are registered in a round of
            // their own.
            let again = {
                let mut registering = REGISTERING.lock().unwrap_or_else(|e| e.into_inner());
                registering.0 = false;
                std::mem::take(&mut registering.1)
            };
            if again {
                register(&center);
            }
        });
        center.getNotificationCategoriesWithCompletionHandler(&posted);
    });
    center.getNotificationCategoriesWithCompletionHandler(&block);
}

/// The framework's category `id`, with `actions` for buttons; it asks for
/// dismissals.
fn category(id: &str, actions: &[Action]) -> Retained<UNNotificationCategory> {
    let actions: Vec<Retained<UNNotificationAction>> = actions
        .iter()
        .map(|action| {
            let options = if action.foreground {
                UNNotificationActionOptions::Foreground
            } else {
                UNNotificationActionOptions::empty()
            };
            UNNotificationAction::actionWithIdentifier_title_options(
                &NSString::from_str(&action.id),
                &NSString::from_str(&action.title),
                options,
            )
        })
        .collect();
    UNNotificationCategory::categoryWithIdentifier_actions_intentIdentifiers_options(
        &NSString::from_str(id),
        &NSArray::from_retained_slice(&actions),
        &NSArray::new(),
        UNNotificationCategoryOptions::CustomDismissAction,
    )
}

/// A framework error as a service error: notifications the user turned
/// off are a refusal.
fn failure(error: &NSError) -> ServiceError {
    // SAFETY: an immutable framework constant.
    let domain = unsafe { UNErrorDomain };
    if domain.is_some_and(|d| *error.domain() == *d)
        && error.code() == UNErrorCode::NotificationsNotAllowed.0
    {
        return ServiceError::Denied;
    }
    ServiceError::Failed(error.localizedDescription().to_string())
}

/// Provisional and ephemeral authorization show notifications, so they
/// count as granted.
fn state(settings: &UNNotificationSettings) -> PermissionState {
    let status = settings.authorizationStatus();
    if status == UNAuthorizationStatus::NotDetermined {
        PermissionState::Prompt
    } else if status == UNAuthorizationStatus::Denied {
        PermissionState::Denied
    } else {
        PermissionState::Granted
    }
}

/// The implementation the crate's response method calls on to.
static RESPONDED: OnceLock<Option<Imp>> = OnceLock::new();

/// Give the center's delegate the crate's response method as the app
/// loads, before it finishes launching.
#[used]
#[unsafe(link_section = "__DATA,__mod_init_func")]
static AT_LOAD: extern "C" fn() = at_load;

extern "C" fn at_load() {
    guarded(install);
}

/// Add the crate's response method to the center's delegate, once, giving
/// the center the crate's delegate where it has none.
fn install() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        // The center exists only for an app bundle.
        if NSBundle::mainBundle().bundleIdentifier().is_some() {
            install_delegate();
        }
    });
}

fn install_delegate() {
    let center = UNUserNotificationCenter::currentNotificationCenter();
    let delegate: Retained<AnyObject> = match center.delegate() {
        Some(delegate) => {
            // SAFETY: a protocol object is an object.
            unsafe { Retained::cast_unchecked(delegate) }
        }
        None => {
            let own = ForegroundPresenter::new();
            // The center holds its delegate weakly; this one lives as long
            // as the process.
            let object: Retained<AnyObject> = Retained::into_super(Retained::into_super(own));
            std::mem::forget(object.clone());
            object
        }
    };
    // SAFETY: the implementation has the signature the selector's type
    // encoding gives.
    unsafe {
        let _ = RESPONDED.set(hook(
            delegate.class(),
            sel!(userNotificationCenter:didReceiveNotificationResponse:withCompletionHandler:),
            as_imp(did_respond as Hook),
            c"v@:@@@?",
        ));
        // The center may have checked what its delegate responds to when it
        // was set: set it again.
        let delegate: &ProtocolObject<dyn UNUserNotificationCenterDelegate> =
            &*(Retained::as_ptr(&delegate).cast());
        center.setDelegate(Some(delegate));
    }
}

/// A delegate method taking three objects.
type Hook = unsafe extern "C-unwind" fn(
    *mut AnyObject,
    Sel,
    *mut AnyObject,
    *mut AnyObject,
    *mut AnyObject,
);

fn as_imp(f: Hook) -> Imp {
    // SAFETY: a method pointer is the size of any function pointer.
    unsafe { std::mem::transmute::<Hook, Imp>(f) }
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

/// Run `f`, keeping a panic from unwinding into the framework.
fn guarded(f: impl FnOnce()) {
    let _ = catch_unwind(AssertUnwindSafe(f));
}

/// The user acted on a notification: opened it, chose one of its actions,
/// or dismissed it.
unsafe extern "C-unwind" fn did_respond(
    this: *mut AnyObject,
    cmd: Sel,
    center: *mut AnyObject,
    response: *mut AnyObject,
    completion: *mut AnyObject,
) {
    guarded(|| {
        // SAFETY: the center passes the response.
        let response = unsafe { response.cast::<UNNotificationResponse>().as_ref() };
        if let Some(response) = response.and_then(respond) {
            SYSTEM.deliver(response);
        }
    });
    let previous = RESPONDED.get().copied().flatten();
    match previous {
        Some(previous) => {
            // SAFETY: the slot holds what the selector had, of the same
            // signature; calling on with the arguments received.
            unsafe {
                let previous = std::mem::transmute::<Imp, Hook>(previous);
                previous(this, cmd, center, response, completion);
            }
        }
        None => {
            // SAFETY: the center passes a completion block, called once.
            if let Some(completion) = unsafe { completion.cast::<DynBlock<dyn Fn()>>().as_ref() } {
                completion.call(());
            }
        }
    }
}

/// The response to one of the crate's notifications.
fn respond(response: &UNNotificationResponse) -> Option<Response> {
    let request = response.notification().request();
    if !is_ours(&request.content().categoryIdentifier().to_string()) {
        return None;
    }
    let id = request.identifier().to_string();
    let action = response.actionIdentifier();
    // SAFETY: immutable framework constants.
    let (opened, dismissed) = unsafe {
        (
            UNNotificationDefaultActionIdentifier,
            UNNotificationDismissActionIdentifier,
        )
    };
    Some(if *action == *opened {
        Response::Opened { id }
    } else if *action == *dismissed {
        Response::Dismissed { id }
    } else {
        Response::Action {
            id,
            action: action.to_string(),
        }
    })
}

define_class!(
    // SAFETY: NSObject has no subclassing requirements, and the presenter
    // has no ivars and no `Drop` impl; the response method is added at run
    // time.
    #[unsafe(super(NSObject))]
    #[name = "VisoLocalNotificationPresenter"]
    struct ForegroundPresenter;

    // SAFETY: NSObject conforms to the protocol, which needs nothing more.
    unsafe impl NSObjectProtocol for ForegroundPresenter {}

    // SAFETY: the one method implemented has the signature the protocol
    // declares, and calls its completion handler exactly once.
    unsafe impl UNUserNotificationCenterDelegate for ForegroundPresenter {
        #[unsafe(method(userNotificationCenter:willPresentNotification:withCompletionHandler:))]
        fn will_present(
            &self,
            _center: &UNUserNotificationCenter,
            _notification: &UNNotification,
            completion: &block2::DynBlock<dyn Fn(UNNotificationPresentationOptions)>,
        ) {
            completion.call((UNNotificationPresentationOptions::Banner
                | UNNotificationPresentationOptions::List
                | UNNotificationPresentationOptions::Sound,));
        }
    }
);

impl ForegroundPresenter {
    fn new() -> Retained<Self> {
        // SAFETY: `init` is NSObject's designated initializer.
        unsafe { msg_send![Self::alloc(), init] }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_same_buttons_share_a_category() {
        let call = Notification::new("a", "", "")
            .foreground_action("answer", "Answer")
            .action("decline", "Decline");
        let again = Notification::new("b", "Other", "")
            .foreground_action("answer", "Answer")
            .action("decline", "Decline");
        let renamed = Notification::new("c", "", "")
            .foreground_action("answer", "Pick up")
            .action("decline", "Decline");
        let background = Notification::new("d", "", "")
            .action("answer", "Answer")
            .action("decline", "Decline");
        let id = category_id(&call.actions);
        assert_eq!(id, category_id(&again.actions));
        assert_ne!(id, category_id(&renamed.actions));
        assert_ne!(id, category_id(&background.actions));
        assert_eq!(category_id(&[]), CATEGORY);
        assert!(is_ours(&id) && is_ours(CATEGORY));
        assert!(!is_ours("viso-local-notificationx") && !is_ours("chat"));
    }
}
