//! macOS and iOS: UserNotifications.
//!
//! The notification center exists only for an app run from its bundle:
//! outside one the framework raises an exception, so without a bundle
//! identifier every call answers [`ServiceError::Unsupported`] and nothing
//! is asked of the framework. A notification posted while the app is
//! frontmost shows as a banner too (the system hides it by default),
//! unless the app set a center delegate of its own first.

use std::sync::Once;

use block2::RcBlock;
use objc2::rc::Retained;
use objc2::runtime::{Bool, NSObject, NSObjectProtocol, ProtocolObject};
use objc2::{AnyThread, define_class, msg_send};
use objc2_foundation::{NSArray, NSBundle, NSError, NSString};
use objc2_user_notifications::{
    UNAuthorizationOptions, UNAuthorizationStatus, UNErrorCode, UNErrorDomain,
    UNMutableNotificationContent, UNNotification, UNNotificationPresentationOptions,
    UNNotificationRequest, UNNotificationSettings, UNUserNotificationCenter,
    UNUserNotificationCenterDelegate,
};
use viso_common::{OnceCompleter, Reply, ServiceError, reply};

use crate::{Notification, PermissionState};

pub(crate) struct System;

impl System {
    pub(crate) fn new(_app: &str) -> Self {
        Self
    }

    pub(crate) fn notify(&self, notification: Notification) -> Reply<()> {
        let Some(center) = center() else {
            return Reply::err(ServiceError::Unsupported);
        };
        let content = UNMutableNotificationContent::new();
        content.setTitle(&NSString::from_str(&notification.title));
        content.setBody(&NSString::from_str(&notification.body));
        let request = UNNotificationRequest::requestWithIdentifier_content_trigger(
            &NSString::from_str(&notification.id),
            &content,
            None,
        );
        let (completer, reply) = reply();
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
        reply
    }

    pub(crate) fn withdraw(&self, id: &str) {
        let Some(center) = center() else { return };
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
        let block = RcBlock::new(move |settings: std::ptr::NonNull<UNNotificationSettings>| {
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
    let center = UNUserNotificationCenter::currentNotificationCenter();
    static DELEGATE: Once = Once::new();
    DELEGATE.call_once(|| {
        if center.delegate().is_some() {
            return;
        }
        let delegate = ForegroundPresenter::new();
        center.setDelegate(Some(ProtocolObject::from_ref(&*delegate)));
        // The center holds its delegate weakly; this one lives as long as
        // the process.
        std::mem::forget(delegate);
    });
    Some(center)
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

define_class!(
    // SAFETY: NSObject has no subclassing requirements, and the presenter
    // has no ivars and no `Drop` impl.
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
