package dev.veylo.nativeapp;

import android.content.Context;
import android.view.View;
import android.view.inputmethod.BaseInputConnection;
import android.view.inputmethod.EditorInfo;
import android.view.inputmethod.InputConnection;

/**
 * Where the keyboard on the screen writes: a view nobody sees, because Android has no other way. All it does is done
 * in Rust (crates/window, android/words.rs).
 */
final class VeyloWords extends View {
    VeyloWords(Context context) {
        super(context);
    }

    @Override
    public native boolean onCheckIsTextEditor();

    @Override
    public native InputConnection onCreateInputConnection(EditorInfo info);

    static final class Words extends BaseInputConnection {
        final long which;

        Words(View view, long which) {
            super(view, true);
            this.which = which;
        }

        @Override
        public native boolean beginBatchEdit();

        @Override
        public native boolean endBatchEdit();

        @Override
        public native boolean commitText(CharSequence text, int position);

        @Override
        public native boolean setComposingText(CharSequence text, int position);

        @Override
        public native boolean setSelection(int start, int end);

        @Override
        public native boolean deleteSurroundingText(int before, int after);

        @Override
        public native boolean performEditorAction(int action);

        @Override
        public native void closeConnection();
    }
}
