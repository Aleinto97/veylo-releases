package dev.veylo.nativeapp;

import android.app.NativeActivity;
import android.content.Intent;
import android.os.Bundle;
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
    }

    @Override
    protected void onNewIntent(Intent intent) {
        super.onNewIntent(intent);
        setIntent(intent);
        keep(intent);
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
            try {
                linkArrived();
            } catch (UnsatisfiedLinkError e) {
                // Not registered yet (the app is starting): its first frames take the link.
            }
        }
    }

    /** Wakes the UI so an idle app takes the link now (android.rs wake_on_links registers it). */
    private static native void linkArrived();

    /** The link the app was opened with, once; null when there is none (or it was taken). */
    public static String takeLink() {
        return LINK.getAndSet(null);
    }
}
