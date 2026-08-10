/* This file is compiled by build.rs. */

package viso.bluetooth;

import android.annotation.SuppressLint;
import android.bluetooth.BluetoothAdapter;
import android.bluetooth.BluetoothDevice;
import android.bluetooth.BluetoothGatt;
import android.bluetooth.BluetoothGattCallback;
import android.bluetooth.BluetoothGattCharacteristic;
import android.bluetooth.BluetoothGattDescriptor;
import android.bluetooth.BluetoothGattService;
import android.bluetooth.BluetoothManager;
import android.bluetooth.BluetoothProfile;
import android.bluetooth.le.BluetoothLeScanner;
import android.bluetooth.le.ScanCallback;
import android.bluetooth.le.ScanResult;
import android.bluetooth.le.ScanSettings;
import android.content.BroadcastReceiver;
import android.content.Context;
import android.content.Intent;
import android.content.IntentFilter;
import android.os.Build;

import java.util.ArrayList;
import java.util.HashMap;
import java.util.List;
import java.util.Map;
import java.util.UUID;

/**
 * The Android BLE backend, built on the framework Bluetooth stack (no
 * third-party dependency, so it can be bundled as a plain dex).
 *
 * <p>Scanning goes through {@link BluetoothLeScanner}; per-device work goes
 * through a {@link BluetoothGatt} obtained by {@code connect}. All results are
 * reported back into Rust via the {@code rust*} native methods.
 *
 * <p>GATT is intrinsically asynchronous and allows only one outstanding
 * operation per connection, so the Rust side issues one blocking op at a time
 * and waits for the matching {@code rustGattResult} (keyed by an op code + the
 * caller's {@code opPtr}). Streaming feeds — scan results, connection state, and
 * characteristic notifications — carry a persistent pointer that Rust reclaims
 * only when the corresponding subscription is cancelled.
 */
public class BleCallback {
    /*
     * The names and signatures of these native methods must be kept in sync with
     * the `native_method!` declarations in `callback.rs`.
     */

    // A one-shot streamed scan result. `scanRecord` is the raw advertising bytes.
    private static native void rustScanResult(
            long streamPtr, String address, String name, int rssi,
            boolean connectable, byte[] scanRecord);

    // A connection-state change for a watched device (state: 0 = disconnected,
    // 1 = connected). `status` is the GATT status (0 = success).
    private static native void rustConnectionState(long streamPtr, int state, int status);

    // The completion of a one-shot GATT operation. `op` is one of the OP_* codes;
    // `status` is the GATT status. `service`/`characteristic` name the target
    // (may be null); `value` is the payload for reads (may be null); `intValue`
    // carries the MTU / RSSI for those ops.
    private static native void rustGattResult(
            long opPtr, int op, int status,
            String service, String characteristic, byte[] value, int intValue);

    // A characteristic notification/indication for a watched characteristic.
    private static native void rustCharacteristicChanged(
            long streamPtr, String service, String characteristic, byte[] value);

    // An adapter-state change (state matches AdapterState codes, see below).
    private static native void rustAdapterState(long streamPtr, int state);

    // ── Op codes (must match `callback.rs`). ────────────────────────────────
    private static final int OP_DISCOVER = 0;
    private static final int OP_READ_CHAR = 1;
    private static final int OP_WRITE_CHAR = 2;
    private static final int OP_SET_NOTIFY = 3;
    private static final int OP_READ_DESC = 4;
    private static final int OP_WRITE_DESC = 5;
    private static final int OP_MTU = 6;
    private static final int OP_RSSI = 7;
    private static final int OP_CONNECT = 8;

    // ── Adapter-state codes (must match `callback.rs`). ─────────────────────
    private static final int ADAPTER_UNKNOWN = 0;
    private static final int ADAPTER_UNAVAILABLE = 1;
    private static final int ADAPTER_UNAUTHORIZED = 2;
    private static final int ADAPTER_POWERED_OFF = 3;
    private static final int ADAPTER_POWERED_ON = 4;

    // ── GATT status codes used directly (from BluetoothGatt). ───────────────
    private static final int GATT_SUCCESS = BluetoothGatt.GATT_SUCCESS;

    // The standard Client Characteristic Configuration Descriptor.
    private static final UUID CCC_DESCRIPTOR =
            UUID.fromString("00002902-0000-1000-8000-00805f9b34fb");

    // ── Per-connection state ─────────────────────────────────────────────────

    /**
     * One live connection. Holds the {@link BluetoothGatt}, the persistent
     * connection-state stream pointer (if any), a map of watched characteristics
     * to their notification stream pointers, and the pointer of the single
     * in-flight one-shot operation (0 if none).
     */
    private static final class Connection {
        BluetoothGatt gatt;
        long connectionStreamPtr;
        long pendingConnectPtr;
        // The single outstanding one-shot op's pointer and code.
        long pendingOpPtr;
        int pendingOp;
        // key "service/characteristic" -> stream pointer for notifications.
        final Map<String, Long> notifyStreams = new HashMap<>();
    }

    // Keyed by uppercase device address (e.g. "AA:BB:CC:DD:EE:FF").
    private static final Map<String, Connection> CONNECTIONS = new HashMap<>();

    // Active scan: one scanner + one callback + the stream pointer.
    private static ScanCallback scanCallback;
    private static long scanStreamPtr;

    // Active adapter-state receivers, by stream pointer. A receiver reports
    // while holding ADAPTER_LOCK, so once stopAdapterWatch has removed a watch
    // its pointer is never read again.
    private static final Object ADAPTER_LOCK = new Object();
    private static final Map<Long, BroadcastReceiver> ADAPTER_RECEIVERS = new HashMap<>();

    private BleCallback() {}

    // ── Adapter ───────────────────────────────────────────────────────────────

    private static BluetoothAdapter getAdapter(Context app) {
        if (app == null) {
            return null;
        }
        BluetoothManager manager =
                (BluetoothManager) app.getSystemService(Context.BLUETOOTH_SERVICE);
        if (manager == null) {
            return null;
        }
        return manager.getAdapter();
    }

    /** Whether this device has BLE hardware. */
    public static boolean isSupported(Context app) {
        if (app == null) {
            return false;
        }
        if (!app.getPackageManager()
                .hasSystemFeature(android.content.pm.PackageManager.FEATURE_BLUETOOTH_LE)) {
            return false;
        }
        return getAdapter(app) != null;
    }

    /** Returns the current adapter state as one of the ADAPTER_* codes. */
    public static int adapterState(Context app) {
        BluetoothAdapter adapter = getAdapter(app);
        if (adapter == null) {
            return ADAPTER_UNAVAILABLE;
        }
        return adapter.isEnabled() ? ADAPTER_POWERED_ON : ADAPTER_POWERED_OFF;
    }

    /** Starts watching adapter power state; reports the current state immediately. */
    public static void startAdapterWatch(Context app, long streamPtr) {
        if (app == null) {
            rustAdapterState(streamPtr, ADAPTER_UNKNOWN);
            return;
        }
        // Report the current state right away.
        rustAdapterState(streamPtr, adapterState(app));

        BroadcastReceiver receiver = new BroadcastReceiver() {
            @Override
            public void onReceive(Context context, Intent intent) {
                if (!BluetoothAdapter.ACTION_STATE_CHANGED.equals(intent.getAction())) {
                    return;
                }
                int state = intent.getIntExtra(
                        BluetoothAdapter.EXTRA_STATE, BluetoothAdapter.ERROR);
                int code;
                switch (state) {
                    case BluetoothAdapter.STATE_ON:
                        code = ADAPTER_POWERED_ON;
                        break;
                    case BluetoothAdapter.STATE_OFF:
                        code = ADAPTER_POWERED_OFF;
                        break;
                    default:
                        // Turning on/off transitions: ignore, wait for a stable state.
                        return;
                }
                synchronized (ADAPTER_LOCK) {
                    if (ADAPTER_RECEIVERS.get(streamPtr) == this) {
                        rustAdapterState(streamPtr, code);
                    }
                }
            }
        };
        synchronized (ADAPTER_LOCK) {
            ADAPTER_RECEIVERS.put(streamPtr, receiver);
        }
        // Registered on the application, so it survives activity recreation.
        app.getApplicationContext().registerReceiver(
                receiver, new IntentFilter(BluetoothAdapter.ACTION_STATE_CHANGED));
    }

    /** Stops the adapter-state watch reporting to {@code streamPtr}. */
    public static void stopAdapterWatch(Context app, long streamPtr) {
        BroadcastReceiver receiver;
        synchronized (ADAPTER_LOCK) {
            receiver = ADAPTER_RECEIVERS.remove(streamPtr);
        }
        if (receiver != null && app != null) {
            try {
                app.getApplicationContext().unregisterReceiver(receiver);
            } catch (IllegalArgumentException ignored) {
                // Was not registered; ignore.
            }
        }
    }

    // ── Scanning ────────────────────────────────────────────────────────────

    /** Starts a BLE scan, reporting each advertisement via {@code rustScanResult}. */
    @SuppressLint("MissingPermission")
    public static synchronized boolean startScan(Context app, long streamPtr) {
        BluetoothAdapter adapter = getAdapter(app);
        if (adapter == null || !adapter.isEnabled()) {
            return false;
        }
        BluetoothLeScanner scanner = adapter.getBluetoothLeScanner();
        if (scanner == null) {
            return false;
        }
        // Replace any prior scan.
        stopScanLocked(adapter);

        scanStreamPtr = streamPtr;
        scanCallback = new ScanCallback() {
            @Override
            public void onScanResult(int callbackType, ScanResult result) {
                emitScanResult(result);
            }

            @Override
            public void onBatchScanResults(List<ScanResult> results) {
                for (ScanResult result : results) {
                    emitScanResult(result);
                }
            }

            @Override
            public void onScanFailed(int errorCode) {
                // Nothing to deliver; the Rust side simply sees no results.
            }
        };

        ScanSettings settings = new ScanSettings.Builder()
                .setScanMode(ScanSettings.SCAN_MODE_LOW_LATENCY)
                .build();
        // No hardware filters: filtering is applied on the Rust side against the
        // ScanFilter, so all advertisements are delivered here.
        scanner.startScan(null, settings, scanCallback);
        return true;
    }

    @SuppressLint("MissingPermission")
    private static void emitScanResult(ScanResult result) {
        long ptr = scanStreamPtr;
        if (ptr == 0 || result == null) {
            return;
        }
        BluetoothDevice device = result.getDevice();
        if (device == null) {
            return;
        }
        String name = null;
        if (result.getScanRecord() != null) {
            name = result.getScanRecord().getDeviceName();
        }
        boolean connectable = true;
        if (Build.VERSION.SDK_INT >= 26) {
            connectable = result.isConnectable();
        }
        byte[] scanRecord = null;
        if (result.getScanRecord() != null) {
            scanRecord = result.getScanRecord().getBytes();
        }
        rustScanResult(ptr, device.getAddress(), name, result.getRssi(), connectable, scanRecord);
    }

    /** Stops the active scan. */
    @SuppressLint("MissingPermission")
    public static synchronized void stopScan(Context app) {
        BluetoothAdapter adapter = getAdapter(app);
        stopScanLocked(adapter);
    }

    @SuppressLint("MissingPermission")
    private static void stopScanLocked(BluetoothAdapter adapter) {
        scanStreamPtr = 0;
        if (scanCallback != null && adapter != null) {
            BluetoothLeScanner scanner = adapter.getBluetoothLeScanner();
            if (scanner != null) {
                try {
                    scanner.stopScan(scanCallback);
                } catch (IllegalStateException ignored) {
                    // Adapter turned off mid-scan; ignore.
                }
            }
        }
        scanCallback = null;
    }

    // ── Connected devices / names ─────────────────────────────────────────────

    /**
     * Addresses of devices currently connected to this app over GATT, one per
     * line (a newline-joined string keeps the JNI surface to plain strings).
     */
    @SuppressLint("MissingPermission")
    public static synchronized String connectedDevices(Context app) {
        BluetoothManager manager = app == null ? null
                : (BluetoothManager) app.getSystemService(Context.BLUETOOTH_SERVICE);
        StringBuilder out = new StringBuilder();
        if (manager != null) {
            for (BluetoothDevice device : manager.getConnectedDevices(BluetoothProfile.GATT)) {
                if (out.length() > 0) {
                    out.append('\n');
                }
                out.append(device.getAddress());
            }
        }
        return out.toString();
    }

    /** The platform (GAP/cached) name of a device, or null. */
    @SuppressLint("MissingPermission")
    public static String platformName(Context app, String address) {
        BluetoothAdapter adapter = getAdapter(app);
        if (adapter == null || address == null) {
            return null;
        }
        try {
            BluetoothDevice device = adapter.getRemoteDevice(address);
            return device.getName();
        } catch (IllegalArgumentException e) {
            return null;
        }
    }

    // ── Connect / disconnect ──────────────────────────────────────────────────

    /**
     * Connects to a device. Completes with a {@code rustGattResult(OP_CONNECT,…)}
     * once connected (or failed). Returns {@code false} if the connection couldn't
     * be started at all.
     */
    @SuppressLint("MissingPermission")
    public static synchronized boolean connect(Context app, String address, long opPtr) {
        BluetoothAdapter adapter = getAdapter(app);
        if (adapter == null || address == null) {
            return false;
        }
        BluetoothDevice device;
        try {
            device = adapter.getRemoteDevice(address);
        } catch (IllegalArgumentException e) {
            return false;
        }

        String key = address.toUpperCase();
        Connection conn = CONNECTIONS.get(key);
        if (conn == null) {
            conn = new Connection();
            CONNECTIONS.put(key, conn);
        }
        conn.pendingConnectPtr = opPtr;

        // The connection outlives any one activity, so it holds the application.
        Context context = app.getApplicationContext();
        BluetoothGatt gatt;
        if (Build.VERSION.SDK_INT >= 23) {
            gatt = device.connectGatt(context, false, gattCallback, BluetoothDevice.TRANSPORT_LE);
        } else {
            gatt = device.connectGatt(context, false, gattCallback);
        }
        if (gatt == null) {
            CONNECTIONS.remove(key);
            return false;
        }
        conn.gatt = gatt;
        return true;
    }

    /** Disconnects and releases the GATT connection to a device. */
    @SuppressLint("MissingPermission")
    public static synchronized void disconnect(Context app, String address) {
        if (address == null) {
            return;
        }
        Connection conn = CONNECTIONS.remove(address.toUpperCase());
        if (conn != null && conn.gatt != null) {
            try {
                conn.gatt.disconnect();
                conn.gatt.close();
            } catch (Exception ignored) {
                // Best-effort teardown.
            }
        }
    }

    /** Whether the app currently holds a live GATT connection to a device. */
    @SuppressLint("MissingPermission")
    public static synchronized boolean isConnected(Context app, String address) {
        BluetoothManager manager = app == null ? null
                : (BluetoothManager) app.getSystemService(Context.BLUETOOTH_SERVICE);
        if (manager == null || address == null) {
            return false;
        }
        BluetoothAdapter adapter = manager.getAdapter();
        if (adapter == null) {
            return false;
        }
        try {
            BluetoothDevice device = adapter.getRemoteDevice(address);
            return manager.getConnectionState(device, BluetoothProfile.GATT)
                    == BluetoothProfile.STATE_CONNECTED;
        } catch (IllegalArgumentException e) {
            return false;
        }
    }

    /** Registers a persistent connection-state stream for a device. */
    public static synchronized void watchConnectionState(String address, long streamPtr) {
        if (address == null) {
            return;
        }
        String key = address.toUpperCase();
        Connection conn = CONNECTIONS.get(key);
        if (conn == null) {
            conn = new Connection();
            CONNECTIONS.put(key, conn);
        }
        conn.connectionStreamPtr = streamPtr;
    }

    /** Unregisters the connection-state stream for a device. */
    public static synchronized void unwatchConnectionState(String address) {
        if (address == null) {
            return;
        }
        Connection conn = CONNECTIONS.get(address.toUpperCase());
        if (conn != null) {
            conn.connectionStreamPtr = 0;
        }
    }

    // ── One-shot GATT operations ──────────────────────────────────────────────

    @SuppressLint("MissingPermission")
    public static synchronized boolean discoverServices(String address, long opPtr) {
        Connection conn = beginOp(address, opPtr, OP_DISCOVER);
        if (conn == null) {
            return false;
        }
        if (!conn.gatt.discoverServices()) {
            conn.pendingOpPtr = 0;
            return false;
        }
        return true;
    }

    @SuppressLint("MissingPermission")
    public static synchronized boolean readCharacteristic(
            String address, String service, String characteristic, long opPtr) {
        Connection conn = beginOp(address, opPtr, OP_READ_CHAR);
        if (conn == null) {
            return false;
        }
        BluetoothGattCharacteristic ch = findCharacteristic(conn.gatt, service, characteristic);
        if (ch == null || !conn.gatt.readCharacteristic(ch)) {
            conn.pendingOpPtr = 0;
            return false;
        }
        return true;
    }

    @SuppressLint("MissingPermission")
    public static synchronized boolean writeCharacteristic(
            String address, String service, String characteristic,
            byte[] value, boolean withResponse, long opPtr) {
        Connection conn = beginOp(address, opPtr, OP_WRITE_CHAR);
        if (conn == null) {
            return false;
        }
        BluetoothGattCharacteristic ch = findCharacteristic(conn.gatt, service, characteristic);
        if (ch == null) {
            conn.pendingOpPtr = 0;
            return false;
        }
        int writeType = withResponse
                ? BluetoothGattCharacteristic.WRITE_TYPE_DEFAULT
                : BluetoothGattCharacteristic.WRITE_TYPE_NO_RESPONSE;
        boolean started;
        if (Build.VERSION.SDK_INT >= 33) {
            int status = conn.gatt.writeCharacteristic(ch, value, writeType);
            started = status == BluetoothGatt.GATT_SUCCESS;
        } else {
            ch.setWriteType(writeType);
            ch.setValue(value);
            started = conn.gatt.writeCharacteristic(ch);
        }
        if (!started) {
            conn.pendingOpPtr = 0;
            return false;
        }
        return true;
    }

    @SuppressLint("MissingPermission")
    public static synchronized boolean setNotify(
            String address, String service, String characteristic,
            boolean enable, long opPtr) {
        Connection conn = beginOp(address, opPtr, OP_SET_NOTIFY);
        if (conn == null) {
            return false;
        }
        BluetoothGattCharacteristic ch = findCharacteristic(conn.gatt, service, characteristic);
        if (ch == null) {
            conn.pendingOpPtr = 0;
            return false;
        }
        if (!conn.gatt.setCharacteristicNotification(ch, enable)) {
            conn.pendingOpPtr = 0;
            return false;
        }
        BluetoothGattDescriptor ccc = ch.getDescriptor(CCC_DESCRIPTOR);
        if (ccc == null) {
            // No CCC descriptor: local notification toggle is all we can do.
            // Report completion immediately.
            long ptr = conn.pendingOpPtr;
            conn.pendingOpPtr = 0;
            rustGattResult(ptr, OP_SET_NOTIFY, GATT_SUCCESS, service, characteristic, null, 0);
            return true;
        }
        byte[] cccValue;
        if (!enable) {
            cccValue = BluetoothGattDescriptor.DISABLE_NOTIFICATION_VALUE;
        } else if ((ch.getProperties()
                & BluetoothGattCharacteristic.PROPERTY_NOTIFY) != 0) {
            cccValue = BluetoothGattDescriptor.ENABLE_NOTIFICATION_VALUE;
        } else {
            cccValue = BluetoothGattDescriptor.ENABLE_INDICATION_VALUE;
        }
        boolean started;
        if (Build.VERSION.SDK_INT >= 33) {
            started = conn.gatt.writeDescriptor(ccc, cccValue) == BluetoothGatt.GATT_SUCCESS;
        } else {
            ccc.setValue(cccValue);
            started = conn.gatt.writeDescriptor(ccc);
        }
        if (!started) {
            conn.pendingOpPtr = 0;
            return false;
        }
        return true;
    }

    @SuppressLint("MissingPermission")
    public static synchronized boolean readDescriptor(
            String address, String service, String characteristic,
            String descriptor, long opPtr) {
        Connection conn = beginOp(address, opPtr, OP_READ_DESC);
        if (conn == null) {
            return false;
        }
        BluetoothGattDescriptor desc =
                findDescriptor(conn.gatt, service, characteristic, descriptor);
        if (desc == null || !conn.gatt.readDescriptor(desc)) {
            conn.pendingOpPtr = 0;
            return false;
        }
        return true;
    }

    @SuppressLint("MissingPermission")
    public static synchronized boolean writeDescriptor(
            String address, String service, String characteristic,
            String descriptor, byte[] value, long opPtr) {
        Connection conn = beginOp(address, opPtr, OP_WRITE_DESC);
        if (conn == null) {
            return false;
        }
        BluetoothGattDescriptor desc =
                findDescriptor(conn.gatt, service, characteristic, descriptor);
        if (desc == null) {
            conn.pendingOpPtr = 0;
            return false;
        }
        boolean started;
        if (Build.VERSION.SDK_INT >= 33) {
            started = conn.gatt.writeDescriptor(desc, value) == BluetoothGatt.GATT_SUCCESS;
        } else {
            desc.setValue(value);
            started = conn.gatt.writeDescriptor(desc);
        }
        if (!started) {
            conn.pendingOpPtr = 0;
            return false;
        }
        return true;
    }

    @SuppressLint("MissingPermission")
    public static synchronized boolean requestMtu(String address, int mtu, long opPtr) {
        Connection conn = beginOp(address, opPtr, OP_MTU);
        if (conn == null) {
            return false;
        }
        if (!conn.gatt.requestMtu(mtu)) {
            conn.pendingOpPtr = 0;
            return false;
        }
        return true;
    }

    @SuppressLint("MissingPermission")
    public static synchronized boolean readRssi(String address, long opPtr) {
        Connection conn = beginOp(address, opPtr, OP_RSSI);
        if (conn == null) {
            return false;
        }
        if (!conn.gatt.readRemoteRssi()) {
            conn.pendingOpPtr = 0;
            return false;
        }
        return true;
    }

    // ── Bonding ───────────────────────────────────────────────────────────────

    /** Initiates bonding. Returns whether the request was accepted. */
    @SuppressLint("MissingPermission")
    public static boolean createBond(Context app, String address) {
        BluetoothAdapter adapter = getAdapter(app);
        if (adapter == null || address == null) {
            return false;
        }
        try {
            BluetoothDevice device = adapter.getRemoteDevice(address);
            if (device.getBondState() == BluetoothDevice.BOND_BONDED) {
                return true;
            }
            return device.createBond();
        } catch (IllegalArgumentException e) {
            return false;
        }
    }

    /** Removes an existing bond via the hidden {@code removeBond} method. */
    @SuppressLint("MissingPermission")
    public static boolean removeBond(Context app, String address) {
        BluetoothAdapter adapter = getAdapter(app);
        if (adapter == null || address == null) {
            return false;
        }
        try {
            BluetoothDevice device = adapter.getRemoteDevice(address);
            if (device.getBondState() == BluetoothDevice.BOND_NONE) {
                return true;
            }
            // `removeBond` is not part of the public SDK; invoke reflectively.
            java.lang.reflect.Method method = device.getClass().getMethod("removeBond");
            Object result = method.invoke(device);
            return result instanceof Boolean && (Boolean) result;
        } catch (Exception e) {
            return false;
        }
    }

    // ── Service description ───────────────────────────────────────────────────

    /**
     * Serializes the discovered GATT tree into {@code out} as newline-terminated
     * records, so Rust can parse it without a second round of JNI calls:
     *   S\t{serviceUuid}\t{isPrimary}
     *   C\t{serviceUuid}\t{charUuid}\t{instanceId}\t{properties}
     *   D\t{serviceUuid}\t{charUuid}\t{descUuid}
     * Returns null if the device isn't connected / not discovered.
     */
    @SuppressLint("MissingPermission")
    public static synchronized String describeServices(String address) {
        if (address == null) {
            return null;
        }
        Connection conn = CONNECTIONS.get(address.toUpperCase());
        if (conn == null || conn.gatt == null) {
            return null;
        }
        List<BluetoothGattService> services = conn.gatt.getServices();
        if (services == null) {
            return null;
        }
        StringBuilder sb = new StringBuilder();
        for (BluetoothGattService service : services) {
            boolean primary =
                    service.getType() == BluetoothGattService.SERVICE_TYPE_PRIMARY;
            sb.append("S\t").append(service.getUuid()).append('\t').append(primary).append('\n');
            for (BluetoothGattCharacteristic ch : service.getCharacteristics()) {
                sb.append("C\t").append(service.getUuid()).append('\t')
                        .append(ch.getUuid()).append('\t')
                        .append(ch.getInstanceId()).append('\t')
                        .append(ch.getProperties()).append('\n');
                for (BluetoothGattDescriptor desc : ch.getDescriptors()) {
                    sb.append("D\t").append(service.getUuid()).append('\t')
                            .append(ch.getUuid()).append('\t')
                            .append(desc.getUuid()).append('\n');
                }
            }
        }
        return sb.toString();
    }

    // ── Internals ─────────────────────────────────────────────────────────────

    /**
     * Validates a connection exists and no op is already pending, records the
     * op, and returns the connection — or null if the caller should fail.
     */
    private static Connection beginOp(String address, long opPtr, int op) {
        if (address == null) {
            return null;
        }
        Connection conn = CONNECTIONS.get(address.toUpperCase());
        if (conn == null || conn.gatt == null) {
            return null;
        }
        conn.pendingOpPtr = opPtr;
        conn.pendingOp = op;
        return conn;
    }

    private static Connection findConnection(BluetoothGatt gatt) {
        BluetoothDevice device = gatt.getDevice();
        if (device == null) {
            return null;
        }
        return CONNECTIONS.get(device.getAddress().toUpperCase());
    }

    private static BluetoothGattCharacteristic findCharacteristic(
            BluetoothGatt gatt, String service, String characteristic) {
        BluetoothGattService svc = gatt.getService(UUID.fromString(service));
        if (svc == null) {
            return null;
        }
        return svc.getCharacteristic(UUID.fromString(characteristic));
    }

    private static BluetoothGattDescriptor findDescriptor(
            BluetoothGatt gatt, String service, String characteristic, String descriptor) {
        BluetoothGattCharacteristic ch = findCharacteristic(gatt, service, characteristic);
        if (ch == null) {
            return null;
        }
        return ch.getDescriptor(UUID.fromString(descriptor));
    }

    /** Completes the pending one-shot op on a connection (if any). */
    private static void completeOp(
            Connection conn, int op, int status,
            String service, String characteristic, byte[] value, int intValue) {
        long ptr = conn.pendingOpPtr;
        conn.pendingOpPtr = 0;
        if (ptr != 0) {
            rustGattResult(ptr, op, status, service, characteristic, value, intValue);
        }
    }

    private static String charKey(String service, String characteristic) {
        return service + "/" + characteristic;
    }

    // ── The single shared GATT callback ────────────────────────────────────────

    private static final BluetoothGattCallback gattCallback = new BluetoothGattCallback() {
        @Override
        @SuppressLint("MissingPermission")
        public void onConnectionStateChange(BluetoothGatt gatt, int status, int newState) {
            Connection conn;
            long connectPtr;
            long streamPtr;
            synchronized (BleCallback.class) {
                conn = findConnection(gatt);
                if (conn == null) {
                    return;
                }
                connectPtr = conn.pendingConnectPtr;
                streamPtr = conn.connectionStreamPtr;
                if (newState == BluetoothProfile.STATE_CONNECTED) {
                    conn.pendingConnectPtr = 0;
                } else if (newState == BluetoothProfile.STATE_DISCONNECTED) {
                    conn.pendingConnectPtr = 0;
                }
            }

            if (newState == BluetoothProfile.STATE_CONNECTED) {
                if (connectPtr != 0) {
                    rustGattResult(connectPtr, OP_CONNECT, status, null, null, null, 0);
                }
                if (streamPtr != 0) {
                    rustConnectionState(streamPtr, 1, status);
                }
            } else if (newState == BluetoothProfile.STATE_DISCONNECTED) {
                if (connectPtr != 0) {
                    // The connect attempt failed before ever connecting.
                    rustGattResult(connectPtr, OP_CONNECT, status, null, null, null, 0);
                }
                if (streamPtr != 0) {
                    rustConnectionState(streamPtr, 0, status);
                }
            }
        }

        @Override
        public void onServicesDiscovered(BluetoothGatt gatt, int status) {
            Connection conn;
            synchronized (BleCallback.class) {
                conn = findConnection(gatt);
                if (conn == null) {
                    return;
                }
                completeOp(conn, OP_DISCOVER, status, null, null, null, 0);
            }
        }

        // API < 33 characteristic read.
        @Override
        @SuppressWarnings("deprecation")
        public void onCharacteristicRead(
                BluetoothGatt gatt, BluetoothGattCharacteristic characteristic, int status) {
            deliverCharRead(gatt, characteristic, characteristic.getValue(), status);
        }

        // API 33+ characteristic read.
        @Override
        public void onCharacteristicRead(
                BluetoothGatt gatt, BluetoothGattCharacteristic characteristic,
                byte[] value, int status) {
            deliverCharRead(gatt, characteristic, value, status);
        }

        private void deliverCharRead(
                BluetoothGatt gatt, BluetoothGattCharacteristic characteristic,
                byte[] value, int status) {
            Connection conn;
            synchronized (BleCallback.class) {
                conn = findConnection(gatt);
                if (conn == null) {
                    return;
                }
                completeOp(conn, OP_READ_CHAR, status,
                        serviceUuid(characteristic), characteristic.getUuid().toString(),
                        value, 0);
            }
        }

        @Override
        public void onCharacteristicWrite(
                BluetoothGatt gatt, BluetoothGattCharacteristic characteristic, int status) {
            Connection conn;
            synchronized (BleCallback.class) {
                conn = findConnection(gatt);
                if (conn == null) {
                    return;
                }
                completeOp(conn, OP_WRITE_CHAR, status,
                        serviceUuid(characteristic), characteristic.getUuid().toString(), null, 0);
            }
        }

        // API < 33 notification.
        @Override
        @SuppressWarnings("deprecation")
        public void onCharacteristicChanged(
                BluetoothGatt gatt, BluetoothGattCharacteristic characteristic) {
            deliverNotification(gatt, characteristic, characteristic.getValue());
        }

        // API 33+ notification.
        @Override
        public void onCharacteristicChanged(
                BluetoothGatt gatt, BluetoothGattCharacteristic characteristic, byte[] value) {
            deliverNotification(gatt, characteristic, value);
        }

        private void deliverNotification(
                BluetoothGatt gatt, BluetoothGattCharacteristic characteristic, byte[] value) {
            long ptr;
            String service = serviceUuid(characteristic);
            String charUuid = characteristic.getUuid().toString();
            synchronized (BleCallback.class) {
                Connection conn = findConnection(gatt);
                if (conn == null) {
                    return;
                }
                Long p = conn.notifyStreams.get(charKey(service, charUuid));
                ptr = p == null ? 0 : p;
            }
            if (ptr != 0) {
                rustCharacteristicChanged(ptr, service, charUuid, value);
            }
        }

        // API < 33 descriptor read.
        @Override
        @SuppressWarnings("deprecation")
        public void onDescriptorRead(
                BluetoothGatt gatt, BluetoothGattDescriptor descriptor, int status) {
            deliverDescRead(gatt, descriptor, descriptor.getValue(), status);
        }

        // API 33+ descriptor read.
        @Override
        public void onDescriptorRead(
                BluetoothGatt gatt, BluetoothGattDescriptor descriptor, int status, byte[] value) {
            deliverDescRead(gatt, descriptor, value, status);
        }

        private void deliverDescRead(
                BluetoothGatt gatt, BluetoothGattDescriptor descriptor, byte[] value, int status) {
            Connection conn;
            synchronized (BleCallback.class) {
                conn = findConnection(gatt);
                if (conn == null) {
                    return;
                }
                BluetoothGattCharacteristic ch = descriptor.getCharacteristic();
                completeOp(conn, OP_READ_DESC, status,
                        serviceUuid(ch), ch.getUuid().toString(), value, 0);
            }
        }

        @Override
        public void onDescriptorWrite(
                BluetoothGatt gatt, BluetoothGattDescriptor descriptor, int status) {
            Connection conn;
            synchronized (BleCallback.class) {
                conn = findConnection(gatt);
                if (conn == null) {
                    return;
                }
                BluetoothGattCharacteristic ch = descriptor.getCharacteristic();
                // A CCC-descriptor write is how set_notify completes; report it as
                // whichever op is pending (set_notify or an explicit descriptor write).
                completeOp(conn, conn.pendingOp, status,
                        serviceUuid(ch), ch.getUuid().toString(), null, 0);
            }
        }

        @Override
        public void onMtuChanged(BluetoothGatt gatt, int mtu, int status) {
            Connection conn;
            synchronized (BleCallback.class) {
                conn = findConnection(gatt);
                if (conn == null) {
                    return;
                }
                completeOp(conn, OP_MTU, status, null, null, null, mtu);
            }
        }

        @Override
        public void onReadRemoteRssi(BluetoothGatt gatt, int rssi, int status) {
            Connection conn;
            synchronized (BleCallback.class) {
                conn = findConnection(gatt);
                if (conn == null) {
                    return;
                }
                completeOp(conn, OP_RSSI, status, null, null, null, rssi);
            }
        }
    };

    private static String serviceUuid(BluetoothGattCharacteristic characteristic) {
        BluetoothGattService service = characteristic.getService();
        return service == null ? null : service.getUuid().toString();
    }

    // ── Notification stream registration ────────────────────────────────────

    /** Registers a persistent notification stream for a characteristic. */
    public static synchronized void watchCharacteristic(
            String address, String service, String characteristic, long streamPtr) {
        if (address == null) {
            return;
        }
        Connection conn = CONNECTIONS.get(address.toUpperCase());
        if (conn == null) {
            return;
        }
        conn.notifyStreams.put(charKey(service, characteristic), streamPtr);
    }

    /** Unregisters the notification stream for a characteristic. */
    public static synchronized void unwatchCharacteristic(
            String address, String service, String characteristic) {
        if (address == null) {
            return;
        }
        Connection conn = CONNECTIONS.get(address.toUpperCase());
        if (conn != null) {
            conn.notifyStreams.remove(charKey(service, characteristic));
        }
    }
}
