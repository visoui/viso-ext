//! Windows connectivity backend.
//!
//! Reads WinRT [`NetworkInformation`] connection profiles. Each connected
//! profile's network adapter reports an IANA interface type, which we map to a
//! [`ConnectivityType`] (Wi-Fi / Ethernet / Mobile / other). VPN profiles are
//! surfaced through the profile's `IsWwanConnectionProfile` / adapter checks as
//! best we can; anything connected but unclassified maps to
//! [`ConnectivityType::Other`].
//!
//! Change events come from the [`NetworkInformation::NetworkStatusChanged`]
//! event; the returned [`Subscription`] removes the handler on drop.
//!
//! [`NetworkInformation`]: https://learn.microsoft.com/uwp/api/windows.networking.connectivity.networkinformation

use windows::{
    Networking::Connectivity::{
        ConnectionProfile, NetworkConnectivityLevel, NetworkInformation,
        NetworkStatusChangedEventHandler,
    },
    core::{IInspectable, Ref},
};

use crate::{ConnectivityType, Error, Result, Subscription, WatchCallback};

/// IANA `ifType` for Ethernet (`ethernetCsmacd`).
const IANA_ETHERNET: u32 = 6;
/// IANA `ifType` for IEEE 802.11 Wi-Fi.
const IANA_WIFI: u32 = 71;
/// IANA `ifType` for `wwanpp` (mobile / GSM-style WWAN).
const IANA_WWANPP: u32 = 243;
/// IANA `ifType` for `wwanpp2` (mobile / CDMA-style WWAN).
const IANA_WWANPP2: u32 = 244;

/// Maps a connected [`ConnectionProfile`] to a [`ConnectivityType`].
///
/// Returns `Ok(None)` when the profile exists but has no network connectivity,
/// so the caller can skip it.
fn profile_type(profile: &ConnectionProfile) -> Result<Option<ConnectivityType>> {
    let level = profile
        .GetNetworkConnectivityLevel()
        .map_err(|e| Error::Platform(format!("GetNetworkConnectivityLevel failed: {e}")))?;
    if level == NetworkConnectivityLevel::None {
        return Ok(None);
    }

    // A WWAN profile is always mobile regardless of the adapter's IANA type.
    if profile.IsWwanConnectionProfile().unwrap_or(false) {
        return Ok(Some(ConnectivityType::Mobile));
    }
    if profile.IsWlanConnectionProfile().unwrap_or(false) {
        return Ok(Some(ConnectivityType::Wifi));
    }

    // Fall back to the network adapter's IANA interface type.
    let ty = match profile.NetworkAdapter() {
        Ok(adapter) => match adapter.IanaInterfaceType() {
            Ok(IANA_WIFI) => ConnectivityType::Wifi,
            Ok(IANA_ETHERNET) => ConnectivityType::Ethernet,
            Ok(IANA_WWANPP) | Ok(IANA_WWANPP2) => ConnectivityType::Mobile,
            _ => ConnectivityType::Other,
        },
        Err(_) => ConnectivityType::Other,
    };
    Ok(Some(ty))
}

/// Reads the distinct active connection types across all connection profiles.
fn read_types() -> Result<Vec<ConnectivityType>> {
    let profiles = NetworkInformation::GetConnectionProfiles()
        .map_err(|e| Error::Platform(format!("GetConnectionProfiles failed: {e}")))?;

    let mut types: Vec<ConnectivityType> = Vec::new();
    for profile in profiles {
        if let Ok(Some(ty)) = profile_type(&profile)
            && !types.contains(&ty)
        {
            types.push(ty);
        }
    }
    Ok(types)
}

pub(crate) fn check() -> Result<Vec<ConnectivityType>> {
    let mut types = read_types()?;
    if types.is_empty() {
        types.push(ConnectivityType::None);
    }
    Ok(types)
}

pub(crate) fn watch(on_change: WatchCallback) -> Result<Subscription> {
    // The handler is invoked on a system thread pool; guard the callback with a
    // mutex so it can be called `&mut`.
    let callback = std::sync::Mutex::new(on_change);

    let handler = NetworkStatusChangedEventHandler::new(move |_sender: Ref<IInspectable>| {
        if let Ok(mut types) = read_types() {
            if types.is_empty() {
                types.push(ConnectivityType::None);
            }
            if let Ok(mut cb) = callback.lock() {
                cb(types);
            }
        }
        Ok(())
    });

    let token = NetworkInformation::NetworkStatusChanged(&handler)
        .map_err(|e| Error::Platform(format!("NetworkStatusChanged registration failed: {e}")))?;

    Ok(Subscription::new(move || {
        // Best-effort removal; nothing sensible to do if it fails.
        let _ = NetworkInformation::RemoveNetworkStatusChanged(token);
    }))
}
