//! The video layer under the interface, Android side: the Rust end of
//! `android/java/dev/veylo/nativeapp/VeyloVideoLayer.java`.
//!
//! One SurfaceView sits behind NativeActivity's window while a film plays. Its Surface is the
//! display window the player's direct output asks for ([`DisplaySurface`]): MediaCodec decodes
//! straight into it and the display composes the picture itself, in the stream's own colours
//! (HDR10 and HLG reach the panel as they are). The interface never draws into that Surface, so
//! there is no hand-over with the GL presenter: `take` only waits for the Surface to exist and
//! for an older decoder to let go of it.
//!
//! A [`Hold`] keeps the layer up for one player session. The player screen asks
//! [`showing`] whether a picture is on the layer (then it leaves the picture's rectangle
//! transparent), places the layer with [`place`], and watches [`generation`] and
//! [`display_epoch`] to bring the picture back after the Surface was replaced or to let the
//! stream choose its output again when the display changed.

use crate::android::{load_app_class, take_static_string, with_activity};
use jni::{jni_sig, jni_str, objects::JObject, Env};
use std::ffi::c_void;
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};
use veylo_player::hwdec::direct_output::{self as policy, DisplaySurface, TakenWindow};

const CLASS: &str = "dev.veylo.nativeapp.VeyloVideoLayer";
/// How long `take` waits for the Surface to exist and for an older decoder to let go of it.
const TAKE_WAIT: Duration = Duration::from_millis(2500);
/// After the layer was asked for, a window counts as available this long before its Surface
/// exists (a stream chooses its output before Android created it).
const EXPECT: Duration = Duration::from_millis(3000);
/// How long a destroyed Surface waits for the decoder to let go (on Android's main thread).
const GONE_WAIT: Duration = Duration::from_millis(400);
/// The interface opens its window onto the layer this long after the first picture's time, so
/// what the Surface showed before (nothing, or an older stream's last picture) is never seen.
const SHOWN_AFTER_NS: i64 = 30_000_000;

/// `Display.HdrCapabilities` types as VeyloVideoLayer reports them.
const HDR10: u32 = 1;
const HLG: u32 = 2;
const HDR10_PLUS: u32 = 4;
const DOLBY_VISION: u32 = 8;

#[link(name = "android")]
extern "C" {
    fn ANativeWindow_fromSurface(
        env: *mut jni::sys::JNIEnv,
        surface: jni::sys::jobject,
    ) -> *mut c_void;
    fn ANativeWindow_acquire(window: *mut c_void);
    fn ANativeWindow_release(window: *mut c_void);
}

/// The decoder that renders into the layer.
struct Holder {
    token: u64,
    /// Told to let go (its window is not valid any more).
    revoked: bool,
    /// The stream's picture in square pixels (for the layer's rectangle).
    picture: (u32, u32),
    /// `CLOCK_MONOTONIC` ns from which a picture of this decoder is on the layer (0: none yet).
    shown_from_ns: i64,
}

/// What the activity's display shows by itself.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct DisplayInfo {
    pub known: bool,
    pub hdr10: bool,
    pub hlg: bool,
    pub hdr10_plus: bool,
    pub dolby_vision: bool,
    pub refresh_hz: f32,
    pub peak_nits: f32,
    /// The panel's own pixels, whatever the interface is drawn with ((0, 0): not known).
    pub panel: (u32, u32),
}

#[derive(Default)]
struct State {
    /// The layer's `ANativeWindow*` with one reference of ours (0: no Surface).
    window: usize,
    /// Bumped whenever the Surface comes, goes or is replaced.
    generation: u64,
    /// Player sessions that want the layer up.
    holds: u32,
    /// The layer was asked for: a Surface is expected until then.
    expecting: Option<Instant>,
    /// A Surface was waited for and never came: no direct output until one does.
    unavailable: bool,
    holder: Option<Holder>,
    next_token: u64,
    display: DisplayInfo,
    /// The display's own report, before the test switch `hdr_off` (for Settings).
    reported: DisplayInfo,
    /// Bumped when what the display shows changed.
    display_epoch: u64,
    /// The layer's rectangle and frame rate as last sent to Java.
    placed: Option<[i32; 4]>,
    frame_rate: (f32, bool),
    ctx: Option<egui::Context>,
}

static LAYER: (Mutex<State>, Condvar) = (
    Mutex::new(State {
        window: 0,
        generation: 0,
        holds: 0,
        expecting: None,
        unavailable: false,
        holder: None,
        next_token: 0,
        display: DisplayInfo {
            known: false,
            hdr10: false,
            hlg: false,
            hdr10_plus: false,
            dolby_vision: false,
            refresh_hz: 0.0,
            peak_nits: 0.0,
            panel: (0, 0),
        },
        reported: DisplayInfo {
            known: false,
            hdr10: false,
            hlg: false,
            hdr10_plus: false,
            dolby_vision: false,
            refresh_hz: 0.0,
            peak_nits: 0.0,
            panel: (0, 0),
        },
        display_epoch: 0,
        placed: None,
        frame_rate: (0.0, false),
        ctx: None,
    }),
    Condvar::new(),
);

fn state() -> MutexGuard<'static, State> {
    LAYER.0.lock().unwrap_or_else(|e| e.into_inner())
}

fn wake_ui(ctx: Option<egui::Context>) {
    if let Some(ctx) = ctx {
        ctx.request_repaint();
    }
}

// ---------------------------------------------------------------------------
// Java
// ---------------------------------------------------------------------------

fn java(
    f: impl FnOnce(&mut Env<'_>, &JObject<'_>, &jni::objects::JClass<'_>) -> jni::errors::Result<()>,
) {
    let _ = with_activity(|env, activity| {
        let cls = load_app_class(env, activity, CLASS)?;
        f(env, activity, &cls)
    });
}

/// Has Java show or hide the layer: which of the two, it asks on its own thread ([`native_wanted`]).
/// Told from here, "hide" for the film that ended could come after "show" for the next one.
fn java_update() {
    java(|env, activity, cls| {
        env.call_static_method(
            cls,
            jni_str!("update"),
            jni_sig!("(Landroid/app/Activity;)V"),
            &[activity.into()],
        )?;
        Ok(())
    });
}

/// Registers the Java class's native callbacks and installs the display window provider, once.
/// `false` when the class or the registration is not there (direct output is then never offered).
fn linked() -> bool {
    static LINKED: OnceLock<bool> = OnceLock::new();
    if let Some(&ok) = LINKED.get() {
        return ok;
    }
    // Asked before the activity exists (a thread at start-up): not yet, and not "never".
    if !crate::android::activity_ready() {
        return false;
    }
    *LINKED.get_or_init(|| {
        let ok = with_activity(|env, activity| {
            let cls = load_app_class(env, activity, CLASS)?;
            // SAFETY: each pointer is an `extern "system"` function below whose arguments match
            // the signature next to it (static natives: JNIEnv*, jclass, then the arguments).
            let methods = unsafe {
                [
                    jni::NativeMethod::from_raw_parts(
                        jni_str!("nativeSurface"),
                        jni_str!("(Landroid/view/Surface;II)V"),
                        native_surface as *mut c_void,
                    ),
                    jni::NativeMethod::from_raw_parts(
                        jni_str!("nativeSurfaceGone"),
                        jni_str!("()V"),
                        native_surface_gone as *mut c_void,
                    ),
                    jni::NativeMethod::from_raw_parts(
                        jni_str!("nativeDisplay"),
                        jni_str!("(IFFII)V"),
                        native_display as *mut c_void,
                    ),
                    jni::NativeMethod::from_raw_parts(
                        jni_str!("nativeWanted"),
                        jni_str!("()Z"),
                        native_wanted as *mut c_void,
                    ),
                    jni::NativeMethod::from_raw_parts(
                        jni_str!("nativeRefresh"),
                        jni_str!("(J)V"),
                        native_refresh as *mut c_void,
                    ),
                ]
            };
            // SAFETY: as above; the functions live as long as the library.
            unsafe { env.register_native_methods(&cls, &methods) }?;
            env.call_static_method(&cls, jni_str!("linked"), jni_sig!("()V"), &[])?;
            Ok(())
        })
        .is_ok();
        if ok {
            policy::set_display_surface(Some(Arc::new(Layer)));
        } else {
            eprintln!("veylo: no video layer under the interface: its Java side did not link");
        }
        ok
    })
}

/// The display's formats as the activity sees them now (asked directly: a stream may choose its
/// output before the layer's own report arrives).
fn ask_display() {
    let packed = with_activity(|env, activity| {
        let cls = load_app_class(env, activity, CLASS)?;
        env.call_static_method(
            &cls,
            jni_str!("display"),
            jni_sig!("(Landroid/app/Activity;)J"),
            &[activity.into()],
        )?
        .j()
    })
    .unwrap_or(-1);
    if packed >= 0 {
        let types = (packed >> 48) as u32;
        let hz = ((packed >> 24) & 0xFF_FFFF) as f32 / 1000.0;
        let peak = (packed & 0xFF_FFFF) as f32;
        display_reported(types, hz, peak, None);
    }
}

/// `VEYLO_HDR=off` or `setprop debug.veylo.hdr off` (for tests): the display counts as SDR, so
/// HDR streams are tone-mapped by the GPU renderer. Otherwise HDR follows what the display shows.
fn hdr_off() -> bool {
    let off = |v: String| v.trim().eq_ignore_ascii_case("off");
    std::env::var("VEYLO_HDR").is_ok_and(off)
        || crate::android::property(c"debug.veylo.hdr").is_some_and(off)
}

/// `panel`: its pixels, where the report says so.
fn display_reported(types: u32, refresh_hz: f32, peak_nits: f32, panel: Option<(u32, u32)>) {
    let panel = panel.unwrap_or_else(|| state().display.panel);
    let describe = |types: u32| DisplayInfo {
        panel,
        known: true,
        hdr10: types & HDR10 != 0,
        hlg: types & HLG != 0,
        hdr10_plus: types & HDR10_PLUS != 0,
        dolby_vision: types & DOLBY_VISION != 0,
        refresh_hz: if refresh_hz.is_finite() && (10.0..=500.0).contains(&refresh_hz) {
            refresh_hz
        } else {
            0.0
        },
        peak_nits: if peak_nits.is_finite() && peak_nits > 0.0 {
            peak_nits
        } else {
            0.0
        },
    };
    let info = describe(if hdr_off() { 0 } else { types });
    state().reported = describe(types);
    let formats = |d: &DisplayInfo| policy::DisplayFormats {
        hdr10: d.hdr10,
        hlg: d.hlg,
        hdr10_plus: d.hdr10_plus,
        dolby_vision: d.dolby_vision,
    };
    let ctx = {
        let mut st = state();
        let formats_changed = !st.display.known || formats(&st.display) != formats(&info);
        if st.display == info {
            return;
        }
        st.display = info;
        if !formats_changed {
            return;
        }
        st.display_epoch += 1;
        st.ctx.clone()
    };
    // HDR10+ is PQ with extra metadata: a display that lists only it still shows PQ.
    policy::set_display_formats(formats(&info));
    // Streams choose their output again at their next seek (the player screen seeks in place).
    policy::policy_changed();
    eprintln!(
        "veylo: display shows HDR10 {} HLG {} HDR10+ {} Dolby Vision {} ({} Hz)",
        u8::from(info.hdr10 || info.hdr10_plus),
        u8::from(info.hlg),
        u8::from(info.hdr10_plus),
        u8::from(info.dolby_vision),
        info.refresh_hz.round()
    );
    wake_ui(ctx);
}

/// Asks the device for its `video/dolby-vision` decoders, once per process, and hands them to
/// the player (a Dolby Vision stream then decodes with one of them where the display shows
/// Dolby Vision).
fn probe_dolby_vision_decoders() {
    static DONE: OnceLock<()> = OnceLock::new();
    DONE.get_or_init(|| {
        let list = take_static_string(CLASS, jni_str!("dolbyVisionDecoders")).unwrap_or_default();
        let decoders = crate::video_layer::parse_dv_decoders(&list);
        eprintln!(
            "veylo: {} Dolby Vision decoder(s){}",
            decoders.len(),
            decoders
                .first()
                .map(|d| format!(", first {}", d.name))
                .unwrap_or_default()
        );
        policy::set_dolby_vision_decoders(decoders);
    });
}

/// What this device's video decoders take, for Play's choice of a source: `None` when they could
/// not be asked (there is no activity yet). The player chooses among the same ones from then on.
pub fn decoders() -> Option<veylo_player::decoders::DecodeCaps> {
    use veylo_player::{decoders, hwdec::mediacodec};
    let list = take_static_string(CLASS, jni_str!("videoDecoders"))?;
    let mut list = decoders::android_decoders(&list);
    if linked() && !state().display.known {
        ask_display();
    }
    let screen = display_as_reported();
    if screen.hdr10 || screen.hdr10_plus || screen.hlg {
        decoders::hdr_display_decodes_10bit(&mut list);
    }
    let emulator = mediacodec::is_emulator();
    let caps = decoders::from_android(&list, emulator)?;
    mediacodec::register_device_codecs(list, emulator);
    Some(caps)
}

/// A Dolby Vision decoder takes Profile 5 or 8 (the profiles streams come in).
fn decodes_dolby_vision() -> bool {
    let p5 = policy::dv_profile_code(5);
    let p8 = policy::dv_profile_code(8);
    policy::dolby_vision_decoders().iter().any(|d| {
        d.profile_levels
            .iter()
            .any(|&(p, _)| Some(p) == p5 || Some(p) == p8)
    })
}

/// What the activity's display shows (asked once when not known yet), for `display::screen`:
/// once that is known. Any thread.
pub fn screen() -> Option<crate::display::Screen> {
    if !linked() {
        return None;
    }
    if !state().display.known {
        ask_display();
    }
    let d = display();
    if !d.known {
        return None;
    }
    probe_dolby_vision_decoders();
    Some(crate::display::Screen {
        dolby_vision: d.dolby_vision && decodes_dolby_vision(),
        hdr: d.hdr10 || d.hdr10_plus || d.hlg,
    })
}

/// `VeyloVideoLayer.nativeSurface`: the layer's Surface exists (or changed size).
extern "system" fn native_surface(
    env: *mut jni::sys::JNIEnv,
    _class: jni::sys::jclass,
    surface: jni::sys::jobject,
    _width: jni::sys::jint,
    _height: jni::sys::jint,
) {
    if env.is_null() || surface.is_null() {
        return;
    }
    // SAFETY: a live JNIEnv and a local reference to an android.view.Surface, as JNI passes
    // them; the returned window carries one reference, which the state keeps or gives up here.
    let window = unsafe { ANativeWindow_fromSurface(env, surface) } as usize;
    if window == 0 {
        return;
    }
    let (lock, cond) = &LAYER;
    let st = lock.lock().unwrap_or_else(|e| e.into_inner());
    if st.window == window {
        // The same Surface at another size: the display scales the picture.
        // SAFETY: the extra reference `ANativeWindow_fromSurface` just took.
        unsafe { ANativeWindow_release(window as *mut c_void) };
        return;
    }
    // A new Surface: whoever renders into the old one lets go first.
    let (mut st, old) = retire_window(st, cond);
    st.window = window;
    st.generation += 1;
    st.expecting = None;
    st.unavailable = false;
    let ctx = st.ctx.clone();
    drop(st);
    cond.notify_all();
    if old != 0 {
        // SAFETY: the state's own reference to the replaced window.
        unsafe { ANativeWindow_release(old as *mut c_void) };
    }
    wake_ui(ctx);
}

/// `VeyloVideoLayer.nativeSurfaceGone`: the Surface is about to be destroyed.
extern "system" fn native_surface_gone(_env: *mut jni::sys::JNIEnv, _class: jni::sys::jclass) {
    let (lock, cond) = &LAYER;
    let st = lock.lock().unwrap_or_else(|e| e.into_inner());
    let (mut st, old) = retire_window(st, cond);
    if old != 0 {
        st.generation += 1;
    }
    let ctx = st.ctx.clone();
    drop(st);
    cond.notify_all();
    if old != 0 {
        // SAFETY: the state's own reference to the window that went away.
        unsafe { ANativeWindow_release(old as *mut c_void) };
    }
    wake_ui(ctx);
}

/// Takes the window out of the state after telling its holder to let go and waiting (bounded)
/// for that. Returns the state's reference to the old window (0: there was none).
fn retire_window<'a>(
    mut st: MutexGuard<'a, State>,
    cond: &Condvar,
) -> (MutexGuard<'a, State>, usize) {
    let old = std::mem::take(&mut st.window);
    if let Some(h) = st.holder.as_mut() {
        h.revoked = true;
        h.shown_from_ns = 0;
        // A paused HDR picture is let go by the interface's next frame, which nothing else asks
        // for: without it this wait always runs out.
        let ctx = st.ctx.clone();
        drop(st);
        wake_ui(ctx);
        st = LAYER.0.lock().unwrap_or_else(|e| e.into_inner());
    }
    let deadline = Instant::now() + GONE_WAIT;
    while st.holder.is_some() {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            // A paused decoder notices at its next packet; its codec keeps its own reference.
            break;
        }
        st = cond
            .wait_timeout(st, left)
            .unwrap_or_else(|e| e.into_inner())
            .0;
    }
    (st, old)
}

/// `VeyloVideoLayer.nativeWanted`: whether a film wants the layer up, or a decoder still renders
/// into it, at this moment.
extern "system" fn native_wanted(
    _env: *mut jni::sys::JNIEnv,
    _class: jni::sys::jclass,
) -> jni::sys::jboolean {
    let st = state();
    st.holds > 0 || st.holder.is_some()
}

/// One of the display's refreshes (`CLOCK_MONOTONIC` ns), told twice a second while the layer is up.
static REFRESH_NS: AtomicI64 = AtomicI64::new(0);

/// `VeyloVideoLayer.nativeRefresh`.
extern "system" fn native_refresh(
    _env: *mut jni::sys::JNIEnv,
    _class: jni::sys::jclass,
    at_ns: jni::sys::jlong,
) {
    REFRESH_NS.store(at_ns, Ordering::Relaxed);
}

/// When the display refreshes, once that is known.
pub fn refreshes() -> Option<policy::Refreshes> {
    let one_ns = REFRESH_NS.load(Ordering::Relaxed);
    let hz = f64::from(display().refresh_hz);
    (one_ns > 0 && hz > 0.0).then_some(policy::Refreshes {
        one_ns,
        period_ns: (1e9 / hz) as i64,
    })
}

/// Veylo comes back to the screen: the layer's Surface is on its way again.
pub fn expect_surface() {
    let mut st = state();
    if st.holds > 0 && st.window == 0 {
        st.expecting = Some(Instant::now() + EXPECT);
        st.unavailable = false;
    }
}

/// `VeyloVideoLayer.nativeDisplay`: what the display shows changed (or was first read).
extern "system" fn native_display(
    _env: *mut jni::sys::JNIEnv,
    _class: jni::sys::jclass,
    hdr_types: jni::sys::jint,
    refresh_hz: jni::sys::jfloat,
    peak_nits: jni::sys::jfloat,
    width: jni::sys::jint,
    height: jni::sys::jint,
) {
    let panel = (width.max(0) as u32, height.max(0) as u32);
    display_reported(hdr_types.max(0) as u32, refresh_hz, peak_nits, Some(panel));
}

// ---------------------------------------------------------------------------
// The player's display window
// ---------------------------------------------------------------------------

struct Layer;

impl DisplaySurface for Layer {
    fn available(&self) -> bool {
        let st = state();
        st.holds > 0
            && !st.unavailable
            && (st.window != 0 || st.expecting.is_some_and(|t| Instant::now() < t))
    }

    fn take(&self, display_w: u32, display_h: u32) -> Option<TakenWindow> {
        let (lock, cond) = &LAYER;
        let mut st = lock.lock().unwrap_or_else(|e| e.into_inner());
        let deadline = Instant::now() + TAKE_WAIT;
        loop {
            if st.holds == 0 || st.unavailable {
                return None;
            }
            // An older stream's decoder (the session being replaced) lets go first.
            if let Some(h) = st.holder.as_mut() {
                h.shown_from_ns = 0;
                if !std::mem::replace(&mut h.revoked, true) {
                    // A paused HDR picture is let go by the interface's next frame, which nothing
                    // else asks for.
                    let ctx = st.ctx.clone();
                    drop(st);
                    wake_ui(ctx);
                    st = lock.lock().unwrap_or_else(|e| e.into_inner());
                    continue;
                }
            } else if st.window != 0 {
                break;
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                if st.window == 0 {
                    // Android made no Surface: do not make every stream wait for one.
                    st.unavailable = true;
                    eprintln!("veylo: the video layer got no Surface; video draws with the GPU");
                }
                return None;
            }
            st = cond
                .wait_timeout(st, left)
                .unwrap_or_else(|e| e.into_inner())
                .0;
        }
        st.next_token += 1;
        let token = st.next_token;
        st.holder = Some(Holder {
            token,
            revoked: false,
            picture: (display_w, display_h),
            shown_from_ns: 0,
        });
        let window = st.window as *mut c_void;
        // SAFETY: the state holds a reference to `window`; this one is the taker's, released
        // in `give_back`.
        unsafe { ANativeWindow_acquire(window) };
        let ctx = st.ctx.clone();
        drop(st);
        wake_ui(ctx);
        Some(TakenWindow { window, token })
    }

    fn valid(&self, token: u64) -> bool {
        let st = state();
        st.window != 0
            && st
                .holder
                .as_ref()
                .is_some_and(|h| h.token == token && !h.revoked)
    }

    fn give_back(&self, token: u64, window: *mut c_void) {
        if !window.is_null() {
            // SAFETY: the reference `take` acquired for this taker, given up once.
            unsafe { ANativeWindow_release(window) };
        }
        let (lock, cond) = &LAYER;
        let mut st = lock.lock().unwrap_or_else(|e| e.into_inner());
        if st.holder.as_ref().is_some_and(|h| h.token == token) {
            st.holder = None;
        }
        let hide = st.holds == 0 && st.holder.is_none();
        let ctx = st.ctx.clone();
        drop(st);
        cond.notify_all();
        if hide {
            // The last session left while its decoder still rendered: the layer goes now.
            java_update();
        }
        wake_ui(ctx);
    }
}

// ---------------------------------------------------------------------------
// The app's side
// ---------------------------------------------------------------------------

/// The window's egui context, for repaints when the Surface or the display changes.
pub fn init(ctx: &egui::Context) {
    state().ctx = Some(ctx.clone());
    policy::set_television(crate::is_tv());
    // The display's formats and the Dolby Vision decoders, asked off the UI thread (listing the
    // decoders takes a moment); Settings, Play's ranking and the first stream find them known.
    let _ = std::thread::Builder::new()
        .name("veylo-display".into())
        .spawn(|| {
            if linked() {
                if !state().display.known {
                    ask_display();
                }
                probe_dolby_vision_decoders();
            }
        });
}

/// Keeps the layer up for one player session (dropped with it).
#[derive(Debug)]
pub struct Hold(());

impl Hold {
    /// Asks for the layer before a stream opens, so the stream can choose direct output. The
    /// layer appears on first use; without it (no Java side, no Surface) playback draws with the
    /// GPU as before.
    pub fn new() -> Self {
        if linked() {
            ask_display();
            probe_dolby_vision_decoders();
            let first = {
                let mut st = state();
                st.holds += 1;
                if st.window == 0 {
                    st.expecting = Some(Instant::now() + EXPECT);
                }
                st.holds == 1
            };
            if first {
                java_update();
            }
        }
        Self(())
    }
}

impl Drop for Hold {
    fn drop(&mut self) {
        if !linked() {
            return;
        }
        let hide = {
            let mut st = state();
            st.holds = st.holds.saturating_sub(1);
            if st.holds > 0 {
                false
            } else {
                st.expecting = None;
                st.placed = None;
                st.frame_rate = (0.0, false);
                // A decoder still rendering is told to stop; the layer goes when it has
                // (`give_back`), so its codec never renders into a destroyed Surface.
                match st.holder.as_mut() {
                    Some(h) => {
                        h.revoked = true;
                        h.shown_from_ns = 0;
                        false
                    }
                    None => true,
                }
            }
        };
        if hide {
            java_update();
        }
    }
}

/// A decoder's picture is on the layer now: the player screen leaves its rectangle transparent.
pub fn showing() -> bool {
    let st = state();
    st.window != 0
        && st.holder.as_ref().is_some_and(|h| {
            !h.revoked
                && h.shown_from_ns > 0
                && veylo_player::time::host_clock_ns() >= h.shown_from_ns
        })
}

/// A decoder renders into the layer (its first picture may not be there yet).
pub fn held() -> bool {
    let st = state();
    st.window != 0 && st.holder.as_ref().is_some_and(|h| !h.revoked)
}

/// The frame pump released a picture to the layer, to be shown at `at_ns`. Returns how long
/// until the interface should look again (the first picture of a decoder: the moment it opens
/// its window onto the layer).
pub fn presented(at_ns: i64) -> Option<Duration> {
    let mut st = state();
    let h = st.holder.as_mut().filter(|h| !h.revoked)?;
    if h.shown_from_ns > 0 {
        return None;
    }
    h.shown_from_ns = at_ns.saturating_add(SHOWN_AFTER_NS).max(1);
    let wait = h
        .shown_from_ns
        .saturating_sub(veylo_player::time::host_clock_ns());
    Some(Duration::from_nanos(wait.clamp(0, 500_000_000) as u64))
}

/// The picture size (square pixels) of the stream on the layer.
pub fn picture() -> Option<(u32, u32)> {
    let st = state();
    st.holder
        .as_ref()
        .filter(|h| !h.revoked && h.picture.0 > 0 && h.picture.1 > 0)
        .map(|h| h.picture)
}

/// Changes whenever the layer's Surface comes, goes or is replaced.
pub fn generation() -> u64 {
    state().generation
}

/// The layer has a Surface now.
pub fn has_surface() -> bool {
    state().window != 0
}

/// Changes whenever the display's HDR formats do.
pub fn display_epoch() -> u64 {
    state().display_epoch
}

pub fn display() -> DisplayInfo {
    state().display
}

fn display_as_reported() -> DisplayInfo {
    state().reported
}

/// Puts the layer at `rect` (`[left, top, width, height]` in window pixels; `None`: the whole
/// window). Cheap when nothing changed.
pub fn place(rect: Option<[i32; 4]>) {
    let rect = rect.unwrap_or([0; 4]);
    {
        let mut st = state();
        if st.holds == 0 || st.placed == Some(rect) {
            return;
        }
        st.placed = Some(rect);
    }
    java(|env, activity, cls| {
        env.call_static_method(
            cls,
            jni_str!("place"),
            jni_sig!("(Landroid/app/Activity;IIII)V"),
            &[
                activity.into(),
                rect[0].into(),
                rect[1].into(),
                rect[2].into(),
                rect[3].into(),
            ],
        )?;
        Ok(())
    });
}

/// How many pictures of the film come in a second, for the display's choice of a refresh rate (0:
/// not known). `on_layer`: they are on the layer, else the GPU draws them into the interface's own
/// window. Cheap when unchanged.
pub fn set_frame_rate(fps: f32, on_layer: bool) {
    let fps = if fps.is_finite() && (1.0..=480.0).contains(&fps) {
        fps
    } else {
        0.0
    };
    {
        let mut st = state();
        let (was, there) = st.frame_rate;
        if st.holds == 0 || (was - fps).abs() < 0.001 && there == on_layer {
            return;
        }
        st.frame_rate = (fps, on_layer);
    }
    java(|env, activity, cls| {
        env.call_static_method(
            cls,
            jni_str!("frameRate"),
            jni_sig!("(Landroid/app/Activity;FZ)V"),
            &[activity.into(), fps.into(), on_layer.into()],
        )?;
        Ok(())
    });
}

// ---------------------------------------------------------------------------
// The test link
// ---------------------------------------------------------------------------

static DEBUG_PLAY: Mutex<Option<String>> = Mutex::new(None);

/// Whether this build may open `veylo://debug-play` links: a debuggable build (CI's test APK),
/// or any build after `adb shell setprop debug.veylo.play_link 1`. Never a normal install.
fn debug_play_allowed() -> bool {
    if crate::android::property(c"debug.veylo.play_link").is_some_and(|v| v.trim() == "1") {
        return true;
    }
    static DEBUGGABLE: OnceLock<bool> = OnceLock::new();
    *DEBUGGABLE.get_or_init(|| {
        with_activity(|env, activity| {
            let info = env
                .call_method(
                    activity,
                    jni_str!("getApplicationInfo"),
                    jni_sig!("()Landroid/content/pm/ApplicationInfo;"),
                    &[],
                )?
                .l()?;
            let flags = env
                .get_field(&info, jni_str!("flags"), jni_sig!("I"))?
                .i()?;
            // ApplicationInfo.FLAG_DEBUGGABLE
            Ok(flags & 2 != 0)
        })
        .unwrap_or(false)
    })
}

/// Keeps `link` when it is a test link this build may open (see [`debug_play_allowed`]) and
/// says whether it was one: such a link is never treated as an add-on link.
pub fn keep_debug_play(link: &str) -> bool {
    let Some(target) = crate::video_layer::debug_play_target(link) else {
        return false;
    };
    if debug_play_allowed() {
        *DEBUG_PLAY.lock().unwrap_or_else(|e| e.into_inner()) = Some(target);
    }
    true
}

/// The stream a test link asked for, once.
pub fn take_debug_play() -> Option<String> {
    DEBUG_PLAY.lock().unwrap_or_else(|e| e.into_inner()).take()
}

// ---------------------------------------------------------------------------
// Settings
// ---------------------------------------------------------------------------

/// The display in Settings' words: its HDR formats and what Veylo does with them. `None` when
/// the display shows no HDR, or could not be asked.
pub fn summary() -> Option<(String, String)> {
    screen()?;
    let d = display_as_reported();
    let mut formats = Vec::new();
    if d.dolby_vision {
        formats.push("Dolby Vision");
    }
    if d.hdr10 {
        formats.push("HDR10");
    }
    if d.hdr10_plus {
        formats.push("HDR10+");
    }
    if d.hlg {
        formats.push("HLG");
    }
    if formats.is_empty() {
        return None;
    }
    let about = if hdr_off() {
        tr!("HDR is tone-mapped to SDR (turned off for testing).")
    } else if d.dolby_vision && !decodes_dolby_vision() {
        tr!(
            "HDR films are sent to the display as they are. No Dolby Vision decoder: Dolby Vision \
         plays as HDR10 or tone-mapped."
        )
    } else {
        tr!("HDR films are sent to the display as they are.")
    };
    Some((formats.join(", "), about.into()))
}
