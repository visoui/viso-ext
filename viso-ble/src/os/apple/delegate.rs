//! The two CoreBluetooth delegate classes.
//!
//! [`CentralDelegate`] receives central-manager callbacks (adapter state, scan
//! results, connect/disconnect); [`PeripheralDelegate`] receives per-peripheral
//! GATT callbacks (service/characteristic discovery, reads, writes,
//! notifications). Both simply forward the event into the shared [`State`],
//! which resolves any waiting one-shot operation and fans out to stream sinks.
//!
//! Every method fires on the manager's serial queue, the one the tasks run on,
//! so the `Rc<RefCell<State>>` is never touched by two threads at once.

use std::cell::RefCell;
use std::rc::Rc;

use objc2::rc::Retained;
use objc2::runtime::{NSObject, NSObjectProtocol};
use objc2::{DeclaredClass, MainThreadMarker, MainThreadOnly, Message, define_class, msg_send};
use objc2_core_bluetooth::{
    CBCentralManager, CBCentralManagerDelegate, CBCharacteristic, CBPeripheral, CBPeripheralDelegate,
    CBService,
};
use objc2_foundation::{NSDictionary, NSError, NSNumber, NSString};

use super::state::State;
use super::{device_id_of, scan_result_from};

// ── Central manager delegate ────────────────────────────────────────────────

pub(super) struct CentralIvars {
    pub(super) state: Rc<RefCell<State>>,
}

define_class!(
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = CentralIvars]
    pub(super) struct CentralDelegate;

    unsafe impl NSObjectProtocol for CentralDelegate {}

    unsafe impl CBCentralManagerDelegate for CentralDelegate {
        #[unsafe(method(centralManagerDidUpdateState:))]
        #[allow(non_snake_case)]
        unsafe fn centralManagerDidUpdateState(&self, central: &CBCentralManager) {
            let adapter = super::adapter_state_of(central);
            self.ivars().state.borrow_mut().on_adapter_state(adapter);
        }

        #[unsafe(method(centralManager:didDiscoverPeripheral:advertisementData:RSSI:))]
        #[allow(non_snake_case)]
        unsafe fn centralManager_didDiscoverPeripheral_advertisementData_RSSI(
            &self,
            _central: &CBCentralManager,
            peripheral: &CBPeripheral,
            advertisement_data: &NSDictionary<NSString>,
            rssi: &NSNumber,
        ) {
            let result = scan_result_from(peripheral, advertisement_data, rssi);
            // Retain the peripheral so a later `connect` can reach it.
            self.ivars()
                .state
                .borrow_mut()
                .remember_peripheral(peripheral.retain());
            self.ivars().state.borrow_mut().on_scan_result(result);
        }

        #[unsafe(method(centralManager:didConnectPeripheral:))]
        #[allow(non_snake_case)]
        unsafe fn centralManager_didConnectPeripheral(
            &self,
            _central: &CBCentralManager,
            peripheral: &CBPeripheral,
        ) {
            let id = device_id_of(peripheral);
            self.ivars().state.borrow_mut().on_connected(&id);
        }

        #[unsafe(method(centralManager:didFailToConnectPeripheral:error:))]
        #[allow(non_snake_case)]
        unsafe fn centralManager_didFailToConnectPeripheral_error(
            &self,
            _central: &CBCentralManager,
            peripheral: &CBPeripheral,
            error: Option<&NSError>,
        ) {
            let id = device_id_of(peripheral);
            let reason = error.map(|e| e.localizedDescription().to_string());
            self.ivars().state.borrow_mut().on_connect_failed(&id, reason);
        }

        #[unsafe(method(centralManager:didDisconnectPeripheral:error:))]
        #[allow(non_snake_case)]
        unsafe fn centralManager_didDisconnectPeripheral_error(
            &self,
            _central: &CBCentralManager,
            peripheral: &CBPeripheral,
            error: Option<&NSError>,
        ) {
            let id = device_id_of(peripheral);
            let reason = error.map(|e| e.localizedDescription().to_string());
            self.ivars().state.borrow_mut().on_disconnected(&id, reason);
        }
    }
);

impl CentralDelegate {
    pub(super) fn new(mtm: MainThreadMarker, state: Rc<RefCell<State>>) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(CentralIvars { state });
        unsafe { msg_send![super(this), init] }
    }
}

// ── Peripheral delegate ─────────────────────────────────────────────────────

pub(super) struct PeripheralIvars {
    pub(super) state: Rc<RefCell<State>>,
}

define_class!(
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = PeripheralIvars]
    pub(super) struct PeripheralDelegate;

    unsafe impl NSObjectProtocol for PeripheralDelegate {}

    unsafe impl CBPeripheralDelegate for PeripheralDelegate {
        #[unsafe(method(peripheral:didReadRSSI:error:))]
        #[allow(non_snake_case)]
        unsafe fn peripheral_didReadRSSI_error(
            &self,
            peripheral: &CBPeripheral,
            rssi: &NSNumber,
            error: Option<&NSError>,
        ) {
            let id = device_id_of(peripheral);
            let result = match error {
                Some(e) => Err(super::map_ns_error(e)),
                None => Ok(rssi.as_i16()),
            };
            self.ivars().state.borrow_mut().on_rssi(&id, result);
        }

        #[unsafe(method(peripheral:didDiscoverServices:))]
        #[allow(non_snake_case)]
        unsafe fn peripheral_didDiscoverServices(
            &self,
            peripheral: &CBPeripheral,
            error: Option<&NSError>,
        ) {
            let id = device_id_of(peripheral);
            self.ivars()
                .state
                .borrow_mut()
                .on_services_discovered(&id, peripheral, error);
        }

        #[unsafe(method(peripheral:didDiscoverCharacteristicsForService:error:))]
        #[allow(non_snake_case)]
        unsafe fn peripheral_didDiscoverCharacteristicsForService_error(
            &self,
            peripheral: &CBPeripheral,
            service: &CBService,
            error: Option<&NSError>,
        ) {
            let id = device_id_of(peripheral);
            self.ivars()
                .state
                .borrow_mut()
                .on_characteristics_discovered(&id, peripheral, service, error);
        }

        #[unsafe(method(peripheral:didDiscoverDescriptorsForCharacteristic:error:))]
        #[allow(non_snake_case)]
        unsafe fn peripheral_didDiscoverDescriptorsForCharacteristic_error(
            &self,
            peripheral: &CBPeripheral,
            characteristic: &CBCharacteristic,
            error: Option<&NSError>,
        ) {
            let id = device_id_of(peripheral);
            self.ivars()
                .state
                .borrow_mut()
                .on_descriptors_discovered(&id, peripheral, characteristic, error);
        }

        #[unsafe(method(peripheral:didUpdateValueForCharacteristic:error:))]
        #[allow(non_snake_case)]
        unsafe fn peripheral_didUpdateValueForCharacteristic_error(
            &self,
            peripheral: &CBPeripheral,
            characteristic: &CBCharacteristic,
            error: Option<&NSError>,
        ) {
            let id = device_id_of(peripheral);
            self.ivars().state.borrow_mut().on_characteristic_value(
                &id,
                characteristic,
                error,
            );
        }

        #[unsafe(method(peripheral:didWriteValueForCharacteristic:error:))]
        #[allow(non_snake_case)]
        unsafe fn peripheral_didWriteValueForCharacteristic_error(
            &self,
            peripheral: &CBPeripheral,
            characteristic: &CBCharacteristic,
            error: Option<&NSError>,
        ) {
            let id = device_id_of(peripheral);
            self.ivars().state.borrow_mut().on_characteristic_written(
                &id,
                characteristic,
                error,
            );
        }

        #[unsafe(method(peripheral:didUpdateNotificationStateForCharacteristic:error:))]
        #[allow(non_snake_case)]
        unsafe fn peripheral_didUpdateNotificationStateForCharacteristic_error(
            &self,
            peripheral: &CBPeripheral,
            characteristic: &CBCharacteristic,
            error: Option<&NSError>,
        ) {
            let id = device_id_of(peripheral);
            self.ivars().state.borrow_mut().on_notify_state(
                &id,
                characteristic,
                error,
            );
        }

        #[unsafe(method(peripheral:didUpdateValueForDescriptor:error:))]
        #[allow(non_snake_case)]
        unsafe fn peripheral_didUpdateValueForDescriptor_error(
            &self,
            peripheral: &CBPeripheral,
            descriptor: &objc2_core_bluetooth::CBDescriptor,
            error: Option<&NSError>,
        ) {
            let id = device_id_of(peripheral);
            self.ivars()
                .state
                .borrow_mut()
                .on_descriptor_value(&id, descriptor, error);
        }

        #[unsafe(method(peripheral:didWriteValueForDescriptor:error:))]
        #[allow(non_snake_case)]
        unsafe fn peripheral_didWriteValueForDescriptor_error(
            &self,
            peripheral: &CBPeripheral,
            descriptor: &objc2_core_bluetooth::CBDescriptor,
            error: Option<&NSError>,
        ) {
            let id = device_id_of(peripheral);
            self.ivars()
                .state
                .borrow_mut()
                .on_descriptor_written(&id, descriptor, error);
        }
    }
);

impl PeripheralDelegate {
    pub(super) fn new(mtm: MainThreadMarker, state: Rc<RefCell<State>>) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(PeripheralIvars { state });
        unsafe { msg_send![super(this), init] }
    }
}
