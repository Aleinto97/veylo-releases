package dev.veylo.nativeapp;

import android.content.BroadcastReceiver;
import android.content.Context;
import android.content.Intent;
import java.lang.reflect.InvocationHandler;
import java.lang.reflect.Method;

/** Whatever Android calls that is not an activity, a view or a class of its own: Rust answers (crates/base, java/door.rs). */
final class VeyloDoor extends BroadcastReceiver implements InvocationHandler {
    /** Which of Rust's answers it is. */
    final long which;

    VeyloDoor(long which) {
        this.which = which;
    }

    @Override
    public native Object invoke(Object proxy, Method method, Object[] with);

    @Override
    public native void onReceive(Context context, Intent intent);
}
