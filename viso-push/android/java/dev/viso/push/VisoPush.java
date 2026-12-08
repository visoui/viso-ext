package dev.viso.push;

import android.app.Activity;
import android.app.ActivityManager;
import android.app.Application;
import android.app.Notification;
import android.app.NotificationChannel;
import android.app.NotificationManager;
import android.app.PendingIntent;
import android.content.ComponentName;
import android.content.Context;
import android.content.Intent;
import android.content.ServiceConnection;
import android.content.SharedPreferences;
import android.content.pm.PackageInfo;
import android.content.pm.PackageManager;
import android.content.pm.Signature;
import android.graphics.Bitmap;
import android.graphics.BitmapFactory;
import android.graphics.drawable.Icon;
import android.net.Uri;
import android.os.Build;
import android.os.Bundle;
import android.os.Handler;
import android.os.HandlerThread;
import android.os.IBinder;
import android.os.Message;
import android.os.Messenger;
import android.os.Parcel;
import android.os.RemoteException;
import android.util.Base64;

import org.json.JSONArray;
import org.json.JSONException;
import org.json.JSONObject;

import java.io.ByteArrayOutputStream;
import java.io.IOException;
import java.io.InputStream;
import java.io.OutputStream;
import java.net.HttpURLConnection;
import java.net.URL;
import java.nio.ByteBuffer;
import java.nio.charset.StandardCharsets;
import java.security.MessageDigest;
import java.security.NoSuchAlgorithmException;
import java.util.UUID;
import java.util.concurrent.LinkedBlockingQueue;
import java.util.concurrent.TimeUnit;
import java.util.concurrent.atomic.AtomicInteger;

/**
 * The Android side of {@code viso-push}: FCM without Firebase's SDK. A registration gets an
 * installation from Firebase Installations, then a token from Google Play services over its
 * messenger; messages come to {@link VisoPushReceiver}, which hands them to the app while it
 * listens and is in the foreground, and otherwise shows their notification or keeps them. A
 * message carrying a call goes to {@code viso-call} instead, where the app links it.
 */
public final class VisoPush {
    // The kinds of answer the native side reads.
    static final int OK = 0;
    static final int UNSUPPORTED = 1;
    static final int FAILED = 2;

    /** The extra a notification's tap intent carries its message in. */
    static final String OPENED = "dev.viso.push.message";

    private static final String GMS = "com.google.android.gms";
    private static final String REGISTER = "com.google.android.c2dm.intent.REGISTER";
    private static final String FIS = "https://firebaseinstallations.googleapis.com/v1/projects/";
    private static final String SDK = "a:17.2.0";
    private static final String CLIENT = "fcm-24.1.0";
    private static final String PREFERENCES = "dev.viso.push";
    private static final String CHANNEL = "dev.viso.push";
    /** The most data-only messages kept for an app that is closed. */
    private static final int KEPT = 32;
    /** The longest side, in pixels, of a notification's picture. */
    private static final int PICTURE_SIDE = 1024;
    /** The most bytes of a notification's picture fetched. */
    private static final int PICTURE_BYTES = 5 * 1024 * 1024;
    /**
     * How long, in seconds, a notification's picture may take: under the ten a broadcast
     * receiver has.
     */
    private static final int PICTURE_TIME = 8;
    /** How long Google Play services and the network may take, in seconds. */
    private static final int PATIENCE = 30;

    private static volatile boolean listening;
    private static boolean watching;
    private static final AtomicInteger requests = new AtomicInteger();
    private static Handler replies;

    private VisoPush() {}

    /** Thrown with the answer a registration fails with. */
    private static final class Failure extends Exception {
        final int kind;

        Failure(int kind, String message) {
            super(message);
            this.kind = kind;
        }
    }

    // ---- Registration ----

    /** Registers on a thread of its own; answers through {@link #nativeToken}. */
    static void register(Context context, long request, String project, String appId,
            String apiKey, String sender) {
        final Context app = context.getApplicationContext();
        new Thread(() -> {
            try {
                String token = token(app, project, appId, apiKey, sender, false);
                nativeToken(request, OK, token);
            } catch (Failure failure) {
                nativeToken(request, failure.kind, failure.getMessage());
            } catch (RuntimeException unexpected) {
                nativeToken(request, FAILED, String.valueOf(unexpected));
            }
        }, "viso-push").start();
    }

    /** Withdraws the token, on a thread of its own; answers through {@link #nativeToken}. */
    static void unregister(Context context, long request, String project, String appId,
            String apiKey, String sender) {
        final Context app = context.getApplicationContext();
        new Thread(() -> {
            try {
                token(app, project, appId, apiKey, sender, true);
                nativeToken(request, OK, "");
            } catch (Failure failure) {
                nativeToken(request, failure.kind, failure.getMessage());
            } catch (RuntimeException unexpected) {
                nativeToken(request, FAILED, String.valueOf(unexpected));
            }
        }, "viso-push").start();
    }

    /** Asks Google Play services for the token of the installation, or to delete it. */
    private static String token(Context app, String project, String appId, String apiKey,
            String sender, boolean delete) throws Failure {
        int gms = gmsVersion(app);
        String[] installation = installation(app, project, appId, apiKey);
        Bundle data = new Bundle();
        data.putString("scope", "*");
        data.putString("sender", sender);
        data.putString("subtype", sender);
        data.putString("gmp_app_id", appId);
        data.putString("gmsv", Integer.toString(gms));
        data.putString("osv", Integer.toString(Build.VERSION.SDK_INT));
        try {
            PackageInfo own = app.getPackageManager().getPackageInfo(app.getPackageName(), 0);
            data.putString("app_ver", Long.toString(own.getLongVersionCode()));
            data.putString("app_ver_name", own.versionName == null ? "" : own.versionName);
        } catch (PackageManager.NameNotFoundException | NoSuchMethodError ignored) {
            // Leave the app's version out.
        }
        data.putString("firebase-app-name-hash", base64(sha1("[DEFAULT]".getBytes(
                StandardCharsets.UTF_8))));
        data.putString("Goog-Firebase-Installations-Auth", installation[1]);
        data.putString("appid", installation[0]);
        data.putString("cliv", CLIENT);
        if (delete) {
            data.putString("delete", "1");
        }
        Bundle answer = rpc(app, data);
        String token = answer.getString("registration_id");
        if (token == null) {
            token = answer.getString("unregistered");
        }
        if (token != null) {
            return token;
        }
        String error = answer.getString("error");
        if ("RST".equals(error)) {
            // The installation was reset: start a new one next time.
            preferences(app).edit().clear().apply();
        }
        throw new Failure(FAILED, "Google Play services: "
                + (error == null ? "no token in " + answer.keySet() : error));
    }

    private static int gmsVersion(Context app) throws Failure {
        try {
            return app.getPackageManager().getPackageInfo(GMS, 0).versionCode;
        } catch (PackageManager.NameNotFoundException missing) {
            throw new Failure(UNSUPPORTED, "no Google Play services");
        }
    }

    /** One request to Google Play services' registration messenger, and its answer. */
    private static Bundle rpc(Context app, Bundle data) throws Failure {
        LinkedBlockingQueue<IBinder> bound = new LinkedBlockingQueue<>();
        LinkedBlockingQueue<Bundle> answered = new LinkedBlockingQueue<>();
        ServiceConnection connection = new ServiceConnection() {
            @Override
            public void onServiceConnected(ComponentName name, IBinder binder) {
                bound.offer(binder);
            }

            @Override
            public void onServiceDisconnected(ComponentName name) {}
        };
        Intent intent = new Intent(REGISTER).setPackage(GMS);
        boolean binding;
        try {
            binding = app.bindService(intent, connection, Context.BIND_AUTO_CREATE);
        } catch (SecurityException refused) {
            binding = false;
        }
        if (!binding) {
            throw new Failure(UNSUPPORTED, "Google Play services has no registration service");
        }
        try {
            IBinder binder = bound.poll(PATIENCE, TimeUnit.SECONDS);
            if (binder == null) {
                throw new Failure(FAILED, "Google Play services did not connect");
            }
            int id = requests.incrementAndGet();
            Message message = Message.obtain();
            message.what = 1;
            message.arg1 = id;
            message.replyTo = new Messenger(replies(id, answered));
            Bundle envelope = new Bundle();
            envelope.putBoolean("oneWay", false);
            envelope.putString("pkg", app.getPackageName());
            envelope.putBundle("data", data);
            message.setData(envelope);
            send(binder, message);
            Bundle answer = answered.poll(PATIENCE, TimeUnit.SECONDS);
            if (answer == null) {
                throw new Failure(FAILED, "Google Play services did not answer");
            }
            if (answer.getBoolean("unsupported", false)) {
                throw new Failure(UNSUPPORTED, "Google Play services does not support it");
            }
            Bundle result = answer.getBundle("data");
            return result == null ? new Bundle() : result;
        } catch (InterruptedException interrupted) {
            Thread.currentThread().interrupt();
            throw new Failure(FAILED, "interrupted");
        } catch (RemoteException gone) {
            throw new Failure(FAILED, "Google Play services: " + gone);
        } finally {
            app.unbindService(connection);
        }
    }

    /** Sends through the messenger Google Play services binds, of either kind it has. */
    private static void send(IBinder binder, Message message) throws RemoteException, Failure {
        String descriptor = binder.getInterfaceDescriptor();
        if ("android.os.IMessenger".equals(descriptor)) {
            new Messenger(binder).send(message);
        } else if ("com.google.android.gms.iid.IMessengerCompat".equals(descriptor)) {
            Parcel parcel = Parcel.obtain();
            try {
                parcel.writeInterfaceToken(descriptor);
                parcel.writeInt(1);
                message.writeToParcel(parcel, 0);
                binder.transact(1, parcel, null, IBinder.FLAG_ONEWAY);
            } finally {
                parcel.recycle();
            }
        } else {
            throw new Failure(FAILED, "Google Play services binds an unknown messenger: "
                    + descriptor);
        }
    }

    /** The handler answers come to, on a thread of the crate's; offers request id's. */
    private static synchronized Handler replies(int id, LinkedBlockingQueue<Bundle> answered) {
        if (replies == null) {
            HandlerThread thread = new HandlerThread("viso-push-replies");
            thread.start();
            replies = new Handler(thread.getLooper());
        }
        return new Handler(replies.getLooper()) {
            @Override
            public void handleMessage(Message message) {
                if (message.arg1 == id) {
                    answered.offer(message.getData());
                }
            }
        };
    }

    /**
     * The installation's id and auth token: kept, refreshed when near its expiry, or created.
     */
    private static synchronized String[] installation(Context app, String project,
            String appId, String apiKey) throws Failure {
        SharedPreferences preferences = preferences(app);
        String fid = preferences.getString("fid", null);
        String refresh = preferences.getString("refresh", null);
        String auth = preferences.getString("auth", null);
        long expiry = preferences.getLong("expiry", 0);
        long now = System.currentTimeMillis();
        if (fid != null && refresh != null && auth != null && now < expiry - 3_600_000L) {
            return new String[] {fid, auth};
        }
        try {
            if (fid != null && refresh != null) {
                JSONObject body = new JSONObject().put("installation",
                        new JSONObject().put("sdkVersion", SDK));
                try {
                    JSONObject token = post(app, FIS + project + "/installations/" + fid
                            + "/authTokens:generate", apiKey, "FIS_v2 " + refresh, body);
                    keepAuth(preferences.edit(), token, now).apply();
                    return new String[] {fid, token.getString("token")};
                } catch (Failure expired) {
                    // The installation is gone: make a new one.
                }
            }
            JSONObject body = new JSONObject()
                    .put("fid", newFid())
                    .put("appId", appId)
                    .put("authVersion", "FIS_v2")
                    .put("sdkVersion", SDK);
            JSONObject created = post(app, FIS + project + "/installations", apiKey, null, body);
            JSONObject token = created.getJSONObject("authToken");
            fid = created.getString("fid");
            keepAuth(preferences.edit()
                    .putString("fid", fid)
                    .putString("refresh", created.getString("refreshToken")), token, now)
                    .apply();
            return new String[] {fid, token.getString("token")};
        } catch (JSONException malformed) {
            throw new Failure(FAILED, "Firebase Installations answered " + malformed);
        }
    }

    private static SharedPreferences.Editor keepAuth(SharedPreferences.Editor editor,
            JSONObject token, long now) throws JSONException {
        String expires = token.optString("expiresIn", "3600s").replace("s", "");
        long seconds;
        try {
            seconds = (long) Double.parseDouble(expires);
        } catch (NumberFormatException odd) {
            seconds = 3600;
        }
        return editor.putString("auth", token.getString("token"))
                .putLong("expiry", now + seconds * 1000);
    }

    /** POSTs JSON to Firebase Installations, as the app; answers the JSON it returns. */
    private static JSONObject post(Context app, String address, String apiKey,
            String authorization, JSONObject body) throws Failure {
        HttpURLConnection connection = null;
        try {
            connection = (HttpURLConnection) new URL(address).openConnection();
            connection.setConnectTimeout(PATIENCE * 1000);
            connection.setReadTimeout(PATIENCE * 1000);
            connection.setRequestMethod("POST");
            connection.setDoOutput(true);
            connection.setRequestProperty("Content-Type", "application/json");
            connection.setRequestProperty("Accept", "application/json");
            connection.setRequestProperty("Cache-Control", "no-cache");
            connection.setRequestProperty("x-goog-api-key", apiKey);
            connection.setRequestProperty("X-Android-Package", app.getPackageName());
            String certificate = certificate(app);
            if (certificate != null) {
                connection.setRequestProperty("X-Android-Cert", certificate);
            }
            if (authorization != null) {
                connection.setRequestProperty("Authorization", authorization);
            }
            try (OutputStream out = connection.getOutputStream()) {
                out.write(body.toString().getBytes(StandardCharsets.UTF_8));
            }
            int status = connection.getResponseCode();
            InputStream in = status < 400 ? connection.getInputStream()
                    : connection.getErrorStream();
            String text = in == null ? "" : read(in);
            if (status >= 200 && status < 300) {
                return new JSONObject(text);
            }
            String reason = text;
            try {
                reason = new JSONObject(text).getJSONObject("error").getString("message");
            } catch (JSONException plain) {
                // Keep the text as it came.
            }
            throw new Failure(FAILED, "Firebase Installations (" + status + "): " + reason);
        } catch (IOException | JSONException offline) {
            throw new Failure(FAILED, "Firebase Installations: " + offline);
        } finally {
            if (connection != null) {
                connection.disconnect();
            }
        }
    }

    private static String read(InputStream in) throws IOException {
        try (InputStream stream = in) {
            ByteArrayOutputStream out = new ByteArrayOutputStream();
            byte[] buffer = new byte[4096];
            for (int n; (n = stream.read(buffer)) > 0; ) {
                out.write(buffer, 0, n);
            }
            return new String(out.toByteArray(), StandardCharsets.UTF_8);
        }
    }

    /** The SHA-1 of the app's signing certificate, in upper-case hex, which API keys check. */
    @SuppressWarnings("deprecation")
    private static String certificate(Context app) {
        try {
            PackageManager manager = app.getPackageManager();
            Signature[] signatures;
            if (Build.VERSION.SDK_INT >= 28) {
                PackageInfo info = manager.getPackageInfo(app.getPackageName(),
                        PackageManager.GET_SIGNING_CERTIFICATES);
                signatures = info.signingInfo == null ? null
                        : info.signingInfo.getApkContentsSigners();
            } else {
                signatures = manager.getPackageInfo(app.getPackageName(),
                        PackageManager.GET_SIGNATURES).signatures;
            }
            if (signatures == null || signatures.length == 0) {
                return null;
            }
            StringBuilder hex = new StringBuilder();
            for (byte b : sha1(signatures[0].toByteArray())) {
                hex.append(String.format("%02X", b));
            }
            return hex.toString();
        } catch (PackageManager.NameNotFoundException missing) {
            return null;
        }
    }

    private static byte[] sha1(byte[] data) {
        try {
            return MessageDigest.getInstance("SHA-1").digest(data);
        } catch (NoSuchAlgorithmException never) {
            throw new IllegalStateException(never);
        }
    }

    private static String base64(byte[] data) {
        return Base64.encodeToString(data, Base64.URL_SAFE | Base64.NO_WRAP | Base64.NO_PADDING);
    }

    /** A new installation id: 22 base64url characters of random bits, starting 0b0111. */
    private static String newFid() {
        UUID uuid = UUID.randomUUID();
        ByteBuffer buffer = ByteBuffer.wrap(new byte[17]);
        buffer.putLong(uuid.getMostSignificantBits());
        buffer.putLong(uuid.getLeastSignificantBits());
        byte[] bytes = buffer.array();
        bytes[16] = bytes[0];
        bytes[0] = (byte) ((bytes[0] & 0x0f) | 0x70);
        return base64(bytes).substring(0, 22);
    }

    private static SharedPreferences preferences(Context app) {
        return app.getSharedPreferences(PREFERENCES, Context.MODE_PRIVATE);
    }

    // ---- Messages ----

    /**
     * The app asks for its messages: hand over those kept, the one whose notification opened
     * the activity, and from now on those that come.
     */
    static void listen(Context context) {
        Context app = context.getApplicationContext();
        synchronized (VisoPush.class) {
            listening = true;
            if (!watching && app instanceof Application) {
                watching = true;
                ((Application) app).registerActivityLifecycleCallbacks(new Opened());
            }
        }
        SharedPreferences preferences = preferences(app);
        String kept = preferences.getString("kept", null);
        if (kept != null) {
            preferences.edit().remove("kept").apply();
            try {
                JSONArray messages = new JSONArray(kept);
                for (int i = 0; i < messages.length(); i++) {
                    deliver(fromJson(messages.getJSONObject(i)), false);
                }
            } catch (JSONException corrupt) {
                // Nothing to hand over.
            }
        }
        if (context instanceof Activity) {
            opened((Activity) context);
        }
    }

    /** Hands over the message the activity was opened from, once. */
    private static void opened(Activity activity) {
        Intent intent = activity.getIntent();
        Bundle message = intent == null ? null : intent.getBundleExtra(OPENED);
        if (message != null) {
            intent.removeExtra(OPENED);
            deliver(message, true);
        }
    }

    private static final class Opened implements Application.ActivityLifecycleCallbacks {
        @Override
        public void onActivityResumed(Activity activity) {
            opened(activity);
        }

        @Override
        public void onActivityCreated(Activity activity, Bundle state) {}

        @Override
        public void onActivityStarted(Activity activity) {}

        @Override
        public void onActivityPaused(Activity activity) {}

        @Override
        public void onActivityStopped(Activity activity) {}

        @Override
        public void onActivitySaveInstanceState(Activity activity, Bundle state) {}

        @Override
        public void onActivityDestroyed(Activity activity) {}
    }

    /** A message from FCM, from {@link VisoPushReceiver}. */
    static void received(Context app, Bundle extras, Runnable done) {
        Bundle message = message(extras);
        boolean notification = message.getString("title") != null
                || message.getString("body") != null;
        if (call(app, message.getBundle("data"))) {
            done.run();
        } else if (listening && foreground()) {
            deliver(message, false);
            done.run();
        } else if (notification) {
            show(app, message, done);
        } else {
            if (listening) {
                deliver(message, false);
            } else {
                keep(app, message);
            }
            done.run();
        }
    }

    /**
     * Hands a data message carrying a call ({@code viso_call}) to {@code viso-call}, where the
     * app links it, which rings the call itself; whether it took the message. Reached by name,
     * so this crate needs nothing of that one.
     */
    private static boolean call(Context app, Bundle data) {
        if (data == null || data.getString("viso_call") == null) {
            return false;
        }
        try {
            Object taken = Class.forName("dev.viso.call.VisoCall")
                    .getMethod("push", Context.class, Bundle.class)
                    .invoke(null, app, data);
            return Boolean.TRUE.equals(taken);
        } catch (ReflectiveOperationException | RuntimeException absent) {
            return false;
        }
    }

    private static boolean foreground() {
        ActivityManager.RunningAppProcessInfo info = new ActivityManager.RunningAppProcessInfo();
        ActivityManager.getMyMemoryState(info);
        return info.importance <= ActivityManager.RunningAppProcessInfo.IMPORTANCE_FOREGROUND;
    }

    /**
     * An FCM intent's extras as a message: the payload's data under "data", the notification's
     * title and body (and channel and tag) beside it.
     */
    private static Bundle message(Bundle extras) {
        Bundle data = new Bundle();
        for (String key : extras.keySet()) {
            Object value = extras.get(key);
            if (value == null || key.startsWith("google.") || key.startsWith("gcm.")
                    || key.equals("from") || key.equals("collapse_key")
                    || key.startsWith("androidx.")) {
                continue;
            }
            data.putString(key, String.valueOf(value));
        }
        Bundle message = new Bundle();
        message.putBundle("data", data);
        for (String field : new String[] {"title", "body", "android_channel_id", "tag", "image"}) {
            String value = extras.getString("gcm.n." + field);
            if (value == null) {
                value = extras.getString("gcm.notification." + field);
            }
            if (value != null && !value.isEmpty()) {
                message.putString(field, value);
            }
        }
        return message;
    }

    private static void deliver(Bundle message, boolean opened) {
        Bundle data = message.getBundle("data");
        int size = data == null ? 0 : data.size();
        String[] keys = new String[size];
        String[] values = new String[size];
        if (data != null) {
            int i = 0;
            for (String key : data.keySet()) {
                keys[i] = key;
                values[i] = String.valueOf(data.get(key));
                i++;
            }
        }
        nativeMessage(keys, values, message.getString("title"), message.getString("body"),
                opened);
    }

    /**
     * Shows the message's notification, with the picture it names, the notification's
     * {@code image} or the data's: fetched off the main thread, and {@code done} run once
     * it is shown.
     */
    private static void show(Context app, Bundle message, Runnable done) {
        Bundle data = message.getBundle("data");
        String image = message.getString("image");
        if (image == null && data != null) {
            image = data.getString("image");
        }
        if (image == null || image.isEmpty()) {
            show(app, message, (Bitmap) null);
            done.run();
            return;
        }
        String url = image;
        new Thread(() -> {
            try {
                show(app, message, picture(url));
            } finally {
                done.run();
            }
        }, "viso-push-image").start();
    }

    /**
     * The picture at {@code url}, an {@code https} one, at most {@link #PICTURE_SIDE} pixels a
     * side; none when it cannot be had in {@link #PICTURE_TIME} seconds or is no picture.
     */
    private static Bitmap picture(String url) {
        long deadline = System.nanoTime() + TimeUnit.SECONDS.toNanos(PICTURE_TIME);
        HttpURLConnection connection = null;
        try {
            URL at = new URL(url);
            if (!"https".equalsIgnoreCase(at.getProtocol())) {
                return null;
            }
            connection = (HttpURLConnection) at.openConnection();
            connection.setConnectTimeout(PICTURE_TIME * 1000 / 2);
            connection.setReadTimeout(PICTURE_TIME * 1000 / 2);
            if (connection.getResponseCode() / 100 != 2) {
                return null;
            }
            ByteArrayOutputStream bytes = new ByteArrayOutputStream();
            try (InputStream in = connection.getInputStream()) {
                byte[] chunk = new byte[16 * 1024];
                for (int read; (read = in.read(chunk)) != -1; ) {
                    bytes.write(chunk, 0, read);
                    if (bytes.size() > PICTURE_BYTES || System.nanoTime() > deadline) {
                        return null;
                    }
                }
            }
            byte[] encoded = bytes.toByteArray();
            BitmapFactory.Options bounds = new BitmapFactory.Options();
            bounds.inJustDecodeBounds = true;
            BitmapFactory.decodeByteArray(encoded, 0, encoded.length, bounds);
            int side = Math.max(bounds.outWidth, bounds.outHeight);
            if (side <= 0) {
                return null;
            }
            BitmapFactory.Options sampled = new BitmapFactory.Options();
            sampled.inSampleSize = 1;
            while (side / (sampled.inSampleSize * 2) >= PICTURE_SIDE) {
                sampled.inSampleSize *= 2;
            }
            Bitmap decoded = BitmapFactory.decodeByteArray(encoded, 0, encoded.length, sampled);
            if (decoded == null) {
                return null;
            }
            float scale = (float) PICTURE_SIDE
                    / Math.max(decoded.getWidth(), decoded.getHeight());
            if (scale >= 1) {
                return decoded;
            }
            return Bitmap.createScaledBitmap(decoded,
                    Math.max(1, Math.round(decoded.getWidth() * scale)),
                    Math.max(1, Math.round(decoded.getHeight() * scale)), true);
        } catch (IOException | RuntimeException failed) {
            return null;
        } finally {
            if (connection != null) {
                connection.disconnect();
            }
        }
    }

    /**
     * Shows a message's notification, with {@code picture} when there is one; tapping it opens
     * the app with the message, and with its {@code link} when it has one: a view intent to the
     * launch activity by name, which hands the link on as any link the app opens.
     */
    private static void show(Context app, Bundle message, Bitmap picture) {
        NotificationManager manager = app.getSystemService(NotificationManager.class);
        if (manager == null) {
            return;
        }
        String channel = message.getString("android_channel_id");
        if (channel == null || manager.getNotificationChannel(channel) == null) {
            channel = CHANNEL;
            if (manager.getNotificationChannel(CHANNEL) == null) {
                manager.createNotificationChannel(new NotificationChannel(CHANNEL,
                        "Notifications", NotificationManager.IMPORTANCE_DEFAULT));
            }
        }
        int id = (int) (System.currentTimeMillis() & 0x7fffffff);
        Intent open = app.getPackageManager().getLaunchIntentForPackage(app.getPackageName());
        int icon = app.getApplicationInfo().icon;
        Notification.Builder builder = new Notification.Builder(app, channel)
                .setSmallIcon(icon != 0 ? icon : android.R.drawable.ic_dialog_info)
                .setContentTitle(message.getString("title"))
                .setContentText(message.getString("body"))
                .setAutoCancel(true);
        if (picture != null) {
            builder.setLargeIcon(picture).setStyle(new Notification.BigPictureStyle()
                    .bigPicture(picture).bigLargeIcon((Icon) null));
        }
        if (open != null) {
            open.addFlags(Intent.FLAG_ACTIVITY_NEW_TASK);
            open.putExtra(OPENED, message);
            Bundle data = message.getBundle("data");
            String link = data == null ? null : data.getString("link");
            if (link != null && !link.isEmpty()) {
                open.setAction(Intent.ACTION_VIEW).setData(Uri.parse(link));
                open.removeCategory(Intent.CATEGORY_LAUNCHER);
            }
            builder.setContentIntent(PendingIntent.getActivity(app, id, open,
                    PendingIntent.FLAG_IMMUTABLE | PendingIntent.FLAG_UPDATE_CURRENT));
        }
        try {
            manager.notify(message.getString("tag"), id, builder.build());
        } catch (RuntimeException refused) {
            // A notification the system refuses must not take the app down.
        }
    }

    /** Keeps a data-only message that came while the app was closed, the newest {@link #KEPT}. */
    private static synchronized void keep(Context app, Bundle message) {
        SharedPreferences preferences = preferences(app);
        try {
            JSONArray kept = new JSONArray(preferences.getString("kept", "[]"));
            JSONArray newest = new JSONArray();
            for (int i = Math.max(0, kept.length() - KEPT + 1); i < kept.length(); i++) {
                newest.put(kept.get(i));
            }
            newest.put(toJson(message));
            preferences.edit().putString("kept", newest.toString()).apply();
        } catch (JSONException corrupt) {
            preferences.edit().remove("kept").apply();
        }
    }

    private static JSONObject toJson(Bundle message) throws JSONException {
        JSONObject data = new JSONObject();
        Bundle values = message.getBundle("data");
        if (values != null) {
            for (String key : values.keySet()) {
                data.put(key, String.valueOf(values.get(key)));
            }
        }
        return new JSONObject().put("data", data);
    }

    private static Bundle fromJson(JSONObject json) throws JSONException {
        Bundle data = new Bundle();
        JSONObject values = json.getJSONObject("data");
        for (java.util.Iterator<String> keys = values.keys(); keys.hasNext(); ) {
            String key = keys.next();
            data.putString(key, values.getString(key));
        }
        Bundle message = new Bundle();
        message.putBundle("data", data);
        return message;
    }

    static native void nativeToken(long request, int kind, String value);

    static native void nativeMessage(String[] keys, String[] values, String title, String body,
            boolean opened);
}
