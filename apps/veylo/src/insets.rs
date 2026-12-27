//! The parts of the window the system draws over: the status bar and display cutout at
//! the top, the navigation bar or gesture pill at the bottom, and a side navigation bar
//! on a phone held sideways.
//!
//! Android 15 (SDK 35) makes every app that targets it edge to edge: the window, and so
//! NativeActivity's surface, reaches under the status and navigation bars, and
//! `onContentRectChanged` reports the whole window (`top == 0`). The bars are therefore
//! read from the window's own `WindowInsets` (see `android::probe`), with the content
//! rect and the framework's bar dimensions as fallbacks. Everywhere else, and on any
//! desktop, the insets are zero and every layout is exactly what it was without them.
// Resolving what the window reports only runs on Android; the tests run it everywhere.
#![cfg_attr(not(target_os = "android"), allow(dead_code))]
use egui::{Context, Id, Rect};

/// Insets in logical points (egui's units), one per edge.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct SystemInsets {
    pub top: f32,
    pub bottom: f32,
    pub left: f32,
    pub right: f32,
    /// What the on-screen keyboard covers of the window from below, the bar under it included; 0
    /// while it is away.
    pub keyboard: f32,
}
impl SystemInsets {
    pub const ZERO: Self = Self {
        top: 0.,
        bottom: 0.,
        left: 0.,
        right: 0.,
        keyboard: 0.,
    };
    /// `r` with every edge moved in by its inset.
    pub fn shrink(self, r: Rect) -> Rect {
        let mut out = r;
        out.min.x += self.left;
        out.min.y += self.top;
        out.max.x -= self.right;
        out.max.y -= self.bottom;
        if out.width() < 0. {
            out.max.x = out.min.x;
        }
        if out.height() < 0. {
            out.max.y = out.min.y;
        }
        out
    }
}

/// Insets in physical pixels, as Android reports them.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct PxInsets {
    pub top: i32,
    pub bottom: i32,
    pub left: i32,
    pub right: i32,
}

/// What the platform told us about the window, in physical pixels.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct Probe {
    /// The window (and surface) size.
    pub window: (i32, i32),
    /// NativeActivity's content rect: left, top, right, bottom (all zero until known).
    pub content: (i32, i32, i32, i32),
    /// The window's system bar and cutout insets (`WindowInsets`), when they could be read.
    pub reported: Option<PxInsets>,
    /// The on-screen keyboard's own inset from below, where the window tells it (Android 11 on).
    pub keyboard: Option<i32>,
    /// The framework's `status_bar_height` and `navigation_bar_height`.
    pub bars: (i32, i32),
    /// `Build.VERSION.SDK_INT`, 0 when unknown.
    pub sdk: i32,
}

/// The first Android release that lays every window out edge to edge.
pub(crate) const EDGE_TO_EDGE_SDK: i32 = 35;

/// How much of the window the on-screen keyboard covers from below, in pixels. Before Android 11
/// only the content rect tells: what it lost at the bottom is more than any bar takes.
pub(crate) fn keyboard(p: &Probe) -> i32 {
    let (w, h) = p.window;
    let (l, t, r, b) = p.content;
    let known = l >= 0 && t >= 0 && r > l && b > t && r <= w && b <= h;
    let lost = if known && h - b > h / 6 { h - b } else { 0 };
    p.keyboard.unwrap_or(lost).clamp(0, (h * 4 / 5).max(0))
}

/// The insets to keep clear of, and whether they are certain (read from the window)
/// rather than estimated. Each edge is the largest of what the content rect and the
/// window's insets say, never negative and never more than a quarter of the window.
pub(crate) fn resolve(p: &Probe) -> (PxInsets, bool) {
    let (w, h) = p.window;
    if w <= 0 || h <= 0 {
        return (PxInsets::default(), false);
    }
    let (l, t, r, b) = p.content;
    // An empty or out-of-window rect (not yet reported) says nothing.
    let content = if l >= 0 && t >= 0 && r > l && b > t && r <= w && b <= h {
        PxInsets {
            top: t,
            // (Less a sixth of the window at the most: more is the keyboard's.)
            bottom: if h - b > h / 6 { 0 } else { h - b },
            left: l,
            right: w - r,
        }
    } else {
        PxInsets::default()
    };
    let mut out = content;
    let exact = p.reported.is_some();
    match p.reported {
        Some(i) => {
            out.top = out.top.max(i.top);
            out.bottom = out.bottom.max(i.bottom);
            out.left = out.left.max(i.left);
            out.right = out.right.max(i.right);
        }
        // Edge to edge with nothing read from the window yet: the bars are surely there,
        // so keep clear of their standard sizes until the window can say.
        None if p.sdk >= EDGE_TO_EDGE_SDK && content.top == 0 => {
            out.top = out.top.max(p.bars.0);
            out.bottom = out.bottom.max(p.bars.1);
        }
        None => {}
    }
    let cap = |v: i32, span: i32| v.clamp(0, span / 4);
    (
        PxInsets {
            top: cap(out.top, h),
            bottom: cap(out.bottom, h),
            left: cap(out.left, w),
            right: cap(out.right, w),
        },
        exact,
    )
}

/// Pixels to points, rounded to whole points so the layout stays on the pixel grid.
pub(crate) fn to_points(px: PxInsets, pixels_per_point: f32) -> SystemInsets {
    if !(pixels_per_point.is_finite() && pixels_per_point > 0.) {
        return SystemInsets::ZERO;
    }
    // A hair under a whole point is that point (104 px at 2.6 is 40, not 41).
    let pt = |v: i32| (v.max(0) as f32 / pixels_per_point - 1e-3).ceil().max(0.);
    SystemInsets {
        top: pt(px.top),
        bottom: pt(px.bottom),
        left: pt(px.left),
        right: pt(px.right),
        keyboard: 0.,
    }
}

const KEY: &str = "system-insets";

/// What the cache was filled from, so it is only asked again when something changed.
#[derive(Clone, Copy, PartialEq)]
struct Cached {
    window: (i32, i32),
    ppp: f32,
    content: (i32, i32, i32, i32),
    epoch: u64,
    insets: SystemInsets,
    exact: bool,
    at: f64,
    reprobe_until: f64,
}

/// The insets of the window in points. Zero on desktop (unless a test set them). On
/// Android they are asked of the window once per size, density or content-rect change and each
/// time it says that they changed (`android::insets_epoch`), and again at most four times a second
/// while only estimated; nothing here asks for frames.
pub(crate) fn system_insets(ctx: &Context) -> SystemInsets {
    let id = Id::unique(KEY);
    #[cfg(target_os = "android")]
    {
        let ppp = ctx.pixels_per_point();
        let size = ctx.content_rect().size() * ppp;
        let window = (size.x.round() as i32, size.y.round() as i32);
        let content = crate::android::content_rect();
        let epoch = crate::android::insets_epoch();
        let now = ctx.input(|i| i.time);
        let cached = ctx.data(|d| d.get_temp::<Cached>(id));
        let mut reprobe_until = cached.map_or(0.0, |c| c.reprobe_until);
        if let Some(c) = cached {
            if c.epoch != epoch {
                // The bars hide and show, the keyboard slides: that settles a moment later.
                reprobe_until = now + 1.0;
            } else if c.window == window
                && c.ppp == ppp
                && c.content == content
                && ((c.exact && now >= c.reprobe_until) || now - c.at < 0.25)
            {
                return c.insets;
            }
        }
        let probe = crate::android::probe(window, content);
        let (px, exact) = resolve(&probe);
        let insets = SystemInsets {
            keyboard: (keyboard(&probe) as f32 / ppp).ceil(),
            ..to_points(px, ppp)
        };
        ctx.data_mut(|d| {
            d.insert_temp(
                id,
                Cached {
                    window,
                    ppp,
                    content,
                    epoch,
                    insets,
                    exact,
                    at: now,
                    reprobe_until,
                },
            )
        });
        insets
    }
    #[cfg(not(target_os = "android"))]
    {
        ctx.data(|d| d.get_temp::<SystemInsets>(id))
            .unwrap_or_default()
    }
}

/// Lays the UI out as if the system drew over these insets (desktop tests only).
#[cfg(all(test, not(target_os = "android")))]
pub(crate) fn set_for_test(ctx: &Context, insets: SystemInsets) {
    ctx.data_mut(|d| d.insert_temp(Id::unique(KEY), insets));
}

#[cfg(test)]
mod tests {
    use super::*;

    fn probe() -> Probe {
        Probe {
            window: (1600, 2560),
            content: (0, 0, 1600, 2560),
            reported: None,
            keyboard: None,
            bars: (96, 72),
            sdk: 37,
        }
    }

    #[cfg(not(target_os = "android"))]
    #[test]
    fn desktop_has_no_insets() {
        let ctx = Context::default();
        assert_eq!(system_insets(&ctx), SystemInsets::ZERO);
        let r = Rect::from_min_size(egui::pos2(0., 0.), egui::vec2(1280., 820.));
        assert_eq!(SystemInsets::ZERO.shrink(r), r);
    }

    #[test]
    fn reported_window_insets_win_over_an_edge_to_edge_content_rect() {
        // SDK 35+: the content rect is the whole window, the bars come from WindowInsets.
        let p = Probe {
            reported: Some(PxInsets {
                top: 104,
                bottom: 60,
                left: 0,
                right: 0,
            }),
            ..probe()
        };
        assert_eq!(
            resolve(&p),
            (
                PxInsets {
                    top: 104,
                    bottom: 60,
                    left: 0,
                    right: 0
                },
                true
            )
        );
        // Neither source alone: the larger of the two per edge.
        let p = Probe {
            content: (0, 80, 1600, 2500),
            reported: Some(PxInsets {
                top: 60,
                bottom: 0,
                left: 0,
                right: 12,
            }),
            ..probe()
        };
        assert_eq!(
            resolve(&p).0,
            PxInsets {
                top: 80,
                bottom: 60,
                left: 0,
                right: 12
            }
        );
    }

    #[test]
    fn edge_to_edge_without_window_insets_falls_back_to_the_bar_dimensions() {
        let (px, exact) = resolve(&probe());
        assert_eq!(
            px,
            PxInsets {
                top: 96,
                bottom: 72,
                left: 0,
                right: 0
            }
        );
        assert!(!exact, "an estimate is asked again");
        // Not yet reported (all zero) counts as no content rect.
        let p = Probe {
            content: (0, 0, 0, 0),
            ..probe()
        };
        assert_eq!(resolve(&p).0.top, 96);
        // Before SDK 35 the window is laid out inside the bars: nothing to add.
        let p = Probe { sdk: 34, ..probe() };
        assert_eq!(resolve(&p).0, PxInsets::default());
        // A content rect that already clears the status bar is trusted as it is.
        let p = Probe {
            content: (0, 90, 1600, 2560),
            ..probe()
        };
        assert_eq!(
            resolve(&p).0,
            PxInsets {
                top: 90,
                bottom: 0,
                left: 0,
                right: 0
            }
        );
    }

    /// Regression: the keyboard covered the field typed in on Android 15 (the window goes under
    /// it), and nobody knew when it was put away.
    #[test]
    fn the_keyboard_is_told_from_the_bars() {
        let p = Probe {
            reported: Some(PxInsets {
                bottom: 60,
                ..Default::default()
            }),
            keyboard: Some(980),
            ..probe()
        };
        assert_eq!((resolve(&p).0.bottom, keyboard(&p)), (60, 980));
        let away = Probe {
            keyboard: Some(0),
            ..p
        };
        assert_eq!(keyboard(&away), 0);
        // Android 8 to 10 take it off the content rect.
        let old = Probe {
            content: (0, 60, 1600, 1600),
            sdk: 28,
            ..probe()
        };
        assert_eq!((resolve(&old).0.bottom, keyboard(&old)), (0, 960));
        assert_eq!(keyboard(&probe()), 0);
    }

    #[test]
    fn insets_are_clamped_and_converted_to_points() {
        let p = Probe {
            reported: Some(PxInsets {
                top: 5000,
                bottom: -40,
                left: 900,
                right: 3,
            }),
            ..probe()
        };
        assert_eq!(
            resolve(&p).0,
            PxInsets {
                top: 640,
                bottom: 0,
                left: 400,
                right: 3
            }
        );
        // A bogus rect larger than the window is ignored.
        let p = Probe {
            content: (-5, 0, 9999, 2560),
            ..probe()
        };
        assert_eq!(resolve(&p).0.top, 96);
        let pt = to_points(
            PxInsets {
                top: 104,
                bottom: 60,
                left: 0,
                right: 3,
            },
            2.6,
        );
        assert_eq!(
            pt,
            SystemInsets {
                top: 40.,
                bottom: 24.,
                right: 2.,
                ..SystemInsets::ZERO
            }
        );
        assert_eq!(
            to_points(
                PxInsets {
                    top: 10,
                    ..Default::default()
                },
                0.
            ),
            SystemInsets::ZERO
        );
        assert_eq!(
            resolve(&Probe {
                window: (0, 0),
                ..probe()
            })
            .0,
            PxInsets::default()
        );
    }

    #[test]
    fn shrink_moves_each_edge_and_never_inverts() {
        let r = Rect::from_min_size(egui::pos2(0., 0.), egui::vec2(400., 800.));
        let i = SystemInsets {
            top: 40.,
            bottom: 24.,
            left: 10.,
            right: 6.,
            keyboard: 0.,
        };
        assert_eq!(
            i.shrink(r),
            Rect::from_min_max(egui::pos2(10., 40.), egui::pos2(394., 776.))
        );
        let huge = SystemInsets {
            top: 900.,
            bottom: 0.,
            left: 500.,
            ..SystemInsets::ZERO
        };
        let s = huge.shrink(r);
        assert!(s.width() >= 0. && s.height() >= 0.);
    }

    #[cfg(not(target_os = "android"))]
    #[test]
    fn a_test_can_lay_out_under_insets() {
        let ctx = Context::default();
        let i = SystemInsets {
            top: 32.,
            bottom: 20.,
            ..SystemInsets::ZERO
        };
        let _ = crate::run_headless(&ctx, Default::default(), |_| {});
        let screen = ctx.content_rect();
        let before = crate::glass::safe(&ctx);
        set_for_test(&ctx, i);
        assert_eq!(system_insets(&ctx), i);
        // The readable area for keyboard focus keeps clear of the bars too.
        let after = crate::glass::safe(&ctx);
        assert_eq!(after.top() - before.top(), 32.);
        assert_eq!(before.bottom() - after.bottom(), 20.);
        assert_eq!(before.top() - screen.top(), 92.);
    }
}
