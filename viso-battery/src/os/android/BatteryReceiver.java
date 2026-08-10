/* This file is compiled by build.rs. */

package viso.battery;

import android.content.BroadcastReceiver;
import android.content.Context;
import android.content.Intent;
import android.content.IntentFilter;
import android.os.BatteryManager;
import android.os.Build;
import android.os.PowerManager;

/**
 * A small helper that reads {@link BatteryManager} and observes
 * {@code ACTION_BATTERY_CHANGED} broadcasts, forwarding state changes back into
 * Rust via a registered native method.
 *
 * <p>All the {@code state} integers returned here match the Rust
 * {@code BatteryState} mapping in {@code os/android/mod.rs}:
 * 0 = Unknown, 1 = Full, 2 = Charging, 3 = ConnectedNotCharging,
 * 4 = Discharging.
 */
public class BatteryReceiver extends BroadcastReceiver {
    // Must match the `BatteryState` codes in `os/android/callback.rs`.
    private static final int STATE_UNKNOWN = 0;
    private static final int STATE_FULL = 1;
    private static final int STATE_CHARGING = 2;
    private static final int STATE_CONNECTED_NOT_CHARGING = 3;
    private static final int STATE_DISCHARGING = 4;

    private static final int LEVEL_UNKNOWN = -1;

    /*
     * The name and signature of this method must be kept in sync with
     * `RUST_CALLBACK_NAME` and `RUST_CALLBACK_SIGNATURE` in `callback.rs`.
     */
    private static native void rustCallback(long callbackPtr, int state);

    /** The Rust-side callback pointer this receiver forwards changes to. */
    private long callbackPtr;

    private BatteryReceiver(long callbackPtr) {
        this.callbackPtr = callbackPtr;
    }

    /** Reads the current battery level as a percentage in {@code 0..=100}, or -1. */
    public static int readLevel(Context context) {
        Intent intent = registerSticky(context);
        if (intent == null) {
            return LEVEL_UNKNOWN;
        }
        return levelFromIntent(intent);
    }

    /** Reads the current {@code BatteryState} code (see the constants above). */
    public static int readState(Context context) {
        Intent intent = registerSticky(context);
        if (intent == null) {
            return STATE_UNKNOWN;
        }
        return stateFromIntent(intent);
    }

    /** Reads whether the device is in power-save (battery-saver) mode. */
    public static boolean isPowerSaveMode(Context context) {
        PowerManager pm = (PowerManager) context.getSystemService(Context.POWER_SERVICE);
        if (pm == null) {
            return false;
        }
        return pm.isPowerSaveMode();
    }

    /**
     * Registers a receiver that forwards {@code ACTION_BATTERY_CHANGED} updates
     * to Rust. Returns the receiver so the caller can hand its handle back to
     * {@link #stopWatching}.
     */
    public static BatteryReceiver startWatching(Context context, long callbackPtr) {
        BatteryReceiver receiver = new BatteryReceiver(callbackPtr);
        IntentFilter filter = new IntentFilter(Intent.ACTION_BATTERY_CHANGED);
        context.getApplicationContext().registerReceiver(receiver, filter);
        return receiver;
    }

    /** Unregisters a receiver previously returned by {@link #startWatching}. */
    public static void stopWatching(Context context, BatteryReceiver receiver) {
        if (receiver == null) {
            return;
        }
        try {
            context.getApplicationContext().unregisterReceiver(receiver);
        } catch (IllegalArgumentException ignored) {
            // Already unregistered; nothing to do.
        }
        receiver.callbackPtr = 0;
    }

    @Override
    public void onReceive(Context context, Intent intent) {
        if (callbackPtr == 0 || intent == null) {
            return;
        }
        rustCallback(callbackPtr, stateFromIntent(intent));
    }

    /** Reads the sticky `ACTION_BATTERY_CHANGED` intent without a receiver. */
    private static Intent registerSticky(Context context) {
        IntentFilter filter = new IntentFilter(Intent.ACTION_BATTERY_CHANGED);
        // A null receiver just fetches the current sticky broadcast value.
        return context.getApplicationContext().registerReceiver(null, filter);
    }

    private static int levelFromIntent(Intent intent) {
        int level = intent.getIntExtra(BatteryManager.EXTRA_LEVEL, -1);
        int scale = intent.getIntExtra(BatteryManager.EXTRA_SCALE, -1);
        if (level < 0 || scale <= 0) {
            return LEVEL_UNKNOWN;
        }
        return Math.round(level * 100.0f / scale);
    }

    private static int stateFromIntent(Intent intent) {
        int status = intent.getIntExtra(
                BatteryManager.EXTRA_STATUS, BatteryManager.BATTERY_STATUS_UNKNOWN);
        switch (status) {
            case BatteryManager.BATTERY_STATUS_CHARGING:
                return STATE_CHARGING;
            case BatteryManager.BATTERY_STATUS_FULL:
                return STATE_FULL;
            case BatteryManager.BATTERY_STATUS_NOT_CHARGING:
                return STATE_CONNECTED_NOT_CHARGING;
            case BatteryManager.BATTERY_STATUS_DISCHARGING:
                return STATE_DISCHARGING;
            default:
                return STATE_UNKNOWN;
        }
    }
}
