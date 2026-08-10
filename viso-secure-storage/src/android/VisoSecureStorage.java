package dev.viso.securestorage;

import android.content.Context;
import android.content.SharedPreferences;
import android.security.keystore.KeyGenParameterSpec;
import android.security.keystore.KeyProperties;
import android.util.Base64;

import java.nio.charset.StandardCharsets;
import java.security.KeyStore;
import java.util.HashMap;
import java.util.Map;
import java.util.concurrent.ExecutorService;
import java.util.concurrent.Executors;

import javax.crypto.AEADBadTagException;
import javax.crypto.Cipher;
import javax.crypto.KeyGenerator;
import javax.crypto.SecretKey;
import javax.crypto.spec.GCMParameterSpec;

/**
 * Secrets sealed with an AES-GCM key the Android keystore holds, one key per app id; the sealed
 * bytes, bound to their key name, live in the app's private preferences file for that id. The
 * native side calls the static methods below with a token and is answered through the native
 * callbacks, on a worker thread that runs the calls in the order they came.
 */
final class VisoSecureStorage {
    // The outcome of a request, as the native side reads it.
    private static final int OK = 0;
    private static final int FAILED = 3;

    private static final String KEYSTORE = "AndroidKeyStore";
    private static final String TRANSFORMATION = "AES/GCM/NoPadding";
    private static final int IV_BYTES = 12;
    private static final int TAG_BITS = 128;

    private static final ExecutorService WORKER = Executors.newSingleThreadExecutor();
    /** The keystore keys already looked up, by alias. Worker thread only. */
    private static final Map<String, SecretKey> KEYS = new HashMap<>();

    private VisoSecureStorage() {
    }

    static void get(Context context, long token, String app, String key) {
        Context application = context.getApplicationContext();
        WORKER.execute(() -> {
            byte[] value;
            try {
                SharedPreferences preferences = preferences(application, app);
                String sealed = preferences.getString(key, null);
                value = sealed == null ? null : open(app, key, Base64.decode(sealed, Base64.NO_WRAP));
                if (sealed != null && value == null) {
                    // Sealed by a key the keystore no longer holds, as after a backup is
                    // restored on another device: nothing can read it again.
                    preferences.edit().remove(key).commit();
                }
            } catch (Exception e) {
                nativeBytes(token, FAILED, e.toString(), null);
                return;
            }
            nativeBytes(token, OK, null, value);
        });
    }

    static void set(Context context, long token, String app, String key, byte[] value) {
        Context application = context.getApplicationContext();
        WORKER.execute(() -> {
            try {
                String sealed = Base64.encodeToString(seal(app, key, value), Base64.NO_WRAP);
                boolean saved = preferences(application, app).edit().putString(key, sealed).commit();
                if (!saved) {
                    nativeDone(token, FAILED, "the value could not be written");
                    return;
                }
            } catch (Exception e) {
                nativeDone(token, FAILED, e.toString());
                return;
            }
            nativeDone(token, OK, null);
        });
    }

    static void remove(Context context, long token, String app, String key) {
        Context application = context.getApplicationContext();
        WORKER.execute(() -> {
            boolean removed;
            try {
                removed = preferences(application, app).edit().remove(key).commit();
            } catch (Exception e) {
                nativeDone(token, FAILED, e.toString());
                return;
            }
            nativeDone(token, removed ? OK : FAILED, removed ? null : "the value could not be removed");
        });
    }

    /** The name shared by the app id's preferences file and keystore key. */
    private static String name(String app) {
        return app.replaceAll("[^A-Za-z0-9._-]", "_") + ".secure-storage";
    }

    private static SharedPreferences preferences(Context context, String app) {
        return context.getSharedPreferences(name(app), Context.MODE_PRIVATE);
    }

    private static SecretKey secretKey(String app) throws Exception {
        String alias = name(app);
        SecretKey cached = KEYS.get(alias);
        if (cached != null) {
            return cached;
        }
        KeyStore store = KeyStore.getInstance(KEYSTORE);
        store.load(null);
        java.security.Key existing = store.getKey(alias, null);
        SecretKey key;
        if (existing instanceof SecretKey) {
            key = (SecretKey) existing;
        } else {
            KeyGenerator generator = KeyGenerator.getInstance(KeyProperties.KEY_ALGORITHM_AES, KEYSTORE);
            generator.init(new KeyGenParameterSpec.Builder(alias,
                    KeyProperties.PURPOSE_ENCRYPT | KeyProperties.PURPOSE_DECRYPT)
                    .setBlockModes(KeyProperties.BLOCK_MODE_GCM)
                    .setEncryptionPaddings(KeyProperties.ENCRYPTION_PADDING_NONE)
                    .setKeySize(256)
                    .build());
            key = generator.generateKey();
        }
        KEYS.put(alias, key);
        return key;
    }

    /** The IV, then `value` encrypted and bound to `key`. */
    private static byte[] seal(String app, String key, byte[] value) throws Exception {
        Cipher cipher = Cipher.getInstance(TRANSFORMATION);
        cipher.init(Cipher.ENCRYPT_MODE, secretKey(app));
        cipher.updateAAD(key.getBytes(StandardCharsets.UTF_8));
        byte[] iv = cipher.getIV();
        byte[] sealed = cipher.doFinal(value);
        byte[] out = new byte[iv.length + sealed.length];
        System.arraycopy(iv, 0, out, 0, iv.length);
        System.arraycopy(sealed, 0, out, iv.length, sealed.length);
        return out;
    }

    /** The value `sealed` holds, or null when the key that sealed it is gone. */
    private static byte[] open(String app, String key, byte[] sealed) throws Exception {
        if (sealed.length < IV_BYTES) {
            return null;
        }
        Cipher cipher = Cipher.getInstance(TRANSFORMATION);
        cipher.init(Cipher.DECRYPT_MODE, secretKey(app),
                new GCMParameterSpec(TAG_BITS, sealed, 0, IV_BYTES));
        cipher.updateAAD(key.getBytes(StandardCharsets.UTF_8));
        try {
            return cipher.doFinal(sealed, IV_BYTES, sealed.length - IV_BYTES);
        } catch (AEADBadTagException e) {
            return null;
        }
    }

    // The native side's answers.

    private static native void nativeBytes(long token, int status, String message, byte[] value);

    private static native void nativeDone(long token, int status, String message);
}
