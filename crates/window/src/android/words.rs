//! What is written, by the keyboard on the screen (`VeyloWords.java`) and by one with keys; what is copied and pasted.

use std::collections::VecDeque;
use std::ffi::c_void;
use std::sync::{Mutex, PoisonError};

use egui::{IMEPurpose, Key};
use veylo_base::error::{Context, Result};
use veylo_base::java::{self, Global, Value};

use crate::input::{Input, Stroke};

/// What the keyboard on the screen did to the text it knows of.
#[derive(Clone, Debug, PartialEq)]
enum Change {
    /// The caret goes so many letters on, or back.
    Move(i32),
    /// So many letters before the caret go.
    Erase(usize),
    Write(String),
    /// The key that ends it.
    Done,
}
static CHANGES: Mutex<VecDeque<Change>> = Mutex::new(VecDeque::new());

const WORDS: &str = "dev.veylo.nativeapp.VeyloWords";

unsafe extern "system" fn changed(
    table: *mut c_void,
    _class: *mut c_void,
    caret: i32,
    erase: i32,
    text: *mut c_void,
) {
    // SAFETY: what came with the call.
    let text = unsafe { java::read_argument(table, text) };
    let mut changes = CHANGES.lock().unwrap_or_else(PoisonError::into_inner);
    if caret != 0 {
        changes.push_back(Change::Move(caret));
    }
    if erase > 0 {
        changes.push_back(Change::Erase(erase.cast_unsigned() as usize));
    }
    if !text.is_empty() {
        changes.push_back(Change::Write(text));
    }
    drop(changes);
    super::wake();
}
unsafe extern "system" fn done(_table: *mut c_void, _class: *mut c_void) {
    let mut changes = CHANGES.lock().unwrap_or_else(PoisonError::into_inner);
    changes.push_back(Change::Done);
    drop(changes);
    super::wake();
}
/// Its methods, once.
pub fn register() -> Result<()> {
    java::with(|java| {
        let class = java.own_class(WORDS)?;
        // SAFETY: each function takes what its kinds say.
        unsafe {
            java.register(
                class,
                &[
                    (
                        c"changed",
                        c"(IILjava/lang/String;)V",
                        changed as *const c_void,
                    ),
                    (c"done", c"()V", done as *const c_void),
                ],
            )
        }
    })
}
/// The keyboard comes, for this kind of text, or goes. `is_anew`: what it knows of the text is no longer so.
pub fn show(purpose: Option<IMEPurpose>, is_anew: bool) {
    let kind = match purpose {
        None => 0,
        Some(IMEPurpose::Password) => 2,
        Some(_) => 1,
    };
    let shown = java::with(|java| {
        let class = java.own_class(WORDS)?;
        let kinds = c"(Landroid/app/Activity;IZ)V";
        let with = [
            java.activity()?.into(),
            Value::Int(kind),
            Value::Truth(is_anew),
        ];
        java.call_static(class, c"show", kinds, &with)?;
        Ok(())
    });
    if let Err(why) = shown {
        eprintln!("The keyboard on the screen: {why:#}");
    }
}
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
                let class = java.class(c"android/view/KeyCharacterMap")?;
                let kinds = c"(I)Landroid/view/KeyCharacterMap;";
                let found = java.call_static(class, c"load", kinds, &[device.into()])?;
                let found = found.object().context("no map of this keyboard")?;
                *map = Some((device, Global::new(java, found)?));
            }
            let (_, map) = map.as_ref().context("no map of this keyboard")?;
            let map = map.get(java)?;
            let letter = java
                .call(map, c"get", c"(II)I", &[code.into(), held.into()])?
                .int();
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
            let class = java.class(c"android/view/KeyCharacterMap")?;
            let with = [accent.into(), letter.into()];
            Ok(java
                .call_static(class, c"getDeadChar", c"(II)I", &with)?
                .int())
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
        let clipboard = java.service("clipboard")?;
        let class = java.class(c"android/content/ClipData")?;
        let kinds = c"(Ljava/lang/CharSequence;Ljava/lang/CharSequence;)Landroid/content/ClipData;";
        let with = [java.text(label)?.into(), java.text(text)?.into()];
        let clip = java
            .call_static(class, c"newPlainText", kinds, &with)?
            .object();
        let clip = clip.context("nothing to copy")?;
        let kinds = c"()Landroid/content/ClipDescription;";
        let about = java.call(clip, c"getDescription", kinds, &[])?.object();
        let marks = java.make(java.class(c"android/os/PersistableBundle")?, c"()V", &[])?;
        // (`ClipDescription.EXTRA_IS_SENSITIVE`, by its value: the name is Android 13's.)
        let name = java.text("android.content.extra.IS_SENSITIVE")?;
        let with = [name.into(), true.into()];
        java.call(marks, c"putBoolean", c"(Ljava/lang/String;Z)V", &with)?;
        let kinds = c"(Landroid/os/PersistableBundle;)V";
        java.call(
            about.context("no words about it")?,
            c"setExtras",
            kinds,
            &[marks.into()],
        )?;
        let kinds = c"(Landroid/content/ClipData;)V";
        java.call(clipboard, c"setPrimaryClip", kinds, &[clip.into()])?;
        Ok(())
    })
}
/// What was copied last, as text.
pub fn paste() -> Result<Option<String>> {
    java::with(|java| {
        let clipboard = java.service("clipboard")?;
        if !java
            .call(clipboard, c"hasPrimaryClip", c"()Z", &[])?
            .truth()
        {
            return Ok(None);
        }
        let kinds = c"()Landroid/content/ClipData;";
        let clip = java
            .call(clipboard, c"getPrimaryClip", kinds, &[])?
            .object();
        let Some(clip) = clip else { return Ok(None) };
        if java.call(clip, c"getItemCount", c"()I", &[])?.int() < 1 {
            return Ok(None);
        }
        let kinds = c"(I)Landroid/content/ClipData$Item;";
        let item = java.call(clip, c"getItemAt", kinds, &[0.into()])?.object();
        let Some(item) = item else { return Ok(None) };
        let kinds = c"(Landroid/content/Context;)Ljava/lang/CharSequence;";
        let text = java
            .call(item, c"coerceToText", kinds, &[java.activity()?.into()])?
            .object();
        let Some(text) = text else { return Ok(None) };
        let text = java.call(text, c"toString", c"()Ljava/lang/String;", &[])?;
        Ok(java.read_value(text))
    })
}
