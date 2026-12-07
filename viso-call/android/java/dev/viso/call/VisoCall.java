package dev.viso.call;

import android.app.Activity;
import android.app.Application;
import android.content.ComponentName;
import android.content.Context;
import android.content.Intent;
import android.content.SharedPreferences;
import android.graphics.drawable.Icon;
import android.net.Uri;
import android.os.Build;
import android.os.Bundle;
import android.os.Handler;
import android.os.Looper;
import android.os.PowerManager;
import android.telecom.Connection;
import android.telecom.ConnectionRequest;
import android.telecom.DisconnectCause;
import android.telecom.PhoneAccount;
import android.telecom.PhoneAccountHandle;
import android.telecom.TelecomManager;
import android.telecom.VideoProfile;
import android.util.Base64;
import android.view.WindowManager;

import org.json.JSONArray;
import org.json.JSONException;
import org.json.JSONObject;

import java.lang.ref.WeakReference;
import java.util.ArrayList;
import java.util.Arrays;
import java.util.HashMap;
import java.util.HashSet;
import java.util.LinkedHashMap;
import java.util.List;
import java.util.Map;
import java.util.Set;
import java.util.regex.Pattern;

/**
 * The Android side of {@code viso-call}: the app's calls through Telecom, as a self-managed
 * {@link VisoCallService} under the app's own phone account, rung with a full-screen call
 * notification ({@link VisoCallNotices}) and kept going by a foreground service
 * ({@link VisoCallForeground}) while one is under way.
 *
 * <p>The native side attaches as the app makes its calls ({@link #attach}) and asks through the
 * static methods below; what the system and the user do comes back through the natives. A call
 * pushed before the native side is up ({@link #push}, from {@code viso-push}) rings all the
 * same, and what happens to it is kept, across the process too, and told once it attaches.
 * The calls' state lives on the main thread: the native side's requests post to it.
 */
public final class VisoCall {
    // The events, as the native side reads their kinds.
    static final int PUSHED = 0;
    static final int ANSWERED = 1;
    static final int ENDED = 2;
    static final int STARTED = 3;
    static final int MUTED = 4;
    static final int HELD = 5;
    static final int DIGITS = 6;
    static final int AUDIO_STARTED = 7;
    static final int AUDIO_STOPPED = 8;
    static final int DIAL = 9;
    static final int MISSED = 10;

    // What a handle is.
    static final int GENERIC = 0;
    static final int PHONE = 1;
    static final int EMAIL = 2;

    // What the app asks of a call.
    private static final int ANSWER = 0;
    private static final int HANG_UP = 1;
    private static final int MUTE = 2;
    private static final int HOLD = 3;

    // What the app tells of a call, and why one ended.
    private static final int CONNECTING = 0;
    private static final int CONNECTED = 1;
    private static final int END = 2;
    private static final int REMOTE_ENDED = 0;
    private static final int UNANSWERED = 1;
    private static final int FAILED = 2;
    private static final int ANSWERED_ELSEWHERE = 3;
    private static final int DECLINED_ELSEWHERE = 4;

    /** The extras a call carries through Telecom. */
    static final String ID = "dev.viso.call.id";
    private static final String HANDLE = "dev.viso.call.handle";
    private static final String KIND = "dev.viso.call.kind";
    private static final String NAME = "dev.viso.call.name";
    private static final String VIDEO = "dev.viso.call.video";

    /** The intent extra of the call the app is opened to answer, a bundle holding its id. */
    static final String ANSWER_EXTRA = "dev.viso.call.answer";
    /** The intent extra saying the app is opened for a call: it shows over the lock screen. */
    static final String SHOWN_EXTRA = "dev.viso.call.shown";

    private static final String PREFERENCES = "dev.viso.call";
    private static final String MAILTO = "mailto";
    private static final Pattern UUID_TEXT = Pattern.compile(
            "[0-9a-fA-F]{8}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{12}");
    /** The most events kept for a native side not up yet; the oldest go first. */
    private static final int KEPT = 64;
    /** How long a call pushed before the native side is up rings at most, in milliseconds. */
    private static final long RING_LIMIT = 60_000;

    static final Handler main = new Handler(Looper.getMainLooper());

    private static Context app;
    private static volatile Config config;

    /** Guards {@link #attached} and {@link #queue}. */
    private static final Object EVENTS = new Object();
    private static boolean attached;
    private static final List<Event> queue = new ArrayList<>();

    // Main thread only.
    private static final Map<String, VisoCallConnection> calls = new LinkedHashMap<>();
    private static final Map<String, Call> ringing = new HashMap<>();
    private static final Map<String, Call> placing = new HashMap<>();
    /** Calls the app ended before Telecom made their connections: those are refused. */
    private static final Set<String> cancelled = new HashSet<>();
    private static PowerManager.WakeLock proximity;
    private static WeakReference<Activity> shown = new WeakReference<>(null);

    private VisoCall() {}

    /** How the app's calls are shown. */
    static final class Config {
        final String label;
        final boolean video;
        final boolean recents;
        final String ringtone;
        final byte[] icon;

        Config(String label, boolean video, boolean recents, String ringtone, byte[] icon) {
            this.label = label;
            this.video = video;
            this.recents = recents;
            this.ringtone = ringtone;
            this.icon = icon;
        }
    }

    /** A call as the app or a push gives it, before Telecom has it. */
    static final class Call {
        final String id;
        final String handle;
        final int kind;
        final String name;
        final boolean video;
        /** The native side's request, 0 for a pushed call. */
        final long request;
        /** The push's data as JSON, null for a call the app reported or placed. */
        final String data;

        Call(String id, String handle, int kind, String name, boolean video, long request,
                String data) {
            this.id = id;
            this.handle = handle;
            this.kind = kind;
            this.name = name;
            this.video = video;
            this.request = request;
            this.data = data;
        }

        /**
         * The name shown: the call's, else its handle, else the app's; never empty, which a call
         * notification's person may not be.
         */
        String shown() {
            if (name != null && !name.isEmpty()) {
                return name;
            }
            return handle != null && !handle.isEmpty() ? handle : config().label;
        }

        Bundle extras() {
            Bundle extras = new Bundle();
            extras.putString(ID, id);
            extras.putString(HANDLE, handle);
            extras.putInt(KIND, kind);
            extras.putString(NAME, name);
            extras.putBoolean(VIDEO, video);
            return extras;
        }
    }

    /** One event for the native side. */
    private static final class Event {
        final int kind;
        final String id;
        final String text;
        final boolean flag;
        // A pushed call's, or a dialed handle's kind.
        final String handle;
        final int handleKind;
        final String name;
        final String data;

        Event(int kind, String id, String text, boolean flag) {
            this(kind, id, text, flag, null, GENERIC, null, null);
        }

        Event(int kind, String id, String text, boolean flag, String handle, int handleKind,
                String name, String data) {
            this.kind = kind;
            this.id = id;
            this.text = text;
            this.flag = flag;
            this.handle = handle;
            this.handleKind = handleKind;
            this.name = name;
            this.data = data;
        }

        static Event pushed(Call call) {
            return new Event(PUSHED, call.id, null, call.video, call.handle, call.kind, call.name,
                    call.data);
        }

        void send() {
            switch (kind) {
                case PUSHED:
                    nativePushed(id, handle, handleKind, name, flag, data);
                    break;
                case DIAL:
                    nativeDial(handle, handleKind, flag);
                    break;
                default:
                    nativeEvent(kind, id, text, flag);
            }
        }

        JSONObject toJson() throws JSONException {
            return new JSONObject().put("kind", kind).put("id", id).put("text", text)
                    .put("flag", flag).put("handle", handle).put("handleKind", handleKind)
                    .put("name", name).put("data", data);
        }

        static Event fromJson(JSONObject json) {
            return new Event(json.optInt("kind"), text(json, "id"), text(json, "text"),
                    json.optBoolean("flag"), text(json, "handle"), json.optInt("handleKind"),
                    text(json, "name"), text(json, "data"));
        }
    }

    // ---- The process ----

    /**
     * The application context, kept as the first component or call comes: the events a past
     * process kept are taken back, a call they left ringing or under way told ended and its
     * notification taken down, as it went with that process.
     */
    static synchronized Context init(Context context) {
        if (app != null) {
            return app;
        }
        Context application = context.getApplicationContext();
        app = application != null ? application : context;
        SharedPreferences preferences = preferences(app);
        config = loadConfig(preferences);
        String kept = preferences.getString("events", null);
        if (kept != null) {
            synchronized (EVENTS) {
                Set<String> open = new HashSet<>();
                boolean sounding = false;
                try {
                    JSONArray events = new JSONArray(kept);
                    for (int i = 0; i < events.length(); i++) {
                        Event event = Event.fromJson(events.getJSONObject(i));
                        queue.add(event);
                        if (event.kind == PUSHED) {
                            open.add(event.id);
                        } else if (event.kind == ENDED || event.kind == MISSED) {
                            open.remove(event.id);
                        } else if (event.kind == AUDIO_STARTED || event.kind == AUDIO_STOPPED) {
                            sounding = event.kind == AUDIO_STARTED;
                        }
                    }
                } catch (JSONException corrupt) {
                    queue.clear();
                    sounding = false;
                }
                // The calls the last process left went with it: one still ringing was missed,
                // one under way ended (as the native side tells a missed one no longer
                // ringing), and its sound stopped.
                for (String id : open) {
                    queue.add(new Event(MISSED, id, null, false));
                }
                if (sounding) {
                    queue.add(new Event(AUDIO_STOPPED, null, null, false));
                }
                keep();
            }
        }
        VisoCallNotices.clearStale(app);
        if (app instanceof Application) {
            ((Application) app).registerActivityLifecycleCallbacks(new Opened());
        }
        return app;
    }

    private static SharedPreferences preferences(Context context) {
        return context.getSharedPreferences(PREFERENCES, Context.MODE_PRIVATE);
    }

    private static Config loadConfig(SharedPreferences preferences) {
        String label = preferences.getString("label", null);
        if (label == null) {
            return null;
        }
        String icon = preferences.getString("icon", null);
        return new Config(label, preferences.getBoolean("video", true),
                preferences.getBoolean("recents", true), preferences.getString("ringtone", null),
                icon == null ? null : Base64.decode(icon, Base64.NO_WRAP));
    }

    /** How calls are shown: as the app last said, else under the app's name. */
    static Config config() {
        Config kept = config;
        if (kept != null) {
            return kept;
        }
        CharSequence label = app.getApplicationInfo().loadLabel(app.getPackageManager());
        return new Config(label == null ? app.getPackageName() : label.toString(), true, true,
                null, null);
    }

    // ---- The native side ----

    /**
     * The native side is up, its calls shown as the arguments say: the app's phone account is
     * registered so, and what came before is told, in order.
     */
    static void attach(Context context, String label, boolean video, boolean recents,
            String ringtone, byte[] icon) {
        Context app = init(context);
        Config made = new Config(label, video, recents, ringtone, icon);
        config = made;
        SharedPreferences.Editor editor = preferences(app).edit()
                .putString("label", label)
                .putBoolean("video", video)
                .putBoolean("recents", recents)
                .putString("ringtone", ringtone)
                .putString("icon", icon == null ? null : Base64.encodeToString(icon,
                        Base64.NO_WRAP));
        editor.apply();
        register(app, made);
        synchronized (EVENTS) {
            attached = true;
            List<Event> told = new ArrayList<>(queue);
            queue.clear();
            preferences(app).edit().remove("events").apply();
            for (Event event : told) {
                event.send();
            }
        }
    }

    /** Has Telecom ring a call the app reports; answered through {@link #nativeDone}. */
    static void report(String id, String handle, int kind, String name, boolean video,
            long request) {
        final Call call = new Call(id, handle, kind, name, video, request, null);
        main.post(() -> ring(call));
    }

    /** Has Telecom place a call; answered through {@link #nativeDone}. */
    static void place(String id, String handle, int kind, String name, boolean video,
            long request) {
        final Call call = new Call(id, handle, kind, name, video, request, null);
        main.post(() -> dial(call));
    }

    /** Carries out what the app asks of a call; answered through {@link #nativeDone}. */
    static void act(String id, int action, boolean flag, long request) {
        main.post(() -> {
            VisoCallConnection call = calls.get(id);
            if (call == null && action == HANG_UP && pending(id)) {
                // Not rung yet: it never will be, and is told as ended.
                cancelled.add(id);
                emit(new Event(ENDED, id, null, false));
                nativeDone(request, null);
                return;
            }
            if (call == null) {
                nativeDone(request, "Telecom has no call " + id);
                return;
            }
            switch (action) {
                case ANSWER:
                    answer(call);
                    break;
                case HANG_UP:
                    end(call);
                    break;
                case MUTE:
                    emit(new Event(MUTED, id, null, flag));
                    break;
                case HOLD:
                    hold(call, flag);
                    break;
                default:
                    break;
            }
            nativeDone(request, null);
        });
    }

    /** Shows what the app tells of a call. */
    static void update(String id, int what, int reason) {
        main.post(() -> {
            VisoCallConnection call = calls.get(id);
            if (call == null && what == END && pending(id)) {
                cancelled.add(id);
                return;
            }
            if (call == null) {
                return;
            }
            switch (what) {
                case CONNECTING:
                    call.setDialing();
                    break;
                case CONNECTED:
                    call.setActive();
                    if (!call.incoming) {
                        call.since = System.currentTimeMillis();
                        VisoCallForeground.want(app, true);
                    }
                    break;
                case END:
                    call.setDisconnected(new DisconnectCause(cause(reason)));
                    call.destroy();
                    gone(call);
                    break;
                default:
                    break;
            }
        });
    }

    /** Holds the screen off while the phone is at the ear, or not. */
    static void screenOffAtEar(boolean on) {
        main.post(() -> {
            PowerManager power = app.getSystemService(PowerManager.class);
            if (power == null
                    || !power.isWakeLockLevelSupported(PowerManager.PROXIMITY_SCREEN_OFF_WAKE_LOCK)) {
                return;
            }
            if (proximity == null) {
                proximity = power.newWakeLock(PowerManager.PROXIMITY_SCREEN_OFF_WAKE_LOCK,
                        "viso-call:ear");
                proximity.setReferenceCounted(false);
            }
            if (on && !proximity.isHeld()) {
                proximity.acquire();
            } else if (!on && proximity.isHeld()) {
                proximity.release(PowerManager.RELEASE_FLAG_WAIT_FOR_NO_PROXIMITY);
            }
        });
    }

    private static int cause(int reason) {
        switch (reason) {
            case UNANSWERED:
                return DisconnectCause.MISSED;
            case FAILED:
                return DisconnectCause.ERROR;
            case ANSWERED_ELSEWHERE:
                return DisconnectCause.ANSWERED_ELSEWHERE;
            case DECLINED_ELSEWHERE:
                return DisconnectCause.REJECTED;
            case REMOTE_ENDED:
            default:
                return DisconnectCause.REMOTE;
        }
    }

    /** Tells the native side, or keeps the event for it, across the process too. */
    private static void emit(Event event) {
        synchronized (EVENTS) {
            if (attached) {
                event.send();
                return;
            }
            queue.add(event);
            while (queue.size() > KEPT) {
                queue.remove(0);
            }
            keep();
        }
    }

    /** Writes the events kept; under {@link #EVENTS}. */
    private static void keep() {
        JSONArray events = new JSONArray();
        try {
            for (Event event : queue) {
                events.put(event.toJson());
            }
        } catch (JSONException never) {
            return;
        }
        preferences(app).edit().putString("events", events.toString()).apply();
    }

    private static void done(Call call, String error) {
        if (call.request != 0) {
            nativeDone(call.request, error);
        }
    }

    // ---- Pushes ----

    /**
     * A data message from {@code viso-push}: one carrying a call under {@code viso_call} (a JSON
     * object of its {@code id}, {@code handle}, {@code kind}, {@code name} and {@code video})
     * rings, the push's data told with it. Whether it carried one.
     */
    @SuppressWarnings("deprecation")
    public static boolean push(Context context, Bundle data) {
        String text = data == null ? null : data.getString("viso_call");
        if (text == null) {
            return false;
        }
        final Call call;
        try {
            JSONObject json = new JSONObject(text);
            String id = json.optString("id");
            String handle = text(json, "handle");
            if (!UUID_TEXT.matcher(id).matches() || handle == null || handle.isEmpty()) {
                return false;
            }
            JSONObject whole = new JSONObject();
            for (String key : data.keySet()) {
                Object value = data.get(key);
                whole.put(key, key.equals("viso_call") ? json : String.valueOf(value));
            }
            call = new Call(id.toLowerCase(java.util.Locale.ROOT), handle,
                    kindOf(json.optString("kind")), text(json, "name"),
                    json.optBoolean("video", false), 0, whole.toString());
        } catch (JSONException malformed) {
            return false;
        }
        init(context);
        if (Looper.myLooper() == Looper.getMainLooper()) {
            ring(call);
        } else {
            main.post(() -> ring(call));
        }
        return true;
    }

    private static String text(JSONObject json, String key) {
        return json.isNull(key) ? null : json.optString(key, null);
    }

    static int kindOf(String name) {
        if ("phone".equals(name)) {
            return PHONE;
        }
        if ("email".equals(name)) {
            return EMAIL;
        }
        return GENERIC;
    }

    // ---- Telecom ----

    static PhoneAccountHandle account(Context context) {
        return new PhoneAccountHandle(new ComponentName(context, VisoCallService.class), "viso");
    }

    private static void register(Context app, Config config) {
        TelecomManager telecom = app.getSystemService(TelecomManager.class);
        if (telecom == null) {
            return;
        }
        int capabilities = PhoneAccount.CAPABILITY_SELF_MANAGED;
        if (config.video) {
            capabilities |= PhoneAccount.CAPABILITY_VIDEO_CALLING
                    | PhoneAccount.CAPABILITY_SUPPORTS_VIDEO_CALLING;
        }
        PhoneAccount.Builder account = PhoneAccount.builder(account(app), config.label)
                .setCapabilities(capabilities)
                .setShortDescription(config.label)
                .setSupportedUriSchemes(Arrays.asList(PhoneAccount.SCHEME_TEL,
                        PhoneAccount.SCHEME_SIP, MAILTO));
        if (config.icon != null) {
            account.setIcon(Icon.createWithData(config.icon, 0, config.icon.length));
        }
        if (Build.VERSION.SDK_INT >= 30) {
            Bundle extras = new Bundle();
            extras.putBoolean(PhoneAccount.EXTRA_LOG_SELF_MANAGED_CALLS, config.recents);
            account.setExtras(extras);
        }
        try {
            telecom.registerPhoneAccount(account.build());
        } catch (RuntimeException refused) {
            // The calls Telecom then refuses say why.
        }
    }

    /** A handle as Telecom's address: a phone number, a mail address, else a SIP-like id. */
    static Uri address(String handle, int kind) {
        String value = handle == null ? "" : handle;
        switch (kind) {
            case PHONE:
                return Uri.fromParts(PhoneAccount.SCHEME_TEL, value, null);
            case EMAIL:
                return Uri.fromParts(MAILTO, value, null);
            default:
                return Uri.fromParts(PhoneAccount.SCHEME_SIP, value, null);
        }
    }

    private static boolean known(String id) {
        return calls.containsKey(id) || pending(id);
    }

    /** Whether the call is asked of Telecom, its connection not made yet. */
    private static boolean pending(String id) {
        return ringing.containsKey(id) || placing.containsKey(id);
    }

    private static void ring(Call call) {
        if (known(call.id)) {
            // A push delivered twice rings once.
            done(call, "call " + call.id + " is already known");
            return;
        }
        if (call.data != null) {
            register(app, config());
        }
        Bundle extras = new Bundle();
        extras.putBundle(TelecomManager.EXTRA_INCOMING_CALL_EXTRAS, call.extras());
        extras.putParcelable(TelecomManager.EXTRA_INCOMING_CALL_ADDRESS,
                address(call.handle, call.kind));
        if (call.video) {
            extras.putInt(TelecomManager.EXTRA_INCOMING_VIDEO_STATE,
                    VideoProfile.STATE_BIDIRECTIONAL);
        }
        ringing.put(call.id, call);
        try {
            app.getSystemService(TelecomManager.class).addNewIncomingCall(account(app), extras);
        } catch (RuntimeException refused) {
            ringing.remove(call.id);
            refused(call, "Telecom refused the call: " + refused);
        }
    }

    private static void dial(Call call) {
        if (known(call.id)) {
            done(call, "call " + call.id + " is already known");
            return;
        }
        Bundle extras = new Bundle();
        extras.putParcelable(TelecomManager.EXTRA_PHONE_ACCOUNT_HANDLE, account(app));
        extras.putInt(TelecomManager.EXTRA_START_CALL_WITH_VIDEO_STATE,
                call.video ? VideoProfile.STATE_BIDIRECTIONAL : VideoProfile.STATE_AUDIO_ONLY);
        extras.putBundle(TelecomManager.EXTRA_OUTGOING_CALL_EXTRAS, call.extras());
        placing.put(call.id, call);
        try {
            app.getSystemService(TelecomManager.class).placeCall(address(call.handle, call.kind),
                    extras);
        } catch (RuntimeException refused) {
            placing.remove(call.id);
            done(call, "Telecom refused the call: " + refused);
        }
    }

    /** The call a connection request is for, taken from `from`, or made from its extras. */
    private static Call take(ConnectionRequest request, Map<String, Call> from) {
        Bundle extras = request.getExtras();
        if (extras == null) {
            return null;
        }
        String id = extras.getString(ID);
        if (id == null) {
            for (String nested : new String[] {TelecomManager.EXTRA_INCOMING_CALL_EXTRAS,
                    TelecomManager.EXTRA_OUTGOING_CALL_EXTRAS}) {
                Bundle inner = extras.getBundle(nested);
                if (inner != null && inner.getString(ID) != null) {
                    extras = inner;
                    id = inner.getString(ID);
                    break;
                }
            }
        }
        if (id == null) {
            return null;
        }
        Call call = from.remove(id);
        if (call != null) {
            return call;
        }
        return new Call(id, extras.getString(HANDLE), extras.getInt(KIND, GENERIC),
                extras.getString(NAME), extras.getBoolean(VIDEO), 0, null);
    }

    /** {@link VisoCallService#onCreateIncomingConnection}. */
    static Connection incoming(ConnectionRequest request) {
        Call call = take(request, ringing);
        if (call != null && cancelled.remove(call.id)) {
            done(call, null);
            return Connection.createFailedConnection(new DisconnectCause(DisconnectCause.CANCELED));
        }
        if (call == null || calls.containsKey(call.id)) {
            if (call != null) {
                done(call, "call " + call.id + " is already known");
            }
            return Connection.createFailedConnection(new DisconnectCause(DisconnectCause.ERROR));
        }
        final VisoCallConnection connection = new VisoCallConnection(call, true);
        connection.setRinging();
        calls.put(call.id, connection);
        done(call, null);
        if (call.data != null) {
            emit(Event.pushed(call));
            boolean up;
            synchronized (EVENTS) {
                up = attached;
            }
            if (!up) {
                main.postDelayed(() -> unanswered(connection), RING_LIMIT);
            }
        }
        return connection;
    }

    /** A pushed call no one answered before the native side came up to end it. */
    private static void unanswered(VisoCallConnection call) {
        synchronized (EVENTS) {
            if (attached) {
                return;
            }
        }
        if (calls.get(call.id) == call && call.getState() == Connection.STATE_RINGING) {
            call.setDisconnected(new DisconnectCause(DisconnectCause.MISSED));
            call.destroy();
            gone(call);
            emit(new Event(MISSED, call.id, null, false));
        }
    }

    /** {@link VisoCallService#onCreateIncomingConnectionFailed}. */
    static void refusedIncoming(ConnectionRequest request) {
        Call call = take(request, ringing);
        if (call != null && cancelled.remove(call.id)) {
            done(call, null);
        } else if (call != null) {
            refused(call, "Telecom refused the call");
        }
    }

    /** A call Telecom would not ring: a pushed one is told as come and missed. */
    private static void refused(Call call, String why) {
        done(call, why);
        if (call.data != null) {
            emit(Event.pushed(call));
            emit(new Event(MISSED, call.id, null, false));
        }
    }

    /** {@link VisoCallService#onCreateOutgoingConnection}. */
    static Connection outgoing(ConnectionRequest request) {
        Call call = take(request, placing);
        if (call == null) {
            // The system asks the app to call someone: from its call log, a contact.
            Uri address = request.getAddress();
            if (address != null) {
                String scheme = address.getScheme();
                int kind = PhoneAccount.SCHEME_TEL.equals(scheme) ? PHONE
                        : MAILTO.equals(scheme) ? EMAIL : GENERIC;
                emit(new Event(DIAL, null, null,
                        request.getVideoState() != VideoProfile.STATE_AUDIO_ONLY,
                        address.getSchemeSpecificPart(), kind, null, null));
            }
            return Connection.createCanceledConnection();
        }
        if (cancelled.remove(call.id)) {
            done(call, null);
            return Connection.createCanceledConnection();
        }
        if (calls.containsKey(call.id)) {
            done(call, "call " + call.id + " is already known");
            return Connection.createFailedConnection(new DisconnectCause(DisconnectCause.ERROR));
        }
        VisoCallConnection connection = new VisoCallConnection(call, false);
        connection.setInitializing();
        calls.put(call.id, connection);
        emit(new Event(STARTED, call.id, null, false));
        activate(connection);
        done(call, null);
        return connection;
    }

    /** {@link VisoCallService#onCreateOutgoingConnectionFailed}. */
    static void refusedOutgoing(ConnectionRequest request) {
        Call call = take(request, placing);
        if (call != null && cancelled.remove(call.id)) {
            done(call, null);
        } else if (call != null) {
            done(call, "Telecom refused the call");
        }
    }

    // ---- The calls ----

    /** The calls under way, oldest first. */
    static List<VisoCallConnection> calls() {
        return new ArrayList<>(calls.values());
    }

    static VisoCallConnection call(String id) {
        return id == null ? null : calls.get(id);
    }

    /** The user answered the call, on the system's screen, the notification or the app's. */
    static void answer(VisoCallConnection call) {
        if (call.active || calls.get(call.id) != call) {
            return;
        }
        call.setActive();
        VisoCallNotices.stopRinging(app, call);
        emit(new Event(ANSWERED, call.id, null, false));
        activate(call);
    }

    /** The user declined the call, or ended it. */
    static void end(VisoCallConnection call) {
        if (calls.get(call.id) != call) {
            return;
        }
        boolean ringing = call.getState() == Connection.STATE_RINGING;
        call.setDisconnected(new DisconnectCause(ringing ? DisconnectCause.REJECTED
                : DisconnectCause.LOCAL));
        call.destroy();
        emit(new Event(ENDED, call.id, null, false));
        gone(call);
    }

    /**
     * The system ended the call: one ringing is missed (Telecom giving up on it unanswered),
     * one under way ended.
     */
    static void dropped(VisoCallConnection call) {
        if (calls.get(call.id) != call) {
            return;
        }
        if (call.getState() != Connection.STATE_RINGING) {
            end(call);
            return;
        }
        call.setDisconnected(new DisconnectCause(DisconnectCause.MISSED));
        call.destroy();
        emit(new Event(MISSED, call.id, null, false));
        gone(call);
    }

    /** The user, or the system for another call, holds the call or takes it back. */
    static void hold(VisoCallConnection call, boolean held) {
        if (held) {
            call.setOnHold();
        } else {
            call.setActive();
        }
        emit(new Event(HELD, call.id, null, held));
    }

    /** The user muted the call or not, through the system: a headset's button, the car. */
    static void muted(VisoCallConnection call, boolean muted) {
        emit(new Event(MUTED, call.id, null, muted));
    }

    static void digits(VisoCallConnection call, char digit) {
        emit(new Event(DIGITS, call.id, String.valueOf(digit), false));
    }

    /** The system asks the call to ring quietly. */
    static void silence(VisoCallConnection call) {
        if (call.getState() == Connection.STATE_RINGING) {
            VisoCallNotices.ring(app, call, true);
        }
    }

    /** Telecom asks the app to show the call ringing. */
    static void showRinging(VisoCallConnection call) {
        VisoCallNotices.ring(app, call, false);
    }

    private static boolean anyActive() {
        for (VisoCallConnection call : calls.values()) {
            if (call.active) {
                return true;
            }
        }
        return false;
    }

    /** The call is answered or placed: the sound starts with the first such. */
    private static void activate(VisoCallConnection call) {
        boolean first = !anyActive();
        call.active = true;
        call.since = System.currentTimeMillis();
        if (first) {
            emit(new Event(AUDIO_STARTED, null, null, false));
        }
        VisoCallForeground.want(app, true);
    }

    /** The call is over: the sound stops with the last answered or placed. */
    private static void gone(VisoCallConnection call) {
        calls.remove(call.id);
        VisoCallNotices.stopRinging(app, call);
        if (call.active) {
            call.active = false;
            if (!anyActive()) {
                emit(new Event(AUDIO_STOPPED, null, null, false));
                VisoCallForeground.want(app, false);
            } else {
                VisoCallForeground.want(app, true);
            }
        }
        if (calls.isEmpty()) {
            Activity activity = shown.get();
            if (activity != null) {
                showOverLock(activity, false);
            }
            shown = new WeakReference<>(null);
        }
    }

    /** The first call answered or placed, for the ongoing notification. */
    static VisoCallConnection ongoing() {
        for (VisoCallConnection call : calls.values()) {
            if (call.active) {
                return call;
            }
        }
        return null;
    }

    // ---- The app's activity ----

    /** An intent opening the app for the call `id`: to answer it, or to show it. */
    static Intent opening(Context context, String id, boolean answer) {
        Intent open = context.getPackageManager()
                .getLaunchIntentForPackage(context.getPackageName());
        if (open == null) {
            return null;
        }
        open.addFlags(Intent.FLAG_ACTIVITY_NEW_TASK);
        open.putExtra(SHOWN_EXTRA, true);
        if (answer) {
            // A bundle, not a string: a launch intent's strings are the app's launch variables.
            Bundle which = new Bundle();
            which.putString(ID, id);
            open.putExtra(ANSWER_EXTRA, which);
        }
        return open;
    }

    /**
     * The app's activity comes up or to the front: it answers the call it was opened to answer,
     * shows over the lock screen while there are calls, and lets the foreground service take the
     * microphone now that the app is in front.
     */
    private static void opened(Activity activity) {
        Intent intent = activity.getIntent();
        if (intent == null) {
            return;
        }
        Bundle which = intent.getBundleExtra(ANSWER_EXTRA);
        if (which != null) {
            intent.removeExtra(ANSWER_EXTRA);
            VisoCallConnection call = call(which.getString(ID));
            boolean replayed = (intent.getFlags() & Intent.FLAG_ACTIVITY_LAUNCHED_FROM_HISTORY) != 0;
            if (call != null && !replayed) {
                answer(call);
            }
        }
        if (intent.getBooleanExtra(SHOWN_EXTRA, false) && !calls.isEmpty()) {
            showOverLock(activity, true);
            shown = new WeakReference<>(activity);
        }
        if (anyActive()) {
            VisoCallForeground.want(app, true);
        }
    }

    @SuppressWarnings("deprecation")
    private static void showOverLock(Activity activity, boolean on) {
        if (Build.VERSION.SDK_INT >= 27) {
            activity.setShowWhenLocked(on);
            activity.setTurnScreenOn(on);
        } else {
            int flags = WindowManager.LayoutParams.FLAG_SHOW_WHEN_LOCKED
                    | WindowManager.LayoutParams.FLAG_TURN_SCREEN_ON;
            if (on) {
                activity.getWindow().addFlags(flags);
            } else {
                activity.getWindow().clearFlags(flags);
            }
        }
    }

    private static final class Opened implements Application.ActivityLifecycleCallbacks {
        @Override
        public void onActivityCreated(Activity activity, Bundle state) {
            opened(activity);
        }

        @Override
        public void onActivityResumed(Activity activity) {
            opened(activity);
        }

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

    static native void nativeEvent(int kind, String id, String text, boolean flag);

    static native void nativePushed(String id, String handle, int kind, String name,
            boolean video, String data);

    static native void nativeDial(String handle, int kind, boolean video);

    static native void nativeDone(long request, String error);
}
