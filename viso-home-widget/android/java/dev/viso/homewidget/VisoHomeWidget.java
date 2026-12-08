package dev.viso.homewidget;

import android.app.Notification;
import android.app.NotificationChannel;
import android.app.NotificationManager;
import android.app.PendingIntent;
import android.appwidget.AppWidgetManager;
import android.appwidget.AppWidgetProviderInfo;
import android.content.ComponentName;
import android.content.Context;
import android.content.Intent;
import android.content.SharedPreferences;
import android.net.Uri;
import android.os.Build;
import android.service.notification.StatusBarNotification;
import android.util.Base64;

import org.json.JSONArray;
import org.json.JSONException;
import org.json.JSONObject;

import java.io.File;
import java.io.FileOutputStream;
import java.io.IOException;
import java.util.ArrayList;
import java.util.List;
import java.util.UUID;

/**
 * viso-home-widget's Java half: what the app's widgets show, kept in the app's preferences and
 * files, and its Live Activities, as ongoing notifications. Rust calls {@link #call} with an
 * operation and its JSON; the answer goes back through {@link #nativeAnswer}, a kind and its
 * JSON.
 */
public final class VisoHomeWidget {
    static final int OK = 0;
    static final int UNSUPPORTED = 1;
    static final int DENIED = 2;
    static final int FAILED = 3;

    /** The preferences each kind's entries are kept in, under the kind. */
    static final String PREFERENCES = "dev.viso.homewidget";
    /** The kind of the crate's widget. */
    static final String TEMPLATE = "viso";
    /** Where the entries' pictures are kept, under the app's files. */
    static final String PICTURES = "viso-home-widget";

    private static final String ACTIVITIES = "dev.viso.homewidget.activities";
    private static final String CHANNEL = "dev.viso.homewidget.activity";
    private static final String TAG = "dev.viso.homewidget.activity";
    private static final String EXTRA_ID = "dev.viso.homewidget.id";
    /** How long an ended activity's notification stays by default, in ms: four hours. */
    private static final long LINGER = 4L * 60 * 60 * 1000;

    private VisoHomeWidget() {}

    static native void nativeAnswer(long request, int kind, String text);

    private static final class Refused extends Exception {
        private static final long serialVersionUID = 1L;
        final int kind;

        Refused(int kind, String why) {
            super(why);
            this.kind = kind;
        }
    }

    /** Does {@code op} with {@code json} on a thread of its own, answering the request. */
    public static void call(Context context, long request, String op, String json) {
        Context app = context.getApplicationContext();
        new Thread(() -> {
            try {
                nativeAnswer(request, OK, run(app, op, new JSONObject(json)));
            } catch (Refused refused) {
                nativeAnswer(request, refused.kind, String.valueOf(refused.getMessage()));
            } catch (Exception failed) {
                nativeAnswer(request, FAILED, String.valueOf(failed));
            }
        }, "viso-home-widget").start();
    }

    private static String run(Context app, String op, JSONObject args) throws Exception {
        switch (op) {
            case "set":
                set(app, args.getString("kind"), args.getJSONArray("entries"));
                reload(app);
                return "null";
            case "reload":
                reload(app);
                return "null";
            case "placed":
                return placed(app).toString();
            case "pin":
                return String.valueOf(pin(app));
            case "start":
                return JSONObject.quote(start(app, args.getString("name"),
                        args.getJSONObject("state")));
            case "update":
                update(app, args.getString("id"), args.getJSONObject("state"));
                return "null";
            case "end":
                end(app, args.getString("id"), args.optJSONObject("state"),
                        args.optString("dismissal", "default"), args.optLong("at", 0));
                return "null";
            case "running":
                return running(app).toString();
            default:
                throw new Refused(FAILED, "no operation `" + op + "`");
        }
    }

    // Widgets.

    /** Keeps {@code entries} as what the widgets of {@code kind} show, their pictures as files. */
    private static synchronized void set(Context app, String kind, JSONArray entries)
            throws JSONException, IOException {
        File dir = new File(app.getFilesDir(), PICTURES);
        if (!dir.isDirectory() && !dir.mkdirs()) {
            throw new IOException("cannot make " + dir);
        }
        String prefix = kind + "-";
        File[] old = dir.listFiles();
        if (old != null) {
            for (File file : old) {
                if (file.getName().startsWith(prefix)) {
                    file.delete();
                }
            }
        }
        String stamp = UUID.randomUUID().toString();
        JSONArray kept = new JSONArray();
        for (int i = 0; i < entries.length(); i++) {
            JSONObject entry = new JSONObject(entries.getJSONObject(i).toString());
            String image = entry.optString("image", null);
            if (image != null) {
                String name = prefix + stamp + "-" + i + ".png";
                try (FileOutputStream out = new FileOutputStream(new File(dir, name))) {
                    out.write(Base64.decode(image, Base64.DEFAULT));
                }
                entry.put("image", name);
            }
            kept.put(entry);
        }
        app.getSharedPreferences(PREFERENCES, Context.MODE_PRIVATE)
                .edit().putString(kind, kept.toString()).commit();
    }

    /** The entries kept for {@code kind}, in instant order. */
    static JSONArray entries(Context app, String kind) {
        String text = app.getSharedPreferences(PREFERENCES, Context.MODE_PRIVATE)
                .getString(kind, "[]");
        try {
            return new JSONArray(text);
        } catch (JSONException corrupt) {
            return new JSONArray();
        }
    }

    /** Has each of the app's widget providers draw its widgets again. */
    private static void reload(Context app) {
        AppWidgetManager manager = AppWidgetManager.getInstance(app);
        if (manager == null) {
            return;
        }
        for (AppWidgetProviderInfo info : providers(app, manager)) {
            int[] ids = manager.getAppWidgetIds(info.provider);
            if (ids.length == 0) {
                continue;
            }
            Intent update = new Intent(AppWidgetManager.ACTION_APPWIDGET_UPDATE)
                    .setComponent(info.provider)
                    .putExtra(AppWidgetManager.EXTRA_APPWIDGET_IDS, ids);
            app.sendBroadcast(update);
        }
    }

    private static List<AppWidgetProviderInfo> providers(Context app, AppWidgetManager manager) {
        List<AppWidgetProviderInfo> found = manager.getInstalledProvidersForPackage(
                app.getPackageName(), null);
        return found == null ? new ArrayList<>() : found;
    }

    /** The kind of each placed widget: the crate's is {@code viso}, another its class's name. */
    private static JSONArray placed(Context app) {
        JSONArray kinds = new JSONArray();
        AppWidgetManager manager = AppWidgetManager.getInstance(app);
        if (manager == null) {
            return kinds;
        }
        ComponentName template = new ComponentName(app, VisoWidgetProvider.class);
        for (AppWidgetProviderInfo info : providers(app, manager)) {
            String kind = info.provider.equals(template) ? TEMPLATE : info.provider.getClassName();
            for (int ignored : manager.getAppWidgetIds(info.provider)) {
                kinds.put(kind);
            }
        }
        return kinds;
    }

    private static boolean pin(Context app) throws Refused {
        AppWidgetManager manager = AppWidgetManager.getInstance(app);
        if (manager == null || !manager.isRequestPinAppWidgetSupported()) {
            return false;
        }
        ComponentName template = new ComponentName(app, VisoWidgetProvider.class);
        if (manager.getInstalledProvidersForPackage(app.getPackageName(), null).stream()
                .noneMatch(info -> info.provider.equals(template))) {
            throw new Refused(UNSUPPORTED, "the app offers no widget of the crate's");
        }
        return manager.requestPinAppWidget(template, null, null);
    }

    /** What opens the app with {@code link}, or opens it, when tapped. */
    static PendingIntent opening(Context app, String link, int code) {
        Intent open = app.getPackageManager().getLaunchIntentForPackage(app.getPackageName());
        if (open == null) {
            return null;
        }
        open.addFlags(Intent.FLAG_ACTIVITY_NEW_TASK);
        if (link != null && !link.isEmpty()) {
            open.setAction(Intent.ACTION_VIEW).setData(Uri.parse(link));
            open.removeCategory(Intent.CATEGORY_LAUNCHER);
        }
        return PendingIntent.getActivity(app, code, open,
                PendingIntent.FLAG_IMMUTABLE | PendingIntent.FLAG_UPDATE_CURRENT);
    }

    /** {@code #RRGGBBAA} as an ARGB int; {@code fallback} when absent or unreadable. */
    static int color(String hex, int fallback) {
        if (hex == null || !hex.startsWith("#") || (hex.length() != 9 && hex.length() != 7)) {
            return fallback;
        }
        try {
            long value = Long.parseLong(hex.substring(1), 16);
            if (hex.length() == 7) {
                return (int) (0xFF000000L | value);
            }
            return (int) (((value & 0xFF) << 24) | (value >> 8));
        } catch (NumberFormatException unreadable) {
            return fallback;
        }
    }

    // Live Activities.

    private static NotificationManager notifications(Context app) throws Refused {
        NotificationManager manager = app.getSystemService(NotificationManager.class);
        if (manager == null) {
            throw new Refused(UNSUPPORTED, "");
        }
        if (!manager.areNotificationsEnabled()) {
            throw new Refused(DENIED, "");
        }
        if (manager.getNotificationChannel(CHANNEL) == null) {
            NotificationChannel channel = new NotificationChannel(CHANNEL, "Live activities",
                    NotificationManager.IMPORTANCE_DEFAULT);
            channel.setSound(null, null);
            manager.createNotificationChannel(channel);
        }
        return manager;
    }

    private static SharedPreferences activities(Context app) {
        return app.getSharedPreferences(ACTIVITIES, Context.MODE_PRIVATE);
    }

    private static String start(Context app, String name, JSONObject state) throws Exception {
        NotificationManager manager = notifications(app);
        String id = UUID.randomUUID().toString();
        activities(app).edit().putString(id, new JSONObject()
                .put("name", name).put("state", state).toString()).commit();
        manager.notify(TAG, id.hashCode(), notification(app, id, name, state, true, 0));
        return id;
    }

    private static JSONObject kept(Context app, String id) throws Refused, JSONException {
        String text = activities(app).getString(id, null);
        if (text == null) {
            throw new Refused(FAILED, "no running activity `" + id + "`");
        }
        return new JSONObject(text);
    }

    private static void update(Context app, String id, JSONObject state) throws Exception {
        NotificationManager manager = notifications(app);
        JSONObject activity = kept(app, id);
        activities(app).edit().putString(id, activity.put("state", state).toString()).commit();
        manager.notify(TAG, id.hashCode(),
                notification(app, id, activity.getString("name"), state, true, 0));
    }

    private static void end(Context app, String id, JSONObject last, String dismissal, long at)
            throws Exception {
        NotificationManager manager = app.getSystemService(NotificationManager.class);
        JSONObject activity = kept(app, id);
        activities(app).edit().remove(id).commit();
        if (manager == null) {
            return;
        }
        long linger = "at".equals(dismissal) ? at - System.currentTimeMillis() : LINGER;
        if ("immediately".equals(dismissal) || linger <= 0) {
            manager.cancel(TAG, id.hashCode());
            return;
        }
        JSONObject state = last != null ? last : activity.getJSONObject("state");
        manager.notify(TAG, id.hashCode(),
                notification(app, id, activity.getString("name"), state, false, linger));
    }

    private static JSONArray running(Context app) {
        JSONArray ids = new JSONArray();
        NotificationManager manager = app.getSystemService(NotificationManager.class);
        if (manager == null) {
            return ids;
        }
        SharedPreferences kept = activities(app);
        List<String> shown = new ArrayList<>();
        for (StatusBarNotification posted : manager.getActiveNotifications()) {
            String id = posted.getNotification().extras.getString(EXTRA_ID);
            if (TAG.equals(posted.getTag()) && id != null && kept.contains(id)) {
                shown.add(id);
                ids.put(id);
            }
        }
        // An activity whose notification the user swiped away is over.
        SharedPreferences.Editor gone = kept.edit();
        for (String id : kept.getAll().keySet()) {
            if (!shown.contains(id)) {
                gone.remove(id);
            }
        }
        gone.apply();
        return ids;
    }

    /**
     * The notification of the activity {@code id}: its title and value, its line, its bar or a
     * clock counting down to its end; ongoing while it runs, asking Android 16 to promote it,
     * and once ended gone after {@code linger} ms.
     */
    private static Notification notification(Context app, String id, String name,
            JSONObject state, boolean ongoing, long linger) {
        int icon = app.getApplicationInfo().icon;
        String title = state.optString("title", name);
        String value = state.optString("value", null);
        String subtitle = state.optString("subtitle", null);
        Notification.Builder builder = new Notification.Builder(app, CHANNEL)
                .setSmallIcon(icon != 0 ? icon : android.R.drawable.ic_dialog_info)
                .setSubText(name)
                .setContentTitle(value == null ? title : title + " · " + value)
                .setOngoing(ongoing)
                .setOnlyAlertOnce(true)
                .setAutoCancel(!ongoing)
                .setCategory(Notification.CATEGORY_PROGRESS)
                .setShowWhen(false);
        if (subtitle != null) {
            builder.setContentText(subtitle);
        }
        if (state.has("progress")) {
            double progress = Math.max(0, Math.min(1, state.optDouble("progress", 0)));
            builder.setProgress(1000, (int) Math.round(progress * 1000), false);
        }
        long ends = state.optLong("ends", 0);
        if (ends > 0 && ongoing) {
            builder.setWhen(ends).setShowWhen(true).setUsesChronometer(true)
                    .setChronometerCountDown(true);
        }
        int tint = color(state.optString("tint", null), 0);
        if (tint != 0) {
            builder.setColor(tint);
        }
        PendingIntent open = opening(app, state.optString("link", null), id.hashCode());
        if (open != null) {
            builder.setContentIntent(open);
        }
        if (!ongoing && linger > 0) {
            builder.setTimeoutAfter(linger);
        }
        if (ongoing && Build.VERSION.SDK_INT >= 36) {
            // `Notification.EXTRA_REQUEST_PROMOTED_ONGOING`, which the API 36 SDK does not
            // name yet.
            builder.getExtras().putBoolean("android.requestPromotedOngoing", true);
            if (value != null) {
                builder.setShortCriticalText(value);
            }
        }
        builder.getExtras().putString(EXTRA_ID, id);
        return builder.build();
    }
}
