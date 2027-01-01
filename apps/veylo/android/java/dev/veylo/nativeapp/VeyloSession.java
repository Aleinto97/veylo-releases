package dev.veylo.nativeapp;

import android.media.session.MediaSession;

/** The buttons of headphones, of the small window and of a watch: Rust answers them (apps/veylo/src/android/film.rs). */
final class VeyloSession extends MediaSession.Callback {
    @Override
    public native void onPlay();

    @Override
    public native void onPause();

    @Override
    public native void onStop();

    @Override
    public native void onSkipToNext();

    @Override
    public native void onSkipToPrevious();

    @Override
    public native void onFastForward();

    @Override
    public native void onRewind();

    @Override
    public native void onSeekTo(long at);
}
