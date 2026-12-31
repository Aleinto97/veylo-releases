//! What is written, by the keyboard on the screen (`VeyloWords.java`) and by one with keys; what is copied and pasted.

use std::collections::VecDeque;
use std::ffi::c_void;
use std::ptr::null_mut;
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::{Mutex, MutexGuard, OnceLock, PoisonError};

use egui::{IMEPurpose, Key};
use veylo_base::error::{Context, Result};
use veylo_base::java::{self, called, came, on_main, Global, Java, Object, Value};

use super::system::Handle;
use crate::input::{Input, Stroke};
use crate::typed::{Change, Typed};

static CHANGES: Mutex<VecDeque<Change>> = Mutex::new(VecDeque::new());
fn tell(changes: impl IntoIterator<Item = Change>) {
    let mut all = CHANGES.lock().unwrap_or_else(PoisonError::into_inner);
    let long = all.len();
    all.extend(changes);
    let is_more = all.len() > long;
    drop(all);
    if is_more {
        super::wake();
    }
}

/// What is written now: nothing, words, or a secret.
static KIND: AtomicU8 = AtomicU8::new(NOTHING);
const NOTHING: u8 = 0;
const WORDS: u8 = 1;
const SECRET: u8 = 2;

/// What the keyboard writes into (`VeyloWords.Words`): there is a new one each time it begins anew.
struct Line {
    which: i64,
    typed: Typed,
    /// So many changes of its own that belong together are under way.
    batches: u32,
}
static LINE: Mutex<Line> = Mutex::new(Line {
    which: 0,
    typed: Typed::new(),
    batches: 0,
});
fn line() -> MutexGuard<'static, Line> {
    LINE.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The keyboard comes, for this kind of text, or goes. `is_anew`: what it knows of the text is no longer so.
pub fn show(purpose: Option<IMEPurpose>, is_anew: bool) {
    let kind = match purpose {
        None => NOTHING,
        Some(IMEPurpose::Password) => SECRET,
        Some(_) => WORDS,
    };
    on_main(move || {
        if let Err(why) = java::with(|java| show_now(java, kind, is_anew)) {
            eprintln!("The keyboard on the screen: {why:#}");
        }
    });
}
fn show_now(java: Java<'_>, kind: u8, is_anew: bool) -> Result<()> {
    static VIEW: OnceLock<Global> = OnceLock::new();
    let keyboard = java.service("input_method")?;
    if VIEW.get().is_none() {
        let context = java.activity()?;
        let new = "dev/veylo/nativeapp/VeyloWords.<init>(Landroid/content/Context;)V";
        let view = java.make(new, &[context.into()])?;
        let size = "android/view/ViewGroup$LayoutParams.<init>(II)V";
        let size = java.make(size, &[1.into(), 1.into()])?;
        let add = "android/app/Activity.addContentView(Landroid/view/View;\
                   Landroid/view/ViewGroup$LayoutParams;)V";
        java.call(context, add, &[view.into(), size.into()])?;
        let _ = VIEW.set(Global::new(java, view)?);
    }
    let view = VIEW.get().context("no view")?.get(java)?;
    let is_other = KIND.swap(kind, Ordering::Relaxed) != kind;
    if kind == NOTHING {
        let token = "android/view/View.getWindowToken()Landroid/os/IBinder;";
        let token = java.call(view, token, &[])?;
        let hide = "android/view/inputmethod/InputMethodManager.hideSoftInputFromWindow(\
                    Landroid/os/IBinder;I)Z";
        java.call(keyboard, hide, &[token, 0.into()])?;
        // (Or Android would have it back when somebody comes back to the window.)
        let focus = "android/view/View.setFocusable(Z)V";
        java.call(view, focus, &[false.into()])?;
        return Ok(());
    }
    let focus = "android/view/View.setFocusableInTouchMode(Z)V";
    java.call(view, focus, &[true.into()])?;
    java.call(view, "android/view/View.requestFocus()Z", &[])?;
    if is_anew || is_other {
        let anew = "android/view/inputmethod/InputMethodManager.restartInput(Landroid/view/View;)V";
        java.call(keyboard, anew, &[view.into()])?;
    }
    let show = "android/view/inputmethod/InputMethodManager.showSoftInput(Landroid/view/View;I)Z";
    java.call(keyboard, show, &[view.into(), 0.into()])?;
    Ok(())
}

// ---------------------------------------------------------------------------------------------------------------------
// What Android asks of the view, and the keyboard of what it writes into, on the main thread

unsafe extern "system" fn is_editor(_table: Handle, _view: Handle) -> u8 {
    (KIND.load(Ordering::Relaxed) != NOTHING).into()
}
unsafe extern "system" fn connect(table: Handle, view: Handle, info: Handle) -> Handle {
    let connect = |java: Java<'_>| {
        // SAFETY: what came with the call.
        let (view, info) = unsafe { (came(view), came(info)) };
        let (view, info) = (view.context("no view")?, info.context("no editor")?);
        // `TYPE_CLASS_TEXT`, with `TYPE_TEXT_VARIATION_PASSWORD` or `TYPE_TEXT_FLAG_NO_SUGGESTIONS`
        let kind = match KIND.load(Ordering::Relaxed) {
            SECRET => 0x1 | 0x80,
            _ => 0x1 | 0x8_0000,
        };
        // `IME_ACTION_DONE`, `IME_FLAG_NO_FULLSCREEN`, `IME_FLAG_NO_EXTRACT_UI`
        let options = 0x6 | 0x200_0000 | 0x1000_0000;
        java.set_number(
            info,
            "android/view/inputmethod/EditorInfo.inputType:I",
            kind,
        )?;
        java.set_number(
            info,
            "android/view/inputmethod/EditorInfo.imeOptions:I",
            options,
        )?;
        java.set_number(
            info,
            "android/view/inputmethod/EditorInfo.initialSelStart:I",
            0,
        )?;
        java.set_number(
            info,
            "android/view/inputmethod/EditorInfo.initialSelEnd:I",
            0,
        )?;
        let which = {
            let mut line = line();
            let which = line.which + 1;
            *line = Line {
                which,
                typed: Typed::new(),
                batches: 0,
            };
            which
        };
        let new = "dev/veylo/nativeapp/VeyloWords$Words.<init>(Landroid/view/View;J)V";
        Ok(java.make(new, &[view.into(), which.into()])?.as_ptr())
    };
    // SAFETY: what came with the call.
    unsafe { called(table, null_mut(), connect) }
}
const WHICH: &str = "dev/veylo/nativeapp/VeyloWords$Words.which:J";
const TEXT: &str =
    "android/view/inputmethod/BaseInputConnection.getEditable()Landroid/text/Editable;";

/// Tells what is different now, if nothing more belongs to it.
fn look(java: Java<'_>, words: Object<'_>) -> Result<()> {
    let which = java.long_number(words, WHICH)?;
    let text = java.call(words, TEXT, &[])?.object().context("no text")?;
    let caret = "android/text/Selection.getSelectionEnd(Ljava/lang/CharSequence;)I";
    let caret = java.call_static(caret, &[text.into()])?.int().max(0);
    let text = java.call(text, "java/lang/Object.toString()Ljava/lang/String;", &[])?;
    let text = java.letters(text.object().context("no words in it")?);
    let mut line = line();
    if line.which == which && line.batches == 0 {
        tell(line.typed.changes(&text, caret.cast_unsigned() as usize));
    }
    Ok(())
}
/// Android's own does it (`BaseInputConnection`), and then what is different is told.
///
/// # Safety
/// What came with a call of the keyboard's.
unsafe fn did(table: Handle, words: Handle, what: &'static str, with: &[Value<'_>]) -> u8 {
    let answer = |java: Java<'_>| {
        // SAFETY: the caller's.
        let words = unsafe { came(words) }.context("no words")?;
        let is_done = java.call_parent(words, what, with)?.truth();
        look(java, words)?;
        Ok(is_done.into())
    };
    // SAFETY: the caller's.
    unsafe { called(table, 0, answer) }
}
/// Changes the count of what is under way, and says how much still is.
unsafe fn batch(table: Handle, words: Handle, change: impl FnOnce(u32) -> u32) -> u8 {
    let answer = |java: Java<'_>| {
        // SAFETY: what came with the call.
        let words = unsafe { came(words) }.context("no words")?;
        let which = java.long_number(words, WHICH)?;
        let batches = {
            let mut line = line();
            if line.which != which {
                return Ok(0);
            }
            line.batches = change(line.batches);
            line.batches
        };
        look(java, words)?;
        Ok((batches > 0).into())
    };
    // SAFETY: what came with the call.
    unsafe { called(table, 0, answer) }
}
unsafe extern "system" fn begin_batch(table: Handle, words: Handle) -> u8 {
    // SAFETY: what came with the call.
    unsafe { batch(table, words, |batches| batches.saturating_add(1)) };
    1
}
unsafe extern "system" fn end_batch(table: Handle, words: Handle) -> u8 {
    // SAFETY: what came with the call.
    unsafe { batch(table, words, |batches| batches.saturating_sub(1)) }
}
unsafe extern "system" fn commit(table: Handle, words: Handle, text: Handle, at: i32) -> u8 {
    // SAFETY: what came with the call.
    unsafe {
        let is_enter = called(table, false, |java| {
            let text = came(text).context("no text")?;
            let text = java.call(text, "java/lang/Object.toString()Ljava/lang/String;", &[])?;
            Ok(java.read_value(text).as_deref() == Some("\n"))
        });
        if is_enter {
            return end(table, words, 0);
        }
        let commit = "android/view/inputmethod/BaseInputConnection.commitText(\
                      Ljava/lang/CharSequence;I)Z";
        did(
            table,
            words,
            commit,
            &[Value::Object(came(text)), at.into()],
        )
    }
}
unsafe extern "system" fn compose(table: Handle, words: Handle, text: Handle, at: i32) -> u8 {
    let compose = "android/view/inputmethod/BaseInputConnection.setComposingText(\
                   Ljava/lang/CharSequence;I)Z";
    // SAFETY: what came with the call.
    unsafe {
        did(
            table,
            words,
            compose,
            &[Value::Object(came(text)), at.into()],
        )
    }
}
unsafe extern "system" fn select(table: Handle, words: Handle, from: i32, to: i32) -> u8 {
    let select = "android/view/inputmethod/BaseInputConnection.setSelection(II)Z";
    // SAFETY: what came with the call.
    unsafe { did(table, words, select, &[from.into(), to.into()]) }
}
unsafe extern "system" fn delete(table: Handle, words: Handle, before: i32, after: i32) -> u8 {
    let delete = "android/view/inputmethod/BaseInputConnection.deleteSurroundingText(II)Z";
    // SAFETY: what came with the call.
    unsafe {
        // (What was there before the keyboard came it does not know: that goes, too.)
        let more = called(table, 0, |java| {
            let text = java.call(came(words).context("no words")?, TEXT, &[])?;
            let start = "android/text/Selection.getSelectionStart(Ljava/lang/CharSequence;)I";
            Ok(before.saturating_sub(java.call_static(start, &[text])?.int().max(0)))
        });
        did(table, words, delete, &[before.into(), after.into()]);
        if let Ok(more @ 1..) = usize::try_from(more) {
            tell([Change::Erase(more)]);
        }
    }
    1
}
unsafe extern "system" fn end(_table: Handle, _words: Handle, _action: i32) -> u8 {
    tell([Change::Done]);
    1
}
unsafe extern "system" fn close(table: Handle, words: Handle) {
    let close = "android/view/inputmethod/BaseInputConnection.closeConnection()V";
    // SAFETY: what came with the call.
    unsafe {
        called(table, (), |java| {
            let words = came(words).context("no words")?;
            java.call_parent(words, close, &[]).map(|_| ())
        });
        batch(table, words, |_| 0);
    }
}
/// Its methods, once.
pub fn register(java: Java<'_>) -> Result<()> {
    let connect_kinds =
        c"(Landroid/view/inputmethod/EditorInfo;)Landroid/view/inputmethod/InputConnection;";
    let view = [
        (c"onCheckIsTextEditor", c"()Z", is_editor as *const c_void),
        (
            c"onCreateInputConnection",
            connect_kinds,
            connect as *const c_void,
        ),
    ];
    let text = c"(Ljava/lang/CharSequence;I)Z";
    let words = [
        (c"beginBatchEdit", c"()Z", begin_batch as *const c_void),
        (c"endBatchEdit", c"()Z", end_batch as *const c_void),
        (c"commitText", text, commit as *const c_void),
        (c"setComposingText", text, compose as *const c_void),
        (c"setSelection", c"(II)Z", select as *const c_void),
        (c"deleteSurroundingText", c"(II)Z", delete as *const c_void),
        (c"performEditorAction", c"(I)Z", end as *const c_void),
        (c"closeConnection", c"()V", close as *const c_void),
    ];
    // SAFETY: each function takes and gives what its kinds say.
    unsafe {
        java.register("dev/veylo/nativeapp/VeyloWords", &view)?;
        java.register("dev/veylo/nativeapp/VeyloWords$Words", &words)
    }
}

// ---------------------------------------------------------------------------------------------------------------------
// On our thread

/// Whether anything of it waits.
pub fn hear(input: &mut Input) {
    let changes = std::mem::take(&mut *CHANGES.lock().unwrap_or_else(PoisonError::into_inner));
    let mut none = || None;
    let mut press = |input: &mut Input, key| {
        for is_down in [true, false] {
            let stroke = Stroke {
                key: Some(key),
                place: Some(key),
                is_down,
                text: None,
            };
            input.key(stroke, &mut none);
        }
    };
    for change in changes {
        match change {
            Change::Move(by) => {
                let key = if by < 0 {
                    Key::ArrowLeft
                } else {
                    Key::ArrowRight
                };
                (0..by.unsigned_abs().min(1000)).for_each(|_| press(input, key));
            }
            Change::Erase(many) => input.erase(many, 0),
            Change::Write(text) => input.write(text),
            Change::Done => press(input, Key::Enter),
        }
    }
}

/// What the keys of a keyboard write.
#[derive(Default)]
pub struct Letters {
    /// The map of one device, as Java has it.
    map: Option<(i32, Global)>,
    /// An accent that waits for its letter.
    accent: Option<i32>,
}
/// `KeyCharacterMap.COMBINING_ACCENT`
const ACCENT: i32 = i32::MIN;
impl Letters {
    /// What a key writes, if it writes something.
    pub fn of(&mut self, device: i32, code: i32, held: i32, is_down: bool) -> Option<char> {
        let accent = &mut self.accent;
        let map = &mut self.map;
        let said = java::with(|java| {
            if map.as_ref().is_none_or(|(known, _)| *known != device) {
                let load = "android/view/KeyCharacterMap.load(I)Landroid/view/KeyCharacterMap;";
                let found = java.call_static(load, &[device.into()])?;
                let found = found.object().context("no map of this keyboard")?;
                *map = Some((device, Global::new(java, found)?));
            }
            let (_, map) = map.as_ref().context("no map of this keyboard")?;
            let map = map.get(java)?;
            let get = "android/view/KeyCharacterMap.get(II)I";
            let letter = java.call(map, get, &[code.into(), held.into()])?.int();
            if !is_down || letter == 0 {
                return Ok(letter);
            }
            if letter & ACCENT != 0 {
                *accent = Some(letter & !ACCENT);
                return Ok(0);
            }
            let Some(accent) = accent.take() else {
                return Ok(letter);
            };
            let both = "android/view/KeyCharacterMap.getDeadChar(II)I";
            let both = java.call_static(both, &[accent.into(), letter.into()])?;
            Ok(both.int())
        });
        let letter = said.unwrap_or(0);
        u32::try_from(letter)
            .ok()
            .and_then(char::from_u32)
            .filter(|letter| *letter != '\0')
    }
}

/// Puts a text where every app finds it, and says that it is not to be shown there: Recovery Keys and add-on links pass
/// through here.
pub fn copy(label: &str, text: &str) -> Result<()> {
    java::with(|java| {
        let clip = "android/content/ClipData.newPlainText(Ljava/lang/CharSequence;\
                    Ljava/lang/CharSequence;)Landroid/content/ClipData;";
        let with = [java.text(label)?.into(), java.text(text)?.into()];
        let clip = java.call_static(clip, &with)?.object();
        let clip = clip.context("nothing to copy")?;
        let about = "android/content/ClipData.getDescription()Landroid/content/ClipDescription;";
        let about = java.call(clip, about, &[])?.object();
        let marks = java.make("android/os/PersistableBundle.<init>()V", &[])?;
        // (`ClipDescription.EXTRA_IS_SENSITIVE`, by its value: the name is Android 13's.)
        let name = java.text("android.content.extra.IS_SENSITIVE")?;
        let mark = "android/os/BaseBundle.putBoolean(Ljava/lang/String;Z)V";
        java.call(marks, mark, &[name.into(), true.into()])?;
        let mark = "android/content/ClipDescription.setExtras(Landroid/os/PersistableBundle;)V";
        java.call(about.context("no words about it")?, mark, &[marks.into()])?;
        let copy = "android/content/ClipboardManager.setPrimaryClip(Landroid/content/ClipData;)V";
        java.call(java.service("clipboard")?, copy, &[clip.into()])?;
        Ok(())
    })
}
/// What was copied last, as text.
pub fn paste() -> Result<Option<String>> {
    java::with(|java| {
        let clip = "android/content/ClipboardManager.getPrimaryClip()Landroid/content/ClipData;";
        let clip = java.call(java.service("clipboard")?, clip, &[])?.object();
        let Some(clip) = clip else { return Ok(None) };
        let many = java.call(clip, "android/content/ClipData.getItemCount()I", &[])?;
        if many.int() < 1 {
            return Ok(None);
        }
        let item = "android/content/ClipData.getItemAt(I)Landroid/content/ClipData$Item;";
        let item = java.call(clip, item, &[0.into()])?.object();
        let Some(item) = item else { return Ok(None) };
        let text = "android/content/ClipData$Item.coerceToText(Landroid/content/Context;)\
                    Ljava/lang/CharSequence;";
        let text = java.call(item, text, &[java.activity()?.into()])?.object();
        let Some(text) = text else { return Ok(None) };
        let text = java.call(text, "java/lang/Object.toString()Ljava/lang/String;", &[])?;
        Ok(java.read_value(text))
    })
}
