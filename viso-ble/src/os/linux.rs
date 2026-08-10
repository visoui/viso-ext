//! Linux BLE backend, built on [BlueZ] over the system D-Bus.
//!
//! BlueZ exposes every adapter, device, GATT service, characteristic and
//! descriptor as a D-Bus object under the `org.bluez` service, discoverable
//! through the standard `org.freedesktop.DBus.ObjectManager` interface. This
//! backend maps the crate's contract onto those objects:
//!
//! * A [`DeviceId`] is a device's MAC address (`AA:BB:CC:DD:EE:FF`); its object
//!   path is `…/dev_AA_BB_CC_DD_EE_FF` under the adapter.
//! * Adapter power / scanning is `org.bluez.Adapter1`.
//! * Connect / disconnect / RSSI / name is `org.bluez.Device1`.
//! * The GATT tree is `org.bluez.GattService1` / `GattCharacteristic1` /
//!   `GattDescriptor1`, walked with `GetManagedObjects`.
//!
//! One-shot operations run synchronously on the calling thread with a
//! short-lived proxy. Continuous `watch_*` feeds each spawn a background thread
//! that blocks on a D-Bus signal iterator (`InterfacesAdded` for scans,
//! `PropertiesChanged` for adapter / connection / notification state) and calls
//! back until its [`Subscription`] is dropped.
//!
//! [BlueZ]: https://www.bluez.org/

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use uuid::Uuid;
use zbus::blocking::{Connection, Proxy};
use zbus::zvariant::{ObjectPath, OwnedObjectPath, OwnedValue, Value};

use crate::{
    AdapterState, AdapterStateCallback, Characteristic, CharacteristicCallback,
    CharacteristicProperties, ConnectionState, ConnectionStateCallback, Descriptor, DeviceId,
    Error, Result, ScanFilter, ScanResult, ScanResultCallback, Service, Subscription, WriteType,
};

const BLUEZ: &str = "org.bluez";
const ADAPTER_IFACE: &str = "org.bluez.Adapter1";
const DEVICE_IFACE: &str = "org.bluez.Device1";
const SERVICE_IFACE: &str = "org.bluez.GattService1";
const CHAR_IFACE: &str = "org.bluez.GattCharacteristic1";
const DESC_IFACE: &str = "org.bluez.GattDescriptor1";
const PROPERTIES_IFACE: &str = "org.freedesktop.DBus.Properties";
const OBJECT_MANAGER_IFACE: &str = "org.freedesktop.DBus.ObjectManager";

/// One entry of the `GetManagedObjects` reply: interface name → its properties.
type Interfaces = HashMap<String, HashMap<String, OwnedValue>>;
/// The full `GetManagedObjects` reply: object path → its interfaces.
type ManagedObjects = HashMap<OwnedObjectPath, Interfaces>;

// ── D-Bus plumbing ──────────────────────────────────────────────────────────

/// Opens a fresh connection to the system bus.
fn connection() -> Result<Connection> {
    Connection::system().map_err(Into::into)
}

/// A proxy for the root object manager (`org.bluez` at `/`).
fn object_manager(conn: &Connection) -> Result<Proxy<'static>> {
    Proxy::new(conn, BLUEZ, "/", OBJECT_MANAGER_IFACE).map_err(Into::into)
}

/// Fetches the whole BlueZ object tree in one call.
fn managed_objects(conn: &Connection) -> Result<ManagedObjects> {
    object_manager(conn)?
        .call("GetManagedObjects", &())
        .map_err(Into::into)
}

/// A `org.freedesktop.DBus.Properties` proxy for an arbitrary BlueZ object.
fn properties_proxy(conn: &Connection, path: &str) -> Result<Proxy<'static>> {
    Proxy::new(conn, BLUEZ, path.to_owned(), PROPERTIES_IFACE).map_err(Into::into)
}

// ── UUID / value helpers ─────────────────────────────────────────────────────

/// Parses a BlueZ UUID string (always the full 128-bit form) into a [`Uuid`].
fn parse_uuid(s: &str) -> Option<Uuid> {
    Uuid::parse_str(s).ok()
}

/// Reads a `Value` as a byte array (`ay`), cloning into a `Vec`.
///
/// BlueZ delivers byte arrays as a D-Bus `ay`, which zvariant models as an
/// [`Array`](zbus::zvariant::Array) of `u8` — there is no `&[u8]` conversion, so
/// we walk the array element by element.
fn value_bytes(v: &Value<'_>) -> Vec<u8> {
    let Ok(arr) = v.downcast_ref::<zbus::zvariant::Array>() else {
        return Vec::new();
    };
    arr.iter()
        .filter_map(|b| b.downcast_ref::<u8>().ok())
        .collect()
}

/// Reads a `Value` as an owned `String`.
fn value_string(v: &Value<'_>) -> Option<String> {
    v.downcast_ref::<&str>().ok().map(|s| s.to_owned())
}

/// Reads a `Value` as a `bool`.
fn value_bool(v: &Value<'_>) -> Option<bool> {
    v.downcast_ref::<bool>().ok()
}

/// Reads a `Value` as an `i16` (BlueZ reports RSSI / tx-power as `n`).
fn value_i16(v: &Value<'_>) -> Option<i16> {
    v.downcast_ref::<i16>().ok()
}

/// Reads a `Value` as a D-Bus object path string (`o`).
fn value_object_path(v: &Value<'_>) -> Option<String> {
    v.downcast_ref::<ObjectPath>()
        .ok()
        .map(|p| p.as_str().to_owned())
}

/// Reads a `Value` as a list of UUID strings (`as`).
fn value_uuids(v: &Value<'_>) -> Vec<Uuid> {
    let Ok(arr) = v.downcast_ref::<zbus::zvariant::Array>() else {
        return Vec::new();
    };
    arr.iter()
        .filter_map(|item| item.downcast_ref::<&str>().ok().and_then(parse_uuid))
        .collect()
}

// ── Object-path <-> DeviceId ─────────────────────────────────────────────────

/// Returns the object path of the first (or given) adapter, e.g. `/org/bluez/hci0`.
fn adapter_path(objects: &ManagedObjects) -> Option<String> {
    objects
        .iter()
        .find(|(_, ifaces)| ifaces.contains_key(ADAPTER_IFACE))
        .map(|(path, _)| path.as_str().to_owned())
}

/// Builds the D-Bus object path for a device MAC under its adapter.
///
/// `AA:BB:CC:DD:EE:FF` under `/org/bluez/hci0` →
/// `/org/bluez/hci0/dev_AA_BB_CC_DD_EE_FF`.
fn device_path(adapter: &str, id: &DeviceId) -> String {
    format!("{adapter}/dev_{}", id.0.replace([':', '-'], "_"))
}

/// Extracts a device MAC ([`DeviceId`]) from any BlueZ object path that lives
/// under a `dev_XX_..` node, or `None` if the path has no device component.
fn device_id_from_path(path: &str) -> Option<DeviceId> {
    let idx = path.find("/dev_")?;
    let rest = &path[idx + "/dev_".len()..];
    // The MAC is the next path segment (services/chars append further segments).
    let seg = rest.split('/').next()?;
    if seg.len() != 17 {
        // "AA_BB_CC_DD_EE_FF" is 17 chars; anything else isn't a MAC.
        return None;
    }
    Some(DeviceId(seg.replace('_', ":")))
}

/// Reads one property off a BlueZ object, mapping a missing object/property to
/// `None` rather than an error.
fn get_prop_opt<T>(conn: &Connection, path: &str, iface: &str, name: &str) -> Option<T>
where
    T: TryFrom<OwnedValue>,
{
    let proxy = properties_proxy(conn, path).ok()?;
    let value: OwnedValue = proxy.call("Get", &(iface, name)).ok()?;
    T::try_from(value).ok()
}

/// Resolves the adapter path, erroring with [`Error::AdapterOff`] if BlueZ
/// reports no adapter at all.
fn require_adapter(conn: &Connection) -> Result<(ManagedObjects, String)> {
    let objects = managed_objects(conn)?;
    let adapter = adapter_path(&objects).ok_or(Error::AdapterOff)?;
    Ok((objects, adapter))
}

// ── Adapter state ────────────────────────────────────────────────────────────

pub(crate) fn is_supported() -> Result<bool> {
    // Supported iff BlueZ exposes at least one adapter on the system bus.
    let Ok(conn) = connection() else {
        return Ok(false);
    };
    match managed_objects(&conn) {
        Ok(objects) => Ok(adapter_path(&objects).is_some()),
        Err(_) => Ok(false),
    }
}

pub(crate) fn adapter_state() -> Result<AdapterState> {
    let conn = connection()?;
    let objects = managed_objects(&conn)?;
    let Some(adapter) = adapter_path(&objects) else {
        return Ok(AdapterState::Unavailable);
    };
    let powered = get_prop_opt::<bool>(&conn, &adapter, ADAPTER_IFACE, "Powered").unwrap_or(false);
    Ok(if powered {
        AdapterState::PoweredOn
    } else {
        AdapterState::PoweredOff
    })
}

pub(crate) fn watch_adapter_state(mut on_change: AdapterStateCallback) -> Result<Subscription> {
    let conn = connection()?;
    let (_, adapter) = require_adapter(&conn)?;

    // Emit the current state immediately.
    on_change(adapter_state()?);

    let running = Arc::new(AtomicBool::new(true));
    let thread_running = Arc::clone(&running);

    std::thread::Builder::new()
        .name("viso-bt-adapter".into())
        .spawn(move || {
            let Ok(conn) = connection() else { return };
            let Ok(props) = properties_proxy(&conn, &adapter) else {
                return;
            };
            let Ok(mut signals) = props.receive_signal("PropertiesChanged") else {
                return;
            };
            for _ in signals.by_ref() {
                if !thread_running.load(Ordering::SeqCst) {
                    break;
                }
                if let Ok(state) = adapter_state() {
                    on_change(state);
                }
            }
        })
        .map_err(|_| Error::Unknown)?;

    Ok(Subscription::new(move || {
        running.store(false, Ordering::SeqCst);
    }))
}

// ── Scanning ─────────────────────────────────────────────────────────────────

pub(crate) fn start_scan(filter: ScanFilter) -> Result<()> {
    let conn = connection()?;
    let (_, adapter) = require_adapter(&conn)?;
    let proxy = Proxy::new(&conn, BLUEZ, adapter, ADAPTER_IFACE)?;

    // Translate the crate filter into BlueZ's `SetDiscoveryFilter` dict.
    if !filter.with_services.is_empty() {
        let uuids: Vec<String> = filter
            .with_services
            .iter()
            .map(|u| u.hyphenated().to_string())
            .collect();
        let mut dict: HashMap<&str, Value> = HashMap::new();
        dict.insert("UUIDs", Value::from(uuids));
        dict.insert("Transport", Value::from("le"));
        // A best-effort filter; ignore failures (older BlueZ may reject keys).
        let _ = proxy.call::<_, _, ()>("SetDiscoveryFilter", &(dict,));
    }

    proxy.call::<_, _, ()>("StartDiscovery", &())?;
    Ok(())
}

pub(crate) fn stop_scan() -> Result<()> {
    let conn = connection()?;
    let (_, adapter) = require_adapter(&conn)?;
    let proxy = Proxy::new(&conn, BLUEZ, adapter, ADAPTER_IFACE)?;
    proxy.call::<_, _, ()>("StopDiscovery", &())?;
    Ok(())
}

/// Builds a [`ScanResult`] from a device's `org.bluez.Device1` property map.
fn scan_result_from_props(id: DeviceId, props: &HashMap<String, OwnedValue>) -> ScanResult {
    let name = props.get("Name").and_then(|v| value_string(v));
    let alias = props.get("Alias").and_then(|v| value_string(v));
    let rssi = props.get("RSSI").and_then(|v| value_i16(v)).unwrap_or(0);
    let tx_power = props.get("TxPower").and_then(|v| value_i16(v));
    let service_uuids = props
        .get("UUIDs")
        .map(|v| value_uuids(v))
        .unwrap_or_default();

    let manufacturer_data = props
        .get("ManufacturerData")
        .and_then(|v| decode_manufacturer_data(v))
        .unwrap_or_default();
    let service_data = props
        .get("ServiceData")
        .and_then(|v| decode_service_data(v))
        .unwrap_or_default();

    ScanResult {
        device_id: id,
        platform_name: name.or(alias.clone()),
        adv_name: alias,
        rssi,
        // BlueZ doesn't surface a connectable flag on advertisements; assume yes.
        connectable: true,
        tx_power,
        manufacturer_data,
        service_data,
        service_uuids,
    }
}

/// Decodes BlueZ `ManufacturerData` (`a{qv}`: company id → byte array).
fn decode_manufacturer_data(v: &Value<'_>) -> Option<HashMap<u16, Vec<u8>>> {
    let dict = v.downcast_ref::<zbus::zvariant::Dict>().ok()?;
    let mut out = HashMap::new();
    for (k, val) in dict.iter() {
        if let (Ok(id), bytes) = (k.downcast_ref::<u16>(), value_bytes(val)) {
            out.insert(id, bytes);
        }
    }
    Some(out)
}

/// Decodes BlueZ `ServiceData` (`a{sv}`: UUID string → byte array).
fn decode_service_data(v: &Value<'_>) -> Option<HashMap<Uuid, Vec<u8>>> {
    let dict = v.downcast_ref::<zbus::zvariant::Dict>().ok()?;
    let mut out = HashMap::new();
    for (k, val) in dict.iter() {
        if let Some(uuid) = k.downcast_ref::<&str>().ok().and_then(parse_uuid) {
            out.insert(uuid, value_bytes(val));
        }
    }
    Some(out)
}

pub(crate) fn watch_scan_results(mut on_result: ScanResultCallback) -> Result<Subscription> {
    let conn = connection()?;

    // Report devices BlueZ already knows about, so callers see cached results
    // even before a fresh advertisement arrives.
    let objects = managed_objects(&conn)?;
    for (path, ifaces) in &objects {
        if let (Some(props), Some(id)) =
            (ifaces.get(DEVICE_IFACE), device_id_from_path(path.as_str()))
        {
            on_result(scan_result_from_props(id, props));
        }
    }

    let running = Arc::new(AtomicBool::new(true));
    let thread_running = Arc::clone(&running);

    std::thread::Builder::new()
        .name("viso-bt-scan".into())
        .spawn(move || {
            let Ok(conn) = connection() else { return };
            let Ok(om) = object_manager(&conn) else {
                return;
            };
            // Newly-seen devices arrive as `InterfacesAdded`; property updates on
            // known devices (RSSI, name) arrive as `PropertiesChanged`.
            let Ok(mut added) = om.receive_signal("InterfacesAdded") else {
                return;
            };
            for signal in added.by_ref() {
                if !thread_running.load(Ordering::SeqCst) {
                    break;
                }
                // Body: (object_path, {iface: {prop: value}}).
                let Ok((obj_path, ifaces)) =
                    signal.body().deserialize::<(OwnedObjectPath, Interfaces)>()
                else {
                    continue;
                };
                let Some(props) = ifaces.get(DEVICE_IFACE) else {
                    continue;
                };
                let Some(id) = device_id_from_path(obj_path.as_str()) else {
                    continue;
                };
                on_result(scan_result_from_props(id, props));
            }
        })
        .map_err(|_| Error::Unknown)?;

    Ok(Subscription::new(move || {
        running.store(false, Ordering::SeqCst);
    }))
}

// ── Device lifecycle ─────────────────────────────────────────────────────────

pub(crate) fn connected_devices() -> Result<Vec<DeviceId>> {
    let conn = connection()?;
    let objects = managed_objects(&conn)?;
    let mut out = Vec::new();
    for (path, ifaces) in &objects {
        let Some(props) = ifaces.get(DEVICE_IFACE) else {
            continue;
        };
        let connected = props
            .get("Connected")
            .and_then(|v| value_bool(v))
            .unwrap_or(false);
        if connected && let Some(id) = device_id_from_path(path.as_str()) {
            out.push(id);
        }
    }
    Ok(out)
}

pub(crate) fn platform_name(id: &DeviceId) -> Result<Option<String>> {
    let conn = connection()?;
    let (_, adapter) = require_adapter(&conn)?;
    let path = device_path(&adapter, id);
    let name = get_prop_opt::<String>(&conn, &path, DEVICE_IFACE, "Name")
        .or_else(|| get_prop_opt::<String>(&conn, &path, DEVICE_IFACE, "Alias"));
    Ok(name)
}

pub(crate) fn connect(id: &DeviceId) -> Result<()> {
    let conn = connection()?;
    let (_, adapter) = require_adapter(&conn)?;
    let path = device_path(&adapter, id);
    let proxy = Proxy::new(&conn, BLUEZ, path, DEVICE_IFACE)?;
    // BlueZ's `Connect` blocks until connected (and services resolved) or fails.
    proxy.call::<_, _, ()>("Connect", &())?;
    Ok(())
}

pub(crate) fn disconnect(id: &DeviceId) -> Result<()> {
    let conn = connection()?;
    let (_, adapter) = require_adapter(&conn)?;
    let path = device_path(&adapter, id);
    let proxy = Proxy::new(&conn, BLUEZ, path, DEVICE_IFACE)?;
    proxy.call::<_, _, ()>("Disconnect", &())?;
    Ok(())
}

pub(crate) fn is_connected(id: &DeviceId) -> Result<bool> {
    let conn = connection()?;
    let (_, adapter) = require_adapter(&conn)?;
    let path = device_path(&adapter, id);
    Ok(get_prop_opt::<bool>(&conn, &path, DEVICE_IFACE, "Connected").unwrap_or(false))
}

pub(crate) fn watch_connection_state(
    id: &DeviceId,
    mut on_change: ConnectionStateCallback,
) -> Result<Subscription> {
    let conn = connection()?;
    let (_, adapter) = require_adapter(&conn)?;
    let path = device_path(&adapter, id);

    // Emit the current state immediately.
    let now = get_prop_opt::<bool>(&conn, &path, DEVICE_IFACE, "Connected").unwrap_or(false);
    on_change(if now {
        ConnectionState::Connected
    } else {
        ConnectionState::Disconnected(None)
    });

    let running = Arc::new(AtomicBool::new(true));
    let thread_running = Arc::clone(&running);
    let watch_path = path.clone();

    std::thread::Builder::new()
        .name("viso-bt-conn".into())
        .spawn(move || {
            let Ok(conn) = connection() else { return };
            let Ok(props) = properties_proxy(&conn, &watch_path) else {
                return;
            };
            let Ok(mut signals) = props.receive_signal("PropertiesChanged") else {
                return;
            };
            for signal in signals.by_ref() {
                if !thread_running.load(Ordering::SeqCst) {
                    break;
                }
                // Body: (interface, {changed}, [invalidated]). We deserialize the
                // changed map as `OwnedValue` (not borrowed `Value`) so it doesn't
                // tie its lifetime to the temporary returned by `body()`.
                let body = signal.body();
                let Ok((iface, changed, _)) =
                    body.deserialize::<(String, HashMap<String, OwnedValue>, Vec<String>)>()
                else {
                    continue;
                };
                if iface != DEVICE_IFACE {
                    continue;
                }
                if let Some(connected) = changed.get("Connected").and_then(|v| value_bool(v)) {
                    on_change(if connected {
                        ConnectionState::Connected
                    } else {
                        ConnectionState::Disconnected(None)
                    });
                }
            }
        })
        .map_err(|_| Error::Unknown)?;

    Ok(Subscription::new(move || {
        running.store(false, Ordering::SeqCst);
    }))
}

pub(crate) fn read_rssi(id: &DeviceId) -> Result<i16> {
    let conn = connection()?;
    let (_, adapter) = require_adapter(&conn)?;
    let path = device_path(&adapter, id);
    get_prop_opt::<i16>(&conn, &path, DEVICE_IFACE, "RSSI").ok_or(Error::NotConnected)
}

pub(crate) fn request_mtu(_id: &DeviceId, _mtu: u16) -> Result<u16> {
    // BlueZ negotiates the ATT MTU automatically; there is no request API.
    Err(Error::Unsupported)
}

// ── GATT discovery ───────────────────────────────────────────────────────────

/// BlueZ characteristic flag strings → our [`CharacteristicProperties`].
fn map_flags(flags: &[String]) -> CharacteristicProperties {
    let mut props = CharacteristicProperties::empty();
    for flag in flags {
        match flag.as_str() {
            "broadcast" => props |= CharacteristicProperties::BROADCAST,
            "read" => props |= CharacteristicProperties::READ,
            "write-without-response" => props |= CharacteristicProperties::WRITE_WITHOUT_RESPONSE,
            "write" => props |= CharacteristicProperties::WRITE,
            "notify" => props |= CharacteristicProperties::NOTIFY,
            "indicate" => props |= CharacteristicProperties::INDICATE,
            "authenticated-signed-writes" => {
                props |= CharacteristicProperties::AUTHENTICATED_SIGNED_WRITES
            }
            "extended-properties" => props |= CharacteristicProperties::EXTENDED_PROPERTIES,
            _ => {}
        }
    }
    props
}

/// Reads a `Value` list of strings (`as`), used for characteristic `Flags`.
fn value_string_list(v: &OwnedValue) -> Vec<String> {
    let Ok(arr) = v.downcast_ref::<zbus::zvariant::Array>() else {
        return Vec::new();
    };
    arr.iter()
        .filter_map(|item| item.downcast_ref::<&str>().ok().map(|s| s.to_owned()))
        .collect()
}

pub(crate) fn discover_services(id: &DeviceId) -> Result<Vec<Service>> {
    let conn = connection()?;
    let (objects, adapter) = require_adapter(&conn)?;
    let dev_path = device_path(&adapter, id);

    if !get_prop_opt::<bool>(&conn, &dev_path, DEVICE_IFACE, "Connected").unwrap_or(false) {
        return Err(Error::NotConnected);
    }

    // Everything for a device is nested under its object path in the tree.
    let prefix = format!("{dev_path}/");

    // First pass: collect services keyed by their object path.
    let mut services: HashMap<String, Service> = HashMap::new();
    for (path, ifaces) in &objects {
        let path = path.as_str();
        if !path.starts_with(&prefix) {
            continue;
        }
        if let Some(props) = ifaces.get(SERVICE_IFACE) {
            let uuid = props
                .get("UUID")
                .and_then(|v| value_string(v))
                .and_then(|s| parse_uuid(&s));
            let Some(uuid) = uuid else { continue };
            let is_primary = props
                .get("Primary")
                .and_then(|v| value_bool(v))
                .unwrap_or(true);
            services.insert(
                path.to_owned(),
                Service {
                    uuid,
                    is_primary,
                    characteristics: Vec::new(),
                },
            );
        }
    }

    // Second pass: attach characteristics to their parent service.
    let mut chars_by_path: HashMap<String, (String, Characteristic)> = HashMap::new();
    for (path, ifaces) in &objects {
        let path = path.as_str();
        if !path.starts_with(&prefix) {
            continue;
        }
        if let Some(props) = ifaces.get(CHAR_IFACE) {
            let uuid = props
                .get("UUID")
                .and_then(|v| value_string(v))
                .and_then(|s| parse_uuid(&s));
            let Some(uuid) = uuid else { continue };
            let service_path = props.get("Service").and_then(|v| value_object_path(v));
            let Some(service_path) = service_path else {
                continue;
            };
            let Some(service) = services.get(&service_path) else {
                continue;
            };
            let flags = props
                .get("Flags")
                .map(value_string_list)
                .unwrap_or_default();
            chars_by_path.insert(
                path.to_owned(),
                (
                    service_path.clone(),
                    Characteristic {
                        service_uuid: service.uuid,
                        uuid,
                        // BlueZ has no per-service instance id; the path is unique.
                        instance_id: 0,
                        properties: map_flags(&flags),
                        descriptors: Vec::new(),
                    },
                ),
            );
        }
    }

    // Third pass: attach descriptors to their parent characteristic.
    for (path, ifaces) in &objects {
        let path = path.as_str();
        if !path.starts_with(&prefix) {
            continue;
        }
        if let Some(props) = ifaces.get(DESC_IFACE) {
            let uuid = props
                .get("UUID")
                .and_then(|v| value_string(v))
                .and_then(|s| parse_uuid(&s));
            let Some(uuid) = uuid else { continue };
            let char_path = props
                .get("Characteristic")
                .and_then(|v| value_object_path(v));
            let Some(char_path) = char_path else { continue };
            if let Some((_, characteristic)) = chars_by_path.get_mut(&char_path) {
                characteristic.descriptors.push(Descriptor {
                    service_uuid: characteristic.service_uuid,
                    characteristic_uuid: characteristic.uuid,
                    uuid,
                });
            }
        }
    }

    // Fold characteristics into their services.
    for (_, (service_path, characteristic)) in chars_by_path {
        if let Some(service) = services.get_mut(&service_path) {
            service.characteristics.push(characteristic);
        }
    }

    Ok(services.into_values().collect())
}

// ── Characteristic / descriptor lookup ───────────────────────────────────────

/// Locates the object path of a characteristic by (service UUID, char UUID).
fn find_characteristic_path(
    conn: &Connection,
    dev_path: &str,
    service: Uuid,
    characteristic: Uuid,
) -> Result<String> {
    let objects = managed_objects(conn)?;
    let prefix = format!("{dev_path}/");

    // Which service object paths carry the wanted service UUID?
    let service_paths: Vec<String> = objects
        .iter()
        .filter(|(path, ifaces)| {
            path.as_str().starts_with(&prefix)
                && ifaces
                    .get(SERVICE_IFACE)
                    .and_then(|p| p.get("UUID"))
                    .and_then(|v| value_string(v))
                    .and_then(|s| parse_uuid(&s))
                    == Some(service)
        })
        .map(|(path, _)| path.as_str().to_owned())
        .collect();

    for (path, ifaces) in &objects {
        let Some(props) = ifaces.get(CHAR_IFACE) else {
            continue;
        };
        let char_uuid = props
            .get("UUID")
            .and_then(|v| value_string(v))
            .and_then(|s| parse_uuid(&s));
        if char_uuid != Some(characteristic) {
            continue;
        }
        let parent = props.get("Service").and_then(|v| value_object_path(v));
        if let Some(parent) = parent
            && service_paths.contains(&parent)
        {
            return Ok(path.as_str().to_owned());
        }
    }
    Err(Error::CharacteristicNotFound)
}

/// Locates a descriptor's object path within a characteristic.
fn find_descriptor_path(conn: &Connection, char_path: &str, descriptor: Uuid) -> Result<String> {
    let objects = managed_objects(conn)?;
    let prefix = format!("{char_path}/");
    for (path, ifaces) in &objects {
        if !path.as_str().starts_with(&prefix) {
            continue;
        }
        let Some(props) = ifaces.get(DESC_IFACE) else {
            continue;
        };
        let uuid = props
            .get("UUID")
            .and_then(|v| value_string(v))
            .and_then(|s| parse_uuid(&s));
        if uuid == Some(descriptor) {
            return Ok(path.as_str().to_owned());
        }
    }
    Err(Error::CharacteristicNotFound)
}

/// Resolves the device object path, requiring the adapter to exist.
fn resolve_device_path(conn: &Connection, id: &DeviceId) -> Result<String> {
    let (_, adapter) = require_adapter(conn)?;
    Ok(device_path(&adapter, id))
}

// ── Characteristic I/O ───────────────────────────────────────────────────────

pub(crate) fn read_characteristic(
    id: &DeviceId,
    service: Uuid,
    characteristic: Uuid,
) -> Result<Vec<u8>> {
    let conn = connection()?;
    let dev_path = resolve_device_path(&conn, id)?;
    let char_path = find_characteristic_path(&conn, &dev_path, service, characteristic)?;
    let proxy = Proxy::new(&conn, BLUEZ, char_path, CHAR_IFACE)?;
    // `ReadValue` takes an options dict (empty here) and returns `ay`.
    let options: HashMap<&str, Value> = HashMap::new();
    let bytes: Vec<u8> = proxy.call("ReadValue", &(options,))?;
    Ok(bytes)
}

pub(crate) fn write_characteristic(
    id: &DeviceId,
    service: Uuid,
    characteristic: Uuid,
    value: &[u8],
    write_type: WriteType,
) -> Result<()> {
    let conn = connection()?;
    let dev_path = resolve_device_path(&conn, id)?;
    let char_path = find_characteristic_path(&conn, &dev_path, service, characteristic)?;
    let proxy = Proxy::new(&conn, BLUEZ, char_path, CHAR_IFACE)?;

    let mut options: HashMap<&str, Value> = HashMap::new();
    options.insert(
        "type",
        Value::from(match write_type {
            WriteType::WithResponse => "request",
            WriteType::WithoutResponse => "command",
        }),
    );
    proxy.call::<_, _, ()>("WriteValue", &(value.to_vec(), options))?;
    Ok(())
}

pub(crate) fn set_notify(
    id: &DeviceId,
    service: Uuid,
    characteristic: Uuid,
    enable: bool,
) -> Result<()> {
    let conn = connection()?;
    let dev_path = resolve_device_path(&conn, id)?;
    let char_path = find_characteristic_path(&conn, &dev_path, service, characteristic)?;
    let proxy = Proxy::new(&conn, BLUEZ, char_path, CHAR_IFACE)?;
    if enable {
        proxy.call::<_, _, ()>("StartNotify", &())?;
    } else {
        proxy.call::<_, _, ()>("StopNotify", &())?;
    }
    Ok(())
}

pub(crate) fn watch_characteristic(
    id: &DeviceId,
    service: Uuid,
    characteristic: Uuid,
    mut on_value: CharacteristicCallback,
) -> Result<Subscription> {
    let conn = connection()?;
    let dev_path = resolve_device_path(&conn, id)?;
    let char_path = find_characteristic_path(&conn, &dev_path, service, characteristic)?;

    let running = Arc::new(AtomicBool::new(true));
    let thread_running = Arc::clone(&running);

    std::thread::Builder::new()
        .name("viso-bt-notify".into())
        .spawn(move || {
            let Ok(conn) = connection() else { return };
            let Ok(props) = properties_proxy(&conn, &char_path) else {
                return;
            };
            let Ok(mut signals) = props.receive_signal("PropertiesChanged") else {
                return;
            };
            // A notification arrives as a `PropertiesChanged` on the char's
            // `Value` property.
            for signal in signals.by_ref() {
                if !thread_running.load(Ordering::SeqCst) {
                    break;
                }
                let body = signal.body();
                let Ok((iface, changed, _)) =
                    body.deserialize::<(String, HashMap<String, OwnedValue>, Vec<String>)>()
                else {
                    continue;
                };
                if iface != CHAR_IFACE {
                    continue;
                }
                if let Some(v) = changed.get("Value") {
                    on_value(Ok(value_bytes(v)));
                }
            }
        })
        .map_err(|_| Error::Unknown)?;

    Ok(Subscription::new(move || {
        running.store(false, Ordering::SeqCst);
    }))
}

// ── Descriptor I/O ───────────────────────────────────────────────────────────

pub(crate) fn read_descriptor(
    id: &DeviceId,
    service: Uuid,
    characteristic: Uuid,
    descriptor: Uuid,
) -> Result<Vec<u8>> {
    let conn = connection()?;
    let dev_path = resolve_device_path(&conn, id)?;
    let char_path = find_characteristic_path(&conn, &dev_path, service, characteristic)?;
    let desc_path = find_descriptor_path(&conn, &char_path, descriptor)?;
    let proxy = Proxy::new(&conn, BLUEZ, desc_path, DESC_IFACE)?;
    let options: HashMap<&str, Value> = HashMap::new();
    let bytes: Vec<u8> = proxy.call("ReadValue", &(options,))?;
    Ok(bytes)
}

pub(crate) fn write_descriptor(
    id: &DeviceId,
    service: Uuid,
    characteristic: Uuid,
    descriptor: Uuid,
    value: &[u8],
) -> Result<()> {
    let conn = connection()?;
    let dev_path = resolve_device_path(&conn, id)?;
    let char_path = find_characteristic_path(&conn, &dev_path, service, characteristic)?;
    let desc_path = find_descriptor_path(&conn, &char_path, descriptor)?;
    let proxy = Proxy::new(&conn, BLUEZ, desc_path, DESC_IFACE)?;
    let options: HashMap<&str, Value> = HashMap::new();
    proxy.call::<_, _, ()>("WriteValue", &(value.to_vec(), options))?;
    Ok(())
}

// ── Bonding ──────────────────────────────────────────────────────────────────

pub(crate) fn create_bond(id: &DeviceId) -> Result<()> {
    // BlueZ bonds via `Device1.Pair`; expose it here for parity with Android.
    let conn = connection()?;
    let (_, adapter) = require_adapter(&conn)?;
    let path = device_path(&adapter, id);
    let proxy = Proxy::new(&conn, BLUEZ, path, DEVICE_IFACE)?;
    proxy.call::<_, _, ()>("Pair", &())?;
    Ok(())
}

pub(crate) fn remove_bond(id: &DeviceId) -> Result<()> {
    // Removal is `Adapter1.RemoveDevice(device_path)`.
    let conn = connection()?;
    let (_, adapter) = require_adapter(&conn)?;
    let path = device_path(&adapter, id);
    let dev_object = OwnedObjectPath::try_from(path).map_err(|_| Error::Unknown)?;
    let proxy = Proxy::new(&conn, BLUEZ, adapter, ADAPTER_IFACE)?;
    proxy.call::<_, _, ()>("RemoveDevice", &(dev_object,))?;
    Ok(())
}
