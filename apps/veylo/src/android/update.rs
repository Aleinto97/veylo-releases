//! An update goes in through Android's own installer (`PackageInstaller`), which asks "Update this app?". On a
//! television it asks nobody ([`prepare`]): the update waits until Veylo is left. The APK was downloaded and looked at
//! (updater/release.rs); it carries the installed app's name and key, so the library and the settings are kept.

use std::fs::File;
use std::io::Read;
use std::path::Path;
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use veylo_base::error::{Context, Result};
use veylo_base::java::{
    self, on_main, on_main_after, sdk, Door, Global, Java, Later, Object, Value,
};

const ACTION: &str = "dev.veylo.dx.UPDATE_STATUS";
const EXTRA_NONCE: &str = "dev.veylo.dx.UPDATE_NONCE";
/// So long somebody may be away from a film before it counts as left.
const AWAY: Duration = Duration::from_secs(20 * 60);

#[derive(Default)]
struct State {
    /// The APK lies with the installer, whose word on it is waited for.
    under_way: Option<Session>,
    /// One that asks nobody lies ready in this session.
    ready: Option<i32>,
    /// How the last one ended: the viewer said no (`None`), or why it stopped.
    ended: Option<Option<String>>,
    /// Android's question came while Veylo was not on the screen: it is asked when it is again.
    question: Option<Global>,
    /// Nobody sees Veylo.
    is_away: bool,
    /// A film is open, though perhaps nobody sees it just now.
    has_film: bool,
    /// What comes once nobody has come back to it.
    when_away: Option<Later>,
}
struct Session {
    id: i32,
    /// What only whoever has it from us can say.
    nonce: String,
    /// It asks nobody.
    is_quiet: bool,
    hears: Door,
}
static STATE: Mutex<State> = Mutex::new(State {
    under_way: None,
    ready: None,
    ended: None,
    question: None,
    is_away: false,
    has_film: false,
    when_away: None,
});
/// (Never held while Java is asked for something that may call back.)
fn state() -> MutexGuard<'static, State> {
    STATE.lock().unwrap_or_else(PoisonError::into_inner)
}

/// How the last update ended after it was handed to Android, once; `None` while nothing went wrong. The viewer said no
/// (`Some(None)`), or why it stopped, in plain words, never a path or an address.
pub fn error() -> Option<Option<String>> {
    state().ended.take()
}
/// A film was opened or closed.
pub fn minds_film(is: bool) {
    state().has_film = is;
}
/// Whether Android lets Veylo update itself without a question: from 12 on, once it may install at all.
pub fn is_quiet() -> bool {
    sdk() >= 31 && java::with(may_install).unwrap_or(false)
}
fn may_install(java: Java<'_>) -> Result<bool> {
    let may = "android/content/pm/PackageManager.canRequestPackageInstalls()Z";
    Ok(java.call(super::packages(java)?, may, &[])?.truth())
}

/// Hands the APK to the installer: "installing", or "permission" when Veylo must first be allowed to install apps
/// (that page of the settings is opened). Copies about 100 MB: never on the UI's thread.
pub fn install(apk: &Path) -> Result<String> {
    if !java::with(may_install)? {
        java::with(|java| {
            let page = java.text("android.settings.MANAGE_UNKNOWN_APP_SOURCES")?;
            let of = format!("package:{}", super::package(java)?);
            let intent = "android/content/Intent.<init>(Ljava/lang/String;Landroid/net/Uri;)V";
            let of = super::address(java, &of)?;
            let intent = java.make(intent, &[page.into(), of.into()])?;
            super::open(java, java.activity()?, intent)
        })?;
        return Ok("permission".into());
    }
    {
        let mut state = state();
        (state.ended, state.question, state.ready) = (None, None, None);
    }
    let id = write(apk, false)?;
    commit(id).inspect_err(|_| abandon(id))?;
    Ok("installing".into())
}
/// Has the update ready, for when Veylo is left. (As slow as [`install`].)
pub fn prepare(apk: &Path) -> Result<()> {
    state().ended = None;
    let id = write(apk, true)?;
    let is_away = {
        let mut state = state();
        state.ready = Some(id);
        state.is_away
    };
    if is_away {
        on_main(left);
    }
    Ok(())
}

/// Nobody sees Veylo any more. It is replaced at once, or once nobody comes back to the film.
fn left() {
    let mut now = state();
    if now.ready.is_none() || !now.is_away {
        return;
    }
    if !now.has_film {
        drop(now);
        return go();
    }
    let due = Instant::now() + AWAY;
    now.when_away = Some(on_main_after(AWAY, move || {
        // (Much too late: Android had stopped it, and somebody is just coming back.)
        if Instant::now() > due + Duration::from_secs(60) {
            left();
        } else if state().is_away {
            go();
        }
    }));
}
fn go() {
    let ready = state().ready.take();
    if let Some(id) = ready {
        if let Err(why) = commit(id) {
            eprintln!("The update was not handed on: {why:#}");
            fail(id, tr!("The update couldn't be handed to Android.").into());
        }
    }
}
/// Veylo came to the screen or left it, on the main thread. Android opens nothing from behind another app.
pub fn seen(is: bool) {
    let question = {
        let mut state = state();
        state.is_away = !is;
        state.when_away = None;
        is.then(|| state.question.take()).flatten()
    };
    if !is {
        left();
    }
    if let Some(question) = question {
        let _ = java::with(|java| {
            ask(java, java.activity()?, question.get(java)?);
            Ok(())
        });
    }
}
fn ask(java: Java<'_>, context: Object<'_>, question: Object<'_>) {
    if super::open(java, context, question).is_err() {
        let id = state().under_way.as_ref().map(|session| session.id);
        fail(
            id.unwrap_or(-1),
            tr!("The installer's confirmation screen couldn't be shown.").into(),
        );
    }
}

/// Says so instead of leaving the update silently unfinished.
fn fail(id: i32, why: String) {
    eprintln!("update: {why}");
    state().ended = Some(Some(why));
    stop_listening(id);
}
fn stop_listening(id: i32) {
    let over = state().under_way.take_if(|session| session.id == id);
    if let Some(session) = over {
        let _ = java::with(|java| {
            let stop = "android/content/Context.unregisterReceiver(\
                        Landroid/content/BroadcastReceiver;)V";
            let hears = session.hears.get(java)?;
            java.call(super::whole_app(java)?, stop, &[hears.into()])
                .map(|_| ())
        });
    }
}

const INSTALLER: &str = "android/content/pm/PackageManager.getPackageInstaller()\
                         Landroid/content/pm/PackageInstaller;";
fn installer(java: Java<'_>) -> Result<Object<'_>> {
    let installer = java.call(super::packages(java)?, INSTALLER, &[])?;
    installer.object().context("no installer")
}
/// Asks something of a session, and closes it again.
fn in_session<T>(id: i32, ask: impl FnOnce(Java<'_>, Object<'_>) -> Result<T>) -> Result<T> {
    java::with(|java| {
        let open = "android/content/pm/PackageInstaller.openSession(I)\
                    Landroid/content/pm/PackageInstaller$Session;";
        let session = java.call(installer(java)?, open, &[id.into()])?.object();
        let session = session.context("no session")?;
        let asked = ask(java, session);
        let close = "android/content/pm/PackageInstaller$Session.close()V";
        let closed = java.call(session, close, &[]);
        let asked = asked?;
        closed.map(|_| asked)
    })
}
fn abandon(id: i32) {
    // (Already finished, or gone.)
    let _ = java::with(|java| {
        let abandon = "android/content/pm/PackageInstaller.abandonSession(I)V";
        java.call(installer(java)?, abandon, &[id.into()])
            .map(|_| ())
    });
    stop_listening(id);
}

/// Copies the APK into a session of its own, which is not handed on yet.
fn write(apk: &Path, is_quiet: bool) -> Result<i32> {
    let mut file = File::open(apk).context("the update file is missing")?;
    let long = file.metadata()?.len();
    let id = java::with(|java| {
        let installer = installer(java)?;
        let before = state().under_way.as_ref().map(|session| session.id);
        if let Some(id) = before {
            abandon(id);
        }
        // (Also one that an earlier start of Veylo left behind.)
        let before = "android/content/pm/PackageInstaller.getMySessions()Ljava/util/List;";
        let before = java
            .call(installer, before, &[])?
            .object()
            .context("no list")?;
        for at in 0..java.call(before, "java/util/List.size()I", &[])?.int() {
            let one = "java/util/List.get(I)Ljava/lang/Object;";
            let one = java.call(before, one, &[at.into()])?.object();
            let id = "android/content/pm/PackageInstaller$SessionInfo.getSessionId()I";
            abandon(java.call(one.context("no session")?, id, &[])?.int());
        }
        // `MODE_FULL_INSTALL`
        let wishes = "android/content/pm/PackageInstaller$SessionParams.<init>(I)V";
        let wishes = java.make(wishes, &[1.into()])?;
        let name = "android/content/pm/PackageInstaller$SessionParams.setAppPackageName(\
                    Ljava/lang/String;)V";
        java.call(wishes, name, &[java.text(&super::package(java)?)?.into()])?;
        if is_quiet && sdk() >= 31 {
            // `USER_ACTION_NOT_REQUIRED`
            let ask =
                "31 android/content/pm/PackageInstaller$SessionParams.setRequireUserAction(I)V";
            java.call(wishes, ask, &[2.into()])?;
        }
        let new = "android/content/pm/PackageInstaller.createSession(\
                   Landroid/content/pm/PackageInstaller$SessionParams;)I";
        let id = java.call(installer, new, &[wishes.into()])?.int();
        listen(java, id, is_quiet)?;
        Ok(id)
    })?;
    copy(id, &mut file, long).inspect_err(|_| abandon(id))?;
    Ok(id)
}
fn copy(id: i32, from: &mut File, long: u64) -> Result<()> {
    in_session(id, |java, session| {
        let to = "android/content/pm/PackageInstaller$Session.openWrite(Ljava/lang/String;JJ)\
                  Ljava/io/OutputStream;";
        let with = [
            java.text("veylo.apk")?.into(),
            0_i64.into(),
            (long as i64).into(),
        ];
        let to = java.call(session, to, &with)?.object().context("nowhere")?;
        let copied = (|| {
            let mut part = vec![0; 1 << 18];
            loop {
                let long = from.read(&mut part)?;
                if long == 0 {
                    break;
                }
                // (Each in a frame of its own: Java forgets what went before.)
                java::with(|java| {
                    let bytes = java.bytes(&part[..long])?;
                    java.call(to, "java/io/OutputStream.write([B)V", &[bytes.into()])
                        .map(|_| ())
                })?;
            }
            let sync = "android/content/pm/PackageInstaller$Session.fsync(Ljava/io/OutputStream;)V";
            java.call(session, sync, &[to.into()]).map(|_| ())
        })();
        let closed = java.call(to, "java/io/OutputStream.close()V", &[]);
        copied?;
        closed.map(|_| ())
    })
}
fn commit(id: i32) -> Result<()> {
    let nonce = state()
        .under_way
        .as_ref()
        .map(|session| session.nonce.clone());
    let nonce = nonce.context("nobody waits for it")?;
    in_session(id, |java, session| {
        let intent = "android/content/Intent.<init>(Ljava/lang/String;)V";
        let intent = java.make(intent, &[java.text(ACTION)?.into()])?;
        let to = "android/content/Intent.setPackage(Ljava/lang/String;)Landroid/content/Intent;";
        java.call(intent, to, &[java.text(&super::package(java)?)?.into()])?;
        let put = "android/content/Intent.putExtra(Ljava/lang/String;Ljava/lang/String;)\
                   Landroid/content/Intent;";
        let with = [java.text(EXTRA_NONCE)?.into(), java.text(&nonce)?.into()];
        java.call(intent, put, &with)?;
        // `FLAG_UPDATE_CURRENT`, `FLAG_MUTABLE`
        let how = 0x0800_0000 | if sdk() >= 31 { 0x0200_0000 } else { 0 };
        let word = "android/app/PendingIntent.getBroadcast(Landroid/content/Context;I\
                    Landroid/content/Intent;I)Landroid/app/PendingIntent;";
        let all = super::whole_app(java)?;
        let word = java.call_static(word, &[all.into(), id.into(), intent.into(), how.into()])?;
        let word = word.object().context("no way to hear of it")?;
        let sender = "android/app/PendingIntent.getIntentSender()Landroid/content/IntentSender;";
        let sender = java.call(word, sender, &[])?;
        let commit = "android/content/pm/PackageInstaller$Session.commit(\
                      Landroid/content/IntentSender;)V";
        java.call(session, commit, &[sender]).map(|_| ())
    })
}

/// The installer reports back: from now on it is heard.
fn listen(java: Java<'_>, id: i32, is_quiet: bool) -> Result<()> {
    let mut nonce = [0; 18];
    if crate::secrets::fill(&mut nonce).is_err() {
        veylo_base::bail!("no secret for the installer");
    }
    let hears = Door::receiver(java, heard)?;
    let of = "android/content/IntentFilter.<init>(Ljava/lang/String;)V";
    let of = java.make(of, &[java.text(ACTION)?.into()])?;
    let register = "android/content/Context.registerReceiver(Landroid/content/BroadcastReceiver;\
                    Landroid/content/IntentFilter;I)Landroid/content/Intent;";
    // `RECEIVER_NOT_EXPORTED`
    let how = if sdk() >= 33 { 4 } else { 0 };
    let with = [hears.get(java)?.into(), of.into(), how.into()];
    java.call(super::whole_app(java)?, register, &with)?;
    let session = Session {
        id,
        nonce: veylo_base::base64::encode_for_links(nonce),
        is_quiet,
        hears,
    };
    state().under_way = Some(session);
    Ok(())
}
fn number_of(java: Java<'_>, intent: Object<'_>, name: &str, or: i32) -> Result<i32> {
    let get = "android/content/Intent.getIntExtra(Ljava/lang/String;I)I";
    let with = [java.text(name)?.into(), or.into()];
    Ok(java.call(intent, get, &with)?.int())
}
fn word_of(java: Java<'_>, intent: Object<'_>, name: &str) -> Result<Option<String>> {
    let get = "android/content/Intent.getStringExtra(Ljava/lang/String;)Ljava/lang/String;";
    let said = java.call(intent, get, &[java.text(name)?.into()])?;
    Ok(java.read_value(said))
}
/// What the installer says, on the main thread. Its question comes as an intent.
fn heard(java: Java<'_>, context: Object<'_>, intent: Object<'_>) -> Result<()> {
    // `PackageInstaller`'s own numbers.
    const ASKS: i32 = -1;
    const DONE: i32 = 0;
    const FAILED: i32 = 1;
    const SAID_NO: i32 = 3;
    const NO_ROOM: i32 = 6;
    let id = number_of(java, intent, "android.content.pm.extra.SESSION_ID", -1)?;
    let nonce = word_of(java, intent, EXTRA_NONCE)?;
    let is_quiet = {
        let state = state();
        match &state.under_way {
            Some(of) if of.id == id && nonce.as_deref() == Some(&of.nonce) => of.is_quiet,
            _ => return Ok(()),
        }
    };
    match number_of(java, intent, "android.content.pm.extra.STATUS", FAILED)? {
        // It has to be asked after all: whoever is in front of the television presses Update.
        ASKS if is_quiet => {
            abandon(id);
            state().ended = Some(None);
        }
        ASKS => match question(java, intent)? {
            Err(why) => fail(id, why.into()),
            Ok(question) => {
                let is_away = state().is_away;
                if is_away {
                    let question = Global::new(java, question)?;
                    state().question = Some(question);
                } else {
                    ask(java, context, question);
                }
            }
        },
        // The new version takes the place of this process.
        DONE => stop_listening(id),
        // "Cancel": the update is there for another time.
        SAID_NO => {
            state().ended = Some(None);
            stop_listening(id);
        }
        NO_ROOM => fail(
            id,
            tr!("There isn't enough free space for the update.").into(),
        ),
        // Told once, with the installer's own words.
        _ => {
            let why = word_of(java, intent, "android.content.pm.extra.STATUS_MESSAGE")?;
            let why = why.filter(|why| !why.trim().is_empty());
            fail(
                id,
                why.map_or_else(
                    || tr!("The update wasn't installed.").into(),
                    |why| tr!("The update wasn't installed: {why}"),
                ),
            );
        }
    }
    Ok(())
}
/// The screen on which Android asks: only its own installer's is opened.
fn question<'a>(
    java: Java<'a>,
    intent: Object<'_>,
) -> Result<std::result::Result<Object<'a>, &'static str>> {
    let get =
        "android/content/Intent.getParcelableExtra(Ljava/lang/String;)Landroid/os/Parcelable;";
    let question = java.call(
        intent,
        get,
        &[java.text("android.intent.extra.INTENT")?.into()],
    )?;
    let Some(question) = question.object() else {
        return Ok(Err(tr!("Android's installer sent no confirmation screen.")));
    };
    let whose = "android/content/Intent.resolveActivityInfo(Landroid/content/pm/PackageManager;I)\
                 Landroid/content/pm/ActivityInfo;";
    let whose = java.call(question, whose, &[super::packages(java)?.into(), 0.into()])?;
    let app =
        "android/content/pm/ComponentInfo.applicationInfo:Landroid/content/pm/ApplicationInfo;";
    let app = match whose.object() {
        Some(whose) => java.part(whose, app)?,
        None => None,
    };
    let Some(app) = app else {
        return Ok(Err(tr!(
            "The installer's confirmation screen can't be opened on this device."
        )));
    };
    // `FLAG_SYSTEM`
    if java.number(app, "android/content/pm/ApplicationInfo.flags:I")? & 1 == 0 {
        return Ok(Err(tr!(
            "The update confirmation did not come from Android's own installer, so it was not opened."
        )));
    }
    // `FLAG_ACTIVITY_NEW_TASK`
    let add = "android/content/Intent.addFlags(I)Landroid/content/Intent;";
    java.call(question, add, &[Value::Int(0x1000_0000)])?;
    Ok(Ok(question))
}
