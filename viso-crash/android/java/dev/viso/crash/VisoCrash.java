package dev.viso.crash;

import android.app.ActivityManager;
import android.app.ApplicationExitInfo;
import android.content.Context;
import android.os.Build;
import java.io.ByteArrayOutputStream;
import java.io.IOException;
import java.io.InputStream;
import java.io.PrintWriter;
import java.io.StringWriter;
import java.util.List;

/**
 * viso-crash's Java: a report of each Java exception no one caught, and the
 * crashes and ANRs the system recorded of earlier runs. Its natives are in
 * the app's library, found by name.
 */
public final class VisoCrash {
    /** The most of a trace read: an ANR's traces of every thread can be large. */
    private static final int MOST = 4 << 20;

    private VisoCrash() {}

    /** A Java exception no one caught, on {@code thread}. */
    static native void nativeException(String thread, String message, String trace);

    /** An end the system recorded: its reason, when, of which process. */
    static native void nativeExit(
            int reason, long timestamp, int pid, int status, String description, byte[] trace);

    /** Writes a report of each Java exception no one caught, then hands it on. */
    public static void install() {
        final Thread.UncaughtExceptionHandler previous = Thread.getDefaultUncaughtExceptionHandler();
        Thread.setDefaultUncaughtExceptionHandler((thread, error) -> {
            try {
                StringWriter text = new StringWriter();
                error.printStackTrace(new PrintWriter(text));
                nativeException(thread.getName(), String.valueOf(error), text.toString());
            } catch (Throwable ignored) {
                // The report is lost; the app still ends as it would have.
            }
            if (previous != null) {
                previous.uncaughtException(thread, error);
            } else {
                android.os.Process.killProcess(android.os.Process.myPid());
                System.exit(10);
            }
        });
    }

    /**
     * Tells of each native crash and ANR the system recorded after {@code since}, in
     * milliseconds since 1970: the latest it recorded, which the next call passes.
     */
    public static long exits(Context context, long since) {
        if (Build.VERSION.SDK_INT < 30) {
            return since;
        }
        ActivityManager manager = context.getSystemService(ActivityManager.class);
        if (manager == null) {
            return since;
        }
        List<ApplicationExitInfo> exits = manager.getHistoricalProcessExitReasons(null, 0, 0);
        long latest = since;
        for (ApplicationExitInfo exit : exits) {
            long at = exit.getTimestamp();
            if (at <= since) {
                continue;
            }
            latest = Math.max(latest, at);
            int reason = exit.getReason();
            if (reason != ApplicationExitInfo.REASON_CRASH_NATIVE
                    && reason != ApplicationExitInfo.REASON_ANR) {
                continue;
            }
            byte[] trace = null;
            try (InputStream in = exit.getTraceInputStream()) {
                if (in != null) {
                    trace = read(in);
                }
            } catch (IOException | RuntimeException ignored) {
                // Told of without its trace.
            }
            nativeExit(reason, at, exit.getPid(), exit.getStatus(), exit.getDescription(), trace);
        }
        return latest;
    }

    private static byte[] read(InputStream in) throws IOException {
        ByteArrayOutputStream out = new ByteArrayOutputStream();
        byte[] chunk = new byte[16384];
        int n;
        while ((n = in.read(chunk)) > 0 && out.size() < MOST) {
            out.write(chunk, 0, n);
        }
        return out.toByteArray();
    }
}
