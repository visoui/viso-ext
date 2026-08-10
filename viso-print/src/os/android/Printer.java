/* This file is compiled by build.rs. */

package viso.print;

import android.app.Activity;
import android.content.Context;
import android.graphics.pdf.PdfRenderer;
import android.os.Bundle;
import android.os.CancellationSignal;
import android.os.Handler;
import android.os.Looper;
import android.os.ParcelFileDescriptor;
import android.print.PageRange;
import android.print.PrintAttributes;
import android.print.PrintDocumentAdapter;
import android.print.PrintDocumentInfo;
import android.print.PrintJob;
import android.print.PrintJobInfo;
import android.print.PrintManager;

import java.io.File;
import java.io.FileOutputStream;
import java.io.IOException;

/**
 * Prints a PDF document through PrintManager: the adapter hands the
 * system the document as it is, and the system's print preview pages it.
 * Once the print UI closes, the job's state answers through nativeDone.
 */
public final class Printer extends PrintDocumentAdapter {
    private static final int OK = 0;
    private static final int CANCELLED = 1;
    private static final int FAILED = 2;
    private static final int UNSUPPORTED = 3;

    /** How often, and how long apart, a just-closed job's state is read
     *  again while the spooler has not moved it past "created". */
    private static final int SETTLE_ATTEMPTS = 20;
    private static final long SETTLE_DELAY_MS = 100;

    private static native void nativeDone(long token, int code);

    /** Whether the activity can reach a print manager. */
    public static boolean isSupported(Activity activity) {
        return activity != null && activity.getSystemService(Context.PRINT_SERVICE) != null;
    }

    /** Shows the print UI for pdf, on the activity's UI thread; answers
     *  token through nativeDone. */
    public static void print(Activity activity, String name, byte[] pdf, long token) {
        if (activity == null) {
            nativeDone(token, UNSUPPORTED);
            return;
        }
        Printer printer = new Printer(activity, name, pdf, token);
        activity.runOnUiThread(printer::start);
    }

    private final Activity activity;
    private final String name;
    private final byte[] pdf;
    private final long token;
    private final Handler main = new Handler(Looper.getMainLooper());
    private PrintJob job;
    private boolean answered;
    private int pageCount = PrintDocumentInfo.PAGE_COUNT_UNKNOWN;

    private Printer(Activity activity, String name, byte[] pdf, long token) {
        this.activity = activity;
        this.name = name;
        this.pdf = pdf;
        this.token = token;
    }

    private void start() {
        if (activity.isFinishing() || activity.isDestroyed()) {
            answer(FAILED);
            return;
        }
        PrintManager manager = (PrintManager) activity.getSystemService(Context.PRINT_SERVICE);
        if (manager == null) {
            answer(UNSUPPORTED);
            return;
        }
        try {
            job = manager.print(name, this, null);
        } catch (RuntimeException e) {
            answer(FAILED);
        }
    }

    @Override
    public void onStart() {
        pageCount = countPages();
    }

    @Override
    public void onLayout(
            PrintAttributes oldAttributes,
            PrintAttributes newAttributes,
            CancellationSignal cancellationSignal,
            LayoutResultCallback callback,
            Bundle extras) {
        if (cancellationSignal.isCanceled()) {
            callback.onLayoutCancelled();
            return;
        }
        PrintDocumentInfo info = new PrintDocumentInfo.Builder(fileName())
                .setContentType(PrintDocumentInfo.CONTENT_TYPE_DOCUMENT)
                .setPageCount(pageCount)
                .build();
        callback.onLayoutFinished(info, !newAttributes.equals(oldAttributes));
    }

    @Override
    public void onWrite(
            PageRange[] pages,
            ParcelFileDescriptor destination,
            CancellationSignal cancellationSignal,
            WriteResultCallback callback) {
        new Thread(() -> {
            try (FileOutputStream out = new FileOutputStream(destination.getFileDescriptor())) {
                out.write(pdf);
                out.flush();
                main.post(() -> {
                    if (cancellationSignal.isCanceled()) {
                        callback.onWriteCancelled();
                    } else {
                        // The whole document: the system picks the pages
                        // the user asked for out of it.
                        callback.onWriteFinished(new PageRange[] {PageRange.ALL_PAGES});
                    }
                });
            } catch (IOException e) {
                String reason = e.toString();
                main.post(() -> callback.onWriteFailed(reason));
            }
        }, "viso-print").start();
    }

    @Override
    public void onFinish() {
        main.post(() -> settle(0));
    }

    /** Answers from the job's state once the spooler has one past
     *  "created", which a cancelled dialog leaves it in. */
    private void settle(int attempt) {
        if (job == null) {
            answer(FAILED);
            return;
        }
        PrintJobInfo info = job.getInfo();
        int state = info != null ? info.getState() : PrintJobInfo.STATE_CANCELED;
        switch (state) {
            case PrintJobInfo.STATE_QUEUED:
            case PrintJobInfo.STATE_STARTED:
            case PrintJobInfo.STATE_BLOCKED:
            case PrintJobInfo.STATE_COMPLETED:
                answer(OK);
                break;
            case PrintJobInfo.STATE_FAILED:
                answer(FAILED);
                break;
            case PrintJobInfo.STATE_CANCELED:
                answer(CANCELLED);
                break;
            default:
                if (attempt < SETTLE_ATTEMPTS) {
                    main.postDelayed(() -> settle(attempt + 1), SETTLE_DELAY_MS);
                } else {
                    answer(CANCELLED);
                }
        }
    }

    private void answer(int code) {
        if (answered) {
            return;
        }
        answered = true;
        nativeDone(token, code);
    }

    /** The document's page count, read with PdfRenderer from a cache
     *  file; unknown when it cannot be read. */
    private int countPages() {
        File file = null;
        try {
            file = File.createTempFile("viso-print", ".pdf", activity.getCacheDir());
            try (FileOutputStream out = new FileOutputStream(file)) {
                out.write(pdf);
            }
            try (ParcelFileDescriptor fd =
                            ParcelFileDescriptor.open(file, ParcelFileDescriptor.MODE_READ_ONLY);
                    PdfRenderer renderer = new PdfRenderer(fd)) {
                return renderer.getPageCount();
            }
        } catch (IOException | RuntimeException e) {
            return PrintDocumentInfo.PAGE_COUNT_UNKNOWN;
        } finally {
            if (file != null) {
                file.delete();
            }
        }
    }

    /** The job's name as a file name, for print services that save it. */
    private String fileName() {
        String base = name.replaceAll("[\\\\/:*?\"<>|\\p{Cntrl}]", "_").trim();
        if (base.isEmpty()) {
            base = "Document";
        }
        return base.toLowerCase().endsWith(".pdf") ? base : base + ".pdf";
    }
}
