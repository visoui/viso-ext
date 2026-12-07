package dev.viso.call;

import android.content.BroadcastReceiver;
import android.content.Context;
import android.content.Intent;

/**
 * Hears the call notifications' Decline and Hang up; the manifest declares it unexported, so
 * only the app's own notifications reach it.
 */
public final class VisoCallReceiver extends BroadcastReceiver {
    /** Declines the call ringing, or hangs up the one under way. */
    static final String END = "dev.viso.call.END";

    @Override
    public void onReceive(Context context, Intent intent) {
        if (!END.equals(intent.getAction())) {
            return;
        }
        VisoCall.init(context);
        VisoCallConnection call = VisoCall.call(intent.getStringExtra(VisoCall.ID));
        if (call != null) {
            VisoCall.end(call);
        }
    }
}
