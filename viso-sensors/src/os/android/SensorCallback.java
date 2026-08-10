package viso.sensors;

import android.content.Context;
import android.hardware.Sensor;
import android.hardware.SensorEvent;
import android.hardware.SensorEventListener;
import android.hardware.SensorManager;
import android.os.SystemClock;

import java.util.HashMap;
import java.util.Map;

/**
 * Bridges Android's {@link SensorManager} to the Rust `viso-sensors` crate.
 *
 * <p>Each sensor stream is driven by a {@link SensorEventListener} registered
 * against a framework sensor type. Readings are forwarded to the native side
 * through {@link #rustSensorEvent}, tagged with the {@code long} id the Rust side
 * registered the stream's handler under. The listener is keyed by that same id
 * so it can be unregistered when the Rust {@code Subscription} drops; a reading
 * for an id the Rust side no longer knows is ignored there.
 *
 * <p>Uses only public framework APIs, so it can be bundled as a plain dex and
 * loaded via {@code InMemoryDexClassLoader}.
 */
public final class SensorCallback {

    // Sensor kinds, mirrored by the SENSOR_* constants on the Rust side.
    public static final int SENSOR_ACCELEROMETER = 0;
    public static final int SENSOR_USER_ACCELEROMETER = 1;
    public static final int SENSOR_GYROSCOPE = 2;
    public static final int SENSOR_MAGNETOMETER = 3;
    public static final int SENSOR_BAROMETER = 4;
    public static final int SENSOR_LIGHT = 5;

    // Live listeners, keyed by the Rust stream id that owns each one.
    private static final Map<Long, SensorEventListener> LISTENERS = new HashMap<>();

    private SensorCallback() {}

    /** Maps our sensor kind to the framework's {@code Sensor.TYPE_*}. */
    private static int frameworkType(int kind) {
        switch (kind) {
            case SENSOR_ACCELEROMETER:
                return Sensor.TYPE_ACCELEROMETER;
            case SENSOR_USER_ACCELEROMETER:
                return Sensor.TYPE_LINEAR_ACCELERATION;
            case SENSOR_GYROSCOPE:
                return Sensor.TYPE_GYROSCOPE;
            case SENSOR_MAGNETOMETER:
                return Sensor.TYPE_MAGNETIC_FIELD;
            case SENSOR_BAROMETER:
                return Sensor.TYPE_PRESSURE;
            case SENSOR_LIGHT:
                return Sensor.TYPE_LIGHT;
            default:
                return -1;
        }
    }

    /**
     * The application's {@link SensorManager}. Each context has its own, and a
     * listener can only be unregistered from the one it was registered with, so
     * the application's is used: it outlives any activity, including the one
     * current when the stream started.
     */
    private static SensorManager sensorManager(Context context) {
        return (SensorManager) context.getApplicationContext()
                .getSystemService(Context.SENSOR_SERVICE);
    }

    /**
     * Starts a sensor stream.
     *
     * @param context           the application context, used to reach the
     *                          {@link SensorManager}.
     * @param kind              one of the {@code SENSOR_*} constants.
     * @param samplingPeriodMicros sampling period hint, in microseconds.
     * @param streamId          id of the Rust handler for this stream.
     * @return {@code true} if the sensor exists and the listener was registered,
     *         {@code false} if the device has no such sensor.
     */
    public static boolean startStream(
            Context context, int kind, int samplingPeriodMicros, final long streamId) {
        SensorManager manager = sensorManager(context);
        if (manager == null) {
            return false;
        }
        Sensor sensor = manager.getDefaultSensor(frameworkType(kind));
        if (sensor == null) {
            return false;
        }

        // Convert the device-boot-relative event timestamps to microseconds since
        // the Unix epoch. Computed once per stream, mirroring the Flutter plugin.
        final long timestampMicroAtBoot =
                System.currentTimeMillis() * 1000L - SystemClock.elapsedRealtimeNanos() / 1000L;

        SensorEventListener listener = new SensorEventListener() {
            @Override
            public void onAccuracyChanged(Sensor sensor, int accuracy) {}

            @Override
            public void onSensorChanged(SensorEvent event) {
                double[] values = new double[event.values.length];
                for (int i = 0; i < event.values.length; i++) {
                    values[i] = event.values[i];
                }
                long timestampMicro = timestampMicroAtBoot + (event.timestamp / 1000L);
                rustSensorEvent(streamId, values, timestampMicro);
            }
        };

        // Android rejects sampling periods of 1-3 µs (reserved), so coerce them to
        // 0 ("fastest"), matching the Flutter plugin's behaviour.
        int period = samplingPeriodMicros;
        if (period >= 1 && period <= 3) {
            period = 0;
        }

        synchronized (LISTENERS) {
            LISTENERS.put(streamId, listener);
        }
        manager.registerListener(listener, sensor, period);
        return true;
    }

    /**
     * Stops the sensor stream identified by {@code streamId}, unregistering its
     * listener. A no-op if the stream is unknown.
     */
    public static void stopStream(Context context, long streamId) {
        SensorEventListener listener;
        synchronized (LISTENERS) {
            listener = LISTENERS.remove(streamId);
        }
        if (listener == null) {
            return;
        }
        SensorManager manager = sensorManager(context);
        if (manager != null) {
            manager.unregisterListener(listener);
        }
    }

    /**
     * Delivers a reading to the Rust side.
     *
     * @param streamId       id of the Rust handler for this stream.
     * @param values         the sensor's axis values (3 for vector sensors, 1 for
     *                       the barometer and the light sensor).
     * @param timestampMicro microseconds since the Unix epoch.
     */
    private static native void rustSensorEvent(long streamId, double[] values, long timestampMicro);
}
