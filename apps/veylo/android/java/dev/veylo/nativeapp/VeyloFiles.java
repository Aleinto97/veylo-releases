package dev.veylo.nativeapp;

import android.app.Activity;
import android.content.ActivityNotFoundException;
import android.content.ContentResolver;
import android.content.ContentValues;
import android.content.Intent;
import android.net.Uri;
import android.os.Build;
import android.os.Environment;
import android.provider.MediaStore;
import java.io.File;
import java.io.FileOutputStream;
import java.io.IOException;
import java.io.InputStream;
import java.io.OutputStream;
import java.util.concurrent.atomic.AtomicReference;

/**
 * Files that leave Veylo or come into it by the viewer's own hand: its private folder is out of
 * their reach. Out into Downloads, in through Android's own picker. Neither needs a permission.
 */
public final class VeyloFiles {
    private static final int PICK = 0x7611;
    /** A history of tens of thousands of episodes is a few megabytes. */
    private static final int MOST = 64 * 1024 * 1024;
    private static final AtomicReference<String> PICKED = new AtomicReference<>(null);

    private VeyloFiles() {}

    /** Writes a file into Downloads. Where it is, as the viewer finds it; null when it could not be. */
    public static String saveToDownloads(Activity activity, String name, String type, byte[] data) {
        try {
            if (Build.VERSION.SDK_INT < 29) {
                // Without a permission only Veylo's own folder on the shared storage is open.
                File folder = activity.getExternalFilesDir(Environment.DIRECTORY_DOWNLOADS);
                if (folder == null) {
                    return null;
                }
                File file = new File(folder, name);
                try (OutputStream out = new FileOutputStream(file)) {
                    out.write(data);
                }
                return file.getPath();
            }
            ContentResolver files = activity.getContentResolver();
            ContentValues about = new ContentValues();
            about.put(MediaStore.MediaColumns.DISPLAY_NAME, name);
            about.put(MediaStore.MediaColumns.MIME_TYPE, type);
            about.put(MediaStore.MediaColumns.RELATIVE_PATH, Environment.DIRECTORY_DOWNLOADS);
            about.put(MediaStore.MediaColumns.IS_PENDING, 1);
            Uri file = files.insert(MediaStore.Downloads.EXTERNAL_CONTENT_URI, about);
            if (file == null) {
                return null;
            }
            try (OutputStream out = files.openOutputStream(file)) {
                if (out == null) {
                    throw new IOException("no stream");
                }
                out.write(data);
            } catch (IOException e) {
                files.delete(file, null, null);
                return null;
            }
            about.clear();
            about.put(MediaStore.MediaColumns.IS_PENDING, 0);
            files.update(file, about, null, null);
            return Environment.DIRECTORY_DOWNLOADS + "/" + name;
        } catch (IOException | RuntimeException e) {
            return null;
        }
    }

    /** Opens Android's file picker for a text file; false where there is none. */
    public static boolean pick(Activity activity) {
        Intent open = new Intent(Intent.ACTION_OPEN_DOCUMENT);
        open.addCategory(Intent.CATEGORY_OPENABLE);
        open.setType("*/*");
        // (Some file managers call a CSV or a JSON file only "a file".)
        String[] types = {"application/json", "text/*", "application/octet-stream"};
        open.putExtra(Intent.EXTRA_MIME_TYPES, types);
        try {
            activity.startActivityForResult(open, PICK);
            return true;
        } catch (ActivityNotFoundException | SecurityException e) {
            return false;
        }
    }

    /** Copies the picked file next to Veylo's own, where Rust reads it, and says so. */
    static void picked(Activity activity, int request, int result, Intent data, Runnable say) {
        Uri from = request == PICK && result == Activity.RESULT_OK && data != null ? data.getData() : null;
        if (from == null) {
            return;
        }
        new Thread(() -> {
            File to = new File(activity.getCacheDir(), "picked-file");
            try (InputStream in = activity.getContentResolver().openInputStream(from);
                    OutputStream out = new FileOutputStream(to)) {
                if (in == null) {
                    return;
                }
                byte[] part = new byte[1 << 16];
                int read;
                int all = 0;
                while ((read = in.read(part)) > 0 && (all += read) <= MOST) {
                    out.write(part, 0, read);
                }
            } catch (IOException | RuntimeException e) {
                return;
            }
            PICKED.set(to.getPath());
            say.run();
        }, "veylo-picked").start();
    }

    /** The copy of the file last picked, once; null when there is none. */
    public static String takePicked() {
        return PICKED.getAndSet(null);
    }
}
