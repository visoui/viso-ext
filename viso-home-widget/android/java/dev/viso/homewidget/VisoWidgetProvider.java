package dev.viso.homewidget;

import android.app.AlarmManager;
import android.app.PendingIntent;
import android.appwidget.AppWidgetManager;
import android.appwidget.AppWidgetProvider;
import android.content.ComponentName;
import android.content.Context;
import android.content.Intent;
import android.graphics.Bitmap;
import android.graphics.BitmapFactory;
import android.os.Bundle;
import android.view.View;
import android.widget.RemoteViews;

import org.json.JSONArray;
import org.json.JSONObject;

import java.io.File;

/**
 * The crate's widget: draws the entry of the kind {@code viso} in effect now, and sets an alarm
 * for the next one's instant, when it draws again.
 */
public final class VisoWidgetProvider extends AppWidgetProvider {
    /** The alarm's action: the next entry's instant came. */
    private static final String NEXT = "dev.viso.homewidget.NEXT";
    /** The longest side, in pixels, of a picture a widget draws. */
    private static final int PICTURE_SIDE = 1024;

    @Override
    public void onUpdate(Context context, AppWidgetManager manager, int[] ids) {
        draw(context, manager, ids);
    }

    @Override
    public void onAppWidgetOptionsChanged(Context context, AppWidgetManager manager, int id,
            Bundle options) {
        draw(context, manager, new int[] {id});
    }

    @Override
    public void onReceive(Context context, Intent intent) {
        if (NEXT.equals(intent.getAction())) {
            AppWidgetManager manager = AppWidgetManager.getInstance(context);
            draw(context, manager,
                    manager.getAppWidgetIds(new ComponentName(context, VisoWidgetProvider.class)));
            return;
        }
        super.onReceive(context, intent);
    }

    private static void draw(Context context, AppWidgetManager manager, int[] ids) {
        if (ids.length == 0) {
            return;
        }
        JSONArray entries = VisoHomeWidget.entries(context, VisoHomeWidget.TEMPLATE);
        long now = System.currentTimeMillis();
        JSONObject shown = null;
        long next = Long.MAX_VALUE;
        for (int i = 0; i < entries.length(); i++) {
            JSONObject entry = entries.optJSONObject(i);
            if (entry == null) {
                continue;
            }
            long at = entry.optLong("at", 0);
            if (at <= now) {
                shown = entry;
            } else {
                next = Math.min(next, at);
            }
        }
        RemoteViews views = views(context, shown);
        for (int id : ids) {
            manager.updateAppWidget(id, views);
        }
        schedule(context, next);
    }

    /** The widget drawing {@code entry}, or the app's name when there is none. */
    private static RemoteViews views(Context context, JSONObject entry) {
        RemoteViews views = new RemoteViews(context.getPackageName(), R.layout.viso_widget);
        JSONObject shown = entry != null ? entry : new JSONObject();
        String title = shown.optString("title", null);
        String value = shown.optString("value", null);
        String subtitle = shown.optString("subtitle", null);
        Bitmap picture = picture(context, shown.optString("image", null));
        if (title == null && value == null && subtitle == null && picture == null) {
            title = String.valueOf(context.getPackageManager()
                    .getApplicationLabel(context.getApplicationInfo()));
        }
        int foreground = VisoHomeWidget.color(shown.optString("foreground", null), 0);
        for (int[] part : new int[][] {
                {R.id.viso_widget_title, 0}, {R.id.viso_widget_value, 1},
                {R.id.viso_widget_subtitle, 2}}) {
            String text = part[1] == 0 ? title : part[1] == 1 ? value : subtitle;
            views.setTextViewText(part[0], text == null ? "" : text);
            views.setViewVisibility(part[0], text == null ? View.GONE : View.VISIBLE);
            if (foreground != 0) {
                views.setTextColor(part[0], foreground);
            }
        }
        int background = VisoHomeWidget.color(shown.optString("background", null), 0);
        if (background != 0) {
            views.setInt(R.id.viso_widget_backdrop, "setColorFilter", background);
        }
        if (picture != null) {
            views.setImageViewBitmap(R.id.viso_widget_image, picture);
            views.setViewVisibility(R.id.viso_widget_image, View.VISIBLE);
        }
        PendingIntent open = VisoHomeWidget.opening(context, shown.optString("link", null), 0);
        if (open != null) {
            views.setOnClickPendingIntent(R.id.viso_widget_root, open);
        }
        return views;
    }

    /** The entry's picture, at most {@link #PICTURE_SIDE} pixels a side; none if unreadable. */
    private static Bitmap picture(Context context, String name) {
        if (name == null) {
            return null;
        }
        File file = new File(new File(context.getFilesDir(), VisoHomeWidget.PICTURES), name);
        BitmapFactory.Options bounds = new BitmapFactory.Options();
        bounds.inJustDecodeBounds = true;
        BitmapFactory.decodeFile(file.getPath(), bounds);
        int side = Math.max(bounds.outWidth, bounds.outHeight);
        if (side <= 0) {
            return null;
        }
        BitmapFactory.Options sampled = new BitmapFactory.Options();
        sampled.inSampleSize = 1;
        while (side / sampled.inSampleSize > PICTURE_SIDE) {
            sampled.inSampleSize *= 2;
        }
        return BitmapFactory.decodeFile(file.getPath(), sampled);
    }

    /** Draws again at {@code at}, when an entry's instant comes; none after the last. */
    private static void schedule(Context context, long at) {
        AlarmManager alarms = context.getSystemService(AlarmManager.class);
        if (alarms == null) {
            return;
        }
        Intent next = new Intent(NEXT).setComponent(
                new ComponentName(context, VisoWidgetProvider.class));
        PendingIntent pending = PendingIntent.getBroadcast(context, 0, next,
                PendingIntent.FLAG_IMMUTABLE | PendingIntent.FLAG_UPDATE_CURRENT);
        if (at == Long.MAX_VALUE) {
            alarms.cancel(pending);
        } else {
            alarms.set(AlarmManager.RTC, at, pending);
        }
    }
}
