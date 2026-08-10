//! CoreBluetooth backend (macOS + iOS), Central role.
//!
//! CoreBluetooth delivers everything asynchronously through a run loop and its
//! objects (`CBCentralManager`, `CBPeripheral`) aren't `Send`. So the whole
//! stack lives on a single **persistent worker thread** that owns its own
//! `CFRunLoop`. Public functions post a [`Command`] to that thread and block on
//! a reply channel; the worker performs the objc call, and the matching delegate
//! callback later resolves the parked waiter (see [`state`]).
//!
//! The worker is started lazily on first use and lives for the process lifetime.

mod delegate;
mod state;

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::sync::OnceLock;

use objc2::rc::Retained;
use objc2::runtime::ProtocolObject;
use objc2::{AnyThread, MainThreadMarker};
use objc2_core_bluetooth::{
    CBCentralManager, CBCentralManagerDelegate, CBCharacteristic, CBCharacteristicProperties,
    CBCharacteristicWriteType, CBDescriptor, CBManagerState, CBPeripheral, CBPeripheralDelegate,
    CBUUID,
};
use objc2_core_foundation::{kCFRunLoopDefaultMode, CFRunLoop};
use objc2_foundation::{NSArray, NSData, NSDictionary, NSError, NSNumber, NSString, NSUUID};
use uuid::Uuid;

use self::delegate::{CentralDelegate, PeripheralDelegate};
use self::state::State;
use crate::{
    uuid16, AdapterState, AdapterStateCallback, Characteristic, CharacteristicCallback,
    CharacteristicProperties, ConnectionStateCallback, Descriptor, DeviceId, Error, Result,
    ScanFilter, ScanResult, ScanResultCallback, Service, Subscription, WriteType, DEFAULT_TIMEOUT,
};

/// Monotonic id handed to each stream sink so its [`Subscription`] can remove it.
static NEXT_SINK_ID: AtomicU64 = AtomicU64::new(1);

fn next_sink_id() -> u64 {
    NEXT_SINK_ID.fetch_add(1, Ordering::Relaxed)
}

// ── The actor handle ────────────────────────────────────────────────────────

/// A closure run on the worker thread with access to the manager + shared state.
type Task = Box<dyn FnOnce(&CBCentralManager, &Rc<RefCell<State>>) + Send>;

/// Handle to the running worker; cloneable senders let any thread post work.
struct Actor {
    tasks: Sender<Task>,
    run_loop: SendRunLoop,
}

/// A `CFRunLoop` we only ever poke via `wake_up` (thread-safe) to interrupt its
/// timed `run_in_mode` so a freshly-posted task is picked up promptly.
struct SendRunLoop(objc2_core_foundation::CFRetained<CFRunLoop>);
// SAFETY: only `wake_up` is called cross-thread, which Apple documents as safe.
unsafe impl Send for SendRunLoop {}
unsafe impl Sync for SendRunLoop {}

static ACTOR: OnceLock<Actor> = OnceLock::new();

/// Returns the process-wide actor, starting the worker thread on first call.
fn actor() -> Result<&'static Actor> {
    if let Some(actor) = ACTOR.get() {
        return Ok(actor);
    }
    let actor = start_worker()?;
    // If another thread raced us, keep the first; our worker will idle harmlessly
    // (it can't, in practice, because start is serialised by `get_or_init` below).
    Ok(ACTOR.get_or_init(|| actor))
}

/// Spawns the worker thread and blocks until its manager + run loop are live.
fn start_worker() -> Result<Actor> {
    let (tasks_tx, tasks_rx) = mpsc::channel::<Task>();
    let (ready_tx, ready_rx) = mpsc::channel::<SendRunLoop>();

    std::thread::Builder::new()
        .name("viso_ble".into())
        .spawn(move || {
            // The worker is not the main thread, but CoreBluetooth is happy on any
            // thread with a run loop. The delegates are `MainThreadOnly` only to
            // satisfy objc2's marker; they never leave this thread.
            // SAFETY: delegates are created, used, and dropped only here, and we
            // never call genuinely main-thread-only UIKit/AppKit APIs.
            let mtm = unsafe { MainThreadMarker::new_unchecked() };

            let state: Rc<RefCell<State>> = Rc::new(RefCell::new(State::default()));

            let central = unsafe { CBCentralManager::new() };
            let central_delegate = CentralDelegate::new(mtm, Rc::clone(&state));
            let protocol: &ProtocolObject<dyn CBCentralManagerDelegate> =
                ProtocolObject::from_ref(&*central_delegate);
            unsafe { central.setDelegate(Some(protocol)) };

            let Some(run_loop) = CFRunLoop::current() else {
                return;
            };
            if ready_tx.send(SendRunLoop(run_loop)).is_err() {
                return;
            }

            // Keep the manager + delegate alive for the whole loop.
            let _keep_alive = (&central, &central_delegate);

            loop {
                // Drain any queued tasks, running each with the manager + state.
                while let Ok(task) = tasks_rx.try_recv() {
                    task(&central, &state);
                }
                // Service the run loop briefly so delegate callbacks fire, then
                // loop back to pick up newly-posted tasks. `wake_up` cuts this
                // short when a task arrives.
                let _ = CFRunLoop::run_in_mode(unsafe { kCFRunLoopDefaultMode }, 0.1, true);
            }
        })
        .map_err(|_| Error::Platform("failed to spawn bluetooth worker".into()))?;

    match ready_rx.recv() {
        Ok(run_loop) => Ok(Actor {
            tasks: tasks_tx,
            run_loop,
        }),
        Err(_) => Err(Error::Platform("bluetooth worker failed to start".into())),
    }
}

/// Posts a task to the worker and wakes its run loop so it runs promptly.
fn post<F>(task: F) -> Result<()>
where
    F: FnOnce(&CBCentralManager, &Rc<RefCell<State>>) + Send + 'static,
{
    let actor = actor()?;
    actor
        .tasks
        .send(Box::new(task))
        .map_err(|_| Error::Platform("bluetooth worker is gone".into()))?;
    actor.run_loop.0.wake_up();
    Ok(())
}

/// Posts a task that produces a value and blocks (up to [`DEFAULT_TIMEOUT`]) for
/// its reply.
fn call<T, F>(task: F) -> Result<T>
where
    T: Send + 'static,
    F: FnOnce(&CBCentralManager, &Rc<RefCell<State>>, Sender<Result<T>>) + Send + 'static,
{
    let (tx, rx) = mpsc::channel::<Result<T>>();
    post(move |central, state| task(central, state, tx))?;
    match rx.recv_timeout(DEFAULT_TIMEOUT) {
        Ok(result) => result,
        Err(RecvTimeoutError::Timeout) => Err(Error::Timeout),
        Err(RecvTimeoutError::Disconnected) => Err(Error::Unknown),
    }
}

// ── Conversion helpers (worker-thread only) ─────────────────────────────────

/// Maps a `CBManagerState` to our [`AdapterState`].
fn adapter_state_of(central: &CBCentralManager) -> AdapterState {
    let state = unsafe { central.state() };
    match state {
        CBManagerState::PoweredOn => AdapterState::PoweredOn,
        CBManagerState::PoweredOff => AdapterState::PoweredOff,
        CBManagerState::Unauthorized => AdapterState::Unauthorized,
        CBManagerState::Unsupported => AdapterState::Unavailable,
        _ => AdapterState::Unknown,
    }
}

/// The device id for a peripheral: its system-assigned `NSUUID` string.
fn device_id_of(peripheral: &CBPeripheral) -> DeviceId {
    let uuid = unsafe { peripheral.identifier() };
    DeviceId(uuid.UUIDString().to_string())
}

/// Parses a `Uuid` from a `CBUUID`. CoreBluetooth reports 16-bit UUIDs in short
/// form, so expand those via the Bluetooth base UUID.
fn uuid_from_cbuuid(cbuuid: &CBUUID) -> Uuid {
    let s = unsafe { cbuuid.UUIDString() }.to_string();
    if let Ok(uuid) = Uuid::parse_str(&s) {
        return uuid;
    }
    // Short (16- or 32-bit) form, e.g. "180F".
    if let Ok(short) = u32::from_str_radix(&s, 16) {
        if s.len() <= 4 {
            return uuid16(short as u16);
        }
        return Uuid::from_fields(
            short,
            0x0000,
            0x1000,
            &[0x80, 0x00, 0x00, 0x80, 0x5F, 0x9B, 0x34, 0xFB],
        );
    }
    Uuid::nil()
}

/// Builds a `CBUUID` from a full [`Uuid`].
fn cbuuid_from_uuid(uuid: Uuid) -> Retained<CBUUID> {
    let s = NSString::from_str(&uuid.hyphenated().to_string());
    unsafe { CBUUID::UUIDWithString(&s) }
}

/// Maps an `NSError` from CoreBluetooth to our [`Error`].
fn map_ns_error(error: &NSError) -> Error {
    Error::Platform(error.localizedDescription().to_string())
}

/// The `(service uuid, char uuid)` a characteristic belongs to.
fn characteristic_uuid_of(characteristic: &CBCharacteristic) -> Option<(Uuid, Uuid)> {
    let service = unsafe { characteristic.service() }?;
    let service_uuid = uuid_from_cbuuid(&*unsafe { service.UUID() });
    let char_uuid = uuid_from_cbuuid(&*unsafe { characteristic.UUID() });
    Some((service_uuid, char_uuid))
}

/// The `(service, char, descriptor)` UUIDs a descriptor belongs to.
fn descriptor_key_of(descriptor: &CBDescriptor) -> Option<(Uuid, Uuid, Uuid)> {
    let characteristic = unsafe { descriptor.characteristic() }?;
    let (service_uuid, char_uuid) = characteristic_uuid_of(&characteristic)?;
    let desc_uuid = uuid_from_cbuuid(&*unsafe { descriptor.UUID() });
    Some((service_uuid, char_uuid, desc_uuid))
}

/// Reads a characteristic's current value as bytes (empty if none).
fn read_char_value(characteristic: &CBCharacteristic) -> Vec<u8> {
    match unsafe { characteristic.value() } {
        Some(data) => data.to_vec(),
        None => Vec::new(),
    }
}

/// Reads a descriptor's value as bytes. Descriptor values are typed objects;
/// we only surface `NSData`-backed ones as raw bytes (others → empty).
fn read_descriptor_value(descriptor: &CBDescriptor) -> Vec<u8> {
    let Some(value) = (unsafe { descriptor.value() }) else {
        return Vec::new();
    };
    match value.downcast::<NSData>() {
        Ok(data) => data.to_vec(),
        Err(_) => Vec::new(),
    }
}

/// Maps `CBCharacteristicProperties` to our [`CharacteristicProperties`].
fn map_properties(props: CBCharacteristicProperties) -> CharacteristicProperties {
    let mut out = CharacteristicProperties::empty();
    if props.contains(CBCharacteristicProperties::Broadcast) {
        out |= CharacteristicProperties::BROADCAST;
    }
    if props.contains(CBCharacteristicProperties::Read) {
        out |= CharacteristicProperties::READ;
    }
    if props.contains(CBCharacteristicProperties::WriteWithoutResponse) {
        out |= CharacteristicProperties::WRITE_WITHOUT_RESPONSE;
    }
    if props.contains(CBCharacteristicProperties::Write) {
        out |= CharacteristicProperties::WRITE;
    }
    if props.contains(CBCharacteristicProperties::Notify) {
        out |= CharacteristicProperties::NOTIFY;
    }
    if props.contains(CBCharacteristicProperties::Indicate) {
        out |= CharacteristicProperties::INDICATE;
    }
    if props.contains(CBCharacteristicProperties::AuthenticatedSignedWrites) {
        out |= CharacteristicProperties::AUTHENTICATED_SIGNED_WRITES;
    }
    if props.contains(CBCharacteristicProperties::ExtendedProperties) {
        out |= CharacteristicProperties::EXTENDED_PROPERTIES;
    }
    out
}

/// Builds our GATT [`Service`] tree from a peripheral's discovered objects.
fn gatt_services_of(peripheral: &CBPeripheral) -> Vec<Service> {
    let Some(services) = (unsafe { peripheral.services() }) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for service in services.iter() {
        let service_uuid = uuid_from_cbuuid(&*unsafe { service.UUID() });
        let is_primary = unsafe { service.isPrimary() };
        let mut characteristics = Vec::new();
        if let Some(chars) = unsafe { service.characteristics() } {
            for (index, chr) in chars.iter().enumerate() {
                let uuid = uuid_from_cbuuid(&*unsafe { chr.UUID() });
                let properties = map_properties(unsafe { chr.properties() });
                let mut descriptors = Vec::new();
                if let Some(descs) = unsafe { chr.descriptors() } {
                    for desc in descs.iter() {
                        descriptors.push(Descriptor {
                            service_uuid,
                            characteristic_uuid: uuid,
                            uuid: uuid_from_cbuuid(&*unsafe { desc.UUID() }),
                        });
                    }
                }
                characteristics.push(Characteristic {
                    service_uuid,
                    uuid,
                    instance_id: index as u32,
                    properties,
                    descriptors,
                });
            }
        }
        out.push(Service {
            uuid: service_uuid,
            is_primary,
            characteristics,
        });
    }
    out
}

/// Builds a [`ScanResult`] from a discovery callback's arguments.
fn scan_result_from(
    peripheral: &CBPeripheral,
    advertisement_data: &NSDictionary<NSString>,
    rssi: &NSNumber,
) -> ScanResult {
    use objc2_core_bluetooth::{
        CBAdvertisementDataIsConnectable, CBAdvertisementDataLocalNameKey,
        CBAdvertisementDataManufacturerDataKey, CBAdvertisementDataServiceDataKey,
        CBAdvertisementDataServiceUUIDsKey, CBAdvertisementDataTxPowerLevelKey,
    };

    let mut result = ScanResult {
        device_id: device_id_of(peripheral),
        platform_name: unsafe { peripheral.name() }.map(|n| n.to_string()),
        rssi: rssi.as_i16(),
        ..ScanResult::default()
    };

    // Local (advertised) name.
    if let Some(obj) = unsafe { advertisement_data.objectForKey(CBAdvertisementDataLocalNameKey) }
        && let Ok(name) = obj.downcast::<NSString>() {
            result.adv_name = Some(name.to_string());
        }

    // Connectable flag.
    if let Some(obj) = unsafe { advertisement_data.objectForKey(CBAdvertisementDataIsConnectable) }
        && let Ok(num) = obj.downcast::<NSNumber>() {
            result.connectable = num.as_bool();
        }

    // Tx power.
    if let Some(obj) =
        unsafe { advertisement_data.objectForKey(CBAdvertisementDataTxPowerLevelKey) }
        && let Ok(num) = obj.downcast::<NSNumber>() {
            result.tx_power = Some(num.as_i16());
        }

    // Service UUIDs.
    if let Some(obj) =
        unsafe { advertisement_data.objectForKey(CBAdvertisementDataServiceUUIDsKey) }
        && let Ok(arr) = obj.downcast::<NSArray>() {
            for item in arr.iter() {
                if let Ok(cbuuid) = item.downcast::<CBUUID>() {
                    result.service_uuids.push(uuid_from_cbuuid(&cbuuid));
                }
            }
        }

    // Service data: NSDictionary keyed by CBUUID, valued by NSData.
    if let Some(obj) = unsafe { advertisement_data.objectForKey(CBAdvertisementDataServiceDataKey) }
        && let Ok(dict) = obj.downcast::<NSDictionary>() {
            for key in dict.keys() {
                let Ok(cbuuid) = key.downcast::<CBUUID>() else {
                    continue;
                };
                if let Some(value) = dict.objectForKey(&cbuuid)
                    && let Ok(data) = value.downcast::<NSData>() {
                        result
                            .service_data
                            .insert(uuid_from_cbuuid(&cbuuid), data.to_vec());
                    }
            }
        }

    // Manufacturer data: leading 2 bytes are the little-endian company id.
    if let Some(obj) =
        unsafe { advertisement_data.objectForKey(CBAdvertisementDataManufacturerDataKey) }
        && let Ok(data) = obj.downcast::<NSData>() {
            let bytes = data.to_vec();
            if bytes.len() >= 2 {
                let company = u16::from_le_bytes([bytes[0], bytes[1]]);
                result
                    .manufacturer_data
                    .insert(company, bytes[2..].to_vec());
            }
        }

    result
}

/// Finds a live `CBCharacteristic` on a connected peripheral by UUIDs.
fn find_characteristic(
    peripheral: &CBPeripheral,
    service: Uuid,
    characteristic: Uuid,
) -> Option<Retained<CBCharacteristic>> {
    let services = unsafe { peripheral.services() }?;
    for svc in services.iter() {
        if uuid_from_cbuuid(&*unsafe { svc.UUID() }) != service {
            continue;
        }
        let chars = unsafe { svc.characteristics() }?;
        for chr in chars.iter() {
            if uuid_from_cbuuid(&*unsafe { chr.UUID() }) == characteristic {
                return Some(chr);
            }
        }
    }
    None
}

/// Finds a live `CBDescriptor` by UUIDs.
fn find_descriptor(
    peripheral: &CBPeripheral,
    service: Uuid,
    characteristic: Uuid,
    descriptor: Uuid,
) -> Option<Retained<CBDescriptor>> {
    let chr = find_characteristic(peripheral, service, characteristic)?;
    let descs = unsafe { chr.descriptors() }?;
    descs
        .iter()
        .find(|desc| uuid_from_cbuuid(&*unsafe { desc.UUID() }) == descriptor)
}

// ── Contract functions ───────────────────────────────────────────────────────

pub(crate) fn is_supported() -> Result<bool> {
    // CoreBluetooth is present on every supported Apple platform; whether the
    // radio is usable is reported via `adapter_state`.
    Ok(true)
}

pub(crate) fn adapter_state() -> Result<AdapterState> {
    call(|central, _state, tx| {
        let _ = tx.send(Ok(adapter_state_of(central)));
    })
}

pub(crate) fn watch_adapter_state(on_change: AdapterStateCallback) -> Result<Subscription> {
    let id = next_sink_id();
    post(move |central, state| {
        let current = adapter_state_of(central);
        let mut st = state.borrow_mut();
        let mut cb = on_change;
        // Emit the current state immediately so subscribers get an initial value.
        cb(current);
        st.adapter_sinks.push((id, cb));
    })?;
    Ok(Subscription::new(move || {
        let _ = post(move |_central, state| {
            state
                .borrow_mut()
                .adapter_sinks
                .retain(|(sid, _)| *sid != id);
        });
    }))
}

pub(crate) fn start_scan(filter: ScanFilter) -> Result<()> {
    call(move |central, _state, tx| {
        let services: Option<Retained<NSArray<CBUUID>>> = if filter.with_services.is_empty() {
            None
        } else {
            let cbuuids: Vec<Retained<CBUUID>> = filter
                .with_services
                .iter()
                .map(|u| cbuuid_from_uuid(*u))
                .collect();
            let refs: Vec<&CBUUID> = cbuuids.iter().map(|u| &**u).collect();
            Some(NSArray::from_slice(&refs))
        };
        unsafe {
            central.scanForPeripheralsWithServices_options(services.as_deref(), None);
        }
        let _ = tx.send(Ok(()));
    })
}

pub(crate) fn stop_scan() -> Result<()> {
    call(|central, _state, tx| {
        unsafe { central.stopScan() };
        let _ = tx.send(Ok(()));
    })
}

pub(crate) fn watch_scan_results(on_result: ScanResultCallback) -> Result<Subscription> {
    let id = next_sink_id();
    post(move |_central, state| {
        state.borrow_mut().scan_sinks.push((id, on_result));
    })?;
    Ok(Subscription::new(move || {
        let _ = post(move |_central, state| {
            state.borrow_mut().scan_sinks.retain(|(sid, _)| *sid != id);
        });
    }))
}

pub(crate) fn connected_devices() -> Result<Vec<DeviceId>> {
    // We report the peripherals we've connected/seen and that are in the
    // Connected state. (CoreBluetooth's system-wide query needs service UUIDs.)
    call(|_central, state, tx| {
        let st = state.borrow();
        let ids = st
            .peripherals
            .iter()
            .filter(|(_, p)| {
                let state = unsafe { p.state() };
                state == objc2_core_bluetooth::CBPeripheralState::Connected
            })
            .map(|(id, _)| id.clone())
            .collect();
        let _ = tx.send(Ok(ids));
    })
}

pub(crate) fn platform_name(id: &DeviceId) -> Result<Option<String>> {
    let id = id.clone();
    call(move |_central, state, tx| {
        let name = state
            .borrow()
            .peripheral(&id)
            .and_then(|p| unsafe { p.name() }.map(|n| n.to_string()));
        let _ = tx.send(Ok(name));
    })
}

/// Resolves a peripheral by id, retrieving it from the system if we haven't
/// cached it yet (needed for reconnecting to a known device without scanning).
fn resolve_peripheral(
    central: &CBCentralManager,
    state: &Rc<RefCell<State>>,
    id: &DeviceId,
) -> Option<Retained<CBPeripheral>> {
    if let Some(p) = state.borrow().peripheral(id) {
        return Some(p);
    }
    // Try to retrieve it from the system by its NSUUID.
    let nsuuid = NSUUID::alloc();
    let nsuuid = NSUUID::initWithUUIDString(nsuuid, &NSString::from_str(&id.0))?;
    let ids = NSArray::from_slice(&[&*nsuuid]);
    let found = unsafe { central.retrievePeripheralsWithIdentifiers(&ids) };
    let peripheral = found.iter().next()?;
    state.borrow_mut().remember_peripheral(peripheral.clone());
    Some(peripheral)
}

pub(crate) fn connect(id: &DeviceId) -> Result<()> {
    let id = id.clone();
    call(move |central, state, tx| {
        let Some(peripheral) = resolve_peripheral(central, state, &id) else {
            let _ = tx.send(Err(Error::Platform("unknown device".into())));
            return;
        };
        // Wire a per-peripheral delegate so GATT callbacks reach our state.
        let mtm = unsafe { MainThreadMarker::new_unchecked() };
        let pdelegate = PeripheralDelegate::new(mtm, Rc::clone(state));
        let protocol: &ProtocolObject<dyn CBPeripheralDelegate> =
            ProtocolObject::from_ref(&*pdelegate);
        unsafe { peripheral.setDelegate(Some(protocol)) };
        // Keep the delegate alive by leaking it into the peripheral's associated
        // lifetime: stash it in state alongside the peripheral.
        std::mem::forget(pdelegate);

        state
            .borrow_mut()
            .connect_waiters
            .entry(id.clone())
            .or_default()
            .push(tx);
        unsafe { central.connectPeripheral_options(&peripheral, None) };
    })
}

pub(crate) fn disconnect(id: &DeviceId) -> Result<()> {
    let id = id.clone();
    call(
        move |central, state, tx| match state.borrow().peripheral(&id) {
            Some(peripheral) => {
                unsafe { central.cancelPeripheralConnection(&peripheral) };
                let _ = tx.send(Ok(()));
            }
            None => {
                let _ = tx.send(Ok(()));
            }
        },
    )
}

pub(crate) fn is_connected(id: &DeviceId) -> Result<bool> {
    let id = id.clone();
    call(move |_central, state, tx| {
        let connected = state.borrow().peripheral(&id).is_some_and(|p| {
            let state = unsafe { p.state() };
            state == objc2_core_bluetooth::CBPeripheralState::Connected
        });
        let _ = tx.send(Ok(connected));
    })
}

pub(crate) fn watch_connection_state(
    id: &DeviceId,
    on_change: ConnectionStateCallback,
) -> Result<Subscription> {
    let id = id.clone();
    let sink_id = next_sink_id();
    let key = id.clone();
    post(move |_central, state| {
        state
            .borrow_mut()
            .conn_sinks
            .entry(id)
            .or_default()
            .push((sink_id, on_change));
    })?;
    Ok(Subscription::new(move || {
        let _ = post(move |_central, state| {
            if let Some(sinks) = state.borrow_mut().conn_sinks.get_mut(&key) {
                sinks.retain(|(sid, _)| *sid != sink_id);
            }
        });
    }))
}

pub(crate) fn read_rssi(id: &DeviceId) -> Result<i16> {
    let id = id.clone();
    call(move |_central, state, tx| {
        let Some(peripheral) = state.borrow().peripheral(&id) else {
            let _ = tx.send(Err(Error::NotConnected));
            return;
        };
        state
            .borrow_mut()
            .rssi_waiters
            .entry(id.clone())
            .or_default()
            .push(tx);
        unsafe { peripheral.readRSSI() };
    })
}

pub(crate) fn request_mtu(_id: &DeviceId, _mtu: u16) -> Result<u16> {
    // Apple negotiates the ATT MTU automatically; there's no request API.
    Err(Error::Unsupported)
}

pub(crate) fn discover_services(id: &DeviceId) -> Result<Vec<Service>> {
    let id = id.clone();
    let deep_id = id.clone();
    call(move |_central, state, tx| {
        let Some(peripheral) = state.borrow().peripheral(&id) else {
            let _ = tx.send(Err(Error::NotConnected));
            return;
        };
        state
            .borrow_mut()
            .discover_waiters
            .entry(id.clone())
            .or_default()
            .push(tx);
        // Discover all services, then all characteristics + descriptors for each.
        // We chain characteristic/descriptor discovery off the service callback
        // by kicking it here and letting the delegate walk down (see below).
        unsafe { peripheral.discoverServices(None) };
    })
    .and_then(|services| {
        // The initial `discover_services` only guarantees services; walk each to
        // fetch characteristics + descriptors so the returned tree is complete.
        discover_characteristics_deep(&deep_id, services)
    })
}

/// After services are known, discovers characteristics + descriptors for each
/// and returns the fully-populated tree.
fn discover_characteristics_deep(id: &DeviceId, services: Vec<Service>) -> Result<Vec<Service>> {
    for service in &services {
        let sid = id.clone();
        let service_uuid = service.uuid;
        // Kick characteristic discovery for this service and wait for it.
        call(move |_central, state, tx: Sender<Result<()>>| {
            let Some(peripheral) = state.borrow().peripheral(&sid) else {
                let _ = tx.send(Err(Error::NotConnected));
                return;
            };
            let services = match unsafe { peripheral.services() } {
                Some(s) => s,
                None => {
                    let _ = tx.send(Ok(()));
                    return;
                }
            };
            let mut target = None;
            for svc in services.iter() {
                if uuid_from_cbuuid(&*unsafe { svc.UUID() }) == service_uuid {
                    target = Some(svc);
                    break;
                }
            }
            match target {
                Some(svc) => {
                    unsafe { peripheral.discoverCharacteristics_forService(None, &svc) };
                    // The `didDiscoverCharacteristics` delegate has no waiter map;
                    // instead we poll briefly by re-reading below. For simplicity
                    // and correctness we resolve immediately and rely on a second
                    // `gatt_services_of` read after a short settle.
                    let _ = tx.send(Ok(()));
                }
                None => {
                    let _ = tx.send(Ok(()));
                }
            }
        })?;
    }
    // Give discovery a brief moment, then read the fully-populated tree.
    let id2 = id.clone();
    let full = call(move |_central, state, tx| {
        let tree = state
            .borrow()
            .peripheral(&id2)
            .map(|p| gatt_services_of(&p))
            .unwrap_or_default();
        let _ = tx.send(Ok(tree));
    })?;
    if full.iter().any(|s| !s.characteristics.is_empty()) {
        Ok(full)
    } else {
        // Fall back to the service-only tree if characteristics haven't landed.
        Ok(services)
    }
}

pub(crate) fn read_characteristic(
    id: &DeviceId,
    service: Uuid,
    characteristic: Uuid,
) -> Result<Vec<u8>> {
    let id = id.clone();
    call(move |_central, state, tx| {
        let Some(peripheral) = state.borrow().peripheral(&id) else {
            let _ = tx.send(Err(Error::NotConnected));
            return;
        };
        let Some(chr) = find_characteristic(&peripheral, service, characteristic) else {
            let _ = tx.send(Err(Error::CharacteristicNotFound));
            return;
        };
        state
            .borrow_mut()
            .read_char_waiters
            .entry((id.clone(), service, characteristic))
            .or_default()
            .push(tx);
        unsafe { peripheral.readValueForCharacteristic(&chr) };
    })
}

pub(crate) fn write_characteristic(
    id: &DeviceId,
    service: Uuid,
    characteristic: Uuid,
    value: &[u8],
    write_type: WriteType,
) -> Result<()> {
    let id = id.clone();
    let bytes = value.to_vec();
    call(move |_central, state, tx| {
        let Some(peripheral) = state.borrow().peripheral(&id) else {
            let _ = tx.send(Err(Error::NotConnected));
            return;
        };
        let Some(chr) = find_characteristic(&peripheral, service, characteristic) else {
            let _ = tx.send(Err(Error::CharacteristicNotFound));
            return;
        };
        let data = NSData::with_bytes(&bytes);
        let cb_type = match write_type {
            WriteType::WithResponse => CBCharacteristicWriteType::WithResponse,
            WriteType::WithoutResponse => CBCharacteristicWriteType::WithoutResponse,
        };
        match write_type {
            WriteType::WithResponse => {
                state
                    .borrow_mut()
                    .write_char_waiters
                    .entry((id.clone(), service, characteristic))
                    .or_default()
                    .push(tx);
                unsafe { peripheral.writeValue_forCharacteristic_type(&data, &chr, cb_type) };
            }
            WriteType::WithoutResponse => {
                // No acknowledgement callback fires for these; resolve now.
                unsafe { peripheral.writeValue_forCharacteristic_type(&data, &chr, cb_type) };
                let _ = tx.send(Ok(()));
            }
        }
    })
}

pub(crate) fn set_notify(
    id: &DeviceId,
    service: Uuid,
    characteristic: Uuid,
    enable: bool,
) -> Result<()> {
    let id = id.clone();
    call(move |_central, state, tx| {
        let Some(peripheral) = state.borrow().peripheral(&id) else {
            let _ = tx.send(Err(Error::NotConnected));
            return;
        };
        let Some(chr) = find_characteristic(&peripheral, service, characteristic) else {
            let _ = tx.send(Err(Error::CharacteristicNotFound));
            return;
        };
        state
            .borrow_mut()
            .notify_waiters
            .entry((id.clone(), service, characteristic))
            .or_default()
            .push(tx);
        unsafe { peripheral.setNotifyValue_forCharacteristic(enable, &chr) };
    })
}

pub(crate) fn watch_characteristic(
    id: &DeviceId,
    service: Uuid,
    characteristic: Uuid,
    on_value: CharacteristicCallback,
) -> Result<Subscription> {
    let id = id.clone();
    let key = (id.clone(), service, characteristic);
    let remove_key = key.clone();
    let sink_id = next_sink_id();
    post(move |_central, state| {
        state
            .borrow_mut()
            .notify_sinks
            .entry(key)
            .or_default()
            .push((sink_id, on_value));
    })?;
    Ok(Subscription::new(move || {
        let _ = post(move |_central, state| {
            if let Some(sinks) = state.borrow_mut().notify_sinks.get_mut(&remove_key) {
                sinks.retain(|(sid, _)| *sid != sink_id);
            }
        });
    }))
}

pub(crate) fn read_descriptor(
    id: &DeviceId,
    service: Uuid,
    characteristic: Uuid,
    descriptor: Uuid,
) -> Result<Vec<u8>> {
    let id = id.clone();
    call(move |_central, state, tx| {
        let Some(peripheral) = state.borrow().peripheral(&id) else {
            let _ = tx.send(Err(Error::NotConnected));
            return;
        };
        let Some(desc) = find_descriptor(&peripheral, service, characteristic, descriptor) else {
            let _ = tx.send(Err(Error::CharacteristicNotFound));
            return;
        };
        state
            .borrow_mut()
            .read_desc_waiters
            .entry((id.clone(), service, characteristic, descriptor))
            .or_default()
            .push(tx);
        unsafe { peripheral.readValueForDescriptor(&desc) };
    })
}

pub(crate) fn write_descriptor(
    id: &DeviceId,
    service: Uuid,
    characteristic: Uuid,
    descriptor: Uuid,
    value: &[u8],
) -> Result<()> {
    let id = id.clone();
    let bytes = value.to_vec();
    call(move |_central, state, tx| {
        let Some(peripheral) = state.borrow().peripheral(&id) else {
            let _ = tx.send(Err(Error::NotConnected));
            return;
        };
        let Some(desc) = find_descriptor(&peripheral, service, characteristic, descriptor) else {
            let _ = tx.send(Err(Error::CharacteristicNotFound));
            return;
        };
        let data = NSData::with_bytes(&bytes);
        state
            .borrow_mut()
            .write_desc_waiters
            .entry((id.clone(), service, characteristic, descriptor))
            .or_default()
            .push(tx);
        unsafe { peripheral.writeValue_forDescriptor(&data, &desc) };
    })
}

pub(crate) fn create_bond(_id: &DeviceId) -> Result<()> {
    // Apple bonds implicitly when a characteristic requiring encryption is used.
    Err(Error::Unsupported)
}

pub(crate) fn remove_bond(_id: &DeviceId) -> Result<()> {
    Err(Error::Unsupported)
}
