package dev.viso.location;

import android.Manifest;
import android.app.Activity;
import android.content.Context;
import android.content.Intent;
import android.content.SharedPreferences;
import android.content.pm.PackageManager;
import android.location.Location;
import android.location.LocationListener;
import android.location.LocationManager;
import android.net.Uri;
import android.os.Build;
import android.os.Bundle;
import android.os.CancellationSignal;
import android.os.Handler;
import android.os.HandlerThread;
import android.provider.Settings;

import java.util.HashSet;
import java.util.List;
import java.util.Set;
import java.util.concurrent.atomic.AtomicBoolean;

import dev.viso.VisoActivity;

/**
 * The Android side of {@code viso-geolocator}: fixes from the framework's
 * {@code LocationManager} (no Play services), taken on a thread of the class's,
 * and the location runtime permissions, asked of the activity. Every answer is
 * told to the native side by the token it was asked with: a request's through
 * {@link #nativeState}, a fix's through {@link #nativePosition}, once for a
 * one-shot and until it is stopped for a watch.
 */
public final class VisoLocation implements LocationListener {
    // The outcome of a call, as the native side reads it.
    static final int OK = 0;
    static final int CANCELLED = 1;
    static final int DENIED = 2;
    static final int FAILED = 3;
    static final int UNSUPPORTED = 4;
    static final int DISABLED = 5;
    static final int TIMED_OUT = 6;

    // Permission states.
    static final int GRANTED = 0;
    static final int REFUSED = 1;
    static final int PROMPT = 2;

    // Accuracies, as the native side asks for them.
    static final int LOWEST = 0;
    static final int LOW = 1;
    static final int MEDIUM = 2;
    static final int HIGH = 3;

    /** The fields of a fix, as {@link #nativePosition} carries them; NaN is unknown. */
    static final int FIELDS = 9;

    private static final String FINE = Manifest.permission.ACCESS_FINE_LOCATION;
    private static final String COARSE = Manifest.permission.ACCESS_COARSE_LOCATION;
    private static final String PREFERENCES = "dev.viso.location";
    private static final String ASKED = "asked";
    private static final int REQUEST = 0x564c;

    /** The tokens of the requests waiting on the user. */
    private static final Set<Long> ASKING = new HashSet<>();

    private static boolean listening;
    private static Handler handler;

    private final LocationManager manager;
    private final long token;
    private final boolean once;
    private final AtomicBoolean done = new AtomicBoolean();
    private CancellationSignal cancel;

    private VisoLocation(LocationManager manager, long token, boolean once) {
        this.manager = manager;
        this.token = token;
        this.once = once;
    }

    // Permission.

    /** Where the permission stands: the system asks again after one refusal, then no more. */
    static int permission(Activity activity) {
        if (granted(activity)) {
            return GRANTED;
        }
        if (!preferences(activity).getBoolean(ASKED, false)
                || activity.shouldShowRequestPermissionRationale(COARSE)
                || activity.shouldShowRequestPermissionRationale(FINE)) {
            return PROMPT;
        }
        return REFUSED;
    }

    /** Asks the user if the permission is undecided, on the activity's thread. */
    static void request(Activity activity, long token) {
        activity.runOnUiThread(() -> {
            int state = permission(activity);
            if (state != PROMPT) {
                nativeState(token, OK, state);
                return;
            }
            try {
                listen();
            } catch (LinkageError notViso) {
                // An activity that is not the framework's tells no results.
                nativeState(token, UNSUPPORTED, 0);
                return;
            }
            preferences(activity).edit().putBoolean(ASKED, true).apply();
            boolean first;
            synchronized (ASKING) {
                first = ASKING.isEmpty();
                ASKING.add(token);
            }
            // One prompt answers every request made while it is up. Both
            // are asked: the user may grant the approximate one only.
            if (first) {
                activity.requestPermissions(new String[] {FINE, COARSE}, REQUEST);
            }
        });
    }

    private static void listen() {
        if (listening) {
            return;
        }
        VisoActivity.addResults(new VisoActivity.Results() {
            @Override
            public void onActivityResult(Activity activity, int request, int result,
                    Intent data) {
            }

            @Override
            public void onRequestPermissionsResult(Activity activity, int request,
                    String[] permissions, int[] grants) {
                if (request != REQUEST) {
                    return;
                }
                Long[] asked;
                synchronized (ASKING) {
                    asked = ASKING.toArray(new Long[0]);
                    ASKING.clear();
                }
                boolean granted = false;
                for (int grant : grants) {
                    granted |= grant == PackageManager.PERMISSION_GRANTED;
                }
                for (long token : asked) {
                    if (grants.length == 0) {
                        // Interrupted before the user answered.
                        nativeState(token, CANCELLED, 0);
                    } else {
                        nativeState(token, OK, granted ? GRANTED : REFUSED);
                    }
                }
            }
        });
        listening = true;
    }

    private static boolean granted(Context context) {
        return context.checkSelfPermission(FINE) == PackageManager.PERMISSION_GRANTED
                || context.checkSelfPermission(COARSE) == PackageManager.PERMISSION_GRANTED;
    }

    private static SharedPreferences preferences(Context context) {
        return context.getSharedPreferences(PREFERENCES, Context.MODE_PRIVATE);
    }

    // The service.

    /** Whether the location services are on. */
    static boolean enabled(Activity activity) {
        LocationManager manager = manager(activity);
        if (manager == null) {
            return false;
        }
        if (Build.VERSION.SDK_INT >= 28) {
            return manager.isLocationEnabled();
        }
        return !manager.getProviders(true).isEmpty();
    }

    /** Why a fix cannot be taken now, or OK. */
    private static int readable(Activity activity, LocationManager manager) {
        if (manager == null) {
            return UNSUPPORTED;
        }
        if (!granted(activity)) {
            return DENIED;
        }
        if (!enabled(activity)) {
            return DISABLED;
        }
        return OK;
    }

    /** One fresh fix, or why there is none, within {@code timeout} milliseconds. */
    static void current(Activity activity, long token, int accuracy, long timeout) {
        LocationManager manager = manager(activity);
        int status = readable(activity, manager);
        String provider = status == OK ? provider(manager, accuracy) : null;
        if (status == OK && provider == null) {
            status = DISABLED;
        }
        if (status != OK) {
            nativePosition(token, status, null, 0, false);
            return;
        }
        VisoLocation shot = new VisoLocation(manager, token, true);
        Handler thread = thread();
        thread.post(() -> {
            try {
                if (Build.VERSION.SDK_INT >= 30) {
                    shot.cancel = new CancellationSignal();
                    manager.getCurrentLocation(provider, shot.cancel, thread::post, location -> {
                        if (location != null) {
                            shot.onLocationChanged(location);
                        } else {
                            shot.finish(FAILED, null);
                        }
                    });
                } else {
                    manager.requestLocationUpdates(provider, 0L, 0f, shot, thread.getLooper());
                }
            } catch (SecurityException refused) {
                shot.finish(DENIED, null);
            } catch (RuntimeException failed) {
                shot.finish(FAILED, null);
            }
        });
        thread.postDelayed(() -> shot.finish(TIMED_OUT, null), timeout);
    }

    /** The freshest fix the providers kept, into {@code out}; whether there was one. */
    static boolean last(Activity activity, double[] out, long[] time, boolean[] mocked) {
        LocationManager manager = manager(activity);
        if (manager == null || !granted(activity)) {
            return false;
        }
        Location best = null;
        try {
            for (String provider : manager.getProviders(true)) {
                Location location = manager.getLastKnownLocation(provider);
                if (location != null && (best == null || location.getTime() > best.getTime())) {
                    best = location;
                }
            }
        } catch (SecurityException refused) {
            return false;
        }
        if (best == null) {
            return false;
        }
        fill(best, out);
        time[0] = best.getTime();
        mocked[0] = mocked(best);
        return true;
    }

    /** Follows the device, each fix told under {@code token} until {@link #stop}. */
    static VisoLocation watch(Activity activity, long token, int accuracy, float distance) {
        LocationManager manager = manager(activity);
        VisoLocation watch = new VisoLocation(manager, token, false);
        int status = readable(activity, manager);
        if (status == DENIED || status == UNSUPPORTED) {
            nativePosition(token, status, null, 0, false);
            return watch;
        }
        if (status == DISABLED) {
            nativePosition(token, DISABLED, null, 0, false);
        }
        String provider = provider(manager, accuracy);
        if (provider == null) {
            // Every provider is off: follow the finest, which reports once on.
            provider = LocationManager.GPS_PROVIDER;
        }
        String chosen = provider;
        Handler thread = thread();
        thread.post(() -> {
            try {
                manager.requestLocationUpdates(chosen, accuracy == LOWEST ? 10_000L : 1_000L,
                        distance, watch, thread.getLooper());
            } catch (SecurityException refused) {
                watch.finish(DENIED, null);
            } catch (RuntimeException failed) {
                watch.finish(FAILED, null);
            }
        });
        return watch;
    }

    /** Stops a watch: nothing is told under its token after this returns. */
    void stop() {
        done.set(true);
        if (manager != null) {
            thread().post(() -> manager.removeUpdates(this));
        }
    }

    /** Opens the app's settings, or the location services'. */
    static boolean settings(Activity activity, boolean app) {
        Intent intent = app
                ? new Intent(Settings.ACTION_APPLICATION_DETAILS_SETTINGS,
                        Uri.fromParts("package", activity.getPackageName(), null))
                : new Intent(Settings.ACTION_LOCATION_SOURCE_SETTINGS);
        try {
            activity.startActivity(intent.addFlags(Intent.FLAG_ACTIVITY_NEW_TASK));
            return true;
        } catch (RuntimeException none) {
            return false;
        }
    }

    // LocationListener, on the class's thread.

    @Override
    public void onLocationChanged(Location location) {
        if (once) {
            finish(OK, location);
            return;
        }
        if (!done.get()) {
            tell(OK, location);
        }
    }

    @Override
    public void onLocationChanged(List<Location> locations) {
        for (Location location : locations) {
            onLocationChanged(location);
        }
    }

    @Override
    public void onProviderDisabled(String provider) {
        if (!once && !done.get()) {
            nativePosition(token, DISABLED, null, 0, false);
        }
    }

    @Override
    public void onProviderEnabled(String provider) {}

    @Override
    public void onStatusChanged(String provider, int status, Bundle extras) {}

    /** Answers a one-shot, or ends a watch, once. */
    private void finish(int status, Location location) {
        if (done.getAndSet(true)) {
            return;
        }
        if (cancel != null) {
            cancel.cancel();
        }
        manager.removeUpdates(this);
        tell(status, location);
    }

    private void tell(int status, Location location) {
        if (location == null) {
            nativePosition(token, status, null, 0, false);
            return;
        }
        double[] fields = new double[FIELDS];
        fill(location, fields);
        nativePosition(token, status, fields, location.getTime(), mocked(location));
    }

    // Helpers.

    /** The class's thread, which takes the fixes. */
    private static synchronized Handler thread() {
        if (handler == null) {
            HandlerThread thread = new HandlerThread("viso-geolocator");
            thread.start();
            handler = new Handler(thread.getLooper());
        }
        return handler;
    }

    private static LocationManager manager(Context context) {
        return context.getSystemService(LocationManager.class);
    }

    /** The enabled provider nearest {@code accuracy}, or null. */
    private static String provider(LocationManager manager, int accuracy) {
        List<String> enabled = manager.getProviders(true);
        String[] order;
        if (accuracy >= HIGH) {
            order = new String[] {LocationManager.GPS_PROVIDER, "fused",
                    LocationManager.NETWORK_PROVIDER};
        } else if (accuracy >= LOW) {
            order = new String[] {"fused", LocationManager.NETWORK_PROVIDER,
                    LocationManager.GPS_PROVIDER};
        } else {
            order = new String[] {LocationManager.NETWORK_PROVIDER, "fused",
                    LocationManager.GPS_PROVIDER, LocationManager.PASSIVE_PROVIDER};
        }
        for (String provider : order) {
            if (enabled.contains(provider)) {
                return provider;
            }
        }
        return null;
    }

    /** latitude, longitude, accuracy, altitude, its accuracy, bearing, its accuracy, speed, its accuracy. */
    private static void fill(Location location, double[] out) {
        out[0] = location.getLatitude();
        out[1] = location.getLongitude();
        out[2] = location.hasAccuracy() ? location.getAccuracy() : Double.NaN;
        out[3] = location.hasAltitude() ? location.getAltitude() : Double.NaN;
        out[4] = location.hasVerticalAccuracy() ? location.getVerticalAccuracyMeters() : Double.NaN;
        out[5] = location.hasBearing() ? location.getBearing() : Double.NaN;
        out[6] = location.hasBearingAccuracy() ? location.getBearingAccuracyDegrees() : Double.NaN;
        out[7] = location.hasSpeed() ? location.getSpeed() : Double.NaN;
        out[8] = location.hasSpeedAccuracy()
                ? location.getSpeedAccuracyMetersPerSecond() : Double.NaN;
    }

    @SuppressWarnings("deprecation")
    private static boolean mocked(Location location) {
        return Build.VERSION.SDK_INT >= 31 ? location.isMock() : location.isFromMockProvider();
    }

    /** Answers the request made with {@code token}. */
    static native void nativeState(long token, int status, int state);

    /** A fix, or why there is none, for the call made with {@code token}. */
    static native void nativePosition(long token, int status, double[] fields, long time,
            boolean mocked);
}
