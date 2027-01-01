//! The layer under the window the interface is drawn in, on Android's main thread (`video_layer_android.rs` says when
//! and where).
//!
//! `NativeActivity` hands the window's own surface to us, and the interface is drawn into it. One `SurfaceView` stands
//! behind that: its layer lies below its window, so wherever the interface leaves the window clear the layer shows
//! through. Android's decoder writes straight into it, which lets the display compose the picture itself, in the
//! stream's own colours: HDR10, HLG and (by a decoder of its own) Dolby Vision reach the panel as they are. Nothing is
//! drawn here.
//!
//! The window is made translucent once: its pixels then carry how clear they are, and the interface is opaque
//! everywhere but over the picture. The view stays, unseen while no film plays, so that its surface is there only as
//! long as somebody wants it.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use veylo_base::error::{Context, Result};
use veylo_base::java::{self, on_main, sdk, Door, Global, Java, Object};

use crate::video_layer_android as layer;

/// What a display shows by itself, by its own word.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Shows {
    pub hdr10: bool,
    pub hlg: bool,
    pub hdr10_plus: bool,
    pub dolby_vision: bool,
    pub refresh_hz: f32,
    /// How bright it gets, in nits (0: it does not say).
    pub peak_nits: f32,
    /// The panel's own pixels ((0, 0): not known).
    pub panel: (u32, u32),
}
/// The activity's display now. Any thread.
pub fn display() -> Result<Shows> {
    java::with(|java| {
        let display = if sdk() >= 30 {
            let display = "30 android/content/Context.getDisplay()Landroid/view/Display;";
            java.call(java.activity()?, display, &[])?
        } else {
            let all = "android/app/Activity.getWindowManager()Landroid/view/WindowManager;";
            let all = java.call(java.activity()?, all, &[])?.object();
            let one = "android/view/WindowManager.getDefaultDisplay()Landroid/view/Display;";
            java.call(all.context("no windows")?, one, &[])?
        };
        described(java, display.object().context("no display")?)
    })
}
fn described(java: Java<'_>, display: Object<'_>) -> Result<Shows> {
    /// `HdrCapabilities.HDR_TYPE_…`
    const KINDS: [i32; 4] = [1, 2, 3, 4];
    let mode = "android/view/Display.getMode()Landroid/view/Display$Mode;";
    let mode = java.call(display, mode, &[])?.object();
    let mut shows = Shows::default();
    if let Some(mode) = mode {
        let wide = java.call(mode, "android/view/Display$Mode.getPhysicalWidth()I", &[])?;
        let high = java.call(mode, "android/view/Display$Mode.getPhysicalHeight()I", &[])?;
        shows.panel = (wide.int().max(0) as u32, high.int().max(0) as u32);
    }
    let hz = java.call(display, "android/view/Display.getRefreshRate()F", &[])?;
    shows.refresh_hz = hz.float();

    // Of the two lists this one leaves out what somebody turned off.
    let hdr = "android/view/Display.getHdrCapabilities()Landroid/view/Display$HdrCapabilities;";
    let Some(hdr) = java.call(display, hdr, &[])?.object() else {
        return Ok(shows);
    };
    let kinds = "android/view/Display$HdrCapabilities.getSupportedHdrTypes()[I";
    let kinds = java.call(hdr, kinds, &[])?.object();
    let mut kinds = kinds.map_or_else(Vec::new, |kinds| java.numbers(kinds));
    if let (true, Some(mode), 34..) = (kinds.is_empty(), mode, sdk()) {
        let of_mode = "34 android/view/Display$Mode.getSupportedHdrTypes()[I";
        let of_mode = java.call(mode, of_mode, &[])?.object();
        kinds = of_mode.map_or_else(Vec::new, |kinds| java.numbers(kinds));
    }
    let peak = "android/view/Display$HdrCapabilities.getDesiredMaxLuminance()F";
    shows.peak_nits = java.call(hdr, peak, &[])?.float();
    // (One that lists formats but says it is no HDR display shows none of them.)
    if java
        .call(display, "android/view/Display.isHdr()Z", &[])?
        .truth()
    {
        [shows.dolby_vision, shows.hdr10, shows.hlg, shows.hdr10_plus] =
            KINDS.map(|kind| kinds.contains(&kind));
    }
    Ok(shows)
}

/// The view, once somebody wanted it.
struct View {
    view: Global,
    /// What it lies in.
    content: Global,
    /// What is called back: kept for as long as the view.
    _doors: Vec<Door>,
    /// Told once in a while when the display refreshes, for as long as there is a surface.
    refreshes: RefCell<Option<Door>>,
    is_seen: Cell<bool>,
    /// Where it is to be, in the window's pixels (no size: all of it), and where Android was told to put it.
    wanted: Cell<[i32; 4]>,
    placed: Cell<[i32; 4]>,
}
thread_local! {
    static VIEW: RefCell<Option<Rc<View>>> = const { RefCell::new(None) };
}
/// (Nothing is held while Android is asked for something: it may tell what comes of it at once.)
fn view() -> Option<Rc<View>> {
    VIEW.with_borrow(Clone::clone)
}
fn tell(what: &str, done: Result<()>) {
    if let Err(why) = done {
        eprintln!("veylo: the video layer, {what}: {why:#}");
    }
}

/// Shows or hides the layer, whichever is right when the main thread comes to it: what one film's end and the next
/// one's beginning ask for may come in either order.
pub fn update() {
    on_main(|| {
        let is_wanted = layer::is_wanted();
        tell("coming or going", show(is_wanted));
        if is_wanted {
            layer::ask_display();
        } else {
            // The next film may not say how fast it runs: the display must not stay at the pace of this one.
            layer::vote();
        }
    });
}
fn show(is: bool) -> Result<()> {
    if is && view().is_none() {
        let made = Rc::new(java::with(make)?);
        VIEW.set(Some(made));
    }
    let Some(view) = view() else { return Ok(()) };
    view.is_seen.set(is);
    java::with(|java| {
        // `View.VISIBLE`, `View.GONE`
        let how = if is { 0 } else { 8 };
        let set = "android/view/View.setVisibility(I)V";
        java.call(view.view.get(java)?, set, &[how.into()])
            .map(|_| ())
    })
}
/// Puts the picture there, in the window's pixels. It may be larger than that (zoomed): the window cuts it off.
pub fn place(at: [i32; 4]) {
    on_main(move || {
        if let Some(view) = view() {
            view.wanted.set(at);
            tell("its place", java::with(|java| arrange(java, &view)));
        }
    });
}
/// Puts the view where it was last asked for. Again after each time Android lays the window out: hiding the system's
/// bars moves what the view lies in a moment after the player opened, and a place worked out from its old corner
/// leaves the picture a bar too low. Where it is right already nothing is changed, so that comes to an end.
fn arrange(java: Java<'_>, view: &View) -> Result<()> {
    /// What a side can be (`View.MEASURED_SIZE_MASK`).
    const MOST: i32 = 0x00ff_ffff;
    let [left, top, wide, high] = view.wanted.get();
    let place = if wide > 0 && high > 0 {
        // (It need not begin at the window's corner: the camera's side, bars that are not hidden.)
        let corner = java.new_numbers(2)?;
        let of = "android/view/View.getLocationInWindow([I)V";
        java.call(view.content.get(java)?, of, &[corner.into()])?;
        let corner = java.numbers(corner);
        let [x, y] = corner[..] else {
            veylo_base::bail!("no corner");
        };
        [left - x, top - y, wide.min(MOST), high.min(MOST)]
    } else {
        [0, 0, ALL, ALL]
    };
    if view.placed.get() == place {
        return Ok(());
    }
    let [left, top, wide, high] = place;
    let how = "android/widget/FrameLayout$LayoutParams.<init>(III)V";
    let how = java.make(how, &[wide.into(), high.into(), CORNER.into()])?;
    let edges = "android/view/ViewGroup$MarginLayoutParams.setMargins(IIII)V";
    let with = [left.into(), top.into(), 0.into(), 0.into()];
    java.call(how, edges, &with)?;
    let set = "android/view/View.setLayoutParams(Landroid/view/ViewGroup$LayoutParams;)V";
    java.call(view.view.get(java)?, set, &[how.into()])?;
    view.placed.set(place);
    Ok(())
}
/// `Gravity.TOP | Gravity.LEFT`
const CORNER: i32 = 0x33;
/// `MATCH_PARENT`
const ALL: i32 = -1;

fn make(java: Java<'_>) -> Result<View> {
    let activity = java.activity()?;
    // `android.R.id.content`
    let content = "android/app/Activity.findViewById(I)Landroid/view/View;";
    let content = java
        .call(activity, content, &[0x0102_0002.into()])?
        .object();
    let content = content.context("nothing to lie in")?;
    let view = "android/view/SurfaceView.<init>(Landroid/content/Context;)V";
    let view = java.make(view, &[activity.into()])?;
    // The remote's keys and fingers stay with the interface.
    java.call(view, "android/view/View.setFocusable(Z)V", &[false.into()])?;
    let touch = "android/view/View.setFocusableInTouchMode(Z)V";
    java.call(view, touch, &[false.into()])?;
    java.call(view, "android/view/View.setClickable(Z)V", &[false.into()])?;
    // Such a view says that the window has nothing to show where it lies, and the window may be left out there. Ours
    // has the controls, the subtitles and more over the picture. One that draws by itself does not say so. (It never
    // comes to that: the window's surface is ours.)
    java.call(
        view,
        "android/view/View.setWillNotDraw(Z)V",
        &[false.into()],
    )?;
    java.call(view, "android/view/View.setVisibility(I)V", &[8.into()])?;

    let holder = "android/view/SurfaceView.getHolder()Landroid/view/SurfaceHolder;";
    let holder = java
        .call(view, holder, &[])?
        .object()
        .context("no surface")?;
    let surface = Door::new(java, &["android/view/SurfaceHolder$Callback"], surface_told)?;
    let hear = "android/view/SurfaceHolder.addCallback(Landroid/view/SurfaceHolder$Callback;)V";
    java.call(holder, hear, &[surface.get(java)?.into()])?;

    // (`NativeActivity` asks for one that counts as opaque.) `PixelFormat.TRANSLUCENT`
    let format = "android/view/Window.setFormat(I)V";
    java.call(super::window_of(java)?, format, &[(-3).into()])?;
    // First of all: behind the activity's own view, too.
    let all = "android/widget/FrameLayout$LayoutParams.<init>(III)V";
    let all = java.make(all, &[ALL.into(), ALL.into(), CORNER.into()])?;
    let add = "android/view/ViewGroup.addView(Landroid/view/View;I\
               Landroid/view/ViewGroup$LayoutParams;)V";
    java.call(content, add, &[view.into(), 0.into(), all.into()])?;

    let laid_out = Door::new(
        java,
        &["android/view/ViewTreeObserver$OnGlobalLayoutListener"],
        |java, _, _| {
            // (While it is hidden there is nothing to place; showing it lays the window out again.)
            if let Some(view) = self::view().filter(|view| view.is_seen.get()) {
                arrange(java, &view)?;
            }
            Ok(None)
        },
    )?;
    let tree = "android/view/View.getViewTreeObserver()Landroid/view/ViewTreeObserver;";
    let tree = java.call(content, tree, &[])?.object().context("no tree")?;
    let hear = "android/view/ViewTreeObserver.addOnGlobalLayoutListener(\
                Landroid/view/ViewTreeObserver$OnGlobalLayoutListener;)V";
    java.call(tree, hear, &[laid_out.get(java)?.into()])?;

    let changed = Door::new(
        java,
        &["android/hardware/display/DisplayManager$DisplayListener"],
        |_, name, _| {
            if name == "onDisplayChanged" {
                layer::ask_display();
            }
            Ok(None)
        },
    )?;
    let hear = "android/hardware/display/DisplayManager.registerDisplayListener(\
                Landroid/hardware/display/DisplayManager$DisplayListener;Landroid/os/Handler;)V";
    let with = [changed.get(java)?.into(), java::Value::Object(None)];
    java.call(java.service("display")?, hear, &with)?;

    Ok(View {
        view: Global::new(java, view)?,
        content: Global::new(java, content)?,
        _doors: vec![surface, laid_out, changed],
        refreshes: RefCell::new(None),
        is_seen: Cell::new(false),
        wanted: Cell::new([0; 4]),
        placed: Cell::new([0, 0, ALL, ALL]),
    })
}

/// The layer's surface came, has another size, or is about to go.
fn surface_told<'a>(
    java: Java<'a>,
    name: &str,
    with: &[Option<Object<'a>>],
) -> Result<Option<Object<'a>>> {
    match (name, with) {
        ("surfaceChanged", [Some(holder), _, wide, high]) => {
            let is_there = java.plain(*wide)? > 0 && java.plain(*high)? > 0;
            let surface = "android/view/SurfaceHolder.getSurface()Landroid/view/Surface;";
            let surface = java.call(*holder, surface, &[])?.object();
            let Some(surface) = surface.filter(|_| is_there) else {
                return Ok(None);
            };
            if !java
                .call(surface, "android/view/Surface.isValid()Z", &[])?
                .truth()
            {
                return Ok(None);
            }
            tell("the display's pace", look_at_refreshes(java));
            layer::surface_came(java, surface);
            layer::vote();
        }
        ("surfaceDestroyed", _) => {
            // (Nothing asks for the next refresh once this is gone.)
            if let Some(view) = view() {
                view.refreshes.take();
            }
            // Back once the decoder has let go of it, or has had its time.
            layer::surface_gone();
        }
        // (`surfaceCreated`: the size follows at once.)
        _ => {}
    }
    Ok(None)
}
/// From now on one of the display's refreshes is told twice a second: pictures are handed over by them.
fn look_at_refreshes(java: Java<'_>) -> Result<()> {
    let Some(view) = view().filter(|view| view.refreshes.borrow().is_none()) else {
        return Ok(());
    };
    let door = Door::new(
        java,
        &["android/view/Choreographer$FrameCallback"],
        |java, _, with| {
            if let [at] = with {
                layer::refreshed(java.plain(*at)?);
            }
            next_refresh(java, 500)?;
            Ok(None)
        },
    )?;
    view.refreshes.replace(Some(door));
    next_refresh(java, 0)
}
/// The first refresh in so many milliseconds is told, if somebody still wants to know.
fn next_refresh(java: Java<'_>, later: i64) -> Result<()> {
    let Some(view) = view() else { return Ok(()) };
    let door = view.refreshes.borrow();
    let Some(door) = &*door else { return Ok(()) };
    let display = "android/view/Choreographer.getInstance()Landroid/view/Choreographer;";
    let display = java.call_static(display, &[])?.object();
    let tell = "android/view/Choreographer.postFrameCallbackDelayed(\
                Landroid/view/Choreographer$FrameCallback;J)V";
    let with = [door.get(java)?.into(), later.into()];
    java.call(display.context("no display")?, tell, &with)
        .map(|_| ())
}
