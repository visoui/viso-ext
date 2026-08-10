package dev.viso.brightness;

import android.app.Activity;
import android.app.Application;
import android.content.ContentResolver;
import android.content.res.Resources;
import android.database.ContentObserver;
import android.net.Uri;
import android.os.Bundle;
import android.os.Handler;
import android.os.Looper;
import android.provider.Settings;
import android.view.Window;
import android.view.WindowManager;

/**
 * The screen's brightness for the Rust half: the system's level in the
 * settings, the app's own on its windows, and the screen kept on.
 *
 * The app's level and keeping the screen on are kept here and laid on every
 * activity the app brings up, from the main thread.
 */
public final class VisoBrightness {
    static final int OK = 0;
    static final int DENIED = 2;
    static final int UNSUPPORTED = 4;

    /** The app's level, or negative for none. */
    private static volatile float application = -1f;

    private static volatile boolean awake;

    /** Whether the lifecycle callbacks that lay both on new activities are in. */
    private static boolean hooked;

    /** The dimmest a window is set: zero turns some panels' backlight off. */
    private static final float DIMMEST = 1f / 255f;

    private final ContentResolver resolver;
    private final ContentObserver observer;

    private VisoBrightness(ContentResolver resolver, ContentObserver observer) {
        this.resolver = resolver;
        this.observer = observer;
    }

    private static native void nativeLevel(long token, float level);

    /** The system's level, from 0 to 1, or negative where it cannot be read. */
    public static float system(Activity activity) {
        return level(activity.getContentResolver());
    }

    /** The system's level as {@code resolver} reads it, as {@link #system} answers. */
    private static float level(ContentResolver resolver) {
        try {
            int value = Settings.System.getInt(resolver, Settings.System.SCREEN_BRIGHTNESS);
            return clamp(value / (float) maximum());
        } catch (Settings.SettingNotFoundException e) {
            return -1f;
        }
    }

    /** Sets the system's level; {@code DENIED} without WRITE_SETTINGS. */
    public static int setSystem(Activity activity, float level) {
        if (!Settings.System.canWrite(activity)) {
            return DENIED;
        }
        try {
            int value = Math.round(clamp(level) * maximum());
            boolean put = Settings.System.putInt(activity.getContentResolver(),
                    Settings.System.SCREEN_BRIGHTNESS, value);
            return put ? OK : UNSUPPORTED;
        } catch (SecurityException e) {
            return DENIED;
        }
    }

    /** The level the app shows at: its own, else the system's. */
    public static float application(Activity activity) {
        float level = application;
        return level >= 0f ? level : system(activity);
    }

    /** Shows the app at {@code level}, or at the system's when negative. */
    public static void setApplication(Activity activity, float level) {
        application = level < 0f ? -1f : clamp(level);
        update(activity);
    }

    public static void keepAwake(Activity activity, boolean on) {
        awake = on;
        update(activity);
    }

    /**
     * A watch of the system's level, which tells {@code token} its level now and each change.
     * It reads through the application's resolver, so it keeps no activity alive.
     */
    public static VisoBrightness watch(Activity activity, final long token) {
        final ContentResolver resolver = activity.getApplicationContext().getContentResolver();
        ContentObserver observer = new ContentObserver(new Handler(Looper.getMainLooper())) {
            @Override
            public void onChange(boolean self) {
                float level = level(resolver);
                if (level >= 0f) {
                    nativeLevel(token, level);
                }
            }
        };
        Uri uri = Settings.System.getUriFor(Settings.System.SCREEN_BRIGHTNESS);
        resolver.registerContentObserver(uri, false, observer);
        float level = level(resolver);
        if (level >= 0f) {
            nativeLevel(token, level);
        }
        return new VisoBrightness(resolver, observer);
    }

    public void stop() {
        resolver.unregisterContentObserver(observer);
    }

    /** The device's top setting: 255 on most, more on some. */
    private static int maximum() {
        Resources resources = Resources.getSystem();
        int id = resources.getIdentifier("config_screenBrightnessSettingMaximum", "integer",
                "android");
        if (id != 0) {
            try {
                int maximum = resources.getInteger(id);
                if (maximum > 0) {
                    return maximum;
                }
            } catch (Resources.NotFoundException e) {
                // The default below.
            }
        }
        return 255;
    }

    private static float clamp(float level) {
        return Math.max(0f, Math.min(1f, level));
    }

    /** Lays the app's level and keeping awake on {@code activity}, and on every later one. */
    private static void update(final Activity activity) {
        activity.runOnUiThread(new Runnable() {
            @Override
            public void run() {
                hook(activity.getApplication());
                lay(activity);
            }
        });
    }

    private static void hook(Application app) {
        if (hooked || app == null) {
            return;
        }
        hooked = true;
        app.registerActivityLifecycleCallbacks(new Application.ActivityLifecycleCallbacks() {
            @Override
            public void onActivityCreated(Activity activity, Bundle state) {}

            @Override
            public void onActivityStarted(Activity activity) {}

            @Override
            public void onActivityResumed(Activity activity) {
                lay(activity);
            }

            @Override
            public void onActivityPaused(Activity activity) {}

            @Override
            public void onActivityStopped(Activity activity) {}

            @Override
            public void onActivitySaveInstanceState(Activity activity, Bundle state) {}

            @Override
            public void onActivityDestroyed(Activity activity) {}
        });
    }

    /** On the main thread. */
    private static void lay(Activity activity) {
        Window window = activity.getWindow();
        if (window == null) {
            return;
        }
        WindowManager.LayoutParams params = window.getAttributes();
        float level = application;
        params.screenBrightness = level >= 0f
                ? Math.max(level, DIMMEST)
                : WindowManager.LayoutParams.BRIGHTNESS_OVERRIDE_NONE;
        window.setAttributes(params);
        if (awake) {
            window.addFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON);
        } else {
            window.clearFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON);
        }
    }
}
