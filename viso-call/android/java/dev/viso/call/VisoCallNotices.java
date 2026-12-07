package dev.viso.call;

import android.app.Notification;
import android.app.NotificationChannel;
import android.app.NotificationManager;
import android.app.PendingIntent;
import android.app.Person;
import android.content.Context;
import android.content.Intent;
import android.graphics.drawable.Icon;
import android.media.AudioAttributes;
import android.net.Uri;
import android.os.Build;
import android.provider.Settings;
import android.service.notification.StatusBarNotification;

/**
 * The calls' notifications: a call ringing, full-screen over the lock screen and with Answer
 * and Decline, ringing with the app's ringtone or the system's until it is answered, declined
 * or silenced; and the call under way, which the foreground service shows.
 */
final class VisoCallNotices {
    private static final String RING = "dev.viso.call.ring";
    private static final String QUIET = "dev.viso.call.quiet";
    private static final String ONGOING = "dev.viso.call.ongoing";
    /** The ringing notifications' id; each call's is tagged with the call's id. */
    private static final int RINGING = 0x5643_0001;
    /** The ongoing notification's id, the foreground service's. */
    static final int UNDER_WAY = 0x5643_0002;

    // What a call's pending intents do, apart in their request codes.
    private static final int OPEN = 0;
    private static final int ANSWER = 1;
    private static final int END = 2;

    private VisoCallNotices() {}

    /** Shows the call ringing; `quiet` once the system silenced it. */
    @SuppressWarnings("deprecation")
    static void ring(Context app, VisoCallConnection call, boolean quiet) {
        NotificationManager manager = app.getSystemService(NotificationManager.class);
        if (manager == null) {
            return;
        }
        VisoCall.Config config = VisoCall.config();
        String channel = quiet ? quietChannel(manager) : ringChannel(app, manager, config);
        PendingIntent open = activity(app, call, false);
        PendingIntent answer = activity(app, call, true);
        PendingIntent decline = ending(app, call);
        Notification.Builder builder = new Notification.Builder(app, channel)
                .setSmallIcon(icon(app, config, android.R.drawable.sym_call_incoming))
                .setContentTitle(call.caller)
                .setContentText(call.video ? "Incoming video call" : "Incoming call")
                .setSubText(config.label)
                .setCategory(Notification.CATEGORY_CALL)
                .setVisibility(Notification.VISIBILITY_PUBLIC)
                .setOngoing(true)
                .setOnlyAlertOnce(quiet);
        if (open != null) {
            builder.setContentIntent(open).setFullScreenIntent(open, true);
        }
        Notification.Builder plain = builder;
        if (Build.VERSION.SDK_INT >= 31 && open != null && answer != null) {
            Notification.Builder styled = builder.setStyle(
                    Notification.CallStyle.forIncomingCall(person(call), decline, answer)
                            .setIsVideo(call.video));
            if (post(manager, call.id, styled.build(), quiet)) {
                return;
            }
            plain = builder.setStyle(null);
        }
        plain.setPriority(Notification.PRIORITY_MAX)
                .addAction(action(app, android.R.drawable.ic_menu_close_clear_cancel, "Decline",
                        decline));
        if (answer != null) {
            plain.addAction(action(app, android.R.drawable.sym_action_call, "Answer", answer));
        }
        post(manager, call.id, plain.build(), quiet);
    }

    private static boolean post(NotificationManager manager, String tag, Notification notice,
            boolean quiet) {
        if (!quiet) {
            notice.flags |= Notification.FLAG_INSISTENT;
        }
        try {
            manager.notify(tag, RINGING, notice);
            return true;
        } catch (RuntimeException refused) {
            return false;
        }
    }

    /** The call no longer rings: its notification goes, and its sound with it. */
    static void stopRinging(Context app, VisoCallConnection call) {
        NotificationManager manager = app.getSystemService(NotificationManager.class);
        if (manager != null) {
            manager.cancel(call.id, RINGING);
        }
    }

    /** Takes down what a past process left ringing: its calls went with it. */
    static void clearStale(Context app) {
        NotificationManager manager = app.getSystemService(NotificationManager.class);
        if (manager == null) {
            return;
        }
        try {
            for (StatusBarNotification notice : manager.getActiveNotifications()) {
                if (notice.getId() == RINGING) {
                    manager.cancel(notice.getTag(), RINGING);
                }
            }
        } catch (RuntimeException unavailable) {
            // Nothing to take down.
        }
    }

    /** The notification of the call under way, with Hang up, counting its time. */
    static Notification ongoing(Context app, VisoCallConnection call) {
        NotificationManager manager = app.getSystemService(NotificationManager.class);
        VisoCall.Config config = VisoCall.config();
        Notification.Builder builder = new Notification.Builder(app, ongoingChannel(manager))
                .setSmallIcon(icon(app, config, android.R.drawable.sym_action_call))
                .setContentTitle(call == null ? config.label : call.caller)
                .setContentText(call != null && call.video ? "Video call" : "Call")
                .setSubText(config.label)
                .setCategory(Notification.CATEGORY_CALL)
                .setVisibility(Notification.VISIBILITY_PUBLIC)
                .setOngoing(true);
        if (call == null) {
            return builder.build();
        }
        builder.setWhen(call.since).setShowWhen(true).setUsesChronometer(true);
        PendingIntent open = activity(app, call, false);
        if (open != null) {
            builder.setContentIntent(open);
        }
        PendingIntent hangUp = ending(app, call);
        if (Build.VERSION.SDK_INT >= 31) {
            builder.setForegroundServiceBehavior(Notification.FOREGROUND_SERVICE_IMMEDIATE)
                    .setStyle(Notification.CallStyle.forOngoingCall(person(call), hangUp)
                            .setIsVideo(call.video));
        } else {
            builder.addAction(action(app, android.R.drawable.ic_menu_close_clear_cancel,
                    "Hang up", hangUp));
        }
        return builder.build();
    }

    /** The channel calls ring on: the ringtone the app names, else the system's. */
    private static String ringChannel(Context app, NotificationManager manager,
            VisoCall.Config config) {
        String id = RING;
        Uri sound = Settings.System.DEFAULT_RINGTONE_URI;
        if (config.ringtone != null) {
            String name = config.ringtone;
            int dot = name.lastIndexOf('.');
            if (dot > 0) {
                name = name.substring(0, dot);
            }
            int resource = app.getResources().getIdentifier(name, "raw", app.getPackageName());
            if (resource != 0) {
                // A channel's sound is fixed once made: another ringtone is another channel.
                id = RING + "." + name;
                sound = Uri.parse("android.resource://" + app.getPackageName() + "/" + resource);
            }
        }
        if (manager.getNotificationChannel(id) == null) {
            NotificationChannel channel = new NotificationChannel(id, "Incoming calls",
                    NotificationManager.IMPORTANCE_HIGH);
            channel.setSound(sound, new AudioAttributes.Builder()
                    .setUsage(AudioAttributes.USAGE_NOTIFICATION_RINGTONE)
                    .setContentType(AudioAttributes.CONTENT_TYPE_SONIFICATION)
                    .build());
            channel.enableVibration(true);
            channel.setVibrationPattern(new long[] {0, 1000, 1000});
            channel.setLockscreenVisibility(Notification.VISIBILITY_PUBLIC);
            manager.createNotificationChannel(channel);
        }
        return id;
    }

    /** The channel a silenced call goes on ringing on, without a sound. */
    private static String quietChannel(NotificationManager manager) {
        if (manager.getNotificationChannel(QUIET) == null) {
            NotificationChannel channel = new NotificationChannel(QUIET, "Silenced calls",
                    NotificationManager.IMPORTANCE_HIGH);
            channel.setSound(null, null);
            channel.enableVibration(false);
            channel.setLockscreenVisibility(Notification.VISIBILITY_PUBLIC);
            manager.createNotificationChannel(channel);
        }
        return QUIET;
    }

    private static String ongoingChannel(NotificationManager manager) {
        if (manager != null && manager.getNotificationChannel(ONGOING) == null) {
            NotificationChannel channel = new NotificationChannel(ONGOING, "Ongoing calls",
                    NotificationManager.IMPORTANCE_DEFAULT);
            channel.setSound(null, null);
            channel.enableVibration(false);
            channel.setLockscreenVisibility(Notification.VISIBILITY_PUBLIC);
            manager.createNotificationChannel(channel);
        }
        return ONGOING;
    }

    /** The status bar icon: the app's call icon, a template its alpha draws, else the system's. */
    private static Icon icon(Context app, VisoCall.Config config, int fallback) {
        if (config.icon != null) {
            return Icon.createWithData(config.icon, 0, config.icon.length);
        }
        return Icon.createWithResource(app, fallback);
    }

    private static Person person(VisoCallConnection call) {
        return new Person.Builder().setName(call.caller).setImportant(true).build();
    }

    private static Notification.Action action(Context app, int icon, String title,
            PendingIntent intent) {
        return new Notification.Action.Builder(Icon.createWithResource(app, icon), title, intent)
                .build();
    }

    private static int code(VisoCallConnection call, int what) {
        return (call.id.hashCode() & 0x0fff_ffff) << 2 | what;
    }

    /** Opens the app's launch activity for the call: to show it, or to answer it. */
    private static PendingIntent activity(Context app, VisoCallConnection call, boolean answer) {
        Intent open = VisoCall.opening(app, call.id, answer);
        if (open == null) {
            return null;
        }
        return PendingIntent.getActivity(app, code(call, answer ? ANSWER : OPEN), open,
                PendingIntent.FLAG_IMMUTABLE | PendingIntent.FLAG_UPDATE_CURRENT);
    }

    /** Declines the call ringing, or hangs it up, through the app's receiver. */
    private static PendingIntent ending(Context app, VisoCallConnection call) {
        Intent end = new Intent(VisoCallReceiver.END)
                .setClass(app, VisoCallReceiver.class)
                .putExtra(VisoCall.ID, call.id);
        return PendingIntent.getBroadcast(app, code(call, END), end,
                PendingIntent.FLAG_IMMUTABLE | PendingIntent.FLAG_UPDATE_CURRENT);
    }
}
