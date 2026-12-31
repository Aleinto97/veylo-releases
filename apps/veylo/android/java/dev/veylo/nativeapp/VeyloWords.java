package dev.veylo.nativeapp;

import android.app.Activity;
import android.content.Context;
import android.text.Editable;
import android.text.InputType;
import android.text.Selection;
import android.view.View;
import android.view.ViewGroup;
import android.view.inputmethod.BaseInputConnection;
import android.view.inputmethod.EditorInfo;
import android.view.inputmethod.InputConnection;
import android.view.inputmethod.InputMethodManager;

/**
 * Where the keyboard on the screen writes: a view nobody sees, because Android has no other way. It keeps the text
 * the keyboard knows of, and tells Rust (crates/window, android/words.rs) after each change what is different: where
 * the caret goes, how much before it goes away, and what is written there. So accents, suggestions, swiping and other
 * languages' keyboards work as in every app.
 */
public final class VeyloWords extends View {
    private static VeyloWords view;
    private int kind;

    private VeyloWords(Context context) {
        super(context);
    }

    /** kind: 0 the keyboard goes, 1 for words, 2 for a secret. anew: what it knows of the text is no longer so. */
    public static void show(final Activity activity, final int kind, final boolean anew) {
        activity.runOnUiThread(() -> {
            InputMethodManager keyboard =
                    (InputMethodManager) activity.getSystemService(Context.INPUT_METHOD_SERVICE);
            if (view == null) {
                view = new VeyloWords(activity);
                activity.addContentView(view, new ViewGroup.LayoutParams(1, 1));
            }
            boolean other = view.kind != kind;
            view.kind = kind;
            if (kind == 0) {
                keyboard.hideSoftInputFromWindow(view.getWindowToken(), 0);
                // (Or Android would have it back when somebody comes back to the window.)
                view.setFocusable(false);
                return;
            }
            view.setFocusableInTouchMode(true);
            view.requestFocus();
            if (anew || other) {
                keyboard.restartInput(view);
            }
            keyboard.showSoftInput(view, 0);
        });
    }

    @Override
    public boolean onCheckIsTextEditor() {
        return kind != 0;
    }

    @Override
    public InputConnection onCreateInputConnection(EditorInfo info) {
        info.inputType = kind == 2
                ? InputType.TYPE_CLASS_TEXT | InputType.TYPE_TEXT_VARIATION_PASSWORD
                : InputType.TYPE_CLASS_TEXT | InputType.TYPE_TEXT_FLAG_NO_SUGGESTIONS;
        info.imeOptions = EditorInfo.IME_ACTION_DONE | EditorInfo.IME_FLAG_NO_FULLSCREEN
                | EditorInfo.IME_FLAG_NO_EXTRACT_UI;
        info.initialSelStart = 0;
        info.initialSelEnd = 0;
        return new Words(this);
    }

    private static final class Words extends BaseInputConnection {
        /** As Rust was told last. */
        private String told = "";
        private int caret;
        private int batches;

        Words(View view) {
            super(view, true);
        }

        /** Tells what is different now. */
        private boolean tell(boolean done) {
            if (batches > 0) {
                return done;
            }
            Editable text = getEditable();
            String now = text.toString();
            int at = Math.max(0, Selection.getSelectionEnd(text));
            int same = 0;
            int least = Math.min(told.length(), now.length());
            while (same < least && told.charAt(same) == now.charAt(same)) {
                same++;
            }
            int end = 0;
            while (end < least - same
                    && told.charAt(told.length() - 1 - end) == now.charAt(now.length() - 1 - end)) {
                end++;
            }
            // (Never half of a letter that is two to Java.)
            while (same > 0 && Character.isHighSurrogate(now.charAt(same - 1))) {
                same--;
            }
            while (end > 0 && Character.isLowSurrogate(now.charAt(now.length() - end))) {
                end--;
            }
            String gone = told.substring(same, told.length() - end);
            String come = now.substring(same, now.length() - end);
            if (!gone.isEmpty() || !come.isEmpty()) {
                changed(letters(told, caret, told.length() - end), letters(gone, 0, gone.length()), come);
                caret = now.length() - end;
                told = now;
            }
            if (at != caret) {
                changed(letters(now, caret, at), 0, "");
                caret = at;
            }
            return done;
        }

        /** How many letters there are from one place to another. */
        private static int letters(String text, int from, int to) {
            return from <= to ? text.codePointCount(from, to) : -text.codePointCount(to, from);
        }

        @Override
        public boolean beginBatchEdit() {
            batches++;
            return true;
        }

        @Override
        public boolean endBatchEdit() {
            batches = Math.max(0, batches - 1);
            tell(true);
            return batches > 0;
        }

        @Override
        public boolean commitText(CharSequence text, int position) {
            if ("\n".contentEquals(text)) {
                done();
                return true;
            }
            return tell(super.commitText(text, position));
        }

        @Override
        public boolean setComposingText(CharSequence text, int position) {
            return tell(super.setComposingText(text, position));
        }

        @Override
        public boolean setSelection(int start, int end) {
            return tell(super.setSelection(start, end));
        }

        @Override
        public boolean deleteSurroundingText(int before, int after) {
            // (What was there before the keyboard came it does not know: that goes, too.)
            int more = before - Math.max(0, Selection.getSelectionStart(getEditable()));
            tell(super.deleteSurroundingText(before, after));
            if (more > 0) {
                changed(0, more, "");
            }
            return true;
        }

        @Override
        public boolean performEditorAction(int action) {
            done();
            return true;
        }

        @Override
        public void closeConnection() {
            super.closeConnection();
            batches = 0;
        }
    }

    /** The caret goes so many letters on (or back), so many before it go away, and this is written there. */
    private static native void changed(int caret, int erase, String text);

    /** The key that ends it. */
    private static native void done();
}
