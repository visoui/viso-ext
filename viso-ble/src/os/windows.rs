//! Windows BLE backend, built on WinRT.
//!
//! Central-role BLE on Windows spreads across three WinRT namespaces:
//!
//! * **Scanning** uses [`BluetoothLEAdvertisementWatcher`] — its `Received`
//!   event delivers each advertisement (address, RSSI, name, service UUIDs,
//!   manufacturer data).
//! * **Devices** are reached by 48-bit address through
//!   [`BluetoothLEDevice::FromBluetoothAddressAsync`]; there is no explicit
//!   "connect" call — resolving the device and doing GATT I/O opens the
//!   connection, and dropping every handle closes it. We keep resolved devices
//!   in a process-wide table so a [`DeviceId`] round-trips to a live handle.
//! * **GATT** hangs off the device: services → characteristics → descriptors,
//!   each read/written through an `IAsyncOperation`.
//!
//! Every WinRT async call is driven by [`block_on`], which parks the calling
//! thread on the operation's completion handler — no async runtime needed. This
//! matches the blocking one-shot shape the crate's public API promises.
//!
//! A [`DeviceId`] is the device's 48-bit Bluetooth address rendered as an
//! uppercase colon-separated MAC (`AA:BB:CC:DD:EE:FF`), matching Android/Linux.

use std::collections::HashMap;
use std::sync::{Mutex, OnceLock, mpsc};
use std::time::Duration;

use uuid::Uuid;
use windows::Devices::Bluetooth::Advertisement::{
    BluetoothLEAdvertisementReceivedEventArgs, BluetoothLEAdvertisementWatcher,
    BluetoothLEScanningMode,
};
use windows::Devices::Bluetooth::GenericAttributeProfile::{
    GattCharacteristic, GattCharacteristicProperties,
    GattClientCharacteristicConfigurationDescriptorValue, GattCommunicationStatus, GattDescriptor,
    GattDeviceService, GattWriteOption,
};
use windows::Devices::Bluetooth::{
    BluetoothCacheMode, BluetoothConnectionStatus, BluetoothLEDevice,
};
use windows::Devices::Radios::RadioState;
use windows::Foundation::TypedEventHandler;
use windows::Storage::Streams::{DataReader, DataWriter, IBuffer};
use windows::core::{GUID, Ref, Result as WinResult};
use windows_future::{AsyncOperationCompletedHandler, AsyncStatus, IAsyncOperation};

use crate::{
    AdapterState, AdapterStateCallback, Characteristic, CharacteristicCallback,
    CharacteristicProperties, ConnectionState, ConnectionStateCallback, DEFAULT_TIMEOUT,
    Descriptor, DeviceId, Error, Result, ScanFilter, ScanResult, ScanResultCallback, Service,
    Subscription, WriteType,
};

// ── async plumbing ──────────────────────────────────────────────────────────

/// Maps a WinRT error to our [`Error`], tagging it with the call that failed.
fn platform(context: &str, err: windows::core::Error) -> Error {
    Error::Platform(format!("{context}: {err}"))
}

/// Blocks the current thread until `op` completes, returning its result.
///
/// Registers a completion handler that signals a channel, then reads the
/// results. If the operation has already finished, `SetCompleted` invokes the
/// handler synchronously, so this never deadlocks.
fn block_on<T>(op: IAsyncOperation<T>, timeout: Duration) -> Result<T>
where
    T: windows::core::RuntimeType + 'static,
{
    let (tx, rx) = mpsc::channel::<()>();
    let handler = AsyncOperationCompletedHandler::<T>::new(
        move |_op: Ref<IAsyncOperation<T>>, _status: AsyncStatus| {
            let _ = tx.send(());
            Ok(())
        },
    );
    op.SetCompleted(&handler)
        .map_err(|e| platform("SetCompleted", e))?;

    match rx.recv_timeout(timeout) {
        Ok(()) => {}
        Err(mpsc::RecvTimeoutError::Timeout) => return Err(Error::Timeout),
        Err(mpsc::RecvTimeoutError::Disconnected) => return Err(Error::Unknown),
    }

    let status = op.Status().map_err(|e| platform("Status", e))?;
    if status != AsyncStatus::Completed {
        return Err(Error::Unknown);
    }
    op.GetResults().map_err(|e| platform("GetResults", e))
}

// ── id / uuid / buffer conversion ───────────────────────────────────────────

/// Formats a 48-bit Bluetooth address as an uppercase colon-MAC.
fn device_id_from_address(address: u64) -> DeviceId {
    let b = address.to_be_bytes();
    DeviceId(format!(
        "{:02X}:{:02X}:{:02X}:{:02X}:{:02X}:{:02X}",
        b[2], b[3], b[4], b[5], b[6], b[7]
    ))
}

/// Parses a colon-MAC [`DeviceId`] back into a 48-bit address.
fn address_from_device_id(id: &DeviceId) -> Result<u64> {
    let mut address: u64 = 0;
    let mut count = 0;
    for part in id.0.split(':') {
        let byte = u8::from_str_radix(part, 16).map_err(|_| Error::Unknown)?;
        address = (address << 8) | byte as u64;
        count += 1;
    }
    if count != 6 {
        return Err(Error::Unknown);
    }
    Ok(address)
}

/// Converts a [`Uuid`] to a WinRT [`GUID`].
fn guid_from_uuid(uuid: Uuid) -> GUID {
    GUID::from_u128(uuid.as_u128())
}

/// Converts a WinRT [`GUID`] to a [`Uuid`].
fn uuid_from_guid(guid: GUID) -> Uuid {
    Uuid::from_u128(guid.to_u128())
}

/// Reads a WinRT [`IBuffer`] into a `Vec<u8>`.
fn buffer_to_vec(buffer: &IBuffer) -> WinResult<Vec<u8>> {
    let len = buffer.Length()?;
    if len == 0 {
        return Ok(Vec::new());
    }
    let reader = DataReader::FromBuffer(buffer)?;
    let mut bytes = vec![0u8; len as usize];
    reader.ReadBytes(&mut bytes)?;
    Ok(bytes)
}

/// Packs `bytes` into a fresh WinRT [`IBuffer`] for a write.
fn vec_to_buffer(bytes: &[u8]) -> WinResult<IBuffer> {
    let writer = DataWriter::new()?;
    writer.WriteBytes(bytes)?;
    writer.DetachBuffer()
}

// ── device handle cache ─────────────────────────────────────────────────────

/// Live [`BluetoothLEDevice`] handles, keyed by [`DeviceId`].
///
/// Windows opens the connection lazily when GATT I/O first touches a resolved
/// device and closes it when the last handle drops, so we must hold the handle
/// for the lifetime of a logical "connection". The [`BluetoothLEDevice`]
/// bindings are agile, but not `Send` in Rust's eyes, so the whole table lives
/// behind a wrapper we assert is safe to share.
struct DeviceCache {
    devices: Mutex<HashMap<DeviceId, BluetoothLEDevice>>,
}

// SAFETY: WinRT `BluetoothLEDevice` objects are agile (free-threaded); the COM
// runtime marshals calls across threads. We only ever touch them under the
// mutex, so there is no data race on the Rust side either.
unsafe impl Send for DeviceCache {}
unsafe impl Sync for DeviceCache {}

fn device_cache() -> &'static DeviceCache {
    static CACHE: OnceLock<DeviceCache> = OnceLock::new();
    CACHE.get_or_init(|| DeviceCache {
        devices: Mutex::new(HashMap::new()),
    })
}

/// Returns the cached handle for `id`, resolving and caching it if absent.
fn resolve_device(id: &DeviceId) -> Result<BluetoothLEDevice> {
    if let Some(device) = device_cache()
        .devices
        .lock()
        .ok()
        .and_then(|map| map.get(id).cloned())
    {
        return Ok(device);
    }

    let address = address_from_device_id(id)?;
    let op = BluetoothLEDevice::FromBluetoothAddressAsync(address)
        .map_err(|e| platform("FromBluetoothAddressAsync", e))?;
    let device = block_on(op, DEFAULT_TIMEOUT)?;
    // `FromBluetoothAddressAsync` yields null when the address is unknown.
    if device.DeviceId().is_err() {
        return Err(Error::NotConnected);
    }

    if let Ok(mut map) = device_cache().devices.lock() {
        map.insert(id.clone(), device.clone());
    }
    Ok(device)
}

/// Drops the cached handle for `id`, which closes the connection.
fn forget_device(id: &DeviceId) {
    if let Ok(mut map) = device_cache().devices.lock() {
        map.remove(id);
    }
}

// ── GATT lookup helpers ─────────────────────────────────────────────────────

/// A small iterator over an `IVectorView`, since the bindings expose only
/// `Size`/`GetAt`.
fn vector_view_iter<T>(view: &windows_collections::IVectorView<T>) -> WinResult<Vec<T>>
where
    T: windows::core::RuntimeType + 'static,
{
    let size = view.Size()?;
    let mut items = Vec::with_capacity(size as usize);
    for i in 0..size {
        items.push(view.GetAt(i)?);
    }
    Ok(items)
}

/// Finds a service on a device by UUID (uncached, i.e. from the device).
fn find_service(device: &BluetoothLEDevice, service: Uuid) -> Result<GattDeviceService> {
    let op = device
        .GetGattServicesForUuidAsync(guid_from_uuid(service))
        .map_err(|e| platform("GetGattServicesForUuidAsync", e))?;
    let result = block_on(op, DEFAULT_TIMEOUT)?;
    if result.Status().map_err(|e| platform("Status", e))? != GattCommunicationStatus::Success {
        return Err(Error::ServiceNotFound);
    }
    let services = result.Services().map_err(|e| platform("Services", e))?;
    vector_view_iter(&services)
        .map_err(|e| platform("Services iter", e))?
        .into_iter()
        .next()
        .ok_or(Error::ServiceNotFound)
}

/// Finds a characteristic on a service by UUID.
fn find_characteristic(
    service: &GattDeviceService,
    characteristic: Uuid,
) -> Result<GattCharacteristic> {
    let op = service
        .GetCharacteristicsForUuidAsync(guid_from_uuid(characteristic))
        .map_err(|e| platform("GetCharacteristicsForUuidAsync", e))?;
    let result = block_on(op, DEFAULT_TIMEOUT)?;
    if result.Status().map_err(|e| platform("Status", e))? != GattCommunicationStatus::Success {
        return Err(Error::CharacteristicNotFound);
    }
    let chars = result
        .Characteristics()
        .map_err(|e| platform("Characteristics", e))?;
    vector_view_iter(&chars)
        .map_err(|e| platform("Characteristics iter", e))?
        .into_iter()
        .next()
        .ok_or(Error::CharacteristicNotFound)
}

/// Finds a descriptor on a characteristic by UUID.
fn find_descriptor(
    characteristic: &GattCharacteristic,
    descriptor: Uuid,
) -> Result<GattDescriptor> {
    let op = characteristic
        .GetDescriptorsForUuidAsync(guid_from_uuid(descriptor))
        .map_err(|e| platform("GetDescriptorsForUuidAsync", e))?;
    let result = block_on(op, DEFAULT_TIMEOUT)?;
    if result.Status().map_err(|e| platform("Status", e))? != GattCommunicationStatus::Success {
        return Err(Error::CharacteristicNotFound);
    }
    let descs = result
        .Descriptors()
        .map_err(|e| platform("Descriptors", e))?;
    vector_view_iter(&descs)
        .map_err(|e| platform("Descriptors iter", e))?
        .into_iter()
        .next()
        .ok_or(Error::CharacteristicNotFound)
}

/// Resolves a device and drills down to one of its characteristics.
fn resolve_characteristic(
    id: &DeviceId,
    service: Uuid,
    characteristic: Uuid,
) -> Result<GattCharacteristic> {
    let device = resolve_device(id)?;
    let service = find_service(&device, service)?;
    find_characteristic(&service, characteristic)
}

/// Maps WinRT characteristic properties to our bitflags.
fn map_properties(props: GattCharacteristicProperties) -> CharacteristicProperties {
    let bits = props.0;
    let mut out = CharacteristicProperties::empty();
    if bits & GattCharacteristicProperties::Broadcast.0 != 0 {
        out |= CharacteristicProperties::BROADCAST;
    }
    if bits & GattCharacteristicProperties::Read.0 != 0 {
        out |= CharacteristicProperties::READ;
    }
    if bits & GattCharacteristicProperties::WriteWithoutResponse.0 != 0 {
        out |= CharacteristicProperties::WRITE_WITHOUT_RESPONSE;
    }
    if bits & GattCharacteristicProperties::Write.0 != 0 {
        out |= CharacteristicProperties::WRITE;
    }
    if bits & GattCharacteristicProperties::Notify.0 != 0 {
        out |= CharacteristicProperties::NOTIFY;
    }
    if bits & GattCharacteristicProperties::Indicate.0 != 0 {
        out |= CharacteristicProperties::INDICATE;
    }
    if bits & GattCharacteristicProperties::AuthenticatedSignedWrites.0 != 0 {
        out |= CharacteristicProperties::AUTHENTICATED_SIGNED_WRITES;
    }
    if bits & GattCharacteristicProperties::ExtendedProperties.0 != 0 {
        out |= CharacteristicProperties::EXTENDED_PROPERTIES;
    }
    out
}

// ── adapter ─────────────────────────────────────────────────────────────────

/// Returns the default Bluetooth adapter, if the machine has one.
fn default_adapter() -> Result<Option<windows::Devices::Bluetooth::BluetoothAdapter>> {
    use windows::Devices::Bluetooth::BluetoothAdapter;
    let op = BluetoothAdapter::GetDefaultAsync().map_err(|e| platform("GetDefaultAsync", e))?;
    match block_on(op, DEFAULT_TIMEOUT) {
        Ok(adapter) => Ok(Some(adapter)),
        // A machine with no adapter yields null → an error resolving it.
        Err(_) => Ok(None),
    }
}

pub(crate) fn is_supported() -> Result<bool> {
    match default_adapter()? {
        Some(adapter) => Ok(adapter
            .IsLowEnergySupported()
            .map_err(|e| platform("IsLowEnergySupported", e))?),
        None => Ok(false),
    }
}

pub(crate) fn adapter_state() -> Result<AdapterState> {
    let Some(adapter) = default_adapter()? else {
        return Ok(AdapterState::Unavailable);
    };
    if !adapter
        .IsLowEnergySupported()
        .map_err(|e| platform("IsLowEnergySupported", e))?
    {
        return Ok(AdapterState::Unavailable);
    }
    let op = adapter
        .GetRadioAsync()
        .map_err(|e| platform("GetRadioAsync", e))?;
    let radio = block_on(op, DEFAULT_TIMEOUT)?;
    let state = radio.State().map_err(|e| platform("Radio.State", e))?;
    Ok(match state {
        RadioState::On => AdapterState::PoweredOn,
        RadioState::Off | RadioState::Disabled => AdapterState::PoweredOff,
        _ => AdapterState::Unknown,
    })
}

pub(crate) fn watch_adapter_state(mut on_change: AdapterStateCallback) -> Result<Subscription> {
    // WinRT has no lightweight radio-state event on `BluetoothAdapter`; report
    // the current state once and hold the subscription open. Consumers get the
    // definitive answer from `adapter_state`.
    on_change(adapter_state().unwrap_or(AdapterState::Unknown));
    Ok(Subscription::new(|| {}))
}

// ── scanning ────────────────────────────────────────────────────────────────

/// The one process-wide advertisement watcher, plus the filter applied to it.
struct ScanState {
    watcher: BluetoothLEAdvertisementWatcher,
    filter: ScanFilter,
    received_token: Mutex<Option<i64>>,
}

// SAFETY: the watcher is an agile WinRT object; we serialise all access.
unsafe impl Send for ScanState {}
unsafe impl Sync for ScanState {}

fn scan_state() -> Result<&'static Mutex<Option<ScanState>>> {
    static STATE: OnceLock<Mutex<Option<ScanState>>> = OnceLock::new();
    Ok(STATE.get_or_init(|| Mutex::new(None)))
}

/// Builds a [`ScanResult`] from a `Received` event's args.
fn scan_result_from(args: &BluetoothLEAdvertisementReceivedEventArgs) -> WinResult<ScanResult> {
    let address = args.BluetoothAddress()?;
    let rssi = args.RawSignalStrengthInDBm()?;
    let advertisement = args.Advertisement()?;

    let mut result = ScanResult {
        device_id: device_id_from_address(address),
        rssi,
        connectable: args.IsConnectable().unwrap_or(false),
        ..Default::default()
    };

    if let Ok(name) = advertisement.LocalName() {
        let name = name.to_string();
        if !name.is_empty() {
            result.adv_name = Some(name);
        }
    }

    if let Ok(tx) = args.TransmitPowerLevelInDBm()
        && let Ok(value) = tx.Value()
    {
        result.tx_power = Some(value);
    }

    if let Ok(uuids) = advertisement.ServiceUuids()
        && let Ok(list) = vector_view_iter_of_ivector(&uuids)
    {
        result.service_uuids = list.into_iter().map(uuid_from_guid).collect();
    }

    if let Ok(mfg) = advertisement.ManufacturerData()
        && let Ok(entries) = vector_view_iter_of_ivector(&mfg)
    {
        for entry in entries {
            if let (Ok(company), Ok(buffer)) = (entry.CompanyId(), entry.Data())
                && let Ok(bytes) = buffer_to_vec(&buffer)
            {
                result.manufacturer_data.insert(company, bytes);
            }
        }
    }

    Ok(result)
}

/// Iterates an `IVector` (not the read-only view) via `Size`/`GetAt`.
fn vector_view_iter_of_ivector<T>(vector: &windows_collections::IVector<T>) -> WinResult<Vec<T>>
where
    T: windows::core::RuntimeType + 'static,
{
    let size = vector.Size()?;
    let mut items = Vec::with_capacity(size as usize);
    for i in 0..size {
        items.push(vector.GetAt(i)?);
    }
    Ok(items)
}

/// Whether a scan result passes the active filter.
fn passes_filter(result: &ScanResult, filter: &ScanFilter) -> bool {
    if !filter.with_remote_ids.is_empty() && !filter.with_remote_ids.contains(&result.device_id) {
        return false;
    }
    if !filter.with_services.is_empty()
        && !filter
            .with_services
            .iter()
            .any(|s| result.service_uuids.contains(s))
    {
        return false;
    }
    if !filter.with_names.is_empty() {
        let matches = result
            .adv_name
            .as_deref()
            .map(|n| filter.with_names.iter().any(|w| w == n))
            .unwrap_or(false);
        if !matches {
            return false;
        }
    }
    true
}

pub(crate) fn start_scan(filter: ScanFilter) -> Result<()> {
    let state = scan_state()?;
    let mut guard = state.lock().map_err(|_| Error::Unknown)?;

    // Stop and replace any prior watcher so the new filter takes effect.
    if let Some(prev) = guard.take() {
        let _ = prev.watcher.Stop();
    }

    let watcher =
        BluetoothLEAdvertisementWatcher::new().map_err(|e| platform("Watcher::new", e))?;
    // Active scanning fetches scan-response payloads (names, more UUIDs).
    watcher
        .SetScanningMode(BluetoothLEScanningMode::Active)
        .map_err(|e| platform("SetScanningMode", e))?;
    watcher.Start().map_err(|e| platform("Watcher.Start", e))?;

    *guard = Some(ScanState {
        watcher,
        filter,
        received_token: Mutex::new(None),
    });
    Ok(())
}

pub(crate) fn stop_scan() -> Result<()> {
    let state = scan_state()?;
    let mut guard = state.lock().map_err(|_| Error::Unknown)?;
    if let Some(scan) = guard.take() {
        scan.watcher
            .Stop()
            .map_err(|e| platform("Watcher.Stop", e))?;
    }
    Ok(())
}

pub(crate) fn watch_scan_results(on_result: ScanResultCallback) -> Result<Subscription> {
    let state = scan_state()?;
    let guard = state.lock().map_err(|_| Error::Unknown)?;
    let Some(scan) = guard.as_ref() else {
        // No scan running: `start_scan` must be called first.
        return Err(Error::Unknown);
    };

    let filter = scan.filter.clone();
    let on_result = Mutex::new(on_result);
    let handler = TypedEventHandler::<
        BluetoothLEAdvertisementWatcher,
        BluetoothLEAdvertisementReceivedEventArgs,
    >::new(
        move |_sender, args: Ref<BluetoothLEAdvertisementReceivedEventArgs>| {
            if let Some(args) = args.as_ref()
                && let Ok(result) = scan_result_from(args)
                && passes_filter(&result, &filter)
                && let Ok(mut cb) = on_result.lock()
            {
                cb(result);
            }
            Ok(())
        },
    );

    let token = scan
        .watcher
        .Received(&handler)
        .map_err(|e| platform("Watcher.Received", e))?;
    if let Ok(mut slot) = scan.received_token.lock() {
        *slot = Some(token);
    }

    Ok(Subscription::new(move || {
        // Remove the handler; the watcher itself is torn down by `stop_scan`.
        if let Ok(state) = scan_state()
            && let Ok(guard) = state.lock()
            && let Some(scan) = guard.as_ref()
        {
            let _ = scan.watcher.RemoveReceived(token);
        }
    }))
}

// ── device queries ──────────────────────────────────────────────────────────

pub(crate) fn connected_devices() -> Result<Vec<DeviceId>> {
    // WinRT offers no system-wide "connected LE devices" list without an
    // enumeration query; report the devices we hold live handles to and that
    // are currently connected.
    let map = device_cache().devices.lock().map_err(|_| Error::Unknown)?;
    let mut ids = Vec::new();
    for (id, device) in map.iter() {
        if let Ok(status) = device.ConnectionStatus()
            && status == BluetoothConnectionStatus::Connected
        {
            ids.push(id.clone());
        }
    }
    Ok(ids)
}

pub(crate) fn platform_name(id: &DeviceId) -> Result<Option<String>> {
    let device = resolve_device(id)?;
    let name = device.Name().map_err(|e| platform("Name", e))?.to_string();
    Ok(if name.is_empty() { None } else { Some(name) })
}

pub(crate) fn connect(id: &DeviceId) -> Result<()> {
    // Resolving the device and touching its services establishes the link;
    // Windows has no separate connect call.
    let device = resolve_device(id)?;
    let op = device
        .GetGattServicesWithCacheModeAsync(BluetoothCacheMode::Uncached)
        .map_err(|e| platform("GetGattServicesAsync", e))?;
    let result = block_on(op, DEFAULT_TIMEOUT)?;
    match result.Status().map_err(|e| platform("Status", e))? {
        GattCommunicationStatus::Success => Ok(()),
        GattCommunicationStatus::Unreachable => Err(Error::NotConnected),
        GattCommunicationStatus::AccessDenied => Err(Error::PermissionDenied),
        _ => Err(Error::Unknown),
    }
}

pub(crate) fn disconnect(id: &DeviceId) -> Result<()> {
    // Dropping the last handle closes the connection.
    forget_device(id);
    Ok(())
}

pub(crate) fn is_connected(id: &DeviceId) -> Result<bool> {
    let map = device_cache().devices.lock().map_err(|_| Error::Unknown)?;
    let Some(device) = map.get(id) else {
        return Ok(false);
    };
    let status = device
        .ConnectionStatus()
        .map_err(|e| platform("ConnectionStatus", e))?;
    Ok(status == BluetoothConnectionStatus::Connected)
}

/// Holds a device handle and its `ConnectionStatusChanged` token so the drop
/// closure can remove the handler.
struct ConnectionWatch {
    device: BluetoothLEDevice,
    token: i64,
}

// SAFETY: agile WinRT object, touched only to remove the handler on drop.
unsafe impl Send for ConnectionWatch {}

pub(crate) fn watch_connection_state(
    id: &DeviceId,
    on_change: ConnectionStateCallback,
) -> Result<Subscription> {
    let device = resolve_device(id)?;

    let on_change = Mutex::new(on_change);
    let handler = TypedEventHandler::<BluetoothLEDevice, windows::core::IInspectable>::new(
        move |sender: Ref<BluetoothLEDevice>, _args| {
            if let Some(device) = sender.as_ref()
                && let Ok(status) = device.ConnectionStatus()
            {
                let state = match status {
                    BluetoothConnectionStatus::Connected => ConnectionState::Connected,
                    _ => ConnectionState::Disconnected(None),
                };
                if let Ok(mut cb) = on_change.lock() {
                    cb(state);
                }
            }
            Ok(())
        },
    );

    let token = device
        .ConnectionStatusChanged(&handler)
        .map_err(|e| platform("ConnectionStatusChanged", e))?;

    let watch = ConnectionWatch { device, token };
    Ok(Subscription::new(move || {
        let watch = watch;
        let _ = watch.device.RemoveConnectionStatusChanged(watch.token);
    }))
}

pub(crate) fn read_rssi(_id: &DeviceId) -> Result<i16> {
    // WinRT surfaces RSSI only through advertisement scans, not on a connected
    // device. Reading it on demand isn't supported.
    Err(Error::Unsupported)
}

pub(crate) fn request_mtu(_id: &DeviceId, _mtu: u16) -> Result<u16> {
    // Windows negotiates the MTU automatically; there is no client-side call.
    Err(Error::Unsupported)
}

// ── service discovery ───────────────────────────────────────────────────────

pub(crate) fn discover_services(id: &DeviceId) -> Result<Vec<Service>> {
    let device = resolve_device(id)?;
    let op = device
        .GetGattServicesWithCacheModeAsync(BluetoothCacheMode::Uncached)
        .map_err(|e| platform("GetGattServicesAsync", e))?;
    let result = block_on(op, DEFAULT_TIMEOUT)?;
    if result.Status().map_err(|e| platform("Status", e))? != GattCommunicationStatus::Success {
        return Err(Error::NotConnected);
    }
    let services = result.Services().map_err(|e| platform("Services", e))?;

    let mut out = Vec::new();
    for service in vector_view_iter(&services).map_err(|e| platform("Services iter", e))? {
        let service_uuid = uuid_from_guid(service.Uuid().map_err(|e| platform("Uuid", e))?);

        let char_op = service
            .GetCharacteristicsWithCacheModeAsync(BluetoothCacheMode::Uncached)
            .map_err(|e| platform("GetCharacteristicsAsync", e))?;
        let char_result = block_on(char_op, DEFAULT_TIMEOUT)?;
        let mut characteristics = Vec::new();
        if char_result.Status().map_err(|e| platform("Status", e))?
            == GattCommunicationStatus::Success
        {
            let chars = char_result
                .Characteristics()
                .map_err(|e| platform("Characteristics", e))?;
            for chr in vector_view_iter(&chars).map_err(|e| platform("Characteristics iter", e))? {
                let char_uuid = uuid_from_guid(chr.Uuid().map_err(|e| platform("Uuid", e))?);
                let properties = map_properties(
                    chr.CharacteristicProperties()
                        .map_err(|e| platform("CharacteristicProperties", e))?,
                );
                let instance_id =
                    chr.AttributeHandle()
                        .map_err(|e| platform("AttributeHandle", e))? as u32;

                let mut descriptors = Vec::new();
                if let Ok(desc_op) =
                    chr.GetDescriptorsWithCacheModeAsync(BluetoothCacheMode::Uncached)
                    && let Ok(desc_result) = block_on(desc_op, DEFAULT_TIMEOUT)
                    && desc_result.Status().ok() == Some(GattCommunicationStatus::Success)
                    && let Ok(descs) = desc_result.Descriptors()
                    && let Ok(list) = vector_view_iter(&descs)
                {
                    for desc in list {
                        if let Ok(guid) = desc.Uuid() {
                            descriptors.push(Descriptor {
                                service_uuid,
                                characteristic_uuid: char_uuid,
                                uuid: uuid_from_guid(guid),
                            });
                        }
                    }
                }

                characteristics.push(Characteristic {
                    service_uuid,
                    uuid: char_uuid,
                    instance_id,
                    properties,
                    descriptors,
                });
            }
        }

        out.push(Service {
            uuid: service_uuid,
            // WinRT only exposes primary services through this API.
            is_primary: true,
            characteristics,
        });
    }
    Ok(out)
}

// ── characteristic I/O ──────────────────────────────────────────────────────

pub(crate) fn read_characteristic(
    id: &DeviceId,
    service: Uuid,
    characteristic: Uuid,
) -> Result<Vec<u8>> {
    let chr = resolve_characteristic(id, service, characteristic)?;
    let op = chr
        .ReadValueWithCacheModeAsync(BluetoothCacheMode::Uncached)
        .map_err(|e| platform("ReadValueAsync", e))?;
    let result = block_on(op, DEFAULT_TIMEOUT)?;
    match result.Status().map_err(|e| platform("Status", e))? {
        GattCommunicationStatus::Success => {}
        GattCommunicationStatus::AccessDenied => return Err(Error::PermissionDenied),
        GattCommunicationStatus::Unreachable => return Err(Error::NotConnected),
        _ => return Err(Error::Unknown),
    }
    let buffer = result.Value().map_err(|e| platform("Value", e))?;
    buffer_to_vec(&buffer).map_err(|e| platform("Value bytes", e))
}

pub(crate) fn write_characteristic(
    id: &DeviceId,
    service: Uuid,
    characteristic: Uuid,
    value: &[u8],
    write_type: WriteType,
) -> Result<()> {
    let chr = resolve_characteristic(id, service, characteristic)?;
    let buffer = vec_to_buffer(value).map_err(|e| platform("write buffer", e))?;
    let option = match write_type {
        WriteType::WithResponse => GattWriteOption::WriteWithResponse,
        WriteType::WithoutResponse => GattWriteOption::WriteWithoutResponse,
    };
    let op = chr
        .WriteValueWithResultAndOptionAsync(&buffer, option)
        .map_err(|e| platform("WriteValueAsync", e))?;
    let result = block_on(op, DEFAULT_TIMEOUT)?;
    match result.Status().map_err(|e| platform("Status", e))? {
        GattCommunicationStatus::Success => Ok(()),
        GattCommunicationStatus::AccessDenied => Err(Error::PermissionDenied),
        GattCommunicationStatus::Unreachable => Err(Error::NotConnected),
        _ => Err(Error::Unknown),
    }
}

pub(crate) fn set_notify(
    id: &DeviceId,
    service: Uuid,
    characteristic: Uuid,
    enable: bool,
) -> Result<()> {
    let chr = resolve_characteristic(id, service, characteristic)?;
    // Pick notify vs indicate from what the characteristic actually supports.
    let value = if !enable {
        GattClientCharacteristicConfigurationDescriptorValue::None
    } else {
        let props = chr
            .CharacteristicProperties()
            .map_err(|e| platform("CharacteristicProperties", e))?;
        if props.0 & GattCharacteristicProperties::Notify.0 != 0 {
            GattClientCharacteristicConfigurationDescriptorValue::Notify
        } else if props.0 & GattCharacteristicProperties::Indicate.0 != 0 {
            GattClientCharacteristicConfigurationDescriptorValue::Indicate
        } else {
            return Err(Error::Unsupported);
        }
    };
    let op = chr
        .WriteClientCharacteristicConfigurationDescriptorWithResultAsync(value)
        .map_err(|e| platform("WriteCccd", e))?;
    let result = block_on(op, DEFAULT_TIMEOUT)?;
    match result.Status().map_err(|e| platform("Status", e))? {
        GattCommunicationStatus::Success => Ok(()),
        GattCommunicationStatus::AccessDenied => Err(Error::PermissionDenied),
        GattCommunicationStatus::Unreachable => Err(Error::NotConnected),
        _ => Err(Error::Unknown),
    }
}

/// Holds a characteristic handle and its `ValueChanged` token.
struct ValueWatch {
    characteristic: GattCharacteristic,
    token: i64,
}

// SAFETY: agile WinRT object, touched only to remove the handler on drop.
unsafe impl Send for ValueWatch {}

pub(crate) fn watch_characteristic(
    id: &DeviceId,
    service: Uuid,
    characteristic: Uuid,
    on_value: CharacteristicCallback,
) -> Result<Subscription> {
    let chr = resolve_characteristic(id, service, characteristic)?;

    let on_value = Mutex::new(on_value);
    let handler = TypedEventHandler::<
        GattCharacteristic,
        windows::Devices::Bluetooth::GenericAttributeProfile::GattValueChangedEventArgs,
    >::new(move |_sender, args| {
        if let Some(args) = args.as_ref() {
            let result = args
                .CharacteristicValue()
                .map_err(|e| platform("CharacteristicValue", e))
                .and_then(|buffer| buffer_to_vec(&buffer).map_err(|e| platform("Value bytes", e)));
            if let Ok(mut cb) = on_value.lock() {
                cb(result);
            }
        }
        Ok(())
    });

    let token = chr
        .ValueChanged(&handler)
        .map_err(|e| platform("ValueChanged", e))?;

    let watch = ValueWatch {
        characteristic: chr,
        token,
    };
    Ok(Subscription::new(move || {
        let watch = watch;
        let _ = watch.characteristic.RemoveValueChanged(watch.token);
    }))
}

// ── descriptor I/O ──────────────────────────────────────────────────────────

pub(crate) fn read_descriptor(
    id: &DeviceId,
    service: Uuid,
    characteristic: Uuid,
    descriptor: Uuid,
) -> Result<Vec<u8>> {
    let chr = resolve_characteristic(id, service, characteristic)?;
    let desc = find_descriptor(&chr, descriptor)?;
    let op = desc
        .ReadValueAsync()
        .map_err(|e| platform("Descriptor.ReadValueAsync", e))?;
    let result = block_on(op, DEFAULT_TIMEOUT)?;
    if result.Status().map_err(|e| platform("Status", e))? != GattCommunicationStatus::Success {
        return Err(Error::Unknown);
    }
    let buffer = result.Value().map_err(|e| platform("Value", e))?;
    buffer_to_vec(&buffer).map_err(|e| platform("Value bytes", e))
}

pub(crate) fn write_descriptor(
    id: &DeviceId,
    service: Uuid,
    characteristic: Uuid,
    descriptor: Uuid,
    value: &[u8],
) -> Result<()> {
    let chr = resolve_characteristic(id, service, characteristic)?;
    let desc = find_descriptor(&chr, descriptor)?;
    let buffer = vec_to_buffer(value).map_err(|e| platform("write buffer", e))?;
    let op = desc
        .WriteValueWithResultAsync(&buffer)
        .map_err(|e| platform("Descriptor.WriteValueAsync", e))?;
    let result = block_on(op, DEFAULT_TIMEOUT)?;
    match result.Status().map_err(|e| platform("Status", e))? {
        GattCommunicationStatus::Success => Ok(()),
        GattCommunicationStatus::AccessDenied => Err(Error::PermissionDenied),
        GattCommunicationStatus::Unreachable => Err(Error::NotConnected),
        _ => Err(Error::Unknown),
    }
}

// ── bonding ─────────────────────────────────────────────────────────────────

pub(crate) fn create_bond(_id: &DeviceId) -> Result<()> {
    // Windows pairs devices through the system UI / `DeviceInformation.Pairing`,
    // not as part of the LE central flow; unsupported here.
    Err(Error::Unsupported)
}

pub(crate) fn remove_bond(_id: &DeviceId) -> Result<()> {
    Err(Error::Unsupported)
}
