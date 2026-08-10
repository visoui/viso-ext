package dev.viso.auth;

import android.app.Activity;
import android.app.KeyguardManager;
import android.content.pm.PackageManager;
import android.hardware.biometrics.BiometricManager;
import android.hardware.biometrics.BiometricPrompt;
import android.os.Build;
import android.os.CancellationSignal;

import java.util.concurrent.Executor;

/**
 * The Android side of {@code viso-auth}: asks {@code BiometricManager} what the device can
 * verify its owner with, and shows the framework's {@code BiometricPrompt} (API 28 and later).
 * A prompt is answered through {@link #nativeDone}, carrying the token it was shown with.
 */
public final class VisoBiometric {
    // The outcome of a prompt, as the native side reads it.
    static final int OK = 0;
    static final int CANCELLED = 1;
    static final int DENIED = 2;
    static final int FAILED = 3;
    static final int UNSUPPORTED = 4;

    // Biometric states, in the low byte of an availability.
    static final int READY = 0;
    static final int NOT_ENROLLED = 1;
    static final int DISABLED = 3;
    static final int UNAVAILABLE = 4;
    /** The manifest does not declare {@code USE_BIOMETRIC}. */
    static final int UNDECLARED = 0xff;

    // Sensor kinds, in the second byte.
    static final int FINGERPRINT = 1;
    static final int FACE = 2;
    static final int IRIS = 4;

    /** The third byte: a passcode, PIN or pattern is set. */
    static final int PASSCODE = 1 << 16;

    // BiometricManager.Authenticators, which exist from API 30.
    private static final int BIOMETRIC_WEAK = 0xff;
    private static final int DEVICE_CREDENTIAL = 0x8000;
    // BiometricManager.BIOMETRIC_ERROR_SECURITY_UPDATE_REQUIRED, from API 31.
    private static final int SECURITY_UPDATE_REQUIRED = 15;

    /** The prompt showing, to take it away; touched on the main thread only. */
    private static Prompt showing;

    private VisoBiometric() {
    }

    /** What the device can verify the user with: a state, kinds and a passcode bit. */
    @SuppressWarnings("deprecation")
    static int availability(Activity activity) {
        if (Build.VERSION.SDK_INT < 28) {
            return UNAVAILABLE;
        }
        PackageManager packages = activity.getPackageManager();
        int kinds = 0;
        if (packages.hasSystemFeature(PackageManager.FEATURE_FINGERPRINT)) {
            kinds |= FINGERPRINT;
        }
        if (Build.VERSION.SDK_INT >= 29) {
            if (packages.hasSystemFeature(PackageManager.FEATURE_FACE)) {
                kinds |= FACE;
            }
            if (packages.hasSystemFeature(PackageManager.FEATURE_IRIS)) {
                kinds |= IRIS;
            }
        }
        KeyguardManager keyguard = activity.getSystemService(KeyguardManager.class);
        int passcode = keyguard != null && keyguard.isDeviceSecure() ? PASSCODE : 0;
        int state;
        if (Build.VERSION.SDK_INT >= 29) {
            BiometricManager manager = activity.getSystemService(BiometricManager.class);
            if (manager == null) {
                return UNAVAILABLE | kinds << 8 | passcode;
            }
            int answer;
            try {
                answer = Build.VERSION.SDK_INT >= 30
                        ? manager.canAuthenticate(BIOMETRIC_WEAK)
                        : manager.canAuthenticate();
            } catch (SecurityException undeclared) {
                return UNDECLARED;
            }
            switch (answer) {
                case BiometricManager.BIOMETRIC_SUCCESS:
                    state = READY;
                    break;
                case BiometricManager.BIOMETRIC_ERROR_NONE_ENROLLED:
                    state = NOT_ENROLLED;
                    break;
                case SECURITY_UPDATE_REQUIRED:
                    state = DISABLED;
                    break;
                default:
                    state = UNAVAILABLE;
            }
        } else {
            // API 28 cannot tell whether anything is enrolled; the prompt says.
            state = kinds != 0 ? READY : UNAVAILABLE;
        }
        return state | kinds << 8 | passcode;
    }

    /** Shows the prompt, on the activity's thread, replacing the one showing. */
    static void authenticate(Activity activity, long token, String title, String reason,
            boolean passcode) {
        activity.runOnUiThread(() -> {
            dismiss();
            if (Build.VERSION.SDK_INT < 28) {
                nativeDone(token, UNSUPPORTED, null);
                return;
            }
            Prompt prompt = new Prompt(token);
            try {
                show(activity, prompt, title, reason, passcode);
                showing = prompt;
            } catch (SecurityException undeclared) {
                prompt.finish(FAILED, "the manifest does not declare "
                        + "android.permission.USE_BIOMETRIC");
            } catch (RuntimeException error) {
                prompt.finish(FAILED, error.toString());
            }
        });
    }

    /** Takes the prompt showing away, on the activity's thread. */
    static void cancel(Activity activity) {
        activity.runOnUiThread(VisoBiometric::dismiss);
    }

    /** Takes the prompt showing away; it answers {@link #CANCELLED}. */
    private static void dismiss() {
        Prompt prompt = showing;
        showing = null;
        if (prompt != null) {
            prompt.signal.cancel();
            // The framework answers a cancelled prompt too; whichever comes first counts.
            prompt.finish(CANCELLED, null);
        }
    }

    @SuppressWarnings("deprecation")
    private static void show(Activity activity, Prompt prompt, String title, String reason,
            boolean passcode) {
        CharSequence heading = title != null
                ? title
                : activity.getApplicationInfo().loadLabel(activity.getPackageManager());
        BiometricPrompt.Builder builder = new BiometricPrompt.Builder(activity).setTitle(heading);
        if (!reason.isEmpty()) {
            builder.setDescription(reason);
        }
        KeyguardManager keyguard = activity.getSystemService(KeyguardManager.class);
        boolean credential = passcode && Build.VERSION.SDK_INT >= 29
                && keyguard != null && keyguard.isDeviceSecure();
        if (Build.VERSION.SDK_INT >= 30) {
            builder.setAllowedAuthenticators(
                    BIOMETRIC_WEAK | (credential ? DEVICE_CREDENTIAL : 0));
        } else if (credential) {
            builder.setDeviceCredentialAllowed(true);
        }
        Executor main = activity.getMainExecutor();
        if (!credential) {
            // Without the passcode, the prompt needs a button of the app's own.
            builder.setNegativeButton(activity.getString(android.R.string.cancel), main,
                    (dialog, which) -> prompt.finish(CANCELLED, null));
        }
        builder.build().authenticate(prompt.signal, main, prompt);
    }

    /** One prompt, answering its token once. */
    private static final class Prompt extends BiometricPrompt.AuthenticationCallback {
        final CancellationSignal signal = new CancellationSignal();
        private long token;

        Prompt(long token) {
            this.token = token;
        }

        synchronized void finish(int status, String message) {
            if (token != 0) {
                nativeDone(token, status, message);
                token = 0;
            }
            if (showing == this) {
                showing = null;
            }
        }

        @Override
        public void onAuthenticationSucceeded(BiometricPrompt.AuthenticationResult result) {
            finish(OK, null);
        }

        @Override
        public void onAuthenticationError(int code, CharSequence message) {
            finish(status(code), message == null ? null : message.toString());
        }

        // A finger or face not recognised: the prompt stays up for another try.
        @Override
        public void onAuthenticationFailed() {
        }

        @Override
        public void onAuthenticationHelp(int code, CharSequence message) {
        }
    }

    /** The outcome a {@code BiometricPrompt} error code stands for. */
    private static int status(int code) {
        switch (code) {
            case BiometricPrompt.BIOMETRIC_ERROR_CANCELED:
            case BiometricPrompt.BIOMETRIC_ERROR_USER_CANCELED:
            case BiometricPrompt.BIOMETRIC_ERROR_TIMEOUT:
            case 13: // BIOMETRIC_ERROR_NEGATIVE_BUTTON
                return CANCELLED;
            case BiometricPrompt.BIOMETRIC_ERROR_LOCKOUT:
            case BiometricPrompt.BIOMETRIC_ERROR_LOCKOUT_PERMANENT:
                return DENIED;
            case BiometricPrompt.BIOMETRIC_ERROR_HW_UNAVAILABLE:
            case BiometricPrompt.BIOMETRIC_ERROR_HW_NOT_PRESENT:
            case BiometricPrompt.BIOMETRIC_ERROR_NO_BIOMETRICS:
            case 14: // BIOMETRIC_ERROR_NO_DEVICE_CREDENTIAL
            case 15: // BIOMETRIC_ERROR_SECURITY_UPDATE_REQUIRED
                return UNSUPPORTED;
            default:
                return FAILED;
        }
    }

    /** Answers the prompt shown with {@code token}. */
    static native void nativeDone(long token, int status, String message);
}
