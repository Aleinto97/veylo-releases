//! What a film asks of Android and Android of the film: while one plays the screen stays on and other apps' sound
//! stops. When the headphones go, a call comes, another app begins to play or this one leaves the screen, the film
//! pauses: its sound would come out of the speaker, over the other one, or out of nowhere. After a call it goes on by
//! itself. And the headphones' button, the small window's, a watch's and a voice reach it.

use std::cell::RefCell;
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::Mutex;
use std::time::Instant;

use veylo_base::error::{Context, Result};
use veylo_base::java::{self, on_main, Door, Global, Java, Object};
use veylo_player::engine::EngineState;

/// The films in a player, and those of them that play: of two sessions the older one ends
/// after the newer has begun.
static FILMS: Mutex<(u32, u32)> = Mutex::new((0, 0));
/// What was told last.
static TOLD: Mutex<Does> = Mutex::new(Does::Closed);
/// 0: nothing; 1: pause; 2: go on.
static WISH: AtomicU32 = AtomicU32::new(0);
const PAUSE: u32 = 1;
const GO_ON: u32 = 2;
/// Veylo is behind another app.
static AWAY: AtomicBool = AtomicBool::new(false);
/// What else is asked for, which the player's screen does as if a key had been pressed.
static ASKED: Mutex<Vec<Asked>> = Mutex::new(Vec::new());
/// Which episode it is, and whether there is one to go on to: the player's screen knows.
static BESIDE: Mutex<(String, bool)> = Mutex::new((String::new(), false));
/// Counts what changes there.
static BESIDES: AtomicU32 = AtomicU32::new(0);

#[derive(Clone, Copy, Debug, PartialEq)]
enum Does {
    Closed,
    Paused,
    Plays,
}
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Asked {
    Stop,
    Next,
    Previous,
    Forward,
    Back,
    /// To this second.
    Seek(f64),
}

/// A film in a player.
pub struct Open {
    /// What Android was told of it last, and when.
    told: Option<(About, Instant)>,
}

/// What Android shows of a film.
#[derive(Clone, Copy, Debug, PartialEq)]
struct About {
    at: f64,
    length: f64,
    plays: bool,
    /// How fast its time runs now: not at all while it waits for the line.
    speed: f64,
    beside: u32,
}

impl About {
    /// Whether `now`, `secs` later, is what follows from it by itself.
    fn leads_to(&self, now: &About, secs: f64) -> bool {
        const NEAR: f64 = 1.5;
        let from = About {
            at: now.at,
            ..*self
        };
        from == *now && (self.at + self.speed * secs - now.at).abs() < NEAR
    }
}

impl Default for Open {
    fn default() -> Self {
        // (What was wished of the one before is not for this one.)
        WISH.store(0, Ordering::Release);
        ASKED.lock().unwrap_or_else(|p| p.into_inner()).clear();
        beside("", false);
        count(|f| f.0 += 1);
        Self { told: None }
    }
}

impl Open {
    /// Asked with every picture; says something only where Android would be wrong by now.
    pub fn is_at(&mut self, title: &str, s: &EngineState) {
        if !s.loaded {
            return;
        }
        let plays = !s.paused && !s.ended;
        let now = About {
            at: s.position_secs.max(0.),
            length: s.duration_secs.max(0.),
            plays,
            speed: if plays && !s.buffering { s.speed } else { 0. },
            beside: BESIDES.load(Ordering::Relaxed),
        };
        let right = (self.told.as_ref())
            .is_some_and(|(was, when)| was.leads_to(&now, when.elapsed().as_secs_f64()));
        if !right {
            self.told = Some((now, Instant::now()));
            about(title, now);
        }
    }
}

impl Drop for Open {
    fn drop(&mut self) {
        count(|f| f.0 = f.0.saturating_sub(1));
    }
}

/// Which episode it is ("" for a film), and whether there is one, or a clip, to go on to.
pub fn beside(line: &str, next: bool) {
    let mut known = BESIDE.lock().unwrap_or_else(|p| p.into_inner());
    if known.0 != line || known.1 != next {
        *known = (line.to_owned(), next);
        BESIDES.fetch_add(1, Ordering::Relaxed);
    }
}

/// One that plays.
pub struct Hold(());

impl Hold {
    pub fn new() -> Self {
        count(|f| f.1 += 1);
        Self(())
    }
}

impl Drop for Hold {
    fn drop(&mut self) {
        count(|f| f.1 = f.1.saturating_sub(1));
    }
}

/// Whether Android wants the film to go on (after a call) or to pause, once.
pub fn wish() -> Option<bool> {
    match WISH.swap(0, Ordering::AcqRel) {
        PAUSE => Some(false),
        GO_ON => Some(true),
        _ => None,
    }
}

/// Whether nobody sees the film: Veylo is not on the screen, not even as a small window.
pub fn away() -> bool {
    AWAY.load(Ordering::Acquire)
}

/// What else was asked of the film since the last call.
pub fn asked() -> Vec<Asked> {
    std::mem::take(&mut *ASKED.lock().unwrap_or_else(|p| p.into_inner()))
}

fn count(change: impl FnOnce(&mut (u32, u32))) {
    // Held while the main thread is asked, so that the last word is the right one.
    let mut films = FILMS.lock().unwrap_or_else(|p| p.into_inner());
    change(&mut films);
    let does = match *films {
        (_, 1..) => Does::Plays,
        (1.., 0) => Does::Paused,
        (0, 0) => Does::Closed,
    };
    let was = std::mem::replace(&mut *TOLD.lock().unwrap_or_else(|p| p.into_inner()), does);
    if was != does {
        on_main(move || STAGE.with_borrow_mut(|stage| stage.now(does)));
    }
}

fn about(title: &str, now: About) {
    let (line, has_next) = BESIDE.lock().unwrap_or_else(|p| p.into_inner()).clone();
    let title = title.to_owned();
    // (That it was so just now, and not when the main thread comes to it.)
    let when = Instant::now();
    on_main(move || {
        STAGE.with_borrow_mut(|stage| {
            stage.film = Some(Shown {
                title,
                line,
                has_next,
                when,
                now,
            });
            tell("the film", stage.show());
        });
    });
}

fn ask(wish: u32) {
    println!(
        "Android wants the film to {}",
        if wish == GO_ON { "go on" } else { "pause" }
    );
    WISH.store(wish, Ordering::Release);
}
fn ask_for(asked: Asked) {
    ASKED.lock().unwrap_or_else(|p| p.into_inner()).push(asked);
    super::wake();
}

/// Veylo is on the screen again: the film shows its picture, still paused.
pub fn back() {
    STAGE.with_borrow_mut(|stage| stage.seen(true));
    // (Before the film asks for it.)
    crate::video_layer_android::expect_surface();
    AWAY.store(false, Ordering::Release);
}
/// Veylo is not on the screen any more, not even as a small window. The film pauses and lets the decoder go: a
/// television has one, and whoever is on the screen now may need it. A film a call had paused does not go on by itself
/// now either: it would be heard from nowhere.
pub fn left() {
    AWAY.store(true, Ordering::Release);
    STAGE.with_borrow_mut(|stage| {
        stage.seen(false);
        stage.is_interrupted = false;
        if stage.plays {
            ask(PAUSE);
        } else {
            tell("the sound", stage.sound(Does::Paused));
        }
    });
}

/// (A system that refuses something: the film plays all the same.)
fn tell(what: &str, done: Result<()>) {
    if let Err(why) = done {
        eprintln!("Android was not told of {what}: {why:#}");
    }
}

/// The film as Android has it.
struct Shown {
    title: String,
    line: String,
    has_next: bool,
    when: Instant,
    now: About,
}
/// What Android was asked for, on the main thread.
#[derive(Default)]
struct Stage {
    plays: bool,
    /// Nobody sees Veylo: it is not for the headphones either.
    is_away: bool,
    /// A call (or the like) paused the film: it goes on when that is over.
    is_interrupted: bool,
    /// The sound is ours (`AudioFocusRequest`), and who hears that it is not any more.
    sound: Option<(Global, Door)>,
    /// Hears that the headphones go.
    headphones: Option<Door>,
    film: Option<Shown>,
    /// `MediaSession`
    session: Option<Global>,
}
thread_local! {
    static STAGE: RefCell<Stage> = RefCell::default();
}

impl Stage {
    fn now(&mut self, does: Does) {
        self.plays = does == Does::Plays;
        tell("the screen", keep_screen_on(self.plays));
        tell("the headphones", self.listen(self.plays));
        tell("the sound", self.sound(does));
        if does == Does::Closed {
            self.film = None;
            tell("the film", self.show());
        }
    }
    fn seen(&mut self, is: bool) {
        self.is_away = !is;
        tell("the film", self.show());
    }

    /// "The sound is about to come out of the speaker": the headphones were pulled out, or are out of reach.
    fn listen(&mut self, is: bool) -> Result<()> {
        if is == self.headphones.is_some() {
            return Ok(());
        }
        java::with(|java| {
            let all = super::whole_app(java)?;
            if let Some(door) = self.headphones.take() {
                let stop = "android/content/Context.unregisterReceiver(\
                            Landroid/content/BroadcastReceiver;)V";
                return java.call(all, stop, &[door.get(java)?.into()]).map(|_| ());
            }
            let door = Door::receiver(java, |_, _, _| {
                ask(PAUSE);
                Ok(())
            })?;
            let of = "android/content/IntentFilter.<init>(Ljava/lang/String;)V";
            let of = java.make(
                of,
                &[java.text("android.media.AUDIO_BECOMING_NOISY")?.into()],
            )?;
            let register = "android/content/Context.registerReceiver(\
                            Landroid/content/BroadcastReceiver;Landroid/content/IntentFilter;)\
                            Landroid/content/Intent;";
            java.call(all, register, &[door.get(java)?.into(), of.into()])?;
            self.headphones = Some(door);
            Ok(())
        })
    }

    fn sound(&mut self, does: Does) -> Result<()> {
        if does == Does::Plays {
            self.is_interrupted = false;
            if self.sound.is_none() {
                self.sound = Some(java::with(ask_for_the_sound)?);
            }
        } else if does == Does::Closed || !self.is_interrupted {
            self.is_interrupted = false;
            if let Some((request, _door)) = self.sound.take() {
                let give = "android/media/AudioManager.abandonAudioFocusRequest(\
                            Landroid/media/AudioFocusRequest;)I";
                java::with(|java| {
                    let sound = java.service("audio")?;
                    java.call(sound, give, &[request.get(java)?.into()])
                        .map(|_| ())
                })?;
            }
        }
        Ok(())
    }

    /// The film as the headphones' button, the small window's Pause, a watch and a voice know it.
    fn show(&mut self) -> Result<()> {
        let film = self.film.as_ref().filter(|_| !self.is_away);
        let Some(film) = film else {
            let Some(session) = self.session.take() else {
                return Ok(());
            };
            return java::with(|java| {
                let session = session.get(java)?;
                let active = "android/media/session/MediaSession.setActive(Z)V";
                java.call(session, active, &[false.into()])?;
                java.call(
                    session,
                    "android/media/session/MediaSession.release()V",
                    &[],
                )?;
                Ok(())
            });
        };
        let session = &mut self.session;
        java::with(|java| {
            if session.is_none() {
                *session = Some(begin_session(java)?);
            }
            let session = session.as_ref().context("no session")?.get(java)?;
            say(java, session, film)
        })
    }
}

fn keep_screen_on(is: bool) -> Result<()> {
    /// `FLAG_KEEP_SCREEN_ON`
    const ON: i32 = 0x80;
    java::with(|java| {
        let line = match is {
            true => "android/view/Window.addFlags(I)V",
            false => "android/view/Window.clearFlags(I)V",
        };
        java.call(super::window_of(java)?, line, &[ON.into()])
            .map(|_| ())
    })
}

fn ask_for_the_sound(java: Java<'_>) -> Result<(Global, Door)> {
    /// `AUDIOFOCUS_GAIN`, `AUDIOFOCUS_LOSS`, `AUDIOFOCUS_LOSS_TRANSIENT`
    const OURS: i32 = 1;
    const LOST: i64 = -1;
    const LOST_FOR_NOW: i64 = -2;
    fn changed<'a>(
        java: Java<'a>,
        name: &str,
        with: &[Option<Object<'a>>],
    ) -> Result<Option<Object<'a>>> {
        let ("onAudioFocusChange", [change]) = (name, with) else {
            return Ok(None);
        };
        let change = java.plain(*change)?;
        STAGE.with_borrow_mut(|stage| {
            // (For a short sound over it, `AUDIOFOCUS_LOSS_TRANSIENT_CAN_DUCK`, Android turns the film down by
            // itself.)
            if change == LOST || change == LOST_FOR_NOW {
                stage.is_interrupted = change == LOST_FOR_NOW;
                ask(PAUSE);
            } else if change == i64::from(OURS) && stage.is_interrupted {
                stage.is_interrupted = false;
                ask(GO_ON);
            }
        });
        Ok(None)
    }
    let door = Door::new(
        java,
        &["android/media/AudioManager$OnAudioFocusChangeListener"],
        changed,
    )?;
    let is = java.make("android/media/AudioAttributes$Builder.<init>()V", &[])?;
    // `USAGE_MEDIA`, `CONTENT_TYPE_MOVIE`
    let usage =
        "android/media/AudioAttributes$Builder.setUsage(I)Landroid/media/AudioAttributes$Builder;";
    java.call(is, usage, &[1.into()])?;
    let kind = "android/media/AudioAttributes$Builder.setContentType(I)\
                Landroid/media/AudioAttributes$Builder;";
    java.call(is, kind, &[3.into()])?;
    let build = "android/media/AudioAttributes$Builder.build()Landroid/media/AudioAttributes;";
    let is = java.call(is, build, &[])?;

    let request = "android/media/AudioFocusRequest$Builder.<init>(I)V";
    let request = java.make(request, &[OURS.into()])?;
    let about = "android/media/AudioFocusRequest$Builder.setAudioAttributes(\
                 Landroid/media/AudioAttributes;)Landroid/media/AudioFocusRequest$Builder;";
    java.call(request, about, &[is])?;
    let hear = "android/media/AudioFocusRequest$Builder.setOnAudioFocusChangeListener(\
                Landroid/media/AudioManager$OnAudioFocusChangeListener;)\
                Landroid/media/AudioFocusRequest$Builder;";
    java.call(request, hear, &[door.get(java)?.into()])?;
    let build = "android/media/AudioFocusRequest$Builder.build()Landroid/media/AudioFocusRequest;";
    let request = java.call(request, build, &[])?.object();
    let request = request.context("no request")?;
    // (Refused, for a call is on: the viewer pressed Play, so it plays.)
    let ask = "android/media/AudioManager.requestAudioFocus(Landroid/media/AudioFocusRequest;)I";
    java.call(java.service("audio")?, ask, &[request.into()])?;
    Ok((Global::new(java, request)?, door))
}

fn begin_session(java: Java<'_>) -> Result<Global> {
    let new =
        "android/media/session/MediaSession.<init>(Landroid/content/Context;Ljava/lang/String;)V";
    let with = [java.activity()?.into(), java.text("Veylo")?.into()];
    let session = java.make(new, &with)?;
    let asked = java.make("dev/veylo/nativeapp/VeyloSession.<init>()V", &[])?;
    let hear = "android/media/session/MediaSession.setCallback(\
                Landroid/media/session/MediaSession$Callback;)V";
    java.call(session, hear, &[asked.into()])?;
    Global::new(java, session)
}
fn say(java: Java<'_>, session: Object<'_>, film: &Shown) -> Result<()> {
    // `PlaybackState`'s own numbers.
    const STOP: i64 = 1;
    const PAUSE: i64 = 1 << 1;
    const PLAY: i64 = 1 << 2;
    const REWIND: i64 = 1 << 3;
    const PREVIOUS: i64 = 1 << 4;
    const NEXT: i64 = 1 << 5;
    const FORWARD: i64 = 1 << 6;
    const SEEK: i64 = 1 << 8;
    const PLAY_PAUSE: i64 = 1 << 9;
    const PAUSED: i32 = 2;
    const PLAYING: i32 = 3;
    let now = film.now;
    let mut can = PLAY | PAUSE | PLAY_PAUSE | STOP | PREVIOUS;
    if now.length > 0. {
        can |= SEEK | REWIND | FORWARD;
    }
    if film.has_next {
        can |= NEXT;
    }
    let clock = "android/os/SystemClock.elapsedRealtime()J";
    let when = java.call_static(clock, &[])?.long() - film.when.elapsed().as_millis() as i64;

    let state = "android/media/session/PlaybackState$Builder.<init>()V";
    let state = java.make(state, &[])?;
    let actions = "android/media/session/PlaybackState$Builder.setActions(J)\
                   Landroid/media/session/PlaybackState$Builder;";
    java.call(state, actions, &[can.into()])?;
    let set = "android/media/session/PlaybackState$Builder.setState(IJFJ)\
               Landroid/media/session/PlaybackState$Builder;";
    let is = if now.plays { PLAYING } else { PAUSED };
    let at = (now.at * 1000.) as i64;
    let with = [is.into(), at.into(), (now.speed as f32).into(), when.into()];
    java.call(state, set, &with)?;
    let build = "android/media/session/PlaybackState$Builder.build()\
                 Landroid/media/session/PlaybackState;";
    let state = java.call(state, build, &[])?;
    let set = "android/media/session/MediaSession.setPlaybackState(\
               Landroid/media/session/PlaybackState;)V";
    java.call(session, set, &[state])?;

    let about = java.make("android/media/MediaMetadata$Builder.<init>()V", &[])?;
    let words = |name: &str, says: &str| -> Result<()> {
        let put = "android/media/MediaMetadata$Builder.putString(Ljava/lang/String;\
                   Ljava/lang/String;)Landroid/media/MediaMetadata$Builder;";
        let with = [java.text(name)?.into(), java.text(says)?.into()];
        java.call(about, put, &with).map(|_| ())
    };
    words("android.media.metadata.TITLE", &film.title)?;
    if !film.line.is_empty() {
        words("android.media.metadata.ARTIST", &film.line)?;
    }
    if now.length > 0. {
        let put = "android/media/MediaMetadata$Builder.putLong(Ljava/lang/String;J)\
                   Landroid/media/MediaMetadata$Builder;";
        let name = java.text("android.media.metadata.DURATION")?;
        let length = (now.length * 1000.) as i64;
        java.call(about, put, &[name.into(), length.into()])?;
    }
    let build = "android/media/MediaMetadata$Builder.build()Landroid/media/MediaMetadata;";
    let about = java.call(about, build, &[])?;
    let set = "android/media/session/MediaSession.setMetadata(Landroid/media/MediaMetadata;)V";
    java.call(session, set, &[about])?;
    let active = "android/media/session/MediaSession.setActive(Z)V";
    java.call(session, active, &[true.into()]).map(|_| ())
}

/// `VeyloSession`: the buttons, on the main thread.
pub fn register(java: Java<'_>) -> Result<()> {
    type This = *mut c_void;
    extern "system" fn play(_: This, _: This) {
        ask(GO_ON);
    }
    /// (The end of a call does not change that.)
    extern "system" fn pause(_: This, _: This) {
        STAGE.with_borrow_mut(|stage| stage.is_interrupted = false);
        ask(PAUSE);
    }
    extern "system" fn stop(_: This, _: This) {
        ask_for(Asked::Stop);
    }
    extern "system" fn next(_: This, _: This) {
        ask_for(Asked::Next);
    }
    extern "system" fn previous(_: This, _: This) {
        ask_for(Asked::Previous);
    }
    extern "system" fn forward(_: This, _: This) {
        ask_for(Asked::Forward);
    }
    extern "system" fn rewind(_: This, _: This) {
        ask_for(Asked::Back);
    }
    extern "system" fn seek(_: This, _: This, at: i64) {
        ask_for(Asked::Seek(at as f64 / 1000.));
    }
    let methods = [
        (c"onPlay", c"()V", play as *const c_void),
        (c"onPause", c"()V", pause as *const c_void),
        (c"onStop", c"()V", stop as *const c_void),
        (c"onSkipToNext", c"()V", next as *const c_void),
        (c"onSkipToPrevious", c"()V", previous as *const c_void),
        (c"onFastForward", c"()V", forward as *const c_void),
        (c"onRewind", c"()V", rewind as *const c_void),
        (c"onSeekTo", c"(J)V", seek as *const c_void),
    ];
    // SAFETY: each function takes what its kinds say, and gives nothing.
    unsafe { java.register("dev/veylo/nativeapp/VeyloSession", &methods) }
}
