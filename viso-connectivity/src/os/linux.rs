//! Linux connectivity backend.
//!
//! Talks to [NetworkManager] over the system D-Bus. The set of active
//! connection types comes from NetworkManager's `ActiveConnections` property:
//! each active connection reports a `Type` string (`802-11-wireless`,
//! `802-3-ethernet`, `gsm`, `vpn`, ...) which we map to [`ConnectivityType`].
//!
//! Change events come from NetworkManager's `StateChanged` signal, watched on a
//! background thread; each signal simply means "re-read the active connections".
//!
//! If NetworkManager isn't available (not installed / not running), calls fail
//! with [`Error::Platform`] rather than silently reporting "offline".
//!
//! [NetworkManager]: https://networkmanager.dev/docs/api/latest/

use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

use zbus::blocking::{Connection, Proxy};

use crate::{ConnectivityType, Result, Subscription, WatchCallback};

const NM_DEST: &str = "org.freedesktop.NetworkManager";
const NM_PATH: &str = "/org/freedesktop/NetworkManager";
const NM_IFACE: &str = "org.freedesktop.NetworkManager";
const ACTIVE_CONNECTION_IFACE: &str = "org.freedesktop.NetworkManager.Connection.Active";

/// Maps a NetworkManager connection `Type` string to a [`ConnectivityType`].
///
/// NetworkManager's connection types are documented under "connection.type" in
/// `nm-settings`. Unrecognized (but present) types map to
/// [`ConnectivityType::Other`] rather than being dropped.
fn map_connection_type(nm_type: &str) -> ConnectivityType {
    match nm_type {
        "802-11-wireless" | "wifi" | "802-11-olpc-mesh" | "wifi-p2p" => ConnectivityType::Wifi,
        "802-3-ethernet" | "ethernet" => ConnectivityType::Ethernet,
        "gsm" | "cdma" | "wwan" => ConnectivityType::Mobile,
        "vpn" | "wireguard" => ConnectivityType::Vpn,
        "bluetooth" => ConnectivityType::Bluetooth,
        _ => ConnectivityType::Other,
    }
}

/// Reads the `Type` of a single active-connection object.
fn active_connection_type(connection: &Connection, path: &str) -> Result<String> {
    let proxy = Proxy::new(connection, NM_DEST, path, ACTIVE_CONNECTION_IFACE)?;
    proxy.get_property("Type").map_err(Into::into)
}

/// Reads the current active connection types from NetworkManager.
///
/// Returns every distinct active type. When there are no active connections the
/// caller ([`check`]) maps the empty result to `[ConnectivityType::None]`.
fn read_types(connection: &Connection) -> Result<Vec<ConnectivityType>> {
    let nm = Proxy::new(connection, NM_DEST, NM_PATH, NM_IFACE)?;
    let active: Vec<zbus::zvariant::OwnedObjectPath> = nm.get_property("ActiveConnections")?;

    let mut types: Vec<ConnectivityType> = Vec::new();
    for path in &active {
        // A connection can disappear between listing and querying; skip it
        // rather than failing the whole read.
        if let Ok(nm_type) = active_connection_type(connection, path.as_str()) {
            let ty = map_connection_type(&nm_type);
            if !types.contains(&ty) {
                types.push(ty);
            }
        }
        // NOTE: the outer `if let` binds `nm_type` used below, so it can't be
        // collapsed with the inner `if`.
    }
    Ok(types)
}

pub(crate) fn check() -> Result<Vec<ConnectivityType>> {
    let connection = Connection::system()?;
    let mut types = read_types(&connection)?;
    if types.is_empty() {
        types.push(ConnectivityType::None);
    }
    Ok(types)
}

pub(crate) fn watch(mut on_change: WatchCallback) -> Result<Subscription> {
    // Fail fast on the calling thread if NetworkManager isn't reachable.
    let _ = Connection::system()?;

    let running = Arc::new(AtomicBool::new(true));
    let thread_running = Arc::clone(&running);

    std::thread::spawn(move || {
        // A fresh connection for the watcher thread.
        let Ok(connection) = Connection::system() else {
            return;
        };
        let Ok(nm) = Proxy::new(&connection, NM_DEST, NM_PATH, NM_IFACE) else {
            return;
        };

        // `StateChanged` fires on every overall-connectivity transition; each
        // signal means "re-read the active connections".
        let Ok(mut signals) = nm.receive_signal("StateChanged") else {
            return;
        };

        for _signal in signals.by_ref() {
            if !thread_running.load(Ordering::SeqCst) {
                break;
            }
            if let Ok(mut types) = read_types(&connection) {
                if types.is_empty() {
                    types.push(ConnectivityType::None);
                }
                on_change(types);
            }
        }
    });

    Ok(Subscription::new(move || {
        running.store(false, Ordering::SeqCst);
        // The signal iterator wakes on the next event and then sees `running`
        // cleared; the connection is dropped when the thread exits.
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_known_connection_types() {
        assert_eq!(map_connection_type("802-11-wireless"), ConnectivityType::Wifi);
        assert_eq!(
            map_connection_type("802-3-ethernet"),
            ConnectivityType::Ethernet
        );
        assert_eq!(map_connection_type("gsm"), ConnectivityType::Mobile);
        assert_eq!(map_connection_type("vpn"), ConnectivityType::Vpn);
        assert_eq!(map_connection_type("bluetooth"), ConnectivityType::Bluetooth);
    }

    #[test]
    fn unknown_connection_type_maps_to_other() {
        assert_eq!(map_connection_type("something-new"), ConnectivityType::Other);
    }
}
