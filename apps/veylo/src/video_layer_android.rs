//! The video layer under the interface, Android side: whose it is, and when (`android/surface.rs` asks Android for it).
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

use crate::android::{codecs, surface};
use std::ffi::c_void;
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};
use veylo_base::java::{sdk, Java, Object};
use veylo_base::library::Library;
use veylo_player::hwdec::direct_output::{self as policy, DisplaySurface, TakenWindow};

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

#[link(name = "android")]
extern "C" {
    fn ANativeWindow_fromSurface(table: *mut c_void, surface: *mut c_void) -> *mut c_void;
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

/// Offers the layer to the player, once there is an activity to have one in.
fn linked() -> bool {
    static OFFERED: OnceLock<()> = OnceLock::new();
    // Asked before the activity exists (a thread at start-up): not yet, and not "never".
    let is_there = crate::android::activity_ready();
    if is_there {
        OFFERED.get_or_init(|| policy::set_display_surface(Some(Arc::new(Layer))));
    }
    is_there
}

/// The display's formats as they are now. A stream may choose its output before anything is told of them.
pub fn ask_display() {
    match surface::display() {
        Ok(shows) => display_reported(shows),
        Err(why) => eprintln!("veylo: the display says nothing of itself: {why:#}"),
    }
}

/// `VEYLO_HDR=off` or `setprop debug.veylo.hdr off` (for tests): the display counts as SDR, so
/// HDR streams are tone-mapped by the GPU renderer. Otherwise HDR follows what the display shows.
fn hdr_off() -> bool {
    let off = |v: String| v.trim().eq_ignore_ascii_case("off");
    std::env::var("VEYLO_HDR").is_ok_and(off)
        || crate::android::property(c"debug.veylo.hdr").is_some_and(off)
}

fn display_reported(shows: surface::Shows) {
    let hz = shows.refresh_hz;
    let nits = shows.peak_nits;
    let reported = DisplayInfo {
        known: true,
        hdr10: shows.hdr10,
        hlg: shows.hlg,
        hdr10_plus: shows.hdr10_plus,
        dolby_vision: shows.dolby_vision,
        // (`contains` and the comparison say no to what is no number.)
        refresh_hz: if (10.0..=500.0).contains(&hz) {
            hz
        } else {
            0.0
        },
        peak_nits: if nits.is_finite() && nits > 0.0 {
            nits
        } else {
            0.0
        },
        panel: match shows.panel {
            (0, _) | (_, 0) => state().display.panel,
            panel => panel,
        },
    };
    let info = if hdr_off() {
        DisplayInfo {
            hdr10: false,
            hlg: false,
            hdr10_plus: false,
            dolby_vision: false,
            ..reported
        }
    } else {
        reported
    };
    state().reported = reported;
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
        let decoders = crate::video_layer::dolby_vision_decoders(codecs::dolby_vision());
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
    let mut list = codecs::all()?;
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

/// The layer's Surface exists (or changed size). On the main thread.
pub fn surface_came(java: Java<'_>, surface: Object<'_>) {
    // SAFETY: this thread's table and an android.view.Surface; the returned window carries one
    // reference, which the state keeps or gives up here.
    let window = unsafe { ANativeWindow_fromSurface(java.as_ptr(), surface.as_ptr()) } as usize;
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

/// The Surface is about to be destroyed: back when nothing renders into it any more. On the main thread.
pub fn surface_gone() {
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

/// Whether a film wants the layer up, or a decoder still renders into it, at this moment.
pub fn is_wanted() -> bool {
    let st = state();
    st.holds > 0 || st.holder.is_some()
}

/// One of the display's refreshes (`CLOCK_MONOTONIC` ns), told twice a second while the layer is up.
static REFRESH_NS: AtomicI64 = AtomicI64::new(0);

pub fn refreshed(at_ns: i64) {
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
            surface::update();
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
                surface::update();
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
            surface::update();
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
    surface::place(rect);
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
    vote();
}
/// Asks the display to go at the film's pace (Android 11 on; 0: at its own). A television changes for that even when
/// the screen goes dark for a moment, the way players on televisions do (its own setting for that still decides); a
/// tablet only where nobody sees it. On a television the interface is asked for, too, while the film is drawn into
/// that. (A tablet's keeps the pace of the finger.)
pub fn vote() {
    let (window, fps, on_layer) = {
        let st = state();
        let window = st.window as *mut c_void;
        if !window.is_null() {
            // SAFETY: the state holds a reference to it; this one is ours, given up below.
            unsafe { ANativeWindow_acquire(window) };
        }
        (window, st.frame_rate.0, st.frame_rate.1)
    };
    if !window.is_null() {
        vote_for(window, if on_layer { fps } else { 0.0 });
        // SAFETY: the reference taken above.
        unsafe { ANativeWindow_release(window) };
    }
    if crate::is_tv() {
        let fps = if on_layer { 0.0 } else { fps };
        veylo_window::android::interface(|window| vote_for(window, fps));
    }
}
/// `window` is an `ANativeWindow` that is there.
fn vote_for(window: *mut c_void, fps: f32) {
    /// `ANativeWindow_setFrameRate` (Android 11), and the same with a word on how (Android 12).
    #[derive(Clone, Copy)]
    enum Ask {
        Plain(unsafe extern "C" fn(*mut c_void, f32, i8) -> i32),
        With(unsafe extern "C" fn(*mut c_void, f32, i8, i8) -> i32),
    }
    static ASK: OnceLock<Option<Ask>> = OnceLock::new();
    let ask = ASK.get_or_init(|| {
        // SAFETY: Android's own library, and functions of it with these signatures.
        unsafe {
            let android = Library::open("libandroid.so").ok()?;
            match sdk() {
                31.. => android
                    .get("ANativeWindow_setFrameRateWithChangeStrategy")
                    .ok()
                    .map(Ask::With),
                30 => android
                    .get("ANativeWindow_setFrameRate")
                    .ok()
                    .map(Ask::Plain),
                _ => None,
            }
        }
    });
    /// `ANATIVEWINDOW_FRAME_RATE_COMPATIBILITY_FIXED_SOURCE`
    const A_FILM: i8 = 1;
    // `ANATIVEWINDOW_CHANGE_FRAME_RATE_ALWAYS`, `_ONLY_IF_SEAMLESS`
    let how = i8::from(crate::is_tv());
    // SAFETY: a window that is there, for whoever calls this. (What is said of it is a wish; nothing depends on it.)
    unsafe {
        match ask {
            Some(Ask::With(ask)) => ask(window, fps, A_FILM, how),
            Some(Ask::Plain(ask)) => ask(window, fps, A_FILM),
            None => 0,
        };
    }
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
    crate::android::is_debuggable()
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
