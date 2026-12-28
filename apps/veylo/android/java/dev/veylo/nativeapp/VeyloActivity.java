package dev.veylo.nativeapp;

import android.app.Activity;
import android.app.NativeActivity;
import android.content.ComponentCallbacks2;
import android.content.Intent;
import android.os.Bundle;
import android.os.Process;
import android.view.Surface;
import android.view.SurfaceHolder;
import android.widget.Toast;
import java.util.concurrent.atomic.AtomicReference;

/**
 * Veylo's only activity: android.app.NativeActivity (which loads libveylo.so, see the manifest's
 * android.app.lib_name) plus the add-on link it was opened with. A stremio:// or veylo:// link
 * that opens the app, or reaches it while it runs (launchMode singleTask, so onNewIntent), is
 * kept here once for Rust to take with {@link #takeLink()} (android.rs launch_link). The link is
 * never logged: it can carry an add-on address with a key in it.
 */
public class VeyloActivity extends NativeActivity {
    private static final AtomicReference<String> LINK = new AtomicReference<>(null);
    /** Longer links are not add-on links; they are dropped rather than handed on. */
    private static final int MAX_LINK = 8192;

    @Override
    protected void onCreate(Bundle savedInstanceState) {
        // A restored activity (process recreated) or one reopened from Recents still holds the
        // intent it was first started with; that link was taken already.
        if (savedInstanceState == null) {
            keep(getIntent());
        }
        super.onCreate(savedInstanceState);
        // The keyboard, the system's bars and, the phone turned upside down, the camera's side: each
        // time what lies over the window changes, the page is laid out again.
        getWindow().getDecorView().setOnApplyWindowInsetsListener((view, insets) -> {
            try {
                insetsChanged();
            } catch (UnsatisfiedLinkError e) {
                // Not registered yet: the first frames ask for them by themselves.
            }
            return view.onApplyWindowInsets(insets);
        });
    }

    /** The file chosen in Android's picker (VeyloFiles.pick) comes back here. */
    @Override
    protected void onActivityResult(int request, int result, Intent data) {
        super.onActivityResult(request, result, data);
        VeyloFiles.picked(this, request, result, data, VeyloActivity::wake);
    }

    /** Has the UI look at what waits for it here: a link, a picked file. */
    private static void wake() {
        try {
            linkArrived();
        } catch (UnsatisfiedLinkError e) {
            // Not registered yet (the app is starting): its first frames look by themselves.
        }
    }

    @Override
    protected void onNewIntent(Intent intent) {
        super.onNewIntent(intent);
        setIntent(intent);
        keep(intent);
    }

    @Override
    protected void onStart() {
        super.onStart();
        VeyloPlayback.back(this);
        VeyloUpdate.onScreen(this, true);
    }

    /** What the interface is drawn into (null while there is none). */
    private static volatile Surface window;

    static Surface window() {
        return window;
    }

    @Override
    public void surfaceCreated(SurfaceHolder holder) {
        window = holder.getSurface();
        super.surfaceCreated(holder);
    }

    @Override
    public void surfaceDestroyed(SurfaceHolder holder) {
        window = null;
        super.surfaceDestroyed(holder);
    }

    /** Off the screen (Home, another app, the screen switched off): a film does not go on unseen. */
    @Override
    protected void onStop() {
        VeyloPlayback.left(this);
        VeyloUpdate.onScreen(this, false);
        super.onStop();
    }

    /**
     * Nobody sees Veylo, or (told up to Android 13) the system is short of memory: what it does not
     * need goes back.
     */
    @Override
    @SuppressWarnings("deprecation")
    public void onTrimMemory(int level) {
        super.onTrimMemory(level);
        if (level >= ComponentCallbacks2.TRIM_MEMORY_RUNNING_LOW) {
            try {
                giveBack();
            } catch (UnsatisfiedLinkError e) {
                // Not registered yet: the app is starting and has nothing to give.
            }
        }
    }

    /**
     * The process ends with the activity. The Rust side cannot run a second time in one process
     * (its event loop is made once), and NativeActivity's own onDestroy waits for a Rust side that
     * is never told to stop: Veylo would hang here. Android starts a fresh process next time, or
     * at once when it only wanted the activity anew (stateNotNeeded in the manifest).
     * After a normal exit everything is saved already; otherwise what still waits is written now.
     * Downloads under way go on at the next start, and an update handed to Android's installer
     * does not need Veylo any more.
     */
    @Override
    protected void onDestroy() {
        try {
            saveNow();
        } catch (UnsatisfiedLinkError e) {
            // Not registered yet: the app was still starting and has nothing to save.
        }
        Process.killProcess(Process.myPid());
        super.onDestroy();
    }

    private static void keep(Intent intent) {
        if (intent == null || !Intent.ACTION_VIEW.equals(intent.getAction())) {
            return;
        }
        if ((intent.getFlags() & Intent.FLAG_ACTIVITY_LAUNCHED_FROM_HISTORY) != 0) {
            return;
        }
        String scheme = intent.getScheme();
        String link = intent.getDataString();
        if (scheme == null || link == null || link.length() > MAX_LINK) {
            return;
        }
        if (scheme.equalsIgnoreCase("stremio") || scheme.equalsIgnoreCase("veylo")) {
            LINK.set(link);
            wake();
        }
    }

    /** Why Veylo cannot start (android.rs toast). */
    public static void toast(final Activity activity, final String text) {
        activity.runOnUiThread(() -> Toast.makeText(activity, text, Toast.LENGTH_LONG).show());
    }

    /** Wakes the UI so an idle app takes the link now (android.rs wake_on_links registers it). */
    private static native void linkArrived();

    /** What the system draws over the window changed (android.rs insets_epoch). */
    private static native void insetsChanged();

    /** Writes what Rust still holds in memory, waiting a moment at most (android.rs save_now). */
    private static native void saveNow();

    /** Returns memory that is free, but kept, to the system (android.rs give_back). */
    private static native void giveBack();

    /** The link the app was opened with, once; null when there is none (or it was taken). */
    public static String takeLink() {
        return LINK.getAndSet(null);
    }
}
