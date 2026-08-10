//! A library to access Bluetooth Low Energy (BLE / GATT) across platforms.
//!
//! It plays the **Central** role: scan for peripherals, connect, discover their
//! GATT services, and read/write/subscribe to characteristics. Every operation
//! that waits on the radio or the OS hands back a [`Reply`] at once and runs on
//! a thread of its own, so a UI thread never blocks on a device: await it in a
//! task (in a Viso app, `cx.spawn_then`), or poll it with [`Reply::try_take`].
//! Continuous feeds (scan results, connection state, notifications) are
//! delivered to a callback, on a background thread, for as long as the
//! [`Subscription`] their reply carries is held.
//!
//! Failures are [`ServiceError`]s: a refused permission is
//! [`ServiceError::Denied`], a powered-off adapter [`ServiceError::Disabled`],
//! a device that does not answer in time [`ServiceError::TimedOut`], an
//! operation this platform lacks [`ServiceError::Unsupported`], and anything
//! else [`ServiceError::Failed`] with what went wrong.
//!
//! ```no_run
//! # async fn scan() -> viso_ble::ServiceResult<()> {
//! use viso_ble::{Bluetooth, ScanFilter};
//!
//! let bt = Bluetooth::new();
//! bt.start_scan(ScanFilter::default()).await?;
//! let _sub = bt
//!     .watch_scan_results(|r| {
//!         println!("found {:?} ({} dBm)", r.platform_name, r.rssi);
//!     })
//!     .await?;
//! # Ok(())
//! # }
//! ```
//!
//! ## Battery level
//!
//! There is no dedicated battery API in BLE — [`Device::read_battery_level`] is a
//! convenience wrapper that reads the standard GATT Battery Service
//! (`0x180F`) / Battery Level characteristic (`0x2A19`).
//!
//! ## Platform notes
//!
//! Several control operations are Android-only (`request_mtu`, `create_bond`,
//! `remove_bond`); they answer [`ServiceError::Unsupported`] elsewhere. The
//! web/wasm target is not supported.

mod error;
mod os;

use std::collections::HashMap;
use std::time::Duration;

pub use uuid::Uuid;

pub use viso_common::{Reply, ServiceError, ServiceResult};

pub(crate) use crate::error::{Error, Result};

/// How long a one-shot operation (connect, read, write, …) waits, on its own
/// thread, before giving up with [`Error::Timeout`].
///
/// Used by the Apple / Windows / Android backends, which park a reply channel and
/// wait on it. The Linux (BlueZ) backend relies on D-Bus's own method-reply
/// timeout instead, so it never reads this — hence `allow(dead_code)`.
#[allow(dead_code)]
pub(crate) const DEFAULT_TIMEOUT: Duration = Duration::from_secs(35);

/// The 16-bit assigned number for the Battery Service.
const BATTERY_SERVICE: u16 = 0x180F;
/// The 16-bit assigned number for the Battery Level characteristic.
const BATTERY_LEVEL_CHAR: u16 = 0x2A19;

/// Builds a full 128-bit [`Uuid`] from a 16-bit BLE assigned number, using the
/// Bluetooth Base UUID `0000xxxx-0000-1000-8000-00805F9B34FB`.
pub fn uuid16(short: u16) -> Uuid {
    Uuid::from_fields(
        short as u32,
        0x0000,
        0x1000,
        &[0x80, 0x00, 0x00, 0x80, 0x5F, 0x9B, 0x34, 0xFB],
    )
}

/// An opaque handle identifying a remote device.
///
/// The underlying string is a MAC address on Android/Linux and a system-assigned
/// UUID on Apple; treat it as an opaque token that round-trips through
/// [`Bluetooth::device`].
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct DeviceId(pub String);

impl std::fmt::Display for DeviceId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl From<String> for DeviceId {
    fn from(value: String) -> Self {
        DeviceId(value)
    }
}

impl From<&str> for DeviceId {
    fn from(value: &str) -> Self {
        DeviceId(value.to_owned())
    }
}

/// Whether the Bluetooth adapter is switched on and usable.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum AdapterState {
    /// The state couldn't be determined yet.
    #[default]
    Unknown,
    /// The device has no Bluetooth Low Energy hardware.
    Unavailable,
    /// The app isn't authorized to use Bluetooth.
    Unauthorized,
    /// The adapter is present but powered off.
    PoweredOff,
    /// The adapter is on and ready.
    PoweredOn,
}

/// A single advertisement heard during a scan.
#[derive(Clone, Debug, Default)]
pub struct ScanResult {
    /// The device that sent the advertisement.
    pub device_id: DeviceId,
    /// The device name reported by the platform, if any (GAP name or cached).
    pub platform_name: Option<String>,
    /// The name carried in the advertisement itself, if any.
    pub adv_name: Option<String>,
    /// Received signal strength, in dBm.
    pub rssi: i16,
    /// Whether the advertiser indicated it is connectable.
    pub connectable: bool,
    /// Transmit power level, in dBm, if advertised.
    pub tx_power: Option<i16>,
    /// Manufacturer-specific data, keyed by company identifier.
    pub manufacturer_data: HashMap<u16, Vec<u8>>,
    /// Service data, keyed by service UUID.
    pub service_data: HashMap<Uuid, Vec<u8>>,
    /// Service UUIDs advertised.
    pub service_uuids: Vec<Uuid>,
}

/// Filters applied when starting a scan.
///
/// An empty filter (the default) reports every advertising device.
#[derive(Clone, Debug, Default)]
pub struct ScanFilter {
    /// Only report devices advertising at least one of these service UUIDs.
    pub with_services: Vec<Uuid>,
    /// Only report devices whose advertised name matches one of these.
    pub with_names: Vec<String>,
    /// Only report these specific devices.
    pub with_remote_ids: Vec<DeviceId>,
}

impl ScanFilter {
    /// Whether `result` passes this filter.
    ///
    /// Each non-empty criterion must match; an empty criterion matches anything,
    /// so the default filter accepts every advertisement. When more than one
    /// criterion is set they are combined with AND. Backends that can push a
    /// criterion down to the OS (e.g. service UUIDs) may still call this to apply
    /// the remaining criteria uniformly.
    pub fn matches(&self, result: &ScanResult) -> bool {
        if !self.with_remote_ids.is_empty() && !self.with_remote_ids.contains(&result.device_id) {
            return false;
        }
        if !self.with_names.is_empty() {
            let name_matches = |n: &Option<String>| {
                n.as_deref()
                    .is_some_and(|n| self.with_names.iter().any(|w| w == n))
            };
            if !name_matches(&result.adv_name) && !name_matches(&result.platform_name) {
                return false;
            }
        }
        !(!self.with_services.is_empty() && !self
                .with_services
                .iter()
                .any(|u| result.service_uuids.contains(u)))
    }
}

/// The connection state of a device.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ConnectionState {
    /// The device is connected.
    Connected,
    /// The device is disconnected, with an optional platform reason string.
    Disconnected(Option<String>),
}

bitflags::bitflags! {
    /// What a characteristic supports, as reported by the platform.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub struct CharacteristicProperties: u16 {
        const BROADCAST = 1 << 0;
        const READ = 1 << 1;
        const WRITE_WITHOUT_RESPONSE = 1 << 2;
        const WRITE = 1 << 3;
        const NOTIFY = 1 << 4;
        const INDICATE = 1 << 5;
        const AUTHENTICATED_SIGNED_WRITES = 1 << 6;
        const EXTENDED_PROPERTIES = 1 << 7;
    }
}

/// A GATT descriptor found on a characteristic.
#[derive(Clone, Debug)]
pub struct Descriptor {
    pub service_uuid: Uuid,
    pub characteristic_uuid: Uuid,
    pub uuid: Uuid,
}

/// A GATT characteristic found on a service.
#[derive(Clone, Debug)]
pub struct Characteristic {
    pub service_uuid: Uuid,
    pub uuid: Uuid,
    /// Disambiguates multiple characteristics with the same UUID on one service.
    pub instance_id: u32,
    pub properties: CharacteristicProperties,
    pub descriptors: Vec<Descriptor>,
}

/// A GATT service discovered on a connected device.
#[derive(Clone, Debug)]
pub struct Service {
    pub uuid: Uuid,
    pub is_primary: bool,
    pub characteristics: Vec<Characteristic>,
}

/// How a characteristic write is delivered.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum WriteType {
    /// Wait for the peripheral to acknowledge the write.
    #[default]
    WithResponse,
    /// Fire-and-forget; no acknowledgement.
    WithoutResponse,
}

/// The handle for accessing Bluetooth.
///
/// Zero-sized; construct it with [`Bluetooth::new`] (or [`Default`]) and call its
/// methods. The handle is cheap to clone and copy.
#[derive(Clone, Copy, Debug, Default)]
pub struct Bluetooth;

impl Bluetooth {
    /// Creates a new Bluetooth handle.
    pub fn new() -> Self {
        Bluetooth
    }

    /// Whether this platform/device supports Bluetooth Low Energy.
    pub fn is_supported(&self) -> Reply<bool> {
        off_thread(os::is_supported)
    }

    /// The current adapter state, without prompting.
    pub fn adapter_state(&self) -> Reply<AdapterState> {
        off_thread(os::adapter_state)
    }

    /// Streams adapter-state changes until the [`Subscription`] the reply
    /// carries is dropped. `on_change` runs on a background / platform thread,
    /// first with the current state.
    pub fn watch_adapter_state<F>(&self, on_change: F) -> Reply<Subscription>
    where
        F: FnMut(AdapterState) + Send + 'static,
    {
        off_thread(move || os::watch_adapter_state(Box::new(on_change)))
    }

    /// Starts scanning for advertising devices matching `filter`, asking for
    /// the Bluetooth permission first where the OS needs it.
    ///
    /// Subscribe with [`watch_scan_results`](Bluetooth::watch_scan_results) to
    /// receive results, and call [`stop_scan`](Bluetooth::stop_scan) when done.
    pub fn start_scan(&self, filter: ScanFilter) -> Reply<()> {
        off_thread(move || os::start_scan(filter))
    }

    /// Stops an in-progress scan.
    pub fn stop_scan(&self) -> Reply<()> {
        off_thread(os::stop_scan)
    }

    /// Streams scan results until the [`Subscription`] the reply carries is
    /// dropped. `on_result` runs on a background / platform thread.
    pub fn watch_scan_results<F>(&self, on_result: F) -> Reply<Subscription>
    where
        F: FnMut(ScanResult) + Send + 'static,
    {
        off_thread(move || os::watch_scan_results(Box::new(on_result)))
    }

    /// A handle to a device by id, without scanning.
    pub fn device(&self, id: DeviceId) -> Device {
        Device { id }
    }

    /// The devices currently connected to the system.
    pub fn connected_devices(&self) -> Reply<Vec<Device>> {
        off_thread(|| {
            Ok(os::connected_devices()?
                .into_iter()
                .map(|id| Device { id })
                .collect())
        })
    }
}

/// A handle to a remote device.
///
/// Cheap to clone; carries only the [`DeviceId`]. Operations resolve the live
/// platform handle each call.
#[derive(Clone, Debug)]
pub struct Device {
    id: DeviceId,
}

impl Device {
    /// The device's identifier.
    pub fn id(&self) -> &DeviceId {
        &self.id
    }

    /// The device name reported by the platform (GAP name once connected, else
    /// the last advertised/cached name), if known.
    pub fn platform_name(&self) -> Reply<Option<String>> {
        let id = self.id.clone();
        off_thread(move || os::platform_name(&id))
    }

    /// Connects to the device; [`ServiceError::TimedOut`] if it does not
    /// answer in time.
    pub fn connect(&self) -> Reply<()> {
        let id = self.id.clone();
        off_thread(move || os::connect(&id))
    }

    /// Disconnects from the device.
    pub fn disconnect(&self) -> Reply<()> {
        let id = self.id.clone();
        off_thread(move || os::disconnect(&id))
    }

    /// Whether the device is currently connected.
    pub fn is_connected(&self) -> Reply<bool> {
        let id = self.id.clone();
        off_thread(move || os::is_connected(&id))
    }

    /// Streams connection-state changes until the [`Subscription`] the reply
    /// carries is dropped. `on_change` runs on a background / platform thread.
    pub fn watch_connection_state<F>(&self, on_change: F) -> Reply<Subscription>
    where
        F: FnMut(ConnectionState) + Send + 'static,
    {
        let id = self.id.clone();
        off_thread(move || os::watch_connection_state(&id, Box::new(on_change)))
    }

    /// Reads the current signal strength, in dBm.
    pub fn read_rssi(&self) -> Reply<i16> {
        let id = self.id.clone();
        off_thread(move || os::read_rssi(&id))
    }

    /// Requests a larger ATT MTU, answering the negotiated value.
    ///
    /// **Android only**; [`ServiceError::Unsupported`] elsewhere (other
    /// platforms negotiate the MTU automatically).
    pub fn request_mtu(&self, mtu: u16) -> Reply<u16> {
        let id = self.id.clone();
        off_thread(move || os::request_mtu(&id, mtu))
    }

    /// Discovers the device's GATT services.
    ///
    /// Must be called after each (re)connect before doing I/O.
    pub fn discover_services(&self) -> Reply<Vec<Service>> {
        let id = self.id.clone();
        off_thread(move || os::discover_services(&id))
    }

    /// Reads a characteristic's value.
    pub fn read_characteristic(&self, service: Uuid, characteristic: Uuid) -> Reply<Vec<u8>> {
        let id = self.id.clone();
        off_thread(move || os::read_characteristic(&id, service, characteristic))
    }

    /// Writes a characteristic's value.
    pub fn write_characteristic(
        &self,
        service: Uuid,
        characteristic: Uuid,
        value: &[u8],
        write_type: WriteType,
    ) -> Reply<()> {
        let id = self.id.clone();
        let value = value.to_vec();
        off_thread(move || {
            os::write_characteristic(&id, service, characteristic, &value, write_type)
        })
    }

    /// Enables or disables notifications/indications for a characteristic.
    ///
    /// Subscribe with [`watch_characteristic`](Device::watch_characteristic) to
    /// receive the values.
    pub fn set_notify(&self, service: Uuid, characteristic: Uuid, enable: bool) -> Reply<()> {
        let id = self.id.clone();
        off_thread(move || os::set_notify(&id, service, characteristic, enable))
    }

    /// Streams values pushed by a characteristic (after [`set_notify`] with
    /// `true`) until the [`Subscription`] the reply carries is dropped.
    /// `on_value` runs on a background / platform thread.
    ///
    /// [`set_notify`]: Device::set_notify
    pub fn watch_characteristic<F>(
        &self,
        service: Uuid,
        characteristic: Uuid,
        mut on_value: F,
    ) -> Reply<Subscription>
    where
        F: FnMut(ServiceResult<Vec<u8>>) + Send + 'static,
    {
        let id = self.id.clone();
        off_thread(move || {
            os::watch_characteristic(
                &id,
                service,
                characteristic,
                Box::new(move |value: Result<Vec<u8>>| on_value(value.map_err(Into::into))),
            )
        })
    }

    /// Reads a descriptor's value.
    pub fn read_descriptor(
        &self,
        service: Uuid,
        characteristic: Uuid,
        descriptor: Uuid,
    ) -> Reply<Vec<u8>> {
        let id = self.id.clone();
        off_thread(move || os::read_descriptor(&id, service, characteristic, descriptor))
    }

    /// Writes a descriptor's value.
    pub fn write_descriptor(
        &self,
        service: Uuid,
        characteristic: Uuid,
        descriptor: Uuid,
        value: &[u8],
    ) -> Reply<()> {
        let id = self.id.clone();
        let value = value.to_vec();
        off_thread(move || os::write_descriptor(&id, service, characteristic, descriptor, &value))
    }

    /// Reads the device's battery level (0–100%).
    ///
    /// Reads the standard GATT Battery Service (`0x180F`) / Battery Level
    /// characteristic (`0x2A19`). The device must be connected and its
    /// services discovered; a device without the battery service fails.
    pub fn read_battery_level(&self) -> Reply<u8> {
        let id = self.id.clone();
        off_thread(move || {
            let value =
                os::read_characteristic(&id, uuid16(BATTERY_SERVICE), uuid16(BATTERY_LEVEL_CHAR))?;
            value.first().copied().ok_or(Error::CharacteristicNotFound)
        })
    }

    /// Initiates bonding (pairing) with the device.
    ///
    /// **Android only**; [`ServiceError::Unsupported`] elsewhere (other
    /// platforms bond automatically as part of connecting/using a device).
    pub fn create_bond(&self) -> Reply<()> {
        let id = self.id.clone();
        off_thread(move || os::create_bond(&id))
    }

    /// Removes an existing bond with the device.
    ///
    /// **Android only**; [`ServiceError::Unsupported`] elsewhere.
    pub fn remove_bond(&self) -> Reply<()> {
        let id = self.id.clone();
        off_thread(move || os::remove_bond(&id))
    }
}

/// Runs `op`, which waits on the Bluetooth stack, on a thread of its own and
/// answers its reply when it returns: the caller's thread, a UI thread
/// among them, never waits on the radio.
#[cfg(any(
    target_os = "android",
    target_vendor = "apple",
    target_os = "windows",
    target_os = "linux"
))]
fn off_thread<T, F>(op: F) -> Reply<T>
where
    T: Send + 'static,
    F: FnOnce() -> Result<T> + Send + 'static,
{
    let (completer, reply) = viso_common::reply();
    let spawned = std::thread::Builder::new()
        .name("viso-ble".into())
        .spawn(move || completer.complete(op().map_err(Into::into)));
    match spawned {
        Ok(_) => reply,
        Err(error) => Reply::err(ServiceError::Failed(error.to_string())),
    }
}

/// Where Bluetooth is unsupported every operation answers at once.
#[cfg(not(any(
    target_os = "android",
    target_vendor = "apple",
    target_os = "windows",
    target_os = "linux"
)))]
fn off_thread<T, F>(op: F) -> Reply<T>
where
    F: FnOnce() -> Result<T>,
{
    Reply::ready(op().map_err(Into::into))
}

/// The callback invoked for each adapter-state change.
pub(crate) type AdapterStateCallback = Box<dyn FnMut(AdapterState) + Send + 'static>;
/// The callback invoked for each scan result.
pub(crate) type ScanResultCallback = Box<dyn FnMut(ScanResult) + Send + 'static>;
/// The callback invoked for each connection-state change.
pub(crate) type ConnectionStateCallback = Box<dyn FnMut(ConnectionState) + Send + 'static>;
/// The callback invoked for each characteristic notification.
pub(crate) type CharacteristicCallback = Box<dyn FnMut(Result<Vec<u8>>) + Send + 'static>;

/// A handle to an active stream (a `watch_*` subscription).
///
/// The stream stays active as long as this handle is alive. Dropping it — or
/// calling [`cancel`](Subscription::cancel) — stops the stream and releases the
/// platform resources behind it.
#[must_use = "the subscription is cancelled as soon as it is dropped; hold onto it to keep receiving updates"]
pub struct Subscription {
    // Called once, on drop, to tear down the platform watcher.
    cancel: Option<Box<dyn FnOnce() + Send>>,
}

impl Subscription {
    /// Builds a subscription from a teardown closure run once when the
    /// subscription is dropped or cancelled.
    #[cfg_attr(
        not(any(
            target_os = "android",
            target_vendor = "apple",
            target_os = "windows",
            target_os = "linux"
        )),
        allow(dead_code)
    )]
    pub(crate) fn new(cancel: impl FnOnce() + Send + 'static) -> Self {
        Subscription {
            cancel: Some(Box::new(cancel)),
        }
    }

    /// Cancels the subscription immediately, rather than waiting for the drop.
    pub fn cancel(mut self) {
        if let Some(cancel) = self.cancel.take() {
            cancel();
        }
    }
}

impl Drop for Subscription {
    fn drop(&mut self) {
        if let Some(cancel) = self.cancel.take() {
            cancel();
        }
    }
}

impl std::fmt::Debug for Subscription {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Subscription").finish_non_exhaustive()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uuid16_expands_to_base_uuid() {
        // The Battery Service short UUID expands to its full 128-bit form.
        assert_eq!(
            uuid16(0x180F),
            Uuid::parse_str("0000180F-0000-1000-8000-00805F9B34FB").unwrap()
        );
    }

    #[test]
    fn device_id_round_trips() {
        let bt = Bluetooth::new();
        let dev = bt.device(DeviceId::from("AA:BB:CC:DD:EE:FF"));
        assert_eq!(dev.id().0, "AA:BB:CC:DD:EE:FF");
    }

    #[test]
    fn properties_are_bitflags() {
        let p = CharacteristicProperties::READ | CharacteristicProperties::NOTIFY;
        assert!(p.contains(CharacteristicProperties::READ));
        assert!(!p.contains(CharacteristicProperties::WRITE));
    }

    #[test]
    fn empty_filter_matches_everything() {
        let filter = ScanFilter::default();
        assert!(filter.matches(&ScanResult::default()));
    }

    #[test]
    fn filter_matches_service_uuid() {
        let wanted = uuid16(0x180F);
        let filter = ScanFilter {
            with_services: vec![wanted],
            ..Default::default()
        };
        let mut result = ScanResult::default();
        assert!(!filter.matches(&result));
        result.service_uuids.push(wanted);
        assert!(filter.matches(&result));
    }

    #[test]
    fn filter_matches_name_against_adv_or_platform() {
        let filter = ScanFilter {
            with_names: vec!["Pixel".to_owned()],
            ..Default::default()
        };
        let mut result = ScanResult::default();
        assert!(!filter.matches(&result));
        result.adv_name = Some("Pixel".to_owned());
        assert!(filter.matches(&result));
        result.adv_name = None;
        result.platform_name = Some("Pixel".to_owned());
        assert!(filter.matches(&result));
    }

    #[test]
    fn filter_matches_remote_id() {
        let filter = ScanFilter {
            with_remote_ids: vec![DeviceId::from("AA:BB:CC:DD:EE:FF")],
            ..Default::default()
        };
        let mut result = ScanResult::default();
        assert!(!filter.matches(&result));
        result.device_id = DeviceId::from("AA:BB:CC:DD:EE:FF");
        assert!(filter.matches(&result));
    }

    #[test]
    fn filter_criteria_are_anded() {
        let wanted = uuid16(0x180F);
        let filter = ScanFilter {
            with_services: vec![wanted],
            with_names: vec!["Pixel".to_owned()],
            ..Default::default()
        };
        let mut result = ScanResult {
            adv_name: Some("Pixel".to_owned()),
            ..Default::default()
        };
        // Name matches but service does not → rejected.
        assert!(!filter.matches(&result));
        result.service_uuids.push(wanted);
        assert!(filter.matches(&result));
    }
}
