package dev.viso.call;

import android.Manifest;
import android.app.Notification;
import android.app.Service;
import android.content.Context;
import android.content.Intent;
import android.content.pm.PackageManager;
import android.content.pm.ServiceInfo;
import android.os.Build;
import android.os.IBinder;

/**
 * The foreground service that keeps the app going, and its microphone and camera, while a call
 * is under way: from the first answered or placed until the last ends, showing the ongoing call.
 * It runs as a phone call, and takes the microphone and the camera where the user let the app
 * and the system lets a service take them then.
 */
public final class VisoCallForeground extends Service {
    // Main thread only.
    private static VisoCallForeground running;
    /** Whether a call is under way. */
    private static boolean wanted;
    /** Whether a start was asked for and the service has not come yet. */
    private static boolean starting;

    /** A call is under way, or none is; called again as the calls change. */
    static void want(Context app, boolean on) {
        wanted = on;
        if (running != null) {
            if (on) {
                running.show();
            } else {
                running.finish();
            }
            return;
        }
        if (!on || starting) {
            return;
        }
        try {
            app.startForegroundService(new Intent(app, VisoCallForeground.class));
            starting = true;
        } catch (RuntimeException refused) {
            // Started from the background where the system does not allow it: the call goes
            // on without, until the app comes to the front and asks again.
        }
    }

    @Override
    public int onStartCommand(Intent intent, int flags, int id) {
        VisoCall.init(this);
        starting = false;
        running = this;
        // The system wants the service in the foreground, even to end it at once.
        show();
        if (!wanted) {
            finish();
        }
        return START_NOT_STICKY;
    }

    @Override
    public void onDestroy() {
        if (running == this) {
            running = null;
        }
        super.onDestroy();
    }

    @Override
    public IBinder onBind(Intent intent) {
        return null;
    }

    private void show() {
        VisoCallConnection call = VisoCall.ongoing();
        Notification notice = VisoCallNotices.ongoing(this, call);
        if (Build.VERSION.SDK_INT < 29) {
            startForeground(VisoCallNotices.UNDER_WAY, notice);
            return;
        }
        int types = ServiceInfo.FOREGROUND_SERVICE_TYPE_PHONE_CALL;
        if (Build.VERSION.SDK_INT >= 30) {
            if (granted(Manifest.permission.RECORD_AUDIO)) {
                types |= ServiceInfo.FOREGROUND_SERVICE_TYPE_MICROPHONE;
            }
            if (call != null && call.video && granted(Manifest.permission.CAMERA)) {
                types |= ServiceInfo.FOREGROUND_SERVICE_TYPE_CAMERA;
            }
        }
        try {
            startForeground(VisoCallNotices.UNDER_WAY, notice, types);
        } catch (RuntimeException refused) {
            // The microphone and the camera are not the app's from the background.
            try {
                startForeground(VisoCallNotices.UNDER_WAY, notice,
                        ServiceInfo.FOREGROUND_SERVICE_TYPE_PHONE_CALL);
            } catch (RuntimeException still) {
                stopSelf();
            }
        }
    }

    private boolean granted(String permission) {
        return checkSelfPermission(permission) == PackageManager.PERMISSION_GRANTED;
    }

    private void finish() {
        stopForeground(STOP_FOREGROUND_REMOVE);
        stopSelf();
        running = null;
    }
}
