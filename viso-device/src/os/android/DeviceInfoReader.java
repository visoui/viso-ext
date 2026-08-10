package viso.device;

import android.app.Activity;
import android.app.ActivityManager;
import android.content.Context;
import android.content.pm.FeatureInfo;
import android.content.pm.PackageManager;
import android.os.Build;
import android.os.Environment;
import android.os.StatFs;
import android.provider.Settings;

/**
 * Reads device / OS information from {@code android.os.Build} and related system
 * services, returning it to Rust as a single newline-delimited string.
 *
 * <p>This is a port of the reference plugin's Kotlin {@code MethodCallHandlerImpl}:
 * every field the Rust {@code AndroidDeviceInfo} exposes is emitted here, in a
 * fixed order, so the Rust side can split on {@code '\n'} and reassemble the
 * struct. List-valued fields (ABIs, system features) are emitted as a single
 * line whose elements are joined with the unit separator (U+001F), and
 * an empty list is emitted as an empty line.
 *
 * <p>The unit separator and newline are control characters that never occur in
 * any of the values we read, so they are unambiguous delimiters.
 */
public final class DeviceInfoReader {
    private static final String LIST_SEP = "\u001F";

    private DeviceInfoReader() {}

    /**
     * Returns all device-info fields as a newline-delimited string. The field
     * order matches the parser in {@code mod.rs}. Missing optional values are
     * emitted as an empty line.
     */
    public static String readAll(Activity activity) {
        Context context = activity.getApplicationContext();
        StringBuilder sb = new StringBuilder();

        // --- Build.VERSION ---
        append(sb, atLeast(23) ? Build.VERSION.BASE_OS : "");         // 0: baseOS (may be empty)
        append(sb, Build.VERSION.CODENAME);                            // 1
        append(sb, Build.VERSION.INCREMENTAL);                         // 2
        append(sb, atLeast(23) ? Integer.toString(Build.VERSION.PREVIEW_SDK_INT) : ""); // 3
        append(sb, Build.VERSION.RELEASE);                             // 4
        append(sb, Integer.toString(Build.VERSION.SDK_INT));           // 5
        append(sb, atLeast(23) ? Build.VERSION.SECURITY_PATCH : "");   // 6: securityPatch

        // --- Build ---
        append(sb, Build.BOARD);          // 7
        append(sb, Build.BOOTLOADER);     // 8
        append(sb, Build.BRAND);          // 9
        append(sb, Build.DEVICE);         // 10
        append(sb, Build.DISPLAY);        // 11
        append(sb, Build.FINGERPRINT);    // 12
        append(sb, Build.HARDWARE);       // 13
        append(sb, Build.HOST);           // 14
        append(sb, Build.ID);             // 15
        append(sb, Build.MANUFACTURER);   // 16
        append(sb, Build.MODEL);          // 17
        append(sb, Build.PRODUCT);        // 18

        // device name (API 25+)
        String deviceName = "";
        if (atLeast(25)) {
            String value = Settings.Global.getString(
                    context.getContentResolver(), Settings.Global.DEVICE_NAME);
            if (value != null) {
                deviceName = value;
            }
        }
        append(sb, deviceName);           // 19: name

        // ABI lists (API 21+)
        append(sb, joinList(Build.SUPPORTED_32_BIT_ABIS));  // 20
        append(sb, joinList(Build.SUPPORTED_64_BIT_ABIS));  // 21
        append(sb, joinList(Build.SUPPORTED_ABIS));         // 22

        append(sb, Build.TAGS);           // 23
        append(sb, Build.TYPE);           // 24

        append(sb, Boolean.toString(!isEmulator()));  // 25: isPhysicalDevice

        // --- disk (bytes) ---
        StatFs statFs = new StatFs(Environment.getDataDirectory().getPath());
        append(sb, Long.toString(statFs.getFreeBytes()));   // 26
        append(sb, Long.toString(statFs.getTotalBytes()));  // 27

        // --- system features ---
        append(sb, joinFeatures(context));  // 28

        // --- RAM ---
        ActivityManager.MemoryInfo memoryInfo = new ActivityManager.MemoryInfo();
        ActivityManager activityManager =
                (ActivityManager) context.getSystemService(Context.ACTIVITY_SERVICE);
        activityManager.getMemoryInfo(memoryInfo);
        append(sb, Boolean.toString(memoryInfo.lowMemory));         // 29: isLowRamDevice
        append(sb, Long.toString(memoryInfo.totalMem / 1048576L));  // 30: physicalRamSize (MB)
        append(sb, Long.toString(memoryInfo.availMem / 1048576L));  // 31: availableRamSize (MB)

        return sb.toString();
    }

    /** Appends one field followed by a trailing newline. */
    private static void append(StringBuilder sb, String value) {
        sb.append(value == null ? "" : value).append('\n');
    }

    /** Joins a possibly-null string array with the list separator. */
    private static String joinList(String[] values) {
        if (values == null || values.length == 0) {
            return "";
        }
        StringBuilder sb = new StringBuilder();
        for (int i = 0; i < values.length; i++) {
            if (i > 0) {
                sb.append(LIST_SEP);
            }
            sb.append(values[i]);
        }
        return sb.toString();
    }

    /** Joins the device's available system-feature names with the list separator. */
    private static String joinFeatures(Context context) {
        PackageManager pm = context.getPackageManager();
        FeatureInfo[] features = pm.getSystemAvailableFeatures();
        if (features == null || features.length == 0) {
            return "";
        }
        StringBuilder sb = new StringBuilder();
        boolean first = true;
        for (FeatureInfo feature : features) {
            if (feature == null || feature.name == null) {
                continue;
            }
            if (!first) {
                sb.append(LIST_SEP);
            }
            sb.append(feature.name);
            first = false;
        }
        return sb.toString();
    }

    /** Whether the current {@code Build.VERSION.SDK_INT} is at least {@code api}. */
    private static boolean atLeast(int api) {
        return Build.VERSION.SDK_INT >= api;
    }

    /**
     * Best-effort emulator detection, matching the reference plugin's heuristic.
     */
    private static boolean isEmulator() {
        return (Build.BRAND.startsWith("generic") && Build.DEVICE.startsWith("generic"))
                || Build.FINGERPRINT.startsWith("generic")
                || Build.FINGERPRINT.startsWith("unknown")
                || Build.HARDWARE.contains("goldfish")
                || Build.HARDWARE.contains("ranchu")
                || Build.MODEL.contains("google_sdk")
                || Build.MODEL.contains("Emulator")
                || Build.MODEL.contains("Android SDK built for x86")
                || Build.MANUFACTURER.contains("Genymotion")
                || Build.PRODUCT.contains("sdk")
                || Build.PRODUCT.contains("vbox86p")
                || Build.PRODUCT.contains("emulator")
                || Build.PRODUCT.contains("simulator");
    }
}
