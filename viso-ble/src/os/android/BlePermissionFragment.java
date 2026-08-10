/* This file is compiled by build.rs. */

package viso.bluetooth;

import android.Manifest;
import android.app.Activity;
import android.app.Fragment;
import android.app.FragmentTransaction;
import android.content.Context;
import android.content.pm.PackageManager;
import android.os.Build;
import android.os.Looper;

import java.util.ArrayList;
import java.util.List;

/**
 * A headless {@link Fragment} that runs the Android runtime-permission flow for
 * Bluetooth access and reports the outcome back into Rust.
 *
 * <p>On Android 12 (API 31)+ the relevant runtime permissions are
 * {@code BLUETOOTH_SCAN} and {@code BLUETOOTH_CONNECT}; before that, scanning for
 * BLE devices required {@code ACCESS_FINE_LOCATION}. Only the permissions the app
 * actually declares in its manifest are requested.
 *
 * <p>The result codes returned here match the Rust {@code Permission} mapping in
 * {@code os/android/callback.rs}:
 * 0 = Denied, 1 = DeniedForever, 2 = Granted, 3 = UnableToDetermine.
 */
public class BlePermissionFragment extends Fragment {
    // Must match the `Permission` codes in `os/android/callback.rs`.
    private static final int PERMISSION_DENIED = 0;
    private static final int PERMISSION_DENIED_FOREVER = 1;
    private static final int PERMISSION_GRANTED = 2;
    private static final int PERMISSION_UNABLE_TO_DETERMINE = 3;

    private static final int REQUEST_CODE = 0x426c; // 'Bl'
    private static final String FRAGMENT_TAG = "viso.bluetooth.BlePermissionFragment";

    private static final int API_M = 23; // Android 6.0, runtime permissions.
    private static final int API_S = 31; // Android 12, new Bluetooth permissions.

    // The Android 12+ Bluetooth runtime permissions (string literals so this
    // compiles against older SDKs too).
    private static final String BLUETOOTH_SCAN = "android.permission.BLUETOOTH_SCAN";
    private static final String BLUETOOTH_CONNECT = "android.permission.BLUETOOTH_CONNECT";

    /*
     * The name and signature of this method must be kept in sync with the
     * `native_method!` declaration in `callback.rs`.
     */
    private static native void rustPermissionCallback(long callbackPtr, int permission);

    /** The Rust-side callback pointer; claimed to at-most-once. */
    private long callbackPtr;
    private boolean launched;

    public BlePermissionFragment() {
        this.callbackPtr = 0;
    }

    private BlePermissionFragment(long callbackPtr) {
        this.callbackPtr = callbackPtr;
        this.launched = false;
    }

    /**
     * Reads the current Bluetooth permission state without prompting. Returns one
     * of the {@code PERMISSION_*} codes above.
     */
    public static int checkPermission(Activity activity) {
        if (activity == null) {
            return PERMISSION_UNABLE_TO_DETERMINE;
        }
        // Before Android 6, permissions are granted at install time.
        if (Build.VERSION.SDK_INT < API_M) {
            return PERMISSION_GRANTED;
        }
        String[] required = requiredPermissions(activity);
        if (required.length == 0) {
            // Nothing declared to request; treat as denied so the caller knows.
            return PERMISSION_DENIED;
        }
        for (String permission : required) {
            if (!hasPermission(activity, permission)) {
                return PERMISSION_DENIED;
            }
        }
        return PERMISSION_GRANTED;
    }

    /**
     * Presents the runtime permission prompt (if needed) and forwards the result
     * to Rust via {@link #rustPermissionCallback}. Returns {@code true} if the
     * request was started.
     */
    public static boolean requestPermission(Activity activity, long callbackPtr) {
        // Already granted, or pre-M: report immediately without a prompt.
        int current = checkPermission(activity);
        if (Build.VERSION.SDK_INT < API_M || current == PERMISSION_GRANTED) {
            rustPermissionCallback(callbackPtr, current);
            return true;
        }

        BlePermissionFragment fragment = new BlePermissionFragment(callbackPtr);
        return showFragment(activity, fragment);
    }

    private static boolean showFragment(Activity activity, BlePermissionFragment fragment) {
        if (Looper.myLooper() == Looper.getMainLooper()) {
            return showFragmentOnUiThread(activity, fragment);
        }

        final boolean[] result = { false };
        final Object lock = new Object();
        final boolean[] done = { false };
        activity.runOnUiThread(() -> {
            synchronized (lock) {
                try {
                    result[0] = showFragmentOnUiThread(activity, fragment);
                } finally {
                    done[0] = true;
                    lock.notifyAll();
                }
            }
        });
        synchronized (lock) {
            while (!done[0]) {
                try {
                    lock.wait();
                } catch (InterruptedException e) {
                    Thread.currentThread().interrupt();
                    break;
                }
            }
        }
        return result[0];
    }

    private static boolean showFragmentOnUiThread(
            Activity activity, BlePermissionFragment fragment) {
        if (activity.isFinishing() || activity.isDestroyed()) {
            return false;
        }

        FragmentTransaction transaction = activity.getFragmentManager().beginTransaction();
        List<Fragment> fragments = activity.getFragmentManager().getFragments();
        if (fragments != null) {
            for (Fragment existing : fragments) {
                if (existing instanceof BlePermissionFragment) {
                    transaction.remove(existing);
                }
            }
        }
        transaction.add(fragment, FRAGMENT_TAG).commitNowAllowingStateLoss();
        return true;
    }

    @Override
    public void onResume() {
        super.onResume();
        if (launched || callbackPtr == 0) {
            return;
        }
        launched = true;

        Activity activity = getActivity();
        if (activity == null) {
            finish(PERMISSION_UNABLE_TO_DETERMINE);
            return;
        }

        String[] permissions = requiredPermissions(activity);
        if (permissions.length == 0) {
            // No Bluetooth permission declared in the manifest; nothing to request.
            finish(PERMISSION_DENIED);
            return;
        }
        requestPermissions(permissions, REQUEST_CODE);
    }

    @Override
    public void onRequestPermissionsResult(
            int requestCode, String[] permissions, int[] grantResults) {
        if (requestCode != REQUEST_CODE) {
            return;
        }

        if (grantResults.length == 0) {
            // The request was cancelled/interrupted.
            finish(PERMISSION_DENIED);
            return;
        }

        // Every requested permission must be granted for BLE to work.
        boolean allGranted = true;
        for (int result : grantResults) {
            if (result != PackageManager.PERMISSION_GRANTED) {
                allGranted = false;
                break;
            }
        }

        if (allGranted) {
            finish(PERMISSION_GRANTED);
            return;
        }

        // Denied. If we may no longer show the prompt for any denied permission,
        // it's a permanent denial.
        Activity activity = getActivity();
        boolean canAskAgain = false;
        if (activity != null && Build.VERSION.SDK_INT >= API_M) {
            for (int i = 0; i < permissions.length; i++) {
                boolean denied = i >= grantResults.length
                        || grantResults[i] != PackageManager.PERMISSION_GRANTED;
                if (denied && shouldShowRequestPermissionRationale(permissions[i])) {
                    canAskAgain = true;
                    break;
                }
            }
        }
        finish(canAskAgain ? PERMISSION_DENIED : PERMISSION_DENIED_FOREVER);
    }

    @Override
    public void onDestroy() {
        super.onDestroy();
        // Guarantee the callback runs exactly once even if we're torn down early.
        long callback = claimCallback();
        if (callback != 0) {
            rustPermissionCallback(callback, PERMISSION_UNABLE_TO_DETERMINE);
        }
    }

    private void finish(int permission) {
        long callback = claimCallback();
        if (callback != 0) {
            rustPermissionCallback(callback, permission);
        }
        removeSelf();
    }

    private synchronized long claimCallback() {
        long callback = callbackPtr;
        callbackPtr = 0;
        return callback;
    }

    private void removeSelf() {
        if (getFragmentManager() != null) {
            getFragmentManager()
                    .beginTransaction()
                    .remove(this)
                    .commitAllowingStateLoss();
        }
    }

    // ── Settings ─────────────────────────────────────────────────────────────

    /** Opens this app's own details/settings page. Returns whether it launched. */
    public static boolean openAppSettings(Activity activity) {
        if (activity == null) {
            return false;
        }
        android.content.Intent intent = new android.content.Intent(
                android.provider.Settings.ACTION_APPLICATION_DETAILS_SETTINGS);
        intent.setData(android.net.Uri.fromParts("package", activity.getPackageName(), null));
        intent.addFlags(android.content.Intent.FLAG_ACTIVITY_NEW_TASK);
        return launch(activity, intent);
    }

    /** Opens the system-wide Bluetooth settings. Returns whether it launched. */
    public static boolean openBluetoothSettings(Activity activity) {
        if (activity == null) {
            return false;
        }
        android.content.Intent intent = new android.content.Intent(
                android.provider.Settings.ACTION_BLUETOOTH_SETTINGS);
        intent.addFlags(android.content.Intent.FLAG_ACTIVITY_NEW_TASK);
        return launch(activity, intent);
    }

    private static boolean launch(Activity activity, android.content.Intent intent) {
        try {
            activity.startActivity(intent);
            return true;
        } catch (android.content.ActivityNotFoundException e) {
            return false;
        }
    }

    // ── Permission helpers ──────────────────────────────────────────────────

    /**
     * The Bluetooth permissions this app must hold, filtered to those actually
     * declared in the manifest. On API 31+ that's {@code BLUETOOTH_SCAN} /
     * {@code BLUETOOTH_CONNECT}; before that, scanning needs
     * {@code ACCESS_FINE_LOCATION}.
     */
    private static String[] requiredPermissions(Context context) {
        List<String> out = new ArrayList<>();
        if (Build.VERSION.SDK_INT >= API_S) {
            if (manifestDeclares(context, BLUETOOTH_SCAN)) {
                out.add(BLUETOOTH_SCAN);
            }
            if (manifestDeclares(context, BLUETOOTH_CONNECT)) {
                out.add(BLUETOOTH_CONNECT);
            }
        } else {
            if (manifestDeclares(context, Manifest.permission.ACCESS_FINE_LOCATION)) {
                out.add(Manifest.permission.ACCESS_FINE_LOCATION);
            } else if (manifestDeclares(context, Manifest.permission.ACCESS_COARSE_LOCATION)) {
                out.add(Manifest.permission.ACCESS_COARSE_LOCATION);
            }
        }
        return out.toArray(new String[0]);
    }

    private static boolean hasPermission(Context context, String permission) {
        return context.checkSelfPermission(permission) == PackageManager.PERMISSION_GRANTED;
    }

    private static boolean manifestDeclares(Context context, String permission) {
        try {
            android.content.pm.PackageInfo info = context.getPackageManager().getPackageInfo(
                    context.getPackageName(), PackageManager.GET_PERMISSIONS);
            if (info.requestedPermissions == null) {
                return false;
            }
            for (String declared : info.requestedPermissions) {
                if (permission.equals(declared)) {
                    return true;
                }
            }
        } catch (PackageManager.NameNotFoundException ignored) {
            // Fall through.
        }
        return false;
    }
}
