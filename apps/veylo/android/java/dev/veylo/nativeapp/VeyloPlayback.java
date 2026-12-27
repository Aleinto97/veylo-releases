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
 * Rust says what the film does ({@link #film}, from android.rs film_state) and registers
 * {@link #wish}, by which the film is told to pause or go on. All else happens on the main thread.
 */
public final class VeyloPlayback {
    /** What {@link #film} is told. */
    private static final int CLOSED = 0;
    private static final int PAUSED = 1;
    private static final int PLAYS = 2;

    private static AudioFocusRequest focus;
    private static BroadcastReceiver headphones;
    /** A call (or the like) paused the film: it goes on when that is over. */
    private static boolean interrupted;
    private static boolean plays;

    private VeyloPlayback() {}

    /** The film was asked to pause (false) or to go on (true). */
    private static native void wish(boolean play);

    public static void film(final Activity activity, final int state) {
        if (activity == null) return;
        activity.runOnUiThread(() -> {
            plays = state == PLAYS;
            try {
                screen(activity, state == PLAYS);
                listen(activity.getApplicationContext(), state == PLAYS);
                sound(activity, state);
            } catch (Throwable ignored) {
                // A system that refuses one of these: the film plays all the same.
            }
        });
    }

    /**
     * The activity is not on the screen any more, not even as a small window. A film a call had
     * paused does not go on by itself now either: it would be heard from nowhere.
     */
    static void left(Activity activity) {
        interrupted = false;
        if (plays) {
            ask(false);
            return;
        }
        try {
            sound(activity, PAUSED);
        } catch (Throwable ignored) {
            // Other apps keep waiting for the sound until the film is closed.
        }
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
                        ask(false);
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
            ask(false);
        } else if (change == AudioManager.AUDIOFOCUS_LOSS) {
            interrupted = false;
            ask(false);
        } else if (change == AudioManager.AUDIOFOCUS_GAIN && interrupted) {
            interrupted = false;
            ask(true);
        }
    }

    private static void ask(boolean play) {
        try {
            wish(play);
        } catch (UnsatisfiedLinkError e) {
            // Not registered: there is no film yet.
        }
    }
}
