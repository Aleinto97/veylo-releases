package dev.veylo.nativeapp;

import android.app.Activity;
import android.content.BroadcastReceiver;
import android.content.Context;
import android.content.Intent;
import android.content.IntentFilter;
import android.media.AudioAttributes;
import android.media.AudioFocusRequest;
import android.media.AudioManager;
import android.view.Window;
import android.view.WindowManager;

/**
 * What a film asks of Android, and what Android asks of the film. While one plays the screen stays
 * on and other apps' sound stops. When the headphones go, a call comes, another app begins to play
 * or this one leaves the screen, the film pauses: its sound would come out of the speaker, over the
 * other one, or out of nowhere. After a call it goes on by itself.
 *
 * Rust says what the film does ({@link #film} and {@link #about}, from android.rs film) and
 * registers {@link #wish}, by which the film is told what to do. All else happens on the main thread.
 */
public final class VeyloPlayback {
    /** What {@link #film} is told. */
    private static final int CLOSED = 0;
    private static final int PAUSED = 1;
    private static final int PLAYS = 2;

    /** What {@link #wish} is told (android.rs film::Wish). */
    static final int PAUSE = 1;
    static final int GO_ON = 2;
    static final int STOP = 3;
    static final int NEXT = 4;
    static final int PREVIOUS = 5;
    static final int FORWARD = 6;
    static final int BACK = 7;
    static final int SEEK = 8;
    static final int LEFT = 9;
    static final int CAME_BACK = 10;

    private static AudioFocusRequest focus;
    private static BroadcastReceiver headphones;
    /** A call (or the like) paused the film: it goes on when that is over. */
    private static boolean interrupted;
    private static boolean plays;

    private VeyloPlayback() {}

    /** What the film is asked to do, and for SEEK where to go (milliseconds). */
    private static native void wish(int what, long at);

    public static void film(final Activity activity, final int state) {
        if (activity == null) return;
        activity.runOnUiThread(() -> {
            plays = state == PLAYS;
            try {
                screen(activity, state == PLAYS);
                listen(activity.getApplicationContext(), state == PLAYS);
                sound(activity, state);
                if (state == CLOSED) VeyloSession.film(activity, null);
            } catch (Throwable ignored) {
                // A system that refuses one of these: the film plays all the same.
            }
        });
    }

    /** Which film is open and where it is, each time that changes otherwise than by playing on. */
    public static void about(final Activity activity, final String title, final String line,
            final long at, final long length, final boolean plays, final float speed,
            final boolean next) {
        if (activity == null) return;
        final VeyloSession.Film film =
                new VeyloSession.Film(title, line, at, length, plays, speed, next);
        activity.runOnUiThread(() -> {
            try {
                VeyloSession.film(activity, film);
            } catch (Throwable ignored) {
                // Without a session the headphones' button does nothing here: no more than that.
            }
        });
    }

    /** The activity is on the screen again: the film shows its picture, still paused. */
    static void back(Activity activity) {
        VeyloSession.onScreen(activity, true);
        ask(CAME_BACK);
    }

    /**
     * The activity is not on the screen any more, not even as a small window. The film pauses and
     * lets the decoder go: a television has one, and whoever is on the screen now may need it. A
     * film a call had paused does not go on by itself now either: it would be heard from nowhere.
     */
    static void left(Activity activity) {
        VeyloSession.onScreen(activity, false);
        interrupted = false;
        ask(LEFT);
        if (plays) {
            ask(PAUSE);
            return;
        }
        try {
            sound(activity, PAUSED);
        } catch (Throwable ignored) {
            // Other apps keep waiting for the sound until the film is closed.
        }
    }

    /** The headphones or the small window paused it: the end of a call does not change that. */
    static void pausedByHand() {
        interrupted = false;
        ask(PAUSE);
    }

    private static void screen(Activity activity, boolean on) {
        Window window = activity.getWindow();
        if (window == null) return;
        if (on) {
            window.addFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON);
        } else {
            window.clearFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON);
        }
    }

    /** "The sound is about to come out of the speaker": headphones pulled out or out of reach. */
    private static void listen(Context context, boolean on) {
        if (on && headphones == null) {
            headphones = new BroadcastReceiver() {
                @Override
                public void onReceive(Context c, Intent intent) {
                    if (AudioManager.ACTION_AUDIO_BECOMING_NOISY.equals(intent.getAction())) {
                        ask(PAUSE);
                    }
                }
            };
            context.registerReceiver(
                    headphones, new IntentFilter(AudioManager.ACTION_AUDIO_BECOMING_NOISY));
        } else if (!on && headphones != null) {
            context.unregisterReceiver(headphones);
            headphones = null;
        }
    }

    private static void sound(Activity activity, int state) {
        AudioManager audio = (AudioManager) activity.getSystemService(Context.AUDIO_SERVICE);
        if (audio == null) return;
        if (state == PLAYS) {
            interrupted = false;
            if (focus == null) {
                focus = new AudioFocusRequest.Builder(AudioManager.AUDIOFOCUS_GAIN)
                        .setAudioAttributes(new AudioAttributes.Builder()
                                .setUsage(AudioAttributes.USAGE_MEDIA)
                                .setContentType(AudioAttributes.CONTENT_TYPE_MOVIE)
                                .build())
                        .setOnAudioFocusChangeListener(VeyloPlayback::changed)
                        .build();
                // Refused (a call is on): the viewer pressed Play, so it plays.
                audio.requestAudioFocus(focus);
            }
        } else if (focus != null && (state == CLOSED || !interrupted)) {
            interrupted = false;
            audio.abandonAudioFocusRequest(focus);
            focus = null;
        }
    }

    private static void changed(int change) {
        // (For a short sound over it, AUDIOFOCUS_LOSS_TRANSIENT_CAN_DUCK, Android turns the film
        // down by itself.)
        if (change == AudioManager.AUDIOFOCUS_LOSS_TRANSIENT) {
            interrupted = true;
            ask(PAUSE);
        } else if (change == AudioManager.AUDIOFOCUS_LOSS) {
            interrupted = false;
            ask(PAUSE);
        } else if (change == AudioManager.AUDIOFOCUS_GAIN && interrupted) {
            interrupted = false;
            ask(GO_ON);
        }
    }

    static void ask(int what) {
        ask(what, 0);
    }

    static void ask(int what, long at) {
        try {
            wish(what, at);
        } catch (UnsatisfiedLinkError e) {
            // Not registered: there is no film yet.
        }
    }
}
