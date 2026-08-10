//! Windows: `Windows.Devices.Geolocation.Geolocator`. Its operations are
//! asynchronous: each reply is completed from the operation's completion
//! handler, on a thread of the system's, and a watch is a `PositionChanged`
//! handler removed when the watch is dropped.
//!
//! Where the permission stands is the location privacy setting, read
//! without asking through `AppCapability` (Windows 10 1903 and later);
//! asking goes through `Geolocator::RequestAccessAsync`, which prompts
//! where Windows prompts and answers the setting elsewhere.

use std::time::{Duration, SystemTime};

use viso_common::{PermissionState, Reply, ServiceError, ServiceResult, reply};
use windows::Devices::Geolocation::{
    Geocoordinate, GeolocationAccessStatus, Geolocator, Geoposition, PositionAccuracy,
    PositionChangedEventArgs, PositionStatus, StatusChangedEventArgs,
};
use windows::Foundation::{TimeSpan, TypedEventHandler};
use windows::Security::Authorization::AppCapabilityAccess::{
    AppCapability, AppCapabilityAccessStatus,
};
use windows::Win32::Foundation::{E_ACCESSDENIED, ERROR_TIMEOUT};
use windows::core::{HRESULT, HSTRING, Ref};

use super::Settings;
use crate::watch::Sink;
use crate::{LocationAccuracy, LocationSettings, Position};

/// Ticks of 100 ns between 1601, where WinRT counts from, and 1970.
const TICKS_TO_1970: i64 = 116_444_736_000_000_000;

/// What a WinRT error stands for.
fn failure(error: &windows::core::Error) -> ServiceError {
    let code = error.code();
    if code == E_ACCESSDENIED {
        ServiceError::Denied
    } else if code == HRESULT::from_win32(ERROR_TIMEOUT.0) {
        ServiceError::TimedOut
    } else {
        ServiceError::Failed(error.message())
    }
}

/// The location privacy setting, where Windows tells it.
fn capability() -> Option<AppCapability> {
    AppCapability::Create(&HSTRING::from("location")).ok()
}

fn capability_state(status: AppCapabilityAccessStatus) -> PermissionState {
    match status {
        AppCapabilityAccessStatus::Allowed => PermissionState::Granted,
        AppCapabilityAccessStatus::UserPromptRequired => PermissionState::Prompt,
        _ => PermissionState::Denied,
    }
}

fn access_state(status: GeolocationAccessStatus) -> PermissionState {
    match status {
        GeolocationAccessStatus::Allowed => PermissionState::Granted,
        GeolocationAccessStatus::Denied => PermissionState::Denied,
        _ => PermissionState::Prompt,
    }
}

pub(crate) fn permission() -> Reply<PermissionState> {
    if let Some(status) = capability().and_then(|capability| capability.CheckAccess().ok()) {
        return Reply::ready(Ok(capability_state(status)));
    }
    // An older Windows: the access status it answers without a prompt.
    request_permission()
}

pub(crate) fn request_permission() -> Reply<PermissionState> {
    let (completer, reply) = reply();
    let asked = Geolocator::RequestAccessAsync().and_then(|operation| {
        operation.when(move |status| {
            completer.complete(status.map(access_state).map_err(|e| failure(&e)))
        })
    });
    match asked {
        Ok(()) => reply,
        Err(error) => Reply::err(failure(&error)),
    }
}

pub(crate) fn service_enabled() -> Reply<bool> {
    Reply::ready(
        Geolocator::new()
            .and_then(|geolocator| geolocator.LocationStatus())
            .map(|status| {
                !matches!(
                    status,
                    PositionStatus::Disabled | PositionStatus::NotAvailable
                )
            })
            .map_err(|e| failure(&e)),
    )
}

/// A geolocator asking for fixes as fine as `accuracy`.
fn geolocator(accuracy: LocationAccuracy) -> windows::core::Result<Geolocator> {
    let geolocator = Geolocator::new()?;
    geolocator.SetDesiredAccuracy(match accuracy {
        LocationAccuracy::Lowest | LocationAccuracy::Low | LocationAccuracy::Medium => {
            PositionAccuracy::Default
        }
        _ => PositionAccuracy::High,
    })?;
    Ok(geolocator)
}

/// Why no fix can be taken now, where the status tells.
fn unreadable(geolocator: &Geolocator) -> Option<ServiceError> {
    match geolocator.LocationStatus().ok()? {
        PositionStatus::Disabled => Some(ServiceError::Denied),
        PositionStatus::NotAvailable => Some(ServiceError::Disabled),
        _ => None,
    }
}

pub(crate) fn current_position(accuracy: LocationAccuracy, timeout: Duration) -> Reply<Position> {
    let geolocator = match geolocator(accuracy) {
        Ok(geolocator) => geolocator,
        Err(error) => return Reply::err(failure(&error)),
    };
    if let Some(error) = unreadable(&geolocator) {
        return Reply::err(error);
    }
    let (completer, reply) = reply();
    let timeout = TimeSpan {
        Duration: i64::try_from(timeout.as_nanos() / 100).unwrap_or(i64::MAX),
    };
    // A fresh fix: none older than a second.
    let age = TimeSpan {
        Duration: 10_000_000,
    };
    let asked = geolocator
        .GetGeopositionAsyncWithAgeAndTimeout(age, timeout)
        .and_then(|operation| {
            operation.when(move |fix| {
                completer.complete(fix.and_then(|fix| position(&fix)).map_err(|e| failure(&e)))
            })
        });
    match asked {
        Ok(()) => reply,
        Err(error) => Reply::err(failure(&error)),
    }
}

/// Windows keeps no fix to read without taking one.
pub(crate) fn last_known_position() -> Reply<Option<Position>> {
    Reply::ready(Ok(None))
}

pub(crate) fn watch(settings: LocationSettings, sink: Sink) -> impl FnOnce() + Send + 'static {
    let started = (|| {
        let geolocator = geolocator(settings.accuracy)?;
        if settings.distance_filter > 0.0 {
            geolocator.SetMovementThreshold(settings.distance_filter)?;
        }
        let fixes = sink.clone();
        let moved = geolocator.PositionChanged(&TypedEventHandler::new(
            move |_, args: Ref<PositionChangedEventArgs>| {
                if let Some(args) = args.as_ref() {
                    match args.Position().and_then(|fix| position(&fix)) {
                        Ok(position) => fixes.position(position),
                        Err(error) => fixes.error(failure(&error)),
                    }
                }
                Ok(())
            },
        ))?;
        let statuses = sink.clone();
        let changed = geolocator.StatusChanged(&TypedEventHandler::new(
            move |_, args: Ref<StatusChangedEventArgs>| {
                if let Some(status) = args.as_ref().and_then(|args| args.Status().ok()) {
                    match status {
                        // The privacy setting turned off for the app.
                        PositionStatus::Disabled => statuses.end(ServiceError::Denied),
                        PositionStatus::NotAvailable => statuses.error(ServiceError::Disabled),
                        _ => {}
                    }
                }
                Ok(())
            },
        ))?;
        Ok::<_, windows::core::Error>((geolocator, moved, changed))
    })();
    let watching = match started {
        Ok(watching) => Some(watching),
        Err(error) => {
            sink.end(failure(&error));
            None
        }
    };
    move || {
        if let Some((geolocator, moved, changed)) = watching {
            let _ = geolocator.RemovePositionChanged(moved);
            let _ = geolocator.RemoveStatusChanged(changed);
        }
    }
}

pub(crate) fn open_settings(_settings: Settings) -> ServiceResult<()> {
    use windows::Win32::UI::Shell::ShellExecuteW;
    use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
    use windows::core::w;
    // One page holds both the switch and each app's leave.
    // SAFETY: static wide strings; no window, parameters or directory.
    let opened = unsafe {
        ShellExecuteW(
            None,
            w!("open"),
            w!("ms-settings:privacy-location"),
            None,
            None,
            SW_SHOWNORMAL,
        )
    };
    // ShellExecuteW answers a value above 32 when it ran.
    if opened.0 as usize > 32 {
        Ok(())
    } else {
        Err(ServiceError::Failed("the settings did not open".into()))
    }
}

/// A fix as WinRT reports it.
fn position(fix: &Geoposition) -> windows::core::Result<Position> {
    let coordinate: Geocoordinate = fix.Coordinate()?;
    let point = coordinate.Point()?.Position()?;
    let mut position = Position::new(point.Latitude, point.Longitude);
    position.accuracy = coordinate.Accuracy()?.max(0.0);
    let known = |value: windows::core::Result<windows::Foundation::IReference<f64>>| {
        value.and_then(|value| value.Value()).ok()
    };
    if let Some(vertical) = known(coordinate.AltitudeAccuracy()) {
        position.altitude = Some(point.Altitude);
        position.altitude_accuracy = Some(vertical);
    }
    position.heading = known(coordinate.Heading()).filter(|heading| heading.is_finite());
    position.speed = known(coordinate.Speed()).filter(|speed| speed.is_finite());
    if let Ok(time) = coordinate.Timestamp()
        && let Some(ticks) = time.UniversalTime.checked_sub(TICKS_TO_1970)
        && let Ok(ticks) = u64::try_from(ticks)
    {
        position.timestamp = SystemTime::UNIX_EPOCH + Duration::from_nanos(ticks * 100);
    }
    Ok(position)
}
