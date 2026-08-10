//! Windows: Windows Hello's `UserConsentVerifier`, over the app's window.
//!
//! Hello verifies by face, fingerprint or its PIN, the user's choice; it
//! does not say which it used, nor which it can, so the kinds are the
//! biometric units the Windows Biometric Framework lists. The prompt's
//! operation answers on a thread of the system's pool.

use std::cell::RefCell;

use viso_common::{OnceCompleter, Reply, ServiceError, reply};
use windows::Security::Credentials::UI::{
    UserConsentVerificationResult, UserConsentVerifier, UserConsentVerifierAvailability,
};
use windows::Win32::Devices::BiometricFramework::{
    WINBIO_UNIT_SCHEMA, WinBioEnumBiometricUnits, WinBioFree,
};
use windows::Win32::Foundation::HWND;
use windows::Win32::System::Threading::GetCurrentProcessId;
use windows::Win32::System::WinRT::IUserConsentVerifierInterop;
use windows::Win32::UI::Input::KeyboardAndMouse::GetActiveWindow;
use windows::Win32::UI::WindowsAndMessaging::{
    GetDesktopWindow, GetForegroundWindow, GetWindowThreadProcessId,
};
use windows_core::{HSTRING, factory};
use windows_future::{AsyncOperationCompletedHandler, AsyncStatus, IAsyncOperation};

use crate::{Availability, BiometricState, Biometry, Prompt};

// The Windows Biometric Framework's sensor types.
const WINBIO_TYPE_FACIAL_FEATURES: u32 = 0x2;
const WINBIO_TYPE_FINGERPRINT: u32 = 0x8;
const WINBIO_TYPE_IRIS: u32 = 0x10;

pub(crate) struct System {
    /// The verification showing, to cancel it.
    showing: RefCell<Option<IAsyncOperation<UserConsentVerificationResult>>>,
}

impl System {
    pub(crate) fn new() -> Self {
        Self {
            showing: RefCell::new(None),
        }
    }

    pub(crate) fn availability(&self) -> Reply<Availability> {
        let operation = match UserConsentVerifier::CheckAvailabilityAsync() {
            Ok(operation) => operation,
            Err(error) => return Reply::err(failure(&error)),
        };
        let kinds = kinds();
        let (completer, reply) = reply();
        let slot = OnceCompleter::new(completer);
        let handler = AsyncOperationCompletedHandler::new(
            move |operation: windows_core::Ref<
                IAsyncOperation<UserConsentVerifierAvailability>,
            >,
                  _status| {
                let answer = operation
                    .ok()
                    .and_then(IAsyncOperation::GetResults)
                    .map_err(|e| failure(&e));
                slot.complete(answer.map(|answer| availability(answer, kinds.clone())));
                Ok(())
            },
        );
        if let Err(error) = operation.SetCompleted(&handler) {
            return Reply::err(failure(&error));
        }
        reply
    }

    pub(crate) fn authenticate(&self, prompt: &Prompt) -> Reply<()> {
        self.cancel();
        let operation = match request(&prompt.reason) {
            Ok(operation) => operation,
            Err(error) => return Reply::err(failure(&error)),
        };
        let (completer, reply) = reply();
        let slot = OnceCompleter::new(completer);
        let handler = AsyncOperationCompletedHandler::new(
            move |operation: windows_core::Ref<IAsyncOperation<UserConsentVerificationResult>>,
                  status| {
                if status == AsyncStatus::Canceled {
                    slot.complete(Err(ServiceError::Cancelled));
                    return Ok(());
                }
                let answer = operation
                    .ok()
                    .and_then(IAsyncOperation::GetResults)
                    .map_err(|e| failure(&e));
                slot.complete(answer.and_then(verified));
                Ok(())
            },
        );
        if let Err(error) = operation.SetCompleted(&handler) {
            return Reply::err(failure(&error));
        }
        *self.showing.borrow_mut() = Some(operation);
        reply
    }

    pub(crate) fn cancel(&self) {
        if let Some(operation) = self.showing.borrow_mut().take() {
            // A verification that answered has nothing to cancel.
            let _ = operation.Cancel();
        }
    }
}

/// Ask Hello to verify the user, over the app's window.
fn request(reason: &str) -> windows_core::Result<IAsyncOperation<UserConsentVerificationResult>> {
    let interop = factory::<UserConsentVerifier, IUserConsentVerifierInterop>()?;
    // SAFETY: the window is a live top-level window or the desktop's; the
    // call only reads the message.
    unsafe { interop.RequestVerificationForWindowAsync(owner(), &HSTRING::from(reason)) }
}

/// The app's window to show the prompt over: the foreground window when it
/// is the app's, else the thread's active one, else the desktop.
fn owner() -> HWND {
    // SAFETY: the calls only read the window manager's state.
    unsafe {
        let foreground = GetForegroundWindow();
        let mut process = 0;
        GetWindowThreadProcessId(foreground, Some(&mut process));
        if !foreground.is_invalid() && process == GetCurrentProcessId() {
            return foreground;
        }
        let active = GetActiveWindow();
        if !active.is_invalid() {
            return active;
        }
        GetDesktopWindow()
    }
}

fn availability(answer: UserConsentVerifierAvailability, kinds: Vec<Biometry>) -> Availability {
    let (biometrics, passcode) = match answer {
        UserConsentVerifierAvailability::Available => (BiometricState::Ready, true),
        UserConsentVerifierAvailability::NotConfiguredForUser => {
            (BiometricState::NotEnrolled, false)
        }
        UserConsentVerifierAvailability::DisabledByPolicy => (BiometricState::Disabled, false),
        _ => (BiometricState::Unavailable, false),
    };
    Availability {
        biometrics,
        kinds,
        passcode,
    }
}

fn verified(result: UserConsentVerificationResult) -> Result<(), ServiceError> {
    match result {
        UserConsentVerificationResult::Verified => Ok(()),
        UserConsentVerificationResult::Canceled => Err(ServiceError::Cancelled),
        UserConsentVerificationResult::RetriesExhausted => Err(ServiceError::Denied),
        UserConsentVerificationResult::DeviceNotPresent
        | UserConsentVerificationResult::NotConfiguredForUser
        | UserConsentVerificationResult::DisabledByPolicy => Err(ServiceError::Unsupported),
        UserConsentVerificationResult::DeviceBusy => {
            Err(ServiceError::Failed("the biometric device is busy".into()))
        }
        _ => Err(ServiceError::Failed(
            "Windows Hello reported an error".into(),
        )),
    }
}

/// The kinds of biometric units the framework lists.
fn kinds() -> Vec<Biometry> {
    [
        (WINBIO_TYPE_FINGERPRINT, Biometry::Fingerprint),
        (WINBIO_TYPE_FACIAL_FEATURES, Biometry::Face),
        (WINBIO_TYPE_IRIS, Biometry::Iris),
    ]
    .into_iter()
    .filter(|(factor, _)| has_unit(*factor))
    .map(|(_, kind)| kind)
    .collect()
}

fn has_unit(factor: u32) -> bool {
    let mut units: *mut WINBIO_UNIT_SCHEMA = std::ptr::null_mut();
    let mut count = 0usize;
    // SAFETY: both out-pointers are valid; the array the framework
    // allocates is freed with `WinBioFree` and not read.
    unsafe {
        let listed = WinBioEnumBiometricUnits(factor, &mut units, &mut count).is_ok();
        if !units.is_null() {
            let _ = WinBioFree(units.cast());
        }
        listed && count > 0
    }
}

fn failure(error: &windows_core::Error) -> ServiceError {
    ServiceError::Failed(error.message())
}
