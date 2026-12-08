package dev.viso.push;

import android.app.Activity;
import android.content.BroadcastReceiver;
import android.content.Context;
import android.content.Intent;
import android.os.Bundle;

/**
 * Hears the messages Google Play services delivers from FCM; the app's manifest declares it,
 * guarded by {@code com.google.android.c2dm.permission.SEND}.
 */
public final class VisoPushReceiver extends BroadcastReceiver {
    private static final String RECEIVE = "com.google.android.c2dm.intent.RECEIVE";

    @Override
    public void onReceive(Context context, Intent intent) {
        if (!RECEIVE.equals(intent.getAction())) {
            return;
        }
        if (isOrderedBroadcast()) {
            setResultCode(Activity.RESULT_OK);
        }
        Bundle extras = intent.getExtras();
        // Held while a notification's picture is fetched.
        PendingResult pending = goAsync();
        VisoPush.received(context.getApplicationContext(),
                extras == null ? new Bundle() : extras, pending::finish);
    }
}
