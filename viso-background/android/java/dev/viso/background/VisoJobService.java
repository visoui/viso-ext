package dev.viso.background;

import android.app.job.JobInfo;
import android.app.job.JobParameters;
import android.app.job.JobScheduler;
import android.app.job.JobService;
import android.content.ComponentName;
import android.content.Context;
import android.content.pm.ActivityInfo;
import android.content.pm.PackageManager;
import android.os.Bundle;
import android.os.PersistableBundle;

import java.util.HashMap;
import java.util.Map;

/**
 * The Android side of {@code viso-background}: schedules the app's tasks with
 * {@code JobScheduler} and runs them as this job service, which the app's manifest declares.
 * A job started while the app is closed loads the app's library first; the task's handler
 * runs natively, and finishes the job through {@link #finish}.
 */
public final class VisoJobService extends JobService {
    // The outcome of a schedule, as the native side reads it.
    static final int OK = 0;
    static final int FAILED = 3;
    static final int UNDECLARED = 5;

    /** The extra naming a job's task. */
    private static final String ID = "dev.viso.background.id";
    /** The launcher activity, whose meta-data names the app's library. */
    private static final String ACTIVITY = "dev.viso.VisoActivity";
    private static final String LIBRARY = "dev.viso.lib_name";

    private static final class Running {
        final JobService service;
        final JobParameters params;

        Running(JobService service, JobParameters params) {
            this.service = service;
            this.params = params;
        }
    }

    /** The jobs whose tasks run, by job id. */
    private static final Map<Integer, Running> RUNNING = new HashMap<>();
    /** The application, kept to schedule from a task run with no activity. */
    private static volatile Context application;
    private static boolean loaded;

    @Override
    public boolean onStartJob(JobParameters params) {
        application = getApplicationContext();
        String id = params.getExtras().getString(ID);
        if (id == null || !load(this)) {
            return false;
        }
        int job = params.getJobId();
        synchronized (RUNNING) {
            RUNNING.put(job, new Running(this, params));
        }
        if (!nativeRun(id, job)) {
            synchronized (RUNNING) {
                RUNNING.remove(job);
            }
            return false;
        }
        return true;
    }

    @Override
    public boolean onStopJob(JobParameters params) {
        boolean running;
        synchronized (RUNNING) {
            running = RUNNING.remove(params.getJobId()) != null;
        }
        if (running) {
            nativeStop(params.getJobId());
        }
        // Run it again later, by its backoff or its period.
        return true;
    }

    /** The task of {@code job} finished; from the native side, on any thread. */
    static void finish(int job, boolean success) {
        Running running;
        synchronized (RUNNING) {
            running = RUNNING.remove(job);
        }
        if (running != null) {
            // A one-off task that failed runs again after a backoff.
            running.service.jobFinished(running.params, !success);
        }
    }

    /** Schedules the task {@code id}, replacing its earlier request. */
    static int schedule(Context context, String id, long delay, long interval, int network,
            boolean charging) {
        Context app = app(context);
        JobScheduler scheduler = app == null ? null : app.getSystemService(JobScheduler.class);
        if (scheduler == null) {
            return FAILED;
        }
        PersistableBundle extras = new PersistableBundle();
        extras.putString(ID, id);
        JobInfo.Builder job = new JobInfo.Builder(job(id),
                new ComponentName(app, VisoJobService.class))
                .setExtras(extras)
                .setRequiredNetworkType(network)
                .setRequiresCharging(charging);
        if (interval > 0) {
            job.setPeriodic(Math.max(interval, JobInfo.getMinPeriodMillis()));
        } else {
            job.setMinimumLatency(delay);
        }
        if (app.checkSelfPermission("android.permission.RECEIVE_BOOT_COMPLETED")
                == PackageManager.PERMISSION_GRANTED) {
            job.setPersisted(true);
        }
        try {
            return scheduler.schedule(job.build()) == JobScheduler.RESULT_SUCCESS ? OK : FAILED;
        } catch (IllegalArgumentException | SecurityException undeclared) {
            return UNDECLARED;
        }
    }

    /** Withdraws the task {@code id}. */
    static void cancel(Context context, String id) {
        Context app = app(context);
        JobScheduler scheduler = app == null ? null : app.getSystemService(JobScheduler.class);
        if (scheduler != null) {
            scheduler.cancel(job(id));
        }
    }

    /** Withdraws every task the app scheduled. */
    static void cancelAll(Context context) {
        Context app = app(context);
        JobScheduler scheduler = app == null ? null : app.getSystemService(JobScheduler.class);
        if (scheduler == null) {
            return;
        }
        for (JobInfo job : scheduler.getAllPendingJobs()) {
            if (job.getService().getClassName().equals(VisoJobService.class.getName())) {
                scheduler.cancel(job.getId());
            }
        }
    }

    /** The job id of the task {@code id}. */
    private static int job(String id) {
        return ("viso-background:" + id).hashCode();
    }

    private static Context app(Context context) {
        return context != null ? context.getApplicationContext() : application;
    }

    /** Loads the app's library, as its activity names it; a loaded one stays. */
    private static synchronized boolean load(Context context) {
        if (loaded) {
            return true;
        }
        String name = "main";
        try {
            ActivityInfo info = context.getPackageManager().getActivityInfo(
                    new ComponentName(context, ACTIVITY), PackageManager.GET_META_DATA);
            Bundle meta = info.metaData;
            if (meta != null && meta.getString(LIBRARY) != null) {
                name = meta.getString(LIBRARY);
            }
        } catch (PackageManager.NameNotFoundException noActivity) {
            // Not a Viso app: try the default name.
        }
        try {
            System.loadLibrary(name);
            loaded = true;
        } catch (UnsatisfiedLinkError missing) {
            return false;
        }
        return true;
    }

    /** Runs the task {@code id} for {@code job}; false when no handler is registered. */
    static native boolean nativeRun(String id, int job);

    /** The system stopped {@code job} before it finished. */
    static native void nativeStop(int job);
}
