package dev.viso.file_picker;

import android.app.Activity;
import android.app.Fragment;
import android.content.ActivityNotFoundException;
import android.content.ClipData;
import android.content.ContentResolver;
import android.content.Context;
import android.content.Intent;
import android.database.Cursor;
import android.net.Uri;
import android.os.Build;
import android.provider.DocumentsContract;
import android.provider.OpenableColumns;
import android.webkit.MimeTypeMap;

import java.io.ByteArrayOutputStream;
import java.io.FileNotFoundException;
import java.io.InputStream;
import java.io.OutputStream;
import java.util.ArrayList;
import java.util.Arrays;
import java.util.HashMap;
import java.util.List;
import java.util.Locale;
import java.util.concurrent.ExecutorService;
import java.util.concurrent.Executors;

import dev.viso.VisoActivity;

/**
 * The Android side of {@code viso-file-picker}. The native side calls the
 * static methods below from any thread, each with a token; the answer comes
 * back through {@code nativeFiles} or {@code nativeSaved}, carrying that
 * token, from whichever thread finished the work.
 *
 * <p>In the framework's own activity ({@code dev.viso.VisoActivity}) the
 * activity starts the picker and hands its result to {@code addResults}'
 * receivers. Any other activity gets a headless fragment, which starts the
 * picker and receives its result; the system re-creates that fragment by
 * class name after the process dies, which fails for a class loaded from
 * memory, so the fragment is only the fallback. Picked files are read, and
 * saved data written, on worker threads.
 */
@SuppressWarnings("deprecation")
public final class FilePicker extends Fragment {
    // The outcome of a request, as the native side reads it.
    static final int OK = 0;
    static final int CANCELLED = 1;
    static final int DENIED = 2;
    static final int FAILED = 3;
    static final int UNSUPPORTED = 4;

    // Media kinds, as the native side passes them.
    private static final int IMAGE = 1;
    private static final int VIDEO = 2;

    // Request codes, within 16 bits as fragments require.
    private static final int FIRST_REQUEST = 0x5800;
    private static final int REQUESTS = 0x100;
    private static final String TAG = "dev.viso.file_picker.";
    private static final String ACTION_PICK_IMAGES = "android.provider.action.PICK_IMAGES";
    private static final String EXTERNAL_STORAGE = "com.android.externalstorage.documents";

    private static final ExecutorService files = Executors.newCachedThreadPool();

    /** A picker on its way: what answers it, and what a save writes. */
    private static final class Request {
        final long token;
        final boolean save;
        final Intent intent;
        final Intent fallback;
        final byte[] contents;

        Request(long token, boolean save, Intent intent, Intent fallback, byte[] contents) {
            this.token = token;
            this.save = save;
            this.intent = intent;
            this.fallback = fallback;
            this.contents = contents;
        }
    }

    // The framework activity's pickers by request code. UI thread only.
    private static final HashMap<Integer, Request> started = new HashMap<>();
    private static int nextRequest;
    private static boolean listening;

    // The request this fragment answers; null once answered, or when the
    // system re-created the fragment without one.
    private Request request;
    private int code;
    private boolean launched;

    public FilePicker() {
    }

    // Requests.

    /**
     * Open documents: {@code extensions} null admits any file, as does an
     * extension without a known type.
     */
    static void open(Activity activity, long token, String[] extensions, String mimeType,
            boolean multiple, String initialFolder) {
        Intent intent = new Intent(Intent.ACTION_OPEN_DOCUMENT);
        intent.addCategory(Intent.CATEGORY_OPENABLE);
        accept(intent, types(extensions, mimeType));
        intent.putExtra(Intent.EXTRA_ALLOW_MULTIPLE, multiple);
        startIn(intent, initialFolder);
        show(activity, token, false, intent, null, null);
    }

    /** One image or video, through the Photo Picker where the device has it. */
    static void pickMedia(Activity activity, long token, int kind) {
        String type = kind == IMAGE ? "image/*" : kind == VIDEO ? "video/*" : null;
        Intent document = new Intent(Intent.ACTION_OPEN_DOCUMENT);
        document.addCategory(Intent.CATEGORY_OPENABLE);
        accept(document, type == null ? new String[] {"image/*", "video/*"}
                : new String[] {type});
        if (!photoPickerAvailable()) {
            show(activity, token, false, document, null, null);
            return;
        }
        Intent photos = new Intent(ACTION_PICK_IMAGES);
        if (type != null) {
            // Without a type the Photo Picker offers both.
            photos.setType(type);
        }
        show(activity, token, false, photos, document, null);
    }

    static void save(Activity activity, long token, String name, String mimeType,
            String initialFolder, byte[] contents) {
        Intent intent = new Intent(Intent.ACTION_CREATE_DOCUMENT);
        intent.addCategory(Intent.CATEGORY_OPENABLE);
        String type = mimeType != null ? mimeType : mimeType(extensionOf(name));
        intent.setType(type != null ? type : "application/octet-stream");
        intent.putExtra(Intent.EXTRA_TITLE, name);
        startIn(intent, initialFolder);
        show(activity, token, true, intent, null, contents);
    }

    // Intents.

    /** The MIME types to accept; none (any file) if an extension has no known type. */
    private static String[] types(String[] extensions, String mimeType) {
        List<String> types = new ArrayList<>();
        if (extensions != null) {
            for (String extension : extensions) {
                String type = mimeType(extension);
                if (type == null) {
                    return new String[0];
                }
                if (!types.contains(type)) {
                    types.add(type);
                }
            }
        }
        if (mimeType != null && !types.contains(mimeType)) {
            types.add(mimeType);
        }
        return types.toArray(new String[0]);
    }

    private static void accept(Intent intent, String[] types) {
        if (types.length == 1) {
            intent.setType(types[0]);
            return;
        }
        intent.setType("*/*");
        if (types.length > 1) {
            intent.putExtra(Intent.EXTRA_MIME_TYPES, types);
        }
    }

    /** Hint a primary-storage folder, such as {@code Download}, to start in. */
    private static void startIn(Intent intent, String folder) {
        if (folder != null) {
            Uri uri = DocumentsContract.buildDocumentUri(EXTERNAL_STORAGE, "primary:" + folder);
            intent.putExtra(DocumentsContract.EXTRA_INITIAL_URI, uri);
        }
    }

    private static String mimeType(String extension) {
        if (extension == null || extension.isEmpty()) {
            return null;
        }
        return MimeTypeMap.getSingleton()
                .getMimeTypeFromExtension(extension.toLowerCase(Locale.ROOT));
    }

    private static String extensionOf(String name) {
        int dot = name.lastIndexOf('.');
        return dot < 0 ? "" : name.substring(dot + 1);
    }

    /** Whether the system Photo Picker ({@code ACTION_PICK_IMAGES}) is available. */
    private static boolean photoPickerAvailable() {
        // Built in from Android 13 (API 33).
        if (Build.VERSION.SDK_INT >= 33) {
            return true;
        }
        // Backported to Android 11 and 12 by a system update, told by the
        // R extension version.
        return Build.VERSION.SDK_INT >= 30 && photoPickerBackported();
    }

    // Kept apart so the API 30 class is never reached on older devices.
    private static boolean photoPickerBackported() {
        return android.os.ext.SdkExtensions.getExtensionVersion(30) >= 2;
    }

    // Starting the picker.

    private static void show(Activity activity, long token, boolean save, Intent intent,
            Intent fallback, byte[] contents) {
        activity.runOnUiThread(() -> {
            if (activity.isFinishing() || activity.isDestroyed()) {
                answer(token, save, FAILED, "the activity is finishing");
                return;
            }
            Request request = new Request(token, save, intent, fallback, contents);
            int code = FIRST_REQUEST + nextRequest;
            nextRequest = (nextRequest + 1) % REQUESTS;
            if (viso(activity)) {
                started.put(code, request);
                if (!start(next -> activity.startActivityForResult(next, code), request)) {
                    started.remove(code);
                    answer(token, save, UNSUPPORTED, null);
                }
                return;
            }
            FilePicker picker = new FilePicker();
            picker.request = request;
            picker.code = code;
            try {
                activity.getFragmentManager().beginTransaction()
                        .add(picker, TAG + token)
                        .commitNowAllowingStateLoss();
            } catch (RuntimeException e) {
                answer(token, save, FAILED, e.toString());
            }
        });
    }

    /**
     * Whether {@code activity} is the framework's, which reports results to
     * its receivers; listens to them the first time.
     */
    private static boolean viso(Activity activity) {
        try {
            if (!(activity instanceof VisoActivity)) {
                return false;
            }
            listen();
            return true;
        } catch (LinkageError notViso) {
            // The app carries no framework activity.
            return false;
        }
    }

    private static void listen() {
        if (listening) {
            return;
        }
        VisoActivity.addResults(new VisoActivity.Results() {
            @Override
            public void onActivityResult(Activity activity, int code, int result, Intent data) {
                Request request = started.remove(code);
                if (request != null) {
                    deliver(activity, request, result, data);
                }
            }

            @Override
            public void onRequestPermissionsResult(Activity activity, int code,
                    String[] permissions, int[] grants) {
            }
        });
        listening = true;
    }

    private interface Starter {
        void start(Intent intent);
    }

    /** Start the request's picker, else its fallback; whether one started. */
    private static boolean start(Starter starter, Request request) {
        try {
            starter.start(request.intent);
            return true;
        } catch (ActivityNotFoundException missing) {
            // Try the fallback.
        }
        if (request.fallback == null) {
            return false;
        }
        try {
            starter.start(request.fallback);
            return true;
        } catch (ActivityNotFoundException missing) {
            return false;
        }
    }

    /** Answer {@code request} with the picker's result. */
    private static void deliver(Activity activity, Request request, int result, Intent data) {
        Context context = activity.getApplicationContext();
        if (result != Activity.RESULT_OK || data == null) {
            answer(request.token, request.save, CANCELLED, null);
        } else if (request.save) {
            write(context, request.token, data, request.contents);
        } else {
            read(context, request.token, data);
        }
    }

    // The fallback fragment.

    @Override
    public void onResume() {
        super.onResume();
        if (launched) {
            return;
        }
        launched = true;
        Request request = this.request;
        if (request == null) {
            remove();
            return;
        }
        if (!start(next -> startActivityForResult(next, code), request)) {
            finish(UNSUPPORTED);
        }
    }

    @Override
    public void onActivityResult(int code, int result, Intent data) {
        super.onActivityResult(code, result, data);
        if (code != this.code) {
            return;
        }
        Request request = claim();
        Activity activity = getActivity();
        if (request != null && activity == null) {
            answer(request.token, request.save, FAILED, "the activity is gone");
        } else if (request != null) {
            deliver(activity, request, result, data);
        }
        remove();
    }

    @Override
    public void onDestroy() {
        super.onDestroy();
        // Torn down unanswered: the request is dismissed.
        Request request = claim();
        if (request != null) {
            answer(request.token, request.save, CANCELLED, null);
        }
    }

    private synchronized Request claim() {
        Request claimed = request;
        request = null;
        return claimed;
    }

    private void finish(int status) {
        Request request = claim();
        if (request != null) {
            answer(request.token, request.save, status, null);
        }
        remove();
    }

    private void remove() {
        if (getFragmentManager() != null) {
            getFragmentManager().beginTransaction().remove(this).commitAllowingStateLoss();
        }
    }

    private static void answer(long token, boolean save, int status, String message) {
        if (save) {
            nativeSaved(token, status, message, null);
        } else {
            nativeFiles(token, status, message, null, null, null);
        }
    }

    // Results.

    private static void read(Context context, long token, Intent data) {
        List<Uri> uris = new ArrayList<>();
        ClipData clip = data.getClipData();
        if (clip != null) {
            for (int i = 0; i < clip.getItemCount(); i++) {
                uris.add(clip.getItemAt(i).getUri());
            }
        } else if (data.getData() != null) {
            uris.add(data.getData());
        }
        if (uris.isEmpty()) {
            nativeFiles(token, CANCELLED, null, null, null, null);
            return;
        }
        boolean persistable = (data.getFlags() & Intent.FLAG_GRANT_PERSISTABLE_URI_PERMISSION) != 0;
        files.execute(() -> {
            ContentResolver resolver = context.getContentResolver();
            String[] locations = new String[uris.size()];
            String[] names = new String[uris.size()];
            byte[][] contents = new byte[uris.size()][];
            try {
                for (int i = 0; i < uris.size(); i++) {
                    Uri uri = uris.get(i);
                    if (persistable) {
                        keep(resolver, uri, Intent.FLAG_GRANT_READ_URI_PERMISSION);
                    }
                    locations[i] = uri.toString();
                    names[i] = displayName(resolver, uri);
                    contents[i] = readAll(resolver, uri);
                }
            } catch (Exception | OutOfMemoryError e) {
                // A file too large for the heap fails the pick instead of
                // ending the process on this executor's thread.
                Arrays.fill(contents, null);
                nativeFiles(token, FAILED, e.toString(), null, null, null);
                return;
            }
            nativeFiles(token, OK, null, locations, names, contents);
        });
    }

    private static void write(Context context, long token, Intent data, byte[] contents) {
        Uri uri = data.getData();
        if (uri == null) {
            nativeSaved(token, CANCELLED, null, null);
            return;
        }
        boolean persistable = (data.getFlags() & Intent.FLAG_GRANT_PERSISTABLE_URI_PERMISSION) != 0;
        files.execute(() -> {
            ContentResolver resolver = context.getContentResolver();
            try (OutputStream out = resolver.openOutputStream(uri, "w")) {
                if (out == null) {
                    throw new FileNotFoundException(uri.toString());
                }
                out.write(contents);
            } catch (Exception e) {
                nativeSaved(token, FAILED, e.toString(), null);
                return;
            }
            if (persistable) {
                keep(resolver, uri, Intent.FLAG_GRANT_READ_URI_PERMISSION
                        | Intent.FLAG_GRANT_WRITE_URI_PERMISSION);
            }
            nativeSaved(token, OK, null, uri.toString());
        });
    }

    /** Keep access to {@code uri} across restarts, where its provider allows. */
    private static void keep(ContentResolver resolver, Uri uri, int flags) {
        try {
            resolver.takePersistableUriPermission(uri, flags);
        } catch (SecurityException refused) {
            // Access lasts as long as the app's task instead.
        }
    }

    private static String displayName(ContentResolver resolver, Uri uri) {
        String[] columns = {OpenableColumns.DISPLAY_NAME};
        try (Cursor cursor = resolver.query(uri, columns, null, null, null)) {
            if (cursor != null && cursor.moveToFirst() && !cursor.isNull(0)) {
                return cursor.getString(0);
            }
        } catch (RuntimeException ignored) {
            // Fall back to the URI's last segment.
        }
        String last = uri.getLastPathSegment();
        return last == null ? "" : last;
    }

    private static byte[] readAll(ContentResolver resolver, Uri uri) throws Exception {
        try (InputStream in = resolver.openInputStream(uri)) {
            if (in == null) {
                throw new FileNotFoundException(uri.toString());
            }
            ByteArrayOutputStream out = new ByteArrayOutputStream();
            byte[] buffer = new byte[64 * 1024];
            for (int n; (n = in.read(buffer)) != -1; ) {
                out.write(buffer, 0, n);
            }
            return out.toByteArray();
        }
    }

    // The native side's answers.

    static native void nativeFiles(long token, int status, String message, String[] locations,
            String[] names, byte[][] contents);

    static native void nativeSaved(long token, int status, String message, String location);
}
