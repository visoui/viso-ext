//! Fallback backend for platforms with no Bluetooth support.
//!
//! Every function here defines the platform-agnostic contract that the real
//! backends (android / apple / windows / linux) implement.

use uuid::Uuid;

use crate::{
    AdapterState, AdapterStateCallback, CharacteristicCallback, ConnectionStateCallback, DeviceId,
    Error, Result, ScanFilter, ScanResultCallback, Service, Subscription, WriteType,
};

pub(crate) fn is_supported() -> Result<bool> {
    Ok(false)
}

pub(crate) fn adapter_state() -> Result<AdapterState> {
    Ok(AdapterState::Unavailable)
}

pub(crate) fn watch_adapter_state(_on_change: AdapterStateCallback) -> Result<Subscription> {
    Err(Error::Unsupported)
}

pub(crate) fn start_scan(_filter: ScanFilter) -> Result<()> {
    Err(Error::Unsupported)
}

pub(crate) fn stop_scan() -> Result<()> {
    Err(Error::Unsupported)
}

pub(crate) fn watch_scan_results(_on_result: ScanResultCallback) -> Result<Subscription> {
    Err(Error::Unsupported)
}

pub(crate) fn connected_devices() -> Result<Vec<DeviceId>> {
    Ok(Vec::new())
}

pub(crate) fn platform_name(_id: &DeviceId) -> Result<Option<String>> {
    Err(Error::Unsupported)
}

pub(crate) fn connect(_id: &DeviceId) -> Result<()> {
    Err(Error::Unsupported)
}

pub(crate) fn disconnect(_id: &DeviceId) -> Result<()> {
    Err(Error::Unsupported)
}

pub(crate) fn is_connected(_id: &DeviceId) -> Result<bool> {
    Ok(false)
}

pub(crate) fn watch_connection_state(
    _id: &DeviceId,
    _on_change: ConnectionStateCallback,
) -> Result<Subscription> {
    Err(Error::Unsupported)
}

pub(crate) fn read_rssi(_id: &DeviceId) -> Result<i16> {
    Err(Error::Unsupported)
}

pub(crate) fn request_mtu(_id: &DeviceId, _mtu: u16) -> Result<u16> {
    Err(Error::Unsupported)
}

pub(crate) fn discover_services(_id: &DeviceId) -> Result<Vec<Service>> {
    Err(Error::Unsupported)
}

pub(crate) fn read_characteristic(
    _id: &DeviceId,
    _service: Uuid,
    _characteristic: Uuid,
) -> Result<Vec<u8>> {
    Err(Error::Unsupported)
}

pub(crate) fn write_characteristic(
    _id: &DeviceId,
    _service: Uuid,
    _characteristic: Uuid,
    _value: &[u8],
    _write_type: WriteType,
) -> Result<()> {
    Err(Error::Unsupported)
}

pub(crate) fn set_notify(
    _id: &DeviceId,
    _service: Uuid,
    _characteristic: Uuid,
    _enable: bool,
) -> Result<()> {
    Err(Error::Unsupported)
}

pub(crate) fn watch_characteristic(
    _id: &DeviceId,
    _service: Uuid,
    _characteristic: Uuid,
    _on_value: CharacteristicCallback,
) -> Result<Subscription> {
    Err(Error::Unsupported)
}

pub(crate) fn read_descriptor(
    _id: &DeviceId,
    _service: Uuid,
    _characteristic: Uuid,
    _descriptor: Uuid,
) -> Result<Vec<u8>> {
    Err(Error::Unsupported)
}

pub(crate) fn write_descriptor(
    _id: &DeviceId,
    _service: Uuid,
    _characteristic: Uuid,
    _descriptor: Uuid,
    _value: &[u8],
) -> Result<()> {
    Err(Error::Unsupported)
}

pub(crate) fn create_bond(_id: &DeviceId) -> Result<()> {
    Err(Error::Unsupported)
}

pub(crate) fn remove_bond(_id: &DeviceId) -> Result<()> {
    Err(Error::Unsupported)
}
