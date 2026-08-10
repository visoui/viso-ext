package dev.viso;

import android.app.Activity;
import android.content.Intent;

/**
 * What the notification class compiles against of the framework's activity, which the
 * app's APK carries: the class loader the notification dex is loaded under finds
 * the real one. Not packed into the dex.
 */
public class VisoActivity extends Activity {
    public interface Results {
        void onActivityResult(Activity activity, int request, int result, Intent data);

        void onRequestPermissionsResult(Activity activity, int request, String[] permissions,
                int[] grants);
    }

    public static void addResults(Results receiver) {}
}
