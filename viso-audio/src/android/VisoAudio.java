package dev.viso.audio;

import android.Manifest;
import android.app.Activity;
import android.content.BroadcastReceiver;
import android.content.Context;
import android.content.Intent;
import android.content.IntentFilter;
import android.content.SharedPreferences;
import android.content.pm.PackageManager;
import android.media.AudioAttributes;
import android.media.AudioDeviceCallback;
import android.media.AudioDeviceInfo;
import android.media.AudioFocusRequest;
import android.media.AudioManager;
import android.os.Build;
import android.os.Handler;
import android.os.Looper;

import java.util.ArrayList;
import java.util.HashSet;
import java.util.List;
import java.util.Set;

import dev.viso.VisoActivity;

/**
 * The audio devices as the audio manager lists them, a watch over them while
 * an instance is open, the microphone permission, asked of the activity, the
 * audio focus with a call's mode and route, and the routes a call may be
 * given. What happens is told to the native side by key: a watch until it is
 * closed, an answer once, the focus's changes until it is abandoned or asked
 * for anew.
 */
final class VisoAudio extends AudioDeviceCallback {
    private static final int REQUEST = 0x5649_4f41;

    private final Context context;
    private final AudioManager audio;
    private final long key;
    private boolean closed;
    /** The communication device's listener, on API 31 and later, while it watches routes. */
    private Object communication;
    /** The Bluetooth headset's audio state's receiver, before API 31, while it watches routes. */
    private BroadcastReceiver sco;

    /** The watches over the routes, told of a route chosen before API 31. */
    private static final Set<VisoAudio> WATCHING = new HashSet<>();

    /**
     * Watches the devices, and with `routes` the route a call takes, telling the native side
     * under `key`.
     */
    VisoAudio(Context context, long key, boolean routes) {
        this.context = context;
        this.audio = context.getSystemService(AudioManager.class);
        this.key = key;
        audio.registerAudioDeviceCallback(this, new Handler(Looper.getMainLooper()));
        if (!routes) {
            return;
        }
        if (Build.VERSION.SDK_INT >= 31) {
            AudioManager.OnCommunicationDeviceChangedListener listener = device -> changed();
            audio.addOnCommunicationDeviceChangedListener(context.getMainExecutor(), listener);
            communication = listener;
        } else {
            sco = new BroadcastReceiver() {
                @Override
                public void onReceive(Context context, Intent intent) {
                    changed();
                }
            };
            context.registerReceiver(sco,
                    new IntentFilter(AudioManager.ACTION_SCO_AUDIO_STATE_UPDATED));
        }
        synchronized (WATCHING) {
            WATCHING.add(this);
        }
    }

    /** Stops the watch: nothing is told under its key after this returns. */
    void close() {
        synchronized (this) {
            closed = true;
        }
        audio.unregisterAudioDeviceCallback(this);
        if (Build.VERSION.SDK_INT >= 31 && communication != null) {
            audio.removeOnCommunicationDeviceChangedListener(
                    (AudioManager.OnCommunicationDeviceChangedListener) communication);
        }
        if (sco != null) {
            context.unregisterReceiver(sco);
        }
        synchronized (WATCHING) {
            WATCHING.remove(this);
        }
    }

    @Override
    public void onAudioDevicesAdded(AudioDeviceInfo[] added) {
        changed();
    }

    @Override
    public void onAudioDevicesRemoved(AudioDeviceInfo[] removed) {
        changed();
    }

    private void changed() {
        synchronized (this) {
            if (!closed) {
                nativeChanged(key);
            }
        }
    }

    /**
     * The outputs or inputs, one line each: the AAudio id, the type, the most
     * channels, the highest rate (0 where any), and the product name.
     */
    static String[] devices(Context context, boolean inputs) {
        AudioManager audio = context.getSystemService(AudioManager.class);
        AudioDeviceInfo[] devices =
                audio.getDevices(inputs ? AudioManager.GET_DEVICES_INPUTS : AudioManager.GET_DEVICES_OUTPUTS);
        String[] out = new String[devices.length];
        for (int i = 0; i < devices.length; i++) {
            AudioDeviceInfo device = devices[i];
            int channels = 0;
            for (int count : device.getChannelCounts()) {
                channels = Math.max(channels, count);
            }
            int rate = 0;
            for (int each : device.getSampleRates()) {
                rate = Math.max(rate, each);
            }
            CharSequence name = device.getProductName();
            out[i] = device.getId() + "\t" + device.getType() + "\t" + channels + "\t" + rate + "\t"
                    + (name == null ? "" : name.toString().replace('\t', ' '));
        }
        return out;
    }

    // Where the permission stands, as the native side reads it.
    static final int GRANTED = 0;
    static final int REFUSED = 1;
    static final int PROMPT = 2;

    private static final String PREFERENCES = "dev.viso.audio";
    private static final String ASKED = "asked";

    /** Where the leave to record stands: the system asks again after one refusal, then no more. */
    static int state(Activity activity) {
        if (activity.checkSelfPermission(Manifest.permission.RECORD_AUDIO)
                == PackageManager.PERMISSION_GRANTED) {
            return GRANTED;
        }
        if (!preferences(activity).getBoolean(ASKED, false)
                || activity.shouldShowRequestPermissionRationale(Manifest.permission.RECORD_AUDIO)) {
            return PROMPT;
        }
        return REFUSED;
    }

    /** Asks the user, on the activity's thread; the answer is told under `key`. */
    static void ask(Activity activity, long key) {
        VisoActivity.addResults(RESULTS);
        activity.runOnUiThread(() -> {
            preferences(activity).edit().putBoolean(ASKED, true).apply();
            boolean first;
            synchronized (ASKING) {
                first = ASKING.isEmpty();
                ASKING.add(key);
            }
            // One prompt answers every request made while it is up.
            if (first) {
                activity.requestPermissions(
                        new String[] {Manifest.permission.RECORD_AUDIO}, REQUEST);
            }
        });
    }

    private static SharedPreferences preferences(Context context) {
        return context.getSharedPreferences(PREFERENCES, Context.MODE_PRIVATE);
    }

    private static final Set<Long> ASKING = new HashSet<>();

    private static final VisoActivity.Results RESULTS = new VisoActivity.Results() {
        @Override
        public void onActivityResult(Activity activity, int request, int result, Intent data) {}

        @Override
        public void onRequestPermissionsResult(Activity activity, int request,
                String[] permissions, int[] grants) {
            if (request != REQUEST) {
                return;
            }
            boolean granted = grants.length > 0 && grants[0] == PackageManager.PERMISSION_GRANTED;
            Long[] asked;
            synchronized (ASKING) {
                asked = ASKING.toArray(new Long[0]);
                ASKING.clear();
            }
            for (long key : asked) {
                nativeAnswered(key, granted);
            }
        }
    };

    private static AudioFocusRequest focus;
    private static int focusUsage;
    private static int focusContent;
    private static int focusGain;
    private static long focusKey;
    /** The watch that routes a call as devices come and go, while in one. */
    private static AudioDeviceCallback routing;

    /**
     * Asks for the audio focus for sound of `usage` and `content`, held as `gain`, its changes
     * told under `key`; for a call, in the communication mode too, on a headset where one is in,
     * else the speaker. The request's result.
     */
    static synchronized int focus(Context context, int usage, int content, int gain, boolean call,
            long key) {
        AudioManager audio = context.getSystemService(AudioManager.class);
        if (focus != null && (usage != focusUsage || content != focusContent || gain != focusGain
                || key != focusKey)) {
            audio.abandonAudioFocusRequest(focus);
            focus = null;
        }
        if (focus == null) {
            AudioAttributes attributes = new AudioAttributes.Builder()
                    .setUsage(usage)
                    .setContentType(content)
                    .build();
            focus = new AudioFocusRequest.Builder(gain)
                    .setAudioAttributes(attributes)
                    .setAcceptsDelayedFocusGain(true)
                    .setOnAudioFocusChangeListener(change -> nativeFocus(key, change),
                            new Handler(Looper.getMainLooper()))
                    .build();
            focusUsage = usage;
            focusContent = content;
            focusGain = gain;
            focusKey = key;
        }
        if (call) {
            communicate(audio);
        } else {
            hangUp(audio);
        }
        return audio.requestAudioFocus(focus);
    }

    /** Gives the focus up, and the call's mode and route. */
    static synchronized void abandon(Context context) {
        AudioManager audio = context.getSystemService(AudioManager.class);
        if (focus != null) {
            audio.abandonAudioFocusRequest(focus);
            focus = null;
        }
        hangUp(audio);
    }

    private static void communicate(AudioManager audio) {
        if (routing != null) {
            return;
        }
        audio.setMode(AudioManager.MODE_IN_COMMUNICATION);
        routing = new AudioDeviceCallback() {
            @Override
            public void onAudioDevicesAdded(AudioDeviceInfo[] added) {
                route(audio);
            }

            @Override
            public void onAudioDevicesRemoved(AudioDeviceInfo[] removed) {
                route(audio);
            }
        };
        // Registering tells of the devices there already, which routes the call.
        audio.registerAudioDeviceCallback(routing, new Handler(Looper.getMainLooper()));
    }

    private static void hangUp(AudioManager audio) {
        if (routing == null) {
            return;
        }
        audio.unregisterAudioDeviceCallback(routing);
        routing = null;
        if (Build.VERSION.SDK_INT >= 31) {
            audio.clearCommunicationDevice();
        } else {
            audio.setSpeakerphoneOn(false);
        }
        audio.setMode(AudioManager.MODE_NORMAL);
    }

    /**
     * Puts a call on the route the app chose while it is there, else on a headset where one is
     * in, else the speaker rather than the earpiece.
     */
    @SuppressWarnings("deprecation")
    private static synchronized void route(AudioManager audio) {
        if (routing == null) {
            return;
        }
        if (chosen != AUTOMATIC) {
            AudioDeviceInfo device = find(audio, chosen);
            if (device != null) {
                apply(audio, device);
                return;
            }
            chosen = AUTOMATIC;
        }
        if (Build.VERSION.SDK_INT >= 31) {
            AudioDeviceInfo speaker = null;
            AudioDeviceInfo headset = null;
            for (AudioDeviceInfo device : audio.getAvailableCommunicationDevices()) {
                int type = device.getType();
                if (type == AudioDeviceInfo.TYPE_BUILTIN_SPEAKER) {
                    speaker = device;
                } else if (type != AudioDeviceInfo.TYPE_BUILTIN_EARPIECE && headset == null) {
                    headset = device;
                }
            }
            AudioDeviceInfo chosen = headset != null ? headset : speaker;
            if (chosen != null) {
                audio.setCommunicationDevice(chosen);
            }
        } else {
            boolean headset = false;
            for (AudioDeviceInfo device : audio.getDevices(AudioManager.GET_DEVICES_OUTPUTS)) {
                int type = device.getType();
                headset |= type == AudioDeviceInfo.TYPE_WIRED_HEADSET
                        || type == AudioDeviceInfo.TYPE_WIRED_HEADPHONES
                        || type == AudioDeviceInfo.TYPE_USB_HEADSET;
            }
            audio.setSpeakerphoneOn(!headset);
        }
    }

    // ---- Routes ----

    /** No route chosen: the call takes a headset where one is in, else the speaker. */
    private static final int AUTOMATIC = -1;
    /** The id of the device the app chose for the call, until it goes. */
    private static int chosen = AUTOMATIC;

    /**
     * The routes a call's sound may take, one line each: the device's id, its type and its
     * product name.
     */
    static synchronized String[] routes(Context context) {
        List<AudioDeviceInfo> devices = callDevices(context.getSystemService(AudioManager.class));
        String[] out = new String[devices.size()];
        for (int i = 0; i < out.length; i++) {
            out[i] = line(devices.get(i));
        }
        return out;
    }

    /** The route the call's sound takes now, as a line of {@link #routes}, or null. */
    static synchronized String route(Context context) {
        AudioDeviceInfo device = current(context.getSystemService(AudioManager.class));
        return device == null ? null : line(device);
    }

    /** Sends the call's sound through the device `id` until another is chosen or it goes. */
    static synchronized boolean setRoute(Context context, int id) {
        AudioManager audio = context.getSystemService(AudioManager.class);
        AudioDeviceInfo device = find(audio, id);
        if (device == null) {
            return false;
        }
        chosen = id;
        boolean done = apply(audio, device);
        if (Build.VERSION.SDK_INT < 31) {
            // The speakerphone tells no one it changed.
            List<VisoAudio> watching;
            synchronized (WATCHING) {
                watching = new ArrayList<>(WATCHING);
            }
            for (VisoAudio watch : watching) {
                watch.changed();
            }
        }
        return done;
    }

    private static String line(AudioDeviceInfo device) {
        CharSequence name = device.getProductName();
        return device.getId() + "\t" + device.getType() + "\t"
                + (name == null ? "" : name.toString().replace('\t', ' '));
    }

    private static AudioDeviceInfo find(AudioManager audio, int id) {
        for (AudioDeviceInfo device : callDevices(audio)) {
            if (device.getId() == id) {
                return device;
            }
        }
        return null;
    }

    private static boolean wired(int type) {
        return type == AudioDeviceInfo.TYPE_WIRED_HEADSET
                || type == AudioDeviceInfo.TYPE_WIRED_HEADPHONES
                || type == AudioDeviceInfo.TYPE_USB_HEADSET;
    }

    /**
     * The devices a call may take: those the system offers for communication; before API 31
     * the phone's own, a headset plugged in, which takes the earpiece's place, and a Bluetooth
     * headset.
     */
    private static List<AudioDeviceInfo> callDevices(AudioManager audio) {
        if (Build.VERSION.SDK_INT >= 31) {
            return audio.getAvailableCommunicationDevices();
        }
        List<AudioDeviceInfo> out = new ArrayList<>();
        boolean headset = false;
        for (AudioDeviceInfo device : audio.getDevices(AudioManager.GET_DEVICES_OUTPUTS)) {
            int type = device.getType();
            headset |= wired(type);
            if (type == AudioDeviceInfo.TYPE_BUILTIN_EARPIECE
                    || type == AudioDeviceInfo.TYPE_BUILTIN_SPEAKER || wired(type)
                    || type == AudioDeviceInfo.TYPE_BLUETOOTH_SCO) {
                out.add(device);
            }
        }
        if (headset) {
            List<AudioDeviceInfo> reachable = new ArrayList<>();
            for (AudioDeviceInfo device : out) {
                if (device.getType() != AudioDeviceInfo.TYPE_BUILTIN_EARPIECE) {
                    reachable.add(device);
                }
            }
            return reachable;
        }
        return out;
    }

    /** The device the call's sound takes now. */
    @SuppressWarnings("deprecation")
    private static AudioDeviceInfo current(AudioManager audio) {
        if (Build.VERSION.SDK_INT >= 31) {
            return audio.getCommunicationDevice();
        }
        List<AudioDeviceInfo> devices = callDevices(audio);
        int[] order = audio.isBluetoothScoOn()
                ? new int[] {AudioDeviceInfo.TYPE_BLUETOOTH_SCO}
                : audio.isSpeakerphoneOn()
                        ? new int[] {AudioDeviceInfo.TYPE_BUILTIN_SPEAKER}
                        : new int[] {AudioDeviceInfo.TYPE_WIRED_HEADSET,
                                AudioDeviceInfo.TYPE_WIRED_HEADPHONES,
                                AudioDeviceInfo.TYPE_USB_HEADSET,
                                AudioDeviceInfo.TYPE_BUILTIN_EARPIECE};
        for (int type : order) {
            for (AudioDeviceInfo device : devices) {
                if (device.getType() == type) {
                    return device;
                }
            }
        }
        return null;
    }

    /** Puts the call on `device`: whether the system took it. */
    @SuppressWarnings("deprecation")
    private static boolean apply(AudioManager audio, AudioDeviceInfo device) {
        if (Build.VERSION.SDK_INT >= 31) {
            return audio.setCommunicationDevice(device);
        }
        if (device.getType() == AudioDeviceInfo.TYPE_BLUETOOTH_SCO) {
            audio.setSpeakerphoneOn(false);
            audio.startBluetoothSco();
            audio.setBluetoothScoOn(true);
        } else {
            if (audio.isBluetoothScoOn()) {
                audio.setBluetoothScoOn(false);
                audio.stopBluetoothSco();
            }
            audio.setSpeakerphoneOn(device.getType() == AudioDeviceInfo.TYPE_BUILTIN_SPEAKER);
        }
        return true;
    }

    private static native void nativeChanged(long key);

    private static native void nativeAnswered(long key, boolean granted);

    private static native void nativeFocus(long key, int change);
}
