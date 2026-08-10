//! macOS, iOS and visionOS: LocalAuthentication.
//!
//! Each prompt gets a fresh `LAContext`, so a success never lets a later
//! prompt through unasked. The context showing is kept to cancel it.

use std::cell::RefCell;

use block2::RcBlock;
use objc2::rc::Retained;
use objc2::runtime::Bool;
use objc2_foundation::{NSBundle, NSError, NSString, ns_string};
use objc2_local_authentication::{LABiometryType, LAContext, LAError, LAPolicy};
use viso_common::{OnceCompleter, Reply, ServiceError, reply};

use crate::{Availability, BiometricState, Biometry, Prompt};

const DOMAIN: &str = "com.apple.LocalAuthentication";
const FACE_ID_KEY: &str = "NSFaceIDUsageDescription";

pub(crate) struct System {
    /// The context of the prompt last shown.
    showing: RefCell<Option<Retained<LAContext>>>,
}

impl System {
    pub(crate) fn new() -> Self {
        Self {
            showing: RefCell::new(None),
        }
    }

    pub(crate) fn availability(&self) -> Reply<Availability> {
        // SAFETY: a new context, asked only preflight questions.
        let context = unsafe { LAContext::new() };
        // SAFETY: as above.
        let biometrics = unsafe {
            context.canEvaluatePolicy_error(LAPolicy::DeviceOwnerAuthenticationWithBiometrics)
        };
        // SAFETY: as above; the type is known once a policy was asked about.
        let kind = biometry(unsafe { context.biometryType() });
        let state = match biometrics {
            Ok(()) => BiometricState::Ready,
            Err(error) if error.domain().to_string() == DOMAIN => {
                match LAError(error.code()) {
                    LAError::BiometryNotEnrolled => BiometricState::NotEnrolled,
                    LAError::BiometryLockout => BiometricState::LockedOut,
                    // Turned off for the app, with the sensor there.
                    LAError::BiometryNotAvailable if kind.is_some() => BiometricState::Disabled,
                    _ => BiometricState::Unavailable,
                }
            }
            Err(_) => BiometricState::Unavailable,
        };
        let state = if state == BiometricState::Ready && !described(kind) {
            BiometricState::Disabled
        } else {
            state
        };
        // SAFETY: as above.
        let passcode =
            unsafe { context.canEvaluatePolicy_error(LAPolicy::DeviceOwnerAuthentication) }.is_ok();
        Reply::ready(Ok(Availability {
            biometrics: state,
            kinds: kind.into_iter().collect(),
            passcode,
        }))
    }

    pub(crate) fn authenticate(&self, prompt: &Prompt) -> Reply<()> {
        // The framework raises on an empty reason.
        if prompt.reason.is_empty() {
            return Reply::err(ServiceError::Failed("the prompt gives no reason".into()));
        }
        self.cancel();
        // SAFETY: a new context, used for one evaluation below.
        let context = unsafe { LAContext::new() };
        let policy = if prompt.passcode {
            LAPolicy::DeviceOwnerAuthentication
        } else {
            // An empty title hides the "Enter Password" button.
            // SAFETY: setting a property of a context not yet evaluated.
            unsafe { context.setLocalizedFallbackTitle(Some(ns_string!(""))) };
            LAPolicy::DeviceOwnerAuthenticationWithBiometrics
        };
        if !prompt.passcode {
            // SAFETY: a preflight question; the type is known after it.
            let _ = unsafe { context.canEvaluatePolicy_error(policy) };
            // SAFETY: as above.
            let kind = biometry(unsafe { context.biometryType() });
            if !described(kind) {
                return Reply::err(ServiceError::Failed(format!(
                    "the app's Info.plist has no {FACE_ID_KEY}"
                )));
            }
        }
        let (completer, reply) = reply();
        let slot = OnceCompleter::new(completer);
        // The context must live until it answers: the block holds it.
        let held = context.clone();
        let block = RcBlock::new(move |success: Bool, error: *mut NSError| {
            let _context = &held;
            // SAFETY: the framework passes a valid error or nil.
            let result = match unsafe { error.as_ref() } {
                _ if success.as_bool() => Ok(()),
                Some(error) => Err(failure(error)),
                None => Err(ServiceError::Failed("the system gave no reason".into())),
            };
            slot.complete(result);
        });
        // SAFETY: the reason is not empty; the block may run on any queue,
        // and everything it holds may be used and released from any thread.
        unsafe {
            context.evaluatePolicy_localizedReason_reply(
                policy,
                &NSString::from_str(&prompt.reason),
                &block,
            );
        }
        *self.showing.borrow_mut() = Some(context);
        reply
    }

    pub(crate) fn cancel(&self) {
        if let Some(context) = self.showing.borrow_mut().take() {
            // SAFETY: invalidating ends an evaluation in progress with
            // `AppCancel`, and does nothing to one that answered.
            unsafe { context.invalidate() };
        }
    }
}

fn biometry(kind: LABiometryType) -> Option<Biometry> {
    match kind {
        LABiometryType::TouchID => Some(Biometry::Fingerprint),
        LABiometryType::FaceID => Some(Biometry::Face),
        LABiometryType::OpticID => Some(Biometry::Iris),
        _ => None,
    }
}

/// Whether the bundle describes the use of `kind`: Face ID and Optic ID
/// on iOS and visionOS need `NSFaceIDUsageDescription`.
fn described(kind: Option<Biometry>) -> bool {
    if cfg!(target_os = "macos") || !matches!(kind, Some(Biometry::Face | Biometry::Iris)) {
        return true;
    }
    NSBundle::mainBundle()
        .objectForInfoDictionaryKey(&NSString::from_str(FACE_ID_KEY))
        .is_some()
}

/// A framework error as a service error.
fn failure(error: &NSError) -> ServiceError {
    if error.domain().to_string() != DOMAIN {
        return ServiceError::Failed(error.localizedDescription().to_string());
    }
    match LAError(error.code()) {
        LAError::UserCancel
        | LAError::SystemCancel
        | LAError::AppCancel
        | LAError::UserFallback => ServiceError::Cancelled,
        LAError::AuthenticationFailed | LAError::BiometryLockout => ServiceError::Denied,
        LAError::BiometryNotAvailable
        | LAError::BiometryNotEnrolled
        | LAError::BiometryNotPaired
        | LAError::BiometryDisconnected
        | LAError::PasscodeNotSet
        | LAError::CompanionNotAvailable => ServiceError::Unsupported,
        _ => ServiceError::Failed(error.localizedDescription().to_string()),
    }
}
