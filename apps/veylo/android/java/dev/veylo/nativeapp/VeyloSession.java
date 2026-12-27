package dev.veylo.nativeapp;

import android.app.Activity;
import android.media.MediaMetadata;
import android.media.session.MediaSession;
import android.media.session.PlaybackState;
import android.os.Handler;
import android.os.Looper;
import android.os.SystemClock;

/**
 * The film as the rest of Android has it, while it is open and Veylo is on the screen: the button
 * on the headphones, the small window's own Pause, a watch or a voice reach it through this. Where
 * an app has none, the headphones' button starts whatever played music last.
 *
 * All on the main thread. What is asked for goes the way of {@link VeyloPlayback#ask}.
 */
final class VeyloSession {
    /** The film as it was told last; null: none is open. */
    static final class Film {
        final String title;
        /** Which episode, or nothing. */
        final String line;
        /** Where it is and how long, in milliseconds (0: nobody knows). */
        final long at;
        final long length;
        final boolean plays;
        /** How fast its time runs now: nothing while it waits for the line. */
        final float speed;
        /** There is one to go on to. */
        final boolean next;
        /** When that was so. */
        final long when = SystemClock.elapsedRealtime();

        Film(String title, String line, long at, long length, boolean plays, float speed, boolean next) {
            this.title = title;
            this.line = line;
            this.at = at;
            this.length = length;
            this.plays = plays;
            this.speed = speed;
            this.next = next;
        }
    }

    private static MediaSession session;
    private static Film film;
    private static boolean onScreen = true;

    private VeyloSession() {}

    static void film(Activity activity, Film now) {
        film = now;
        show(activity);
    }

    /** Veylo came to the screen or left it. Behind another app it is not for the headphones. */
    static void onScreen(Activity activity, boolean is) {
        onScreen = is;
        try {
            show(activity);
        } catch (Throwable ignored) {
            // Without a session the headphones' button does nothing here: no more than that.
        }
    }

    private static void show(Activity activity) {
        Film now = film;
        if (now == null || !onScreen) {
            if (session != null) {
                session.setActive(false);
                session.release();
                session = null;
            }
            return;
        }
        if (session == null) {
            session = new MediaSession(activity, "Veylo");
            session.setCallback(new Asked(), new Handler(Looper.getMainLooper()));
        }
        long can = PlaybackState.ACTION_PLAY | PlaybackState.ACTION_PAUSE
                | PlaybackState.ACTION_PLAY_PAUSE | PlaybackState.ACTION_STOP
                | PlaybackState.ACTION_SKIP_TO_PREVIOUS;
        if (now.length > 0) {
            can |= PlaybackState.ACTION_SEEK_TO | PlaybackState.ACTION_REWIND
                    | PlaybackState.ACTION_FAST_FORWARD;
        }
        if (now.next) {
            can |= PlaybackState.ACTION_SKIP_TO_NEXT;
        }
        session.setPlaybackState(new PlaybackState.Builder()
                .setActions(can)
                .setState(now.plays ? PlaybackState.STATE_PLAYING : PlaybackState.STATE_PAUSED,
                        now.at, now.speed, now.when)
                .build());
        MediaMetadata.Builder about = new MediaMetadata.Builder()
                .putString(MediaMetadata.METADATA_KEY_TITLE, now.title);
        if (!now.line.isEmpty()) {
            about.putString(MediaMetadata.METADATA_KEY_ARTIST, now.line);
        }
        if (now.length > 0) {
            about.putLong(MediaMetadata.METADATA_KEY_DURATION, now.length);
        }
        session.setMetadata(about.build());
        session.setActive(true);
    }

    private static final class Asked extends MediaSession.Callback {
        @Override
        public void onPlay() {
            VeyloPlayback.ask(VeyloPlayback.GO_ON);
        }

        @Override
        public void onPause() {
            VeyloPlayback.pausedByHand();
        }

        @Override
        public void onStop() {
            VeyloPlayback.ask(VeyloPlayback.STOP);
        }

        @Override
        public void onSkipToNext() {
            VeyloPlayback.ask(VeyloPlayback.NEXT);
        }

        @Override
        public void onSkipToPrevious() {
            VeyloPlayback.ask(VeyloPlayback.PREVIOUS);
        }

        @Override
        public void onFastForward() {
            VeyloPlayback.ask(VeyloPlayback.FORWARD);
        }

        @Override
        public void onRewind() {
            VeyloPlayback.ask(VeyloPlayback.BACK);
        }

        @Override
        public void onSeekTo(long at) {
            VeyloPlayback.ask(VeyloPlayback.SEEK, at);
        }
    }
}
