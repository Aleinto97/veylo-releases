//! Files that leave Veylo or come into it by the viewer's own hand: its private folder is out of their reach. Out into
//! Downloads, in through Android's own picker. Neither needs a permission.

use std::fs::File;
use std::io::{Read, Write};
use std::os::fd::FromRawFd;
use std::path::PathBuf;
use std::sync::{Mutex, PoisonError};

use veylo_base::error::{Context, Result};
use veylo_base::java::{self, sdk, Global, Java, Object, Value};

/// What was asked for, when its answer comes.
const PICK: i32 = 0x7611;
/// `Activity.RESULT_OK`
const DONE: i32 = -1;
/// A history of tens of thousands of episodes is a few megabytes.
const MOST: u64 = 64 << 20;
static PICKED: Mutex<Option<PathBuf>> = Mutex::new(None);

/// Android's name for the folder.
const DOWNLOADS: &str = "Download";

fn resolver(java: Java<'_>) -> Result<Object<'_>> {
    let files = "android/content/Context.getContentResolver()Landroid/content/ContentResolver;";
    let files = java.call(java.activity()?, files, &[])?;
    files.object().context("no files")
}
/// The file at one of Android's addresses, `"r"` or `"w"`.
fn open(java: Java<'_>, at: Object<'_>, how: &str) -> Result<File> {
    let open = "android/content/ContentResolver.openFileDescriptor(Landroid/net/Uri;\
                Ljava/lang/String;)Landroid/os/ParcelFileDescriptor;";
    let with = [at.into(), java.text(how)?.into()];
    let file = java.call(resolver(java)?, open, &with)?.object();
    let take = "android/os/ParcelFileDescriptor.detachFd()I";
    let file = java.call(file.context("no file")?, take, &[])?.int();
    // SAFETY: an open file, which is ours from now on.
    Ok(unsafe { File::from_raw_fd(file) })
}
fn folder(java: Java<'_>, folder: Value<'_>) -> Result<PathBuf> {
    let path = java.call(
        folder.object().context("no such folder")?,
        "java/io/File.getPath()Ljava/lang/String;",
        &[],
    )?;
    java.read_value(path)
        .map(PathBuf::from)
        .context("no such folder")
}

/// Writes a file into Downloads, where the viewer finds it. Where it is there.
pub fn save_to_downloads(name: &str, kind: &str, data: &[u8]) -> Result<String> {
    java::with(|java| {
        if sdk() < 29 {
            // Without a permission only Veylo's own folder on the shared storage is open.
            let place = "android/content/Context.getExternalFilesDir(Ljava/lang/String;)\
                         Ljava/io/File;";
            let place = java.call(java.activity()?, place, &[java.text(DOWNLOADS)?.into()])?;
            let file = folder(java, place)?.join(name);
            std::fs::write(&file, data)?;
            return Ok(file.to_string_lossy().into_owned());
        }
        let about = java.make("android/content/ContentValues.<init>()V", &[])?;
        let put = |name: &str, word: &str| -> Result<()> {
            let put = "android/content/ContentValues.put(Ljava/lang/String;Ljava/lang/String;)V";
            let with = [java.text(name)?.into(), java.text(word)?.into()];
            java.call(about, put, &with).map(|_| ())
        };
        let is_pending = |is: i32| -> Result<()> {
            let put = "android/content/ContentValues.put(Ljava/lang/String;Ljava/lang/Integer;)V";
            let is = Value::Object(java.boxed(is.into())?);
            java.call(about, put, &[java.text("is_pending")?.into(), is])
                .map(|_| ())
        };
        put("_display_name", name)?;
        put("mime_type", kind)?;
        put("relative_path", DOWNLOADS)?;
        is_pending(1)?;
        let all = "29 android/provider/MediaStore$Downloads.getContentUri(Ljava/lang/String;)\
                   Landroid/net/Uri;";
        let all = java.call_static(all, &[java.text("external")?.into()])?;
        let new = "android/content/ContentResolver.insert(Landroid/net/Uri;\
                   Landroid/content/ContentValues;)Landroid/net/Uri;";
        let files = resolver(java)?;
        let file = java.call(files, new, &[all, about.into()])?.object();
        let file = file.context("no place for it")?;
        let none = Value::Object(None);
        if let Err(why) = open(java, file, "w").and_then(|mut to| Ok(to.write_all(data)?)) {
            let delete = "android/content/ContentResolver.delete(Landroid/net/Uri;\
                          Ljava/lang/String;[Ljava/lang/String;)I";
            let _ = java.call(files, delete, &[file.into(), none, none]);
            return Err(why);
        }
        java.call(about, "android/content/ContentValues.clear()V", &[])?;
        is_pending(0)?;
        let update = "android/content/ContentResolver.update(Landroid/net/Uri;\
                      Landroid/content/ContentValues;Ljava/lang/String;[Ljava/lang/String;)I";
        java.call(files, update, &[file.into(), about.into(), none, none])?;
        Ok(format!("{DOWNLOADS}/{name}"))
    })
    .map_err(|why| {
        eprintln!("Nothing was written into Downloads: {why:#}");
        veylo_base::error!(tr!("Couldn't write the file"))
    })
}

/// Opens Android's file picker; false where there is none. What was picked comes as [`picked`].
pub fn pick() -> bool {
    java::with(|java| {
        let intent = "android/content/Intent.<init>(Ljava/lang/String;)V";
        let open = java.text("android.intent.action.OPEN_DOCUMENT")?;
        let intent = java.make(intent, &[open.into()])?;
        let add = "android/content/Intent.addCategory(Ljava/lang/String;)Landroid/content/Intent;";
        let that = java.text("android.intent.category.OPENABLE")?;
        java.call(intent, add, &[that.into()])?;
        let kind = "android/content/Intent.setType(Ljava/lang/String;)Landroid/content/Intent;";
        java.call(intent, kind, &[java.text("*/*")?.into()])?;
        // (Some file managers call a CSV or a JSON file only "a file".)
        let kinds = [
            java.text("application/json")?,
            java.text("text/*")?,
            java.text("application/octet-stream")?,
        ];
        let kinds = java.list("java/lang/String", &kinds)?;
        let put = "android/content/Intent.putExtra(Ljava/lang/String;[Ljava/lang/String;)\
                   Landroid/content/Intent;";
        let name = java.text("android.intent.extra.MIME_TYPES")?;
        java.call(intent, put, &[name.into(), kinds.into()])?;
        let start = "android/app/Activity.startActivityForResult(Landroid/content/Intent;I)V";
        java.call(java.activity()?, start, &[intent.into(), PICK.into()])
            .map(|_| ())
    })
    .is_ok()
}
/// The picker's answer: the file is copied next to Veylo's own, where it can be read again.
pub fn came(java: Java<'_>, which: i32, how: i32, data: Option<Object<'_>>) -> Result<()> {
    let Some(data) = data.filter(|_| which == PICK && how == DONE) else {
        return Ok(());
    };
    let at = java.call(data, super::DATA, &[])?.object();
    let Some(at) = at else { return Ok(()) };
    let at = Global::new(java, at)?;
    let copy = move || {
        let copied = java::with(|java| {
            let mut from = open(java, at.get(java)?, "r")?;
            let cache = "android/content/Context.getCacheDir()Ljava/io/File;";
            let cache = java.call(java.activity()?, cache, &[])?;
            let to = folder(java, cache)?.join("picked-file");
            std::io::copy(&mut (&mut from).take(MOST), &mut File::create(&to)?)?;
            Ok(to)
        });
        match copied {
            Ok(copy) => {
                *PICKED.lock().unwrap_or_else(PoisonError::into_inner) = Some(copy);
                super::arrived();
            }
            Err(why) => eprintln!("The picked file: {why:#}"),
        }
    };
    let thread = std::thread::Builder::new().name("veylo-picked".into());
    thread.spawn(copy)?;
    Ok(())
}
/// Veylo's copy of the file picked last, once.
pub fn picked() -> Option<PathBuf> {
    PICKED.lock().unwrap_or_else(PoisonError::into_inner).take()
}
