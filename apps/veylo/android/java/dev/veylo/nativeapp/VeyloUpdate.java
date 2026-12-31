package dev.veylo.nativeapp;

import android.app.Activity;
import android.app.PendingIntent;
import android.content.BroadcastReceiver;
import android.content.Context;
import android.content.Intent;
import android.content.IntentFilter;
import android.content.pm.ActivityInfo;
import android.content.pm.ApplicationInfo;
import android.content.pm.PackageInstaller;
import android.net.Uri;
import android.os.Build;
import android.os.Handler;
import android.os.Looper;
import android.os.SystemClock;
import android.provider.Settings;
import android.util.Log;
import java.io.File;
import java.io.FileInputStream;
import java.io.IOException;
import java.io.InputStream;
import java.io.OutputStream;
import java.security.SecureRandom;
import java.util.Base64;

/**
 * Installs a downloaded Veylo update through PackageInstaller, which shows Android's own
 * "Update this app?" confirmation. On a television it asks nobody ({@link #prepare}): the update
 * waits until Veylo is left. Rust downloads and verifies the APK (updater/release.rs) and
 * calls {@link #install} from a background thread (android.rs install_update); a failure after
 * the hand-off is polled with {@link #takeError} (android.rs update_error). The APK must carry
 * the installed app's package and signing key, so the library and settings are kept.
 * A port of the Flutter app's VeyloUpdate.kt, which itself came from the Dioxus app.
 */
public final class VeyloUpdate {
    private static final String ACTION = "dev.veylo.dx.UPDATE_STATUS";
    private static final String EXTRA_NONCE = "dev.veylo.dx.UPDATE_NONCE";

    private static final SecureRandom RNG = new SecureRandom();
    private static final Object LOCK = new Object();
    private static BroadcastReceiver receiver;
    private static Context receiverContext;
    private static int activeSessionId = -1;
    private static String activeNonce;
    /** That one asks nobody. */
    private static volatile boolean isQuiet;
    /** Why the last install stopped (null: nothing went wrong; empty: the viewer said no). */
    private static volatile String lastError;
    /** Android's question came while Veylo was not on the screen: it is asked when it is again. */
    private static volatile Intent question;
    private static volatile boolean onScreen = true;

    private VeyloUpdate() {}

    /**
     * The reason the installer could not continue, once; null when there is none, empty when the
     * viewer said no. Never a path or URL.
     */
    public static String takeError() {
        String e = lastError;
        lastError = null;
        return e;
    }

    /** One that asks nobody lies ready in this session (-1: none). */
    private static volatile int readySessionId = -1;
    /** A film is open, though perhaps nobody sees it just now. */
    private static volatile boolean hasFilm;
    /** So long somebody may be away from a film before it counts as left. */
    private static final long AWAY = 20 * 60 * 1000;
    private static final Handler LATER = new Handler(Looper.getMainLooper());
    private static Runnable whenAway;

    /** Whether Android lets Veylo update itself without a question: from 12 on, once it may install at all. */
    public static boolean canBeQuiet(Activity activity) {
        return Build.VERSION.SDK_INT >= 31 && activity.getPackageManager().canRequestPackageInstalls();
    }

    /** A film was opened or closed. */
    public static void hasFilm(boolean is) {
        hasFilm = is;
    }

    /** Has the update ready, for when Veylo is left. (As slow as {@link #install}: never on the UI thread.) */
    public static void prepare(Activity activity, String path) throws IOException {
        lastError = null;
        readySessionId = write(activity, path, true);
        if (!onScreen) {
            LATER.post(() -> left(activity.getApplicationContext()));
        }
    }

    /** Nobody sees Veylo any more (main thread). It is replaced at once, or once nobody comes back to the film. */
    private static void left(Context context) {
        if (readySessionId == -1) {
            return;
        }
        if (!hasFilm) {
            go(context);
            return;
        }
        long due = SystemClock.uptimeMillis() + AWAY;
        whenAway = () -> {
            whenAway = null;
            // (Much too late: Android had stopped it, and somebody is just coming back.)
            if (SystemClock.uptimeMillis() > due + 60_000) {
                left(context);
            } else if (!onScreen) {
                go(context);
            }
        };
        LATER.postAtTime(whenAway, due);
    }

    private static void go(Context context) {
        int id = readySessionId;
        readySessionId = -1;
        PackageInstaller installer = context.getPackageManager().getPackageInstaller();
        try (PackageInstaller.Session session = installer.openSession(id)) {
            commit(context, session, id);
        } catch (IOException | RuntimeException e) {
            fail(id, "The update couldn't be handed to Android.");
        }
    }

    /** Veylo came to the screen or left it (main thread). Android opens nothing from behind another app. */
    static void onScreen(Activity activity, boolean is) {
        onScreen = is;
        if (is && whenAway != null) {
            LATER.removeCallbacks(whenAway);
            whenAway = null;
        } else if (!is) {
            left(activity.getApplicationContext());
        }
        Intent waiting = question;
        if (is && waiting != null) {
            question = null;
            ask(activity, waiting);
        }
    }

    private static void ask(Context context, Intent confirm) {
        int sessionId;
        synchronized (LOCK) {
            sessionId = activeSessionId;
        }
        try {
            context.startActivity(confirm);
        } catch (Throwable t) {
            fail(sessionId, "The installer's confirmation screen couldn't be shown.");
        }
    }

    /** Says so (logcat, {@link #takeError}) instead of leaving the update silently unfinished. */
    private static void fail(int sessionId, String message) {
        lastError = message;
        try {
            Log.w("veylo", "update: " + message);
        } catch (Throwable ignored) {
            // Logging must never stop the report.
        }
        stopListening(sessionId);
    }

    /**
     * "installing", or "permission" when Veylo first needs "Install unknown apps" (that Settings
     * page is opened). Copies the APK into a session (about 100 MB: never call it on the UI
     * thread) and commits it; throws when the session cannot be written.
     */
    public static String install(Activity activity, String path) throws IOException {
        if (!activity.getPackageManager().canRequestPackageInstalls()) {
            Intent settings = new Intent(Settings.ACTION_MANAGE_UNKNOWN_APP_SOURCES,
                    Uri.parse("package:" + activity.getPackageName()));
            activity.startActivity(settings);
            return "permission";
        }
        lastError = null;
        question = null;
        readySessionId = -1;
        int id = write(activity, path, false);
        PackageInstaller installer = activity.getPackageManager().getPackageInstaller();
        try (PackageInstaller.Session session = installer.openSession(id)) {
            commit(activity, session, id);
        } catch (IOException | RuntimeException e) {
            abandon(installer, id);
            throw e;
        }
        return "installing";
    }

    /** Copies the APK into a session of its own, which is not handed on yet. */
    private static int write(Activity activity, String path, boolean quietly) throws IOException {
        File file = new File(path);
        if (!file.isFile()) {
            throw new IOException("The update file is missing.");
        }
        PackageInstaller installer = activity.getPackageManager().getPackageInstaller();
        // (Also one that an earlier start of Veylo left behind.)
        for (PackageInstaller.SessionInfo before : installer.getMySessions()) {
            abandon(installer, before.getSessionId());
        }
        PackageInstaller.SessionParams params =
                new PackageInstaller.SessionParams(PackageInstaller.SessionParams.MODE_FULL_INSTALL);
        params.setAppPackageName(activity.getPackageName());
        if (quietly && Build.VERSION.SDK_INT >= 31) {
            params.setRequireUserAction(PackageInstaller.SessionParams.USER_ACTION_NOT_REQUIRED);
        }
        int id = installer.createSession(params);
        byte[] nonceBytes = new byte[18];
        RNG.nextBytes(nonceBytes);
        synchronized (LOCK) {
            activeSessionId = id;
            activeNonce = Base64.getUrlEncoder().withoutPadding().encodeToString(nonceBytes);
            isQuiet = quietly;
            listenLocked(activity.getApplicationContext());
        }
        try (PackageInstaller.Session session = installer.openSession(id);
                InputStream input = new FileInputStream(file);
                OutputStream out = session.openWrite("veylo.apk", 0, file.length())) {
            byte[] buffer = new byte[1 << 16];
            int n;
            while ((n = input.read(buffer)) != -1) {
                out.write(buffer, 0, n);
            }
            session.fsync(out);
        } catch (IOException | RuntimeException e) {
            abandon(installer, id);
            throw e;
        }
        return id;
    }

    private static void commit(Context context, PackageInstaller.Session session, int id) {
        String nonce;
        synchronized (LOCK) {
            nonce = activeNonce;
        }
        int flags = PendingIntent.FLAG_UPDATE_CURRENT
                | (Build.VERSION.SDK_INT >= 31 ? PendingIntent.FLAG_MUTABLE : 0);
        Intent callback = new Intent(ACTION)
                .setPackage(context.getPackageName())
                .putExtra(EXTRA_NONCE, nonce);
        PendingIntent status = PendingIntent.getBroadcast(context, id, callback, flags);
        session.commit(status.getIntentSender());
    }

    private static void abandon(PackageInstaller installer, int id) {
        try {
            installer.abandonSession(id);
        } catch (Throwable ignored) {
            // Already finished or gone.
        }
        stopListening(id);
    }

    private static void stopListening(int expectedSessionId) {
        BroadcastReceiver r;
        Context ctx;
        synchronized (LOCK) {
            if (activeSessionId != expectedSessionId) {
                return;
            }
            r = receiver;
            ctx = receiverContext;
            receiver = null;
            receiverContext = null;
            activeSessionId = -1;
            activeNonce = null;
        }
        if (r != null && ctx != null) {
            try {
                ctx.unregisterReceiver(r);
            } catch (Exception ignored) {
                // Not registered any more.
            }
        }
    }

    /** The installer reports back here; "pending user action" carries the confirmation screen. */
    private static void listenLocked(Context appContext) {
        if (receiver != null) {
            return;
        }
        BroadcastReceiver r = new BroadcastReceiver() {
            @Override
            public void onReceive(Context context, Intent intent) {
                if (!ACTION.equals(intent.getAction())) {
                    return;
                }
                int sessionId = intent.getIntExtra(PackageInstaller.EXTRA_SESSION_ID, -1);
                boolean matched;
                synchronized (LOCK) {
                    String expectedNonce = activeNonce;
                    matched = expectedNonce != null && sessionId == activeSessionId
                            && expectedNonce.equals(intent.getStringExtra(EXTRA_NONCE));
                }
                if (!matched) {
                    return;
                }
                int status = intent.getIntExtra(PackageInstaller.EXTRA_STATUS, PackageInstaller.STATUS_FAILURE);
                if (status == PackageInstaller.STATUS_PENDING_USER_ACTION && isQuiet) {
                    // It has to be asked after all: whoever is in front of the television presses Update.
                    abandon(context.getPackageManager().getPackageInstaller(), sessionId);
                    lastError = "";
                } else if (status == PackageInstaller.STATUS_PENDING_USER_ACTION) {
                    Intent confirm = confirmIntent(intent);
                    if (confirm == null) {
                        fail(sessionId, "Android's installer sent no confirmation screen.");
                        return;
                    }
                    ActivityInfo resolved = confirm.resolveActivityInfo(context.getPackageManager(), 0);
                    if (resolved == null) {
                        fail(sessionId, "The installer's confirmation screen can't be opened on this device.");
                        return;
                    }
                    boolean isSystem = (resolved.applicationInfo.flags & ApplicationInfo.FLAG_SYSTEM) != 0;
                    if (!isSystem) {
                        fail(sessionId, "The update confirmation did not come from Android's own installer, so it was not opened.");
                        return;
                    }
                    confirm.addFlags(Intent.FLAG_ACTIVITY_NEW_TASK);
                    if (onScreen) {
                        ask(context, confirm);
                    } else {
                        question = confirm;
                    }
                } else if (status == PackageInstaller.STATUS_FAILURE_ABORTED) {
                    // "Cancel": the update is there for another time.
                    lastError = "";
                    stopListening(sessionId);
                } else if (status == PackageInstaller.STATUS_FAILURE_STORAGE) {
                    fail(sessionId, "There isn't enough free space for the update.");
                } else if (status != PackageInstaller.STATUS_SUCCESS) {
                    // Success ends quietly (the new version replaces this process); any other
                    // status is told once, with the installer's own words.
                    String why = intent.getStringExtra(PackageInstaller.EXTRA_STATUS_MESSAGE);
                    boolean hasWhy = why != null && !why.trim().isEmpty();
                    fail(sessionId, "The update wasn't installed" + (hasWhy ? ": " + why : "."));
                } else {
                    stopListening(sessionId);
                }
            }
        };
        if (Build.VERSION.SDK_INT >= 33) {
            appContext.registerReceiver(r, new IntentFilter(ACTION), Context.RECEIVER_NOT_EXPORTED);
        } else {
            appContext.registerReceiver(r, new IntentFilter(ACTION));
        }
        receiver = r;
        receiverContext = appContext;
    }

    @SuppressWarnings("deprecation")
    private static Intent confirmIntent(Intent intent) {
        if (Build.VERSION.SDK_INT >= 33) {
            return intent.getParcelableExtra(Intent.EXTRA_INTENT, Intent.class);
        }
        return intent.getParcelableExtra(Intent.EXTRA_INTENT);
    }
}
