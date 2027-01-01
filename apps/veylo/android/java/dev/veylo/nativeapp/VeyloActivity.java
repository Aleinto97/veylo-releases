package dev.veylo.nativeapp;

import android.app.NativeActivity;
import android.content.Intent;

/**
 * Veylo's only activity: Android's own for programs without Java, which loads libveylo.so and tells it nearly
 * everything (see the manifest's android.app.lib_name). These two it keeps to itself; Rust answers them, too
 * (crates/window, android/mod.rs).
 */
public final class VeyloActivity extends NativeActivity {
    @Override
    protected native void onNewIntent(Intent intent);

    @Override
    protected native void onActivityResult(int request, int result, Intent data);
}
