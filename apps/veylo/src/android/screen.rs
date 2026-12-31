//! How Veylo stands on the screen: alone while a film plays, or as a small window over what somebody does meanwhile.

use std::sync::OnceLock;

use veylo_base::error::{Context, Result};
use veylo_base::java::{self, on_main, sdk, Java, Object};

/// (A system that refuses something: the film plays all the same.)
fn tell(what: &str, done: Result<()>) {
    if let Err(why) = done {
        eprintln!("{what}: {why:#}");
    }
}

/// Hides the system's bars, or shows them again.
pub fn immersive(on: bool) {
    super::covered();
    on_main(move || tell("The system's bars", java::with(|java| set_bars(java, on))));
}
fn set_bars(java: Java<'_>, on: bool) -> Result<()> {
    let window = super::window_of(java)?;
    if (28..35).contains(&sdk()) {
        let how = "android/view/Window.getAttributes()Landroid/view/WindowManager$LayoutParams;";
        let how = java.call(window, how, &[])?.object().context("nothing")?;
        // `LAYOUT_IN_DISPLAY_CUTOUT_MODE_SHORT_EDGES`, `_DEFAULT`
        let field = "28 android/view/WindowManager$LayoutParams.layoutInDisplayCutoutMode:I";
        java.set_number(how, field, on.into())?;
        let set = "android/view/Window.setAttributes(Landroid/view/WindowManager$LayoutParams;)V";
        java.call(window, set, &[how.into()])?;
    }
    let view = "android/view/Window.getDecorView()Landroid/view/View;";
    let view = java.call(window, view, &[])?.object().context("no view")?;
    if sdk() >= 30 {
        let bars = "30 android/view/Window.getInsetsController()\
                    Landroid/view/WindowInsetsController;";
        if let Some(bars) = java.call(window, bars, &[])?.object() {
            let all = java.call_static("30 android/view/WindowInsets$Type.systemBars()I", &[])?;
            if on {
                // `BEHAVIOR_SHOW_TRANSIENT_BARS_BY_SWIPE`
                let how = "30 android/view/WindowInsetsController.setSystemBarsBehavior(I)V";
                java.call(bars, how, &[2.into()])?;
                java.call(
                    bars,
                    "30 android/view/WindowInsetsController.hide(I)V",
                    &[all],
                )?;
            } else {
                java.call(
                    bars,
                    "30 android/view/WindowInsetsController.show(I)V",
                    &[all],
                )?;
            }
        }
    } else {
        // `SYSTEM_UI_FLAG_HIDE_NAVIGATION`, `_FULLSCREEN`, `_LAYOUT_STABLE`, `_LAYOUT_HIDE_NAVIGATION`,
        // `_LAYOUT_FULLSCREEN`, `_IMMERSIVE_STICKY`
        let how = if on {
            0x2 | 0x4 | 0x100 | 0x200 | 0x400 | 0x1000
        } else {
            0
        };
        let set = "android/view/View.setSystemUiVisibility(I)V";
        java.call(view, set, &[how.into()])?;
    }
    java.call(view, "android/view/View.requestApplyInsets()V", &[])
        .map(|_| ())
}

/// Whether this device has small windows (asked once).
pub fn has_small_window() -> bool {
    static HAS: OnceLock<bool> = OnceLock::new();
    *HAS.get_or_init(|| {
        java::with(|java| super::has(java, "android.software.picture_in_picture")).unwrap_or(false)
    })
}
/// Makes Veylo a small window of this shape.
pub fn enter_small_window(wide: i32, high: i32) -> bool {
    if !has_small_window() {
        return false;
    }
    on_main(move || {
        let done = java::with(|java| {
            let enter = "android/app/Activity.enterPictureInPictureMode(\
                         Landroid/app/PictureInPictureParams;)Z";
            let how = small_window(java, wide, high, false)?;
            java.call(java.activity()?, enter, &[how.into()])
                .map(|_| ())
        });
        tell("The small window", done);
    });
    true
}
/// Whether Veylo is to become one by itself (from Android 12 on) when it is left now.
pub fn small_window_when_left(plays: bool, wide: i32, high: i32) {
    if sdk() < 31 || !has_small_window() {
        return;
    }
    on_main(move || {
        let done = java::with(|java| {
            let set = "android/app/Activity.setPictureInPictureParams(\
                       Landroid/app/PictureInPictureParams;)V";
            let how = small_window(java, wide, high, plays)?;
            java.call(java.activity()?, set, &[how.into()]).map(|_| ())
        });
        tell("The small window", done);
    });
}
/// Android takes no shape that is wider or higher than so.
fn small_window(java: Java<'_>, wide: i32, high: i32, by_itself: bool) -> Result<Object<'_>> {
    let shape = if wide > 0 && high > 0 {
        f64::from(wide) / f64::from(high)
    } else {
        16. / 9.
    };
    let shape = (shape.clamp(0.42, 2.38) * 1000.).round() as i32;
    let shape = java.make(
        "android/util/Rational.<init>(II)V",
        &[shape.into(), 1000.into()],
    )?;
    let how = java.make("android/app/PictureInPictureParams$Builder.<init>()V", &[])?;
    let set = "android/app/PictureInPictureParams$Builder.setAspectRatio(Landroid/util/Rational;)\
               Landroid/app/PictureInPictureParams$Builder;";
    java.call(how, set, &[shape.into()])?;
    if sdk() >= 31 {
        let set = "31 android/app/PictureInPictureParams$Builder.setAutoEnterEnabled(Z)\
                   Landroid/app/PictureInPictureParams$Builder;";
        java.call(how, set, &[by_itself.into()])?;
        let set = "31 android/app/PictureInPictureParams$Builder.setSeamlessResizeEnabled(Z)\
                   Landroid/app/PictureInPictureParams$Builder;";
        java.call(how, set, &[false.into()])?;
    }
    let build = "android/app/PictureInPictureParams$Builder.build()\
                 Landroid/app/PictureInPictureParams;";
    let how = java.call(how, build, &[])?.object();
    how.context("no small window")
}
/// Whether Veylo is one now.
pub fn is_small_window() -> bool {
    java::with(|java| {
        let is = "android/app/Activity.isInPictureInPictureMode()Z";
        Ok(java.call(java.activity()?, is, &[])?.truth())
    })
    .unwrap_or(false)
}
