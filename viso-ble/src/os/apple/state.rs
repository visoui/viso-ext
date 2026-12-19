//! Shared state for the CoreBluetooth backend.
//!
//! Lives inside an `Rc<RefCell<State>>` shared between the command loop (which
//! initiates objc calls) and the delegates (which receive the async results).
//! Only ever touched on the manager's serial queue, so the `Rc`/`RefCell` are
//! sound.
//!
//! Each one-shot operation parks a reply `Sender` in a map keyed by the target
//! (device, characteristic, …); the matching delegate callback pops the waiters
//! and sends the outcome. Streams register callbacks that the same callbacks fan
//! out to.

use std::collections::HashMap;
use std::sync::mpsc::Sender;

use objc2::rc::Retained;
use objc2_core_bluetooth::{CBCharacteristic, CBDescriptor, CBPeripheral, CBService};
use uuid::Uuid;

use super::{
    characteristic_uuid_of, descriptor_key_of, gatt_services_of, map_ns_error, read_char_value,
    read_descriptor_value,
};
use crate::{
    AdapterState, AdapterStateCallback, CharacteristicCallback, ConnectionState,
    ConnectionStateCallback, DeviceId, Error, Result, ScanResult, ScanResultCallback, Service,
};

/// Identifies a specific characteristic on a device: `(service uuid, char uuid)`.
pub(super) type CharKey = (DeviceId, Uuid, Uuid);
/// Identifies a specific descriptor: `(device, service, char, descriptor)`.
pub(super) type DescKey = (DeviceId, Uuid, Uuid, Uuid);

#[derive(Default)]
pub(super) struct State {
    /// The most recent adapter state reported by the manager.
    pub(super) adapter: AdapterState,
    /// Whether the manager reported its first state yet: until it does, its
    /// `state` reads `Unknown` whatever the radio is.
    pub(super) adapter_known: bool,
    /// The `adapter_state` calls made before that first report.
    pub(super) adapter_waiters: Vec<Sender<Result<AdapterState>>>,

    /// Peripherals we've seen (scan/connect/retrieve), keyed by device id, so a
    /// later command can reach the live objc object.
    pub(super) peripherals: HashMap<DeviceId, Retained<CBPeripheral>>,

    // ── one-shot waiters ────────────────────────────────────────────────────
    pub(super) connect_waiters: HashMap<DeviceId, Vec<Sender<Result<()>>>>,
    pub(super) rssi_waiters: HashMap<DeviceId, Vec<Sender<Result<i16>>>>,
    pub(super) discover_waiters: HashMap<DeviceId, Vec<Sender<Result<Vec<Service>>>>>,
    pub(super) read_char_waiters: HashMap<CharKey, Vec<Sender<Result<Vec<u8>>>>>,
    pub(super) write_char_waiters: HashMap<CharKey, Vec<Sender<Result<()>>>>,
    pub(super) notify_waiters: HashMap<CharKey, Vec<Sender<Result<()>>>>,
    pub(super) read_desc_waiters: HashMap<DescKey, Vec<Sender<Result<Vec<u8>>>>>,
    pub(super) write_desc_waiters: HashMap<DescKey, Vec<Sender<Result<()>>>>,

    // ── stream sinks ─────────────────────────────────────────────────────────
    pub(super) adapter_sinks: Vec<(u64, AdapterStateCallback)>,
    pub(super) scan_sinks: Vec<(u64, ScanResultCallback)>,
    pub(super) conn_sinks: HashMap<DeviceId, Vec<(u64, ConnectionStateCallback)>>,
    pub(super) notify_sinks: HashMap<CharKey, Vec<(u64, CharacteristicCallback)>>,
}

impl State {
    pub(super) fn peripheral(&self, id: &DeviceId) -> Option<Retained<CBPeripheral>> {
        self.peripherals.get(id).cloned()
    }

    pub(super) fn remember_peripheral(&mut self, peripheral: Retained<CBPeripheral>) {
        let id = super::device_id_of(&peripheral);
        self.peripherals.entry(id).or_insert(peripheral);
    }

    // ── adapter ──────────────────────────────────────────────────────────────

    pub(super) fn on_adapter_state(&mut self, state: AdapterState) {
        self.adapter = state;
        self.adapter_known = true;
        for waiter in self.adapter_waiters.drain(..) {
            let _ = waiter.send(Ok(state));
        }
        for (_, cb) in self.adapter_sinks.iter_mut() {
            cb(state);
        }
    }

    // ── scan ───────────────────────────────────────────────────────────────

    pub(super) fn on_scan_result(&mut self, result: ScanResult) {
        for (_, cb) in self.scan_sinks.iter_mut() {
            cb(result.clone());
        }
    }

    // ── connection ────────────────────────────────────────────────────────

    pub(super) fn on_connected(&mut self, id: &DeviceId) {
        if let Some(waiters) = self.connect_waiters.remove(id) {
            for tx in waiters {
                let _ = tx.send(Ok(()));
            }
        }
        self.emit_connection(id, ConnectionState::Connected);
    }

    pub(super) fn on_connect_failed(&mut self, id: &DeviceId, reason: Option<String>) {
        if let Some(waiters) = self.connect_waiters.remove(id) {
            for tx in waiters {
                let _ = tx.send(Err(Error::Platform(
                    reason.clone().unwrap_or_else(|| "connection failed".into()),
                )));
            }
        }
        self.emit_connection(id, ConnectionState::Disconnected(reason));
    }

    pub(super) fn on_disconnected(&mut self, id: &DeviceId, reason: Option<String>) {
        // Fail any operations still parked on this device.
        self.fail_device_waiters(id, || Error::NotConnected);
        self.emit_connection(id, ConnectionState::Disconnected(reason));
    }

    fn emit_connection(&mut self, id: &DeviceId, state: ConnectionState) {
        if let Some(sinks) = self.conn_sinks.get_mut(id) {
            for (_, cb) in sinks.iter_mut() {
                cb(state.clone());
            }
        }
    }

    /// Fails every one-shot waiter targeting `id` (used on disconnect).
    fn fail_device_waiters(&mut self, id: &DeviceId, err: impl Fn() -> Error) {
        if let Some(waiters) = self.rssi_waiters.remove(id) {
            for tx in waiters {
                let _ = tx.send(Err(err()));
            }
        }
        if let Some(waiters) = self.discover_waiters.remove(id) {
            for tx in waiters {
                let _ = tx.send(Err(err()));
            }
        }
        for map_key in self
            .read_char_waiters
            .keys()
            .filter(|(d, _, _)| d == id)
            .cloned()
            .collect::<Vec<_>>()
        {
            if let Some(waiters) = self.read_char_waiters.remove(&map_key) {
                for tx in waiters {
                    let _ = tx.send(Err(err()));
                }
            }
        }
        for map_key in self
            .write_char_waiters
            .keys()
            .filter(|(d, _, _)| d == id)
            .cloned()
            .collect::<Vec<_>>()
        {
            if let Some(waiters) = self.write_char_waiters.remove(&map_key) {
                for tx in waiters {
                    let _ = tx.send(Err(err()));
                }
            }
        }
        for map_key in self
            .notify_waiters
            .keys()
            .filter(|(d, _, _)| d == id)
            .cloned()
            .collect::<Vec<_>>()
        {
            if let Some(waiters) = self.notify_waiters.remove(&map_key) {
                for tx in waiters {
                    let _ = tx.send(Err(err()));
                }
            }
        }
    }

    // ── RSSI ──────────────────────────────────────────────────────────────

    pub(super) fn on_rssi(&mut self, id: &DeviceId, result: Result<i16>) {
        if let Some(waiters) = self.rssi_waiters.remove(id) {
            for tx in waiters {
                let _ = tx.send(result.clone());
            }
        }
    }

    // ── discovery ────────────────────────────────────────────────────────────

    pub(super) fn on_services_discovered(
        &mut self,
        id: &DeviceId,
        peripheral: &CBPeripheral,
        error: Option<&objc2_foundation::NSError>,
    ) {
        let result = match error {
            Some(e) => Err(map_ns_error(e)),
            None => Ok(gatt_services_of(peripheral)),
        };
        if let Some(waiters) = self.discover_waiters.remove(id) {
            for tx in waiters {
                let _ = tx.send(result.clone());
            }
        }
    }

    pub(super) fn on_characteristics_discovered(
        &mut self,
        _id: &DeviceId,
        _peripheral: &CBPeripheral,
        _service: &CBService,
        _error: Option<&objc2_foundation::NSError>,
    ) {
        // Characteristic discovery is driven internally by `discover_services`
        // (see the actor); nothing extra to resolve here beyond keeping the
        // callback wired for completeness.
    }

    pub(super) fn on_descriptors_discovered(
        &mut self,
        _id: &DeviceId,
        _peripheral: &CBPeripheral,
        _characteristic: &CBCharacteristic,
        _error: Option<&objc2_foundation::NSError>,
    ) {
    }

    // ── characteristic value (read + notify) ─────────────────────────────────

    pub(super) fn on_characteristic_value(
        &mut self,
        id: &DeviceId,
        characteristic: &CBCharacteristic,
        error: Option<&objc2_foundation::NSError>,
    ) {
        let Some(key) = char_key(id, characteristic) else {
            return;
        };
        let result = match error {
            Some(e) => Err(map_ns_error(e)),
            None => Ok(read_char_value(characteristic)),
        };
        // Resolve a pending one-shot read, if any.
        if let Some(waiters) = self.read_char_waiters.remove(&key) {
            for tx in waiters {
                let _ = tx.send(result.clone());
            }
        }
        // Fan out to notification subscribers.
        if let Some(sinks) = self.notify_sinks.get_mut(&key) {
            for (_, cb) in sinks.iter_mut() {
                cb(result.clone());
            }
        }
    }

    pub(super) fn on_characteristic_written(
        &mut self,
        id: &DeviceId,
        characteristic: &CBCharacteristic,
        error: Option<&objc2_foundation::NSError>,
    ) {
        let Some(key) = char_key(id, characteristic) else {
            return;
        };
        let result = match error {
            Some(e) => Err(map_ns_error(e)),
            None => Ok(()),
        };
        if let Some(waiters) = self.write_char_waiters.remove(&key) {
            for tx in waiters {
                let _ = tx.send(result.clone());
            }
        }
    }

    pub(super) fn on_notify_state(
        &mut self,
        id: &DeviceId,
        characteristic: &CBCharacteristic,
        error: Option<&objc2_foundation::NSError>,
    ) {
        let Some(key) = char_key(id, characteristic) else {
            return;
        };
        let result = match error {
            Some(e) => Err(map_ns_error(e)),
            None => Ok(()),
        };
        if let Some(waiters) = self.notify_waiters.remove(&key) {
            for tx in waiters {
                let _ = tx.send(result.clone());
            }
        }
    }

    // ── descriptor value ─────────────────────────────────────────────────────

    pub(super) fn on_descriptor_value(
        &mut self,
        id: &DeviceId,
        descriptor: &CBDescriptor,
        error: Option<&objc2_foundation::NSError>,
    ) {
        let Some(key) = desc_key(id, descriptor) else {
            return;
        };
        let result = match error {
            Some(e) => Err(map_ns_error(e)),
            None => Ok(read_descriptor_value(descriptor)),
        };
        if let Some(waiters) = self.read_desc_waiters.remove(&key) {
            for tx in waiters {
                let _ = tx.send(result.clone());
            }
        }
    }

    pub(super) fn on_descriptor_written(
        &mut self,
        id: &DeviceId,
        descriptor: &CBDescriptor,
        error: Option<&objc2_foundation::NSError>,
    ) {
        let Some(key) = desc_key(id, descriptor) else {
            return;
        };
        let result = match error {
            Some(e) => Err(map_ns_error(e)),
            None => Ok(()),
        };
        if let Some(waiters) = self.write_desc_waiters.remove(&key) {
            for tx in waiters {
                let _ = tx.send(result.clone());
            }
        }
    }
}

/// Builds a [`CharKey`] from a characteristic's owning service + own UUID.
fn char_key(id: &DeviceId, characteristic: &CBCharacteristic) -> Option<CharKey> {
    let (service, chr) = characteristic_uuid_of(characteristic)?;
    Some((id.clone(), service, chr))
}

/// Builds a [`DescKey`] from a descriptor's ancestry.
fn desc_key(id: &DeviceId, descriptor: &CBDescriptor) -> Option<DescKey> {
    let (service, chr, desc) = descriptor_key_of(descriptor)?;
    Some((id.clone(), service, chr, desc))
}
