package dev.viso.notification;

import android.app.Activity;
import android.app.Notification;
import android.app.NotificationChannel;
import android.app.NotificationManager;
import android.app.PendingIntent;
import android.content.Context;
import android.content.Intent;
import android.content.SharedPreferences;
import android.content.pm.PackageManager;
import android.os.Build;

import java.util.HashSet;
import java.util.Set;

import dev.viso.VisoActivity;

/**
 * The Android side of {@code viso-local-notification}: posts and cancels
 * notifications through {@code NotificationManager} on one channel of the
 * app's, and owns the {@code POST_NOTIFICATIONS} runtime permission, which
 * API 33 and later ask the user for. A request is answered through
 * {@link #nativeState}, carrying the token it was made with.
 */
public final class VisoNotification {
    // The outcome of a call, as the native side reads it.
    static final int OK = 0;
    static final int CANCELLED = 1;
    static final int DENIED = 2;
    static final int FAILED = 3;
    static final int UNSUPPORTED = 4;

    // Permission states.
    static final int GRANTED = 0;
    static final int REFUSED = 1;
    static final int PROMPT = 2;

    private static final String PERMISSION = "android.permission.POST_NOTIFICATIONS";
    private static final String CHANNEL = "viso";
    private static final String PREFERENCES = "dev.viso.notification";
    private static final String ASKED = "asked";
    private static final int REQUEST = 0x564e;

    /** The tokens of the requests waiting on the user. */
    private static final Set<Long> ASKING = new HashSet<>();

    private static boolean listening;

    private VisoNotification() {
    }

    /** Shows a notification, replacing the one shown with its id. */
    static int notify(Activity activity, String id, String title, String body) {
        Context context = activity.getApplicationContext();
        NotificationManager manager = context.getSystemService(NotificationManager.class);
        if (manager == null) {
            return UNSUPPORTED;
        }
        if (!manager.areNotificationsEnabled()) {
            return DENIED;
        }
        // Creating an existing channel again leaves the user's settings of it.
        manager.createNotificationChannel(new NotificationChannel(
                CHANNEL, "Notifications", NotificationManager.IMPORTANCE_DEFAULT));
        Intent open = new Intent(context, activity.getClass())
                .setFlags(Intent.FLAG_ACTIVITY_NEW_TASK | Intent.FLAG_ACTIVITY_SINGLE_TOP);
        PendingIntent tap = PendingIntent.getActivity(context, 0, open,
                PendingIntent.FLAG_IMMUTABLE | PendingIntent.FLAG_UPDATE_CURRENT);
        int icon = context.getApplicationInfo().icon;
        Notification notification = new Notification.Builder(context, CHANNEL)
                .setSmallIcon(icon != 0 ? icon : android.R.drawable.ic_dialog_info)
                .setContentTitle(title)
                .setContentText(body)
                .setContentIntent(tap)
                .setAutoCancel(true)
                .build();
        try {
            manager.notify(id, 0, notification);
        } catch (SecurityException refused) {
            return DENIED;
        }
        return OK;
    }

    /** Takes the notification shown with {@code id} away. */
    static void withdraw(Activity activity, String id) {
        NotificationManager manager =
                activity.getApplicationContext().getSystemService(NotificationManager.class);
        if (manager != null) {
            manager.cancel(id, 0);
        }
    }

    /** Where the permission stands. */
    static int permission(Activity activity) {
        if (Build.VERSION.SDK_INT < 33) {
            NotificationManager manager = activity.getSystemService(NotificationManager.class);
            return manager != null && manager.areNotificationsEnabled() ? GRANTED : REFUSED;
        }
        if (activity.checkSelfPermission(PERMISSION) == PackageManager.PERMISSION_GRANTED) {
            return GRANTED;
        }
        // The system asks again after one refusal, then no more.
        if (!preferences(activity).getBoolean(ASKED, false)
                || activity.shouldShowRequestPermissionRationale(PERMISSION)) {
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
            // One prompt answers every request made while it is up.
            if (first) {
                activity.requestPermissions(new String[] {PERMISSION}, REQUEST);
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
                for (long token : asked) {
                    if (grants.length == 0) {
                        // Interrupted before the user answered.
                        nativeState(token, CANCELLED, 0);
                    } else {
                        boolean granted = grants[0] == PackageManager.PERMISSION_GRANTED;
                        nativeState(token, OK, granted ? GRANTED : REFUSED);
                    }
                }
            }
        });
        listening = true;
    }

    private static SharedPreferences preferences(Context context) {
        return context.getSharedPreferences(PREFERENCES, Context.MODE_PRIVATE);
    }

    /** Answers the request made with {@code token}. */
    static native void nativeState(long token, int status, int state);
}
