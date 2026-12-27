//! Touch gestures on the video surface (phones, tablets): a tap shows or hides the controls,
//! double taps in the left or right third seek back or forward, a horizontal drag scrubs, and a
//! vertical drag changes the volume (right half) or the screen brightness (left half).
//!
//! The recogniser is a small state machine fed with pointer positions and the input clock, so
//! it is tested without a window. It never sees presses that land on a HUD control, a sheet or a
//! prompt: the session only hands it presses the picture itself received.

use egui::{Pos2, Rect};

/// Movement under which a press still counts as a tap, in points.
pub(super) const TAP_SLOP: f32 = 14.;
/// Longest press that still counts as a tap, in seconds.
pub(super) const TAP_MAX: f64 = 0.35;
/// Longest gap between taps of one double tap (or one seek run), in seconds.
pub(super) const DOUBLE_TAP: f64 = 0.32;
/// Seconds a scrub across the whole width moves (short clips: their whole length).
pub(super) const SCRUB_SPAN: f64 = 120.;
/// Volume a drag over the whole height changes.
pub(super) const VOLUME_SPAN: f64 = 1.;
/// Presses this near to the top or the foot of the screen are the way to the system's own bars, and
/// those this near to a side its Back: no drag of ours begins there.
pub(super) const SYSTEM_EDGE: f32 = 32.;
pub(super) const SYSTEM_SIDE: f32 = 24.;
/// Software brightness range of the dim overlay.
pub(super) const BRIGHTNESS_MIN: f32 = 0.25;
pub(super) const BRIGHTNESS_MAX: f32 = 1.;

/// Which third of the picture a tap landed in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Zone {
    Left,
    Centre,
    Right,
}

impl Zone {
    pub(super) fn of(rect: Rect, p: Pos2) -> Self {
        let w = rect.width().max(1.);
        let f = (p.x - rect.left()) / w;
        if f < 1. / 3. {
            Zone::Left
        } else if f > 2. / 3. {
            Zone::Right
        } else {
            Zone::Centre
        }
    }
}

/// What a drag adjusts, decided once it leaves the tap slop.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum DragKind {
    Scrub,
    Volume,
    Brightness,
}

/// A recognised gesture.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Gesture {
    /// A single tap: show or hide the controls.
    Tap,
    /// A tap that is part of a double tap in a side third: one seek step that way. `count` is
    /// the step's number in this run (1 for the double tap, 2 for a third quick tap, ...).
    SeekTap { forward: bool, count: u32 },
    /// A drag: `amount` is the fraction of the width moved right (scrub) or of the height moved
    /// up (volume, brightness) since the press. `done` on release.
    Drag {
        kind: DragKind,
        amount: f32,
        done: bool,
    },
}

#[derive(Clone, Copy, Debug)]
struct Press {
    origin: Pos2,
    at: f64,
    rect: Rect,
    drag: Option<DragKind>,
    last: Pos2,
    /// It is the system's gesture, not ours: nothing comes of it.
    not_ours: bool,
}
impl Press {
    /// Whether a drag of this `kind` that began here belongs to the system.
    fn is_from_the_edge(&self, kind: DragKind) -> bool {
        let (o, r) = (self.origin, self.rect);
        match kind {
            DragKind::Scrub => o.x < r.left() + SYSTEM_SIDE || o.x > r.right() - SYSTEM_SIDE,
            DragKind::Volume | DragKind::Brightness => {
                o.y < r.top() + SYSTEM_EDGE || o.y > r.bottom() - SYSTEM_EDGE
            }
        }
    }
}

#[derive(Clone, Copy, Debug)]
struct LastTap {
    at: f64,
    zone: Zone,
}

#[derive(Clone, Copy, Debug)]
struct Run {
    forward: bool,
    count: u32,
    at: f64,
}

/// The recogniser. One press at a time; a second finger is ignored.
#[derive(Debug, Default)]
pub(super) struct Gestures {
    press: Option<Press>,
    last_tap: Option<LastTap>,
    run: Option<Run>,
}

impl Gestures {
    /// A press on the picture at `p` (time `t`, seconds), inside `rect`.
    pub(super) fn press(&mut self, p: Pos2, t: f64, rect: Rect) {
        if self.press.is_none() {
            self.press = Some(Press {
                origin: p,
                at: t,
                rect,
                drag: None,
                last: p,
                not_ours: false,
            });
        }
    }

    /// A press is being followed.
    pub(super) fn pressing(&self) -> bool {
        self.press.is_some()
    }

    /// The drag under way, if the press became one.
    #[cfg(test)]
    pub(super) fn dragging(&self) -> Option<DragKind> {
        self.press.and_then(|p| p.drag)
    }

    /// A seek run is still open at `t` (a further tap on its side seeks again).
    #[cfg(test)]
    pub(super) fn in_run(&self, t: f64) -> bool {
        self.run.is_some_and(|r| t - r.at <= DOUBLE_TAP)
    }

    /// The pointer moved to `p`. A drag reports its amount on every move.
    pub(super) fn moved(&mut self, p: Pos2) -> Option<Gesture> {
        let press = self.press.as_mut()?;
        press.last = p;
        let d = p - press.origin;
        if press.not_ours {
            return None;
        }
        if press.drag.is_none() {
            if d.length() <= TAP_SLOP {
                return None;
            }
            let kind = if d.x.abs() > d.y.abs() {
                DragKind::Scrub
            } else if press.origin.x >= press.rect.center().x {
                DragKind::Volume
            } else {
                DragKind::Brightness
            };
            press.not_ours = press.is_from_the_edge(kind);
            press.drag = (!press.not_ours).then_some(kind);
            // A drag breaks any double tap or seek run.
            self.last_tap = None;
            self.run = None;
        }
        let press = *press;
        Some(Gesture::Drag {
            kind: press.drag?,
            amount: amount(&press, p),
            done: false,
        })
    }

    /// The pointer was released at time `t`.
    pub(super) fn release(&mut self, t: f64) -> Option<Gesture> {
        let press = self.press.take()?;
        if let Some(kind) = press.drag {
            return Some(Gesture::Drag {
                kind,
                amount: amount(&press, press.last),
                done: true,
            });
        }
        if t - press.at > TAP_MAX || press.not_ours {
            // A long press without movement, or the system's own gesture: nothing.
            self.last_tap = None;
            return None;
        }
        let zone = Zone::of(press.rect, press.origin);
        let side = match zone {
            Zone::Left => Some(false),
            Zone::Right => Some(true),
            Zone::Centre => None,
        };
        // A quick further tap on the side of a running seek seeks again.
        if let (Some(forward), Some(run)) = (side, self.run.as_mut()) {
            if t - run.at <= DOUBLE_TAP && run.forward == forward {
                run.count += 1;
                run.at = t;
                return Some(Gesture::SeekTap {
                    forward,
                    count: run.count,
                });
            }
        }
        self.run = None;
        if let (Some(forward), Some(last)) = (side, self.last_tap) {
            if t - last.at <= DOUBLE_TAP && last.zone == zone {
                self.last_tap = None;
                self.run = Some(Run {
                    forward,
                    count: 1,
                    at: t,
                });
                return Some(Gesture::SeekTap { forward, count: 1 });
            }
        }
        self.last_tap = Some(LastTap { at: t, zone });
        Some(Gesture::Tap)
    }

    /// Drops the press (a sheet opened, the session went busy). The drag it was, if any:
    /// its preview is abandoned, never committed.
    pub(super) fn cancel(&mut self) -> Option<DragKind> {
        self.last_tap = None;
        self.run = None;
        self.press.take().and_then(|p| p.drag)
    }
}

fn amount(press: &Press, p: Pos2) -> f32 {
    let d = p - press.origin;
    match press.drag {
        Some(DragKind::Scrub) => d.x / press.rect.width().max(1.),
        Some(_) => -d.y / press.rect.height().max(1.),
        None => 0.,
    }
}

/// Seconds a scrub of `fraction` of the width moves for a film of `dur` seconds.
pub(super) fn scrub_seconds(fraction: f32, dur: f64) -> f64 {
    let f = if fraction.is_finite() {
        f64::from(fraction)
    } else {
        0.
    };
    let span = if dur.is_finite() && dur > 0. {
        SCRUB_SPAN.min(dur)
    } else {
        SCRUB_SPAN
    };
    f * span
}

/// Where a scrub of `fraction` from `from` lands, clamped to the film.
pub(super) fn scrub_target(from: f64, fraction: f32, dur: f64) -> f64 {
    let to = from + scrub_seconds(fraction, dur);
    if dur.is_finite() && dur > 0. {
        to.clamp(0., dur)
    } else {
        to.max(0.)
    }
}

/// Volume after a vertical drag of `fraction` from `from`, held at exactly 100 % near it.
pub(super) fn drag_volume(from: f64, fraction: f32, max: f64) -> f64 {
    let from = if from.is_finite() { from } else { 1. };
    let f = if fraction.is_finite() {
        f64::from(fraction)
    } else {
        0.
    };
    let v = (from + f * VOLUME_SPAN).clamp(0., max);
    let v = (v * 100.).round() / 100.;
    if (v - 1.).abs() < 0.03 {
        1.
    } else {
        v
    }
}

/// Brightness after a vertical drag of `fraction` from `from`.
pub(super) fn drag_brightness(from: f32, fraction: f32) -> f32 {
    let from = if from.is_finite() {
        from
    } else {
        BRIGHTNESS_MAX
    };
    let f = if fraction.is_finite() { fraction } else { 0. };
    (from + f * (BRIGHTNESS_MAX - BRIGHTNESS_MIN)).clamp(BRIGHTNESS_MIN, BRIGHTNESS_MAX)
}

/// "+0:42" / "-1:05:00" for a scrub preview.
pub(super) fn signed_clock(delta: f64) -> String {
    let sign = if delta < 0. { '-' } else { '+' };
    let t = delta.abs().round() as u64;
    let (h, m, s) = (t / 3600, t / 60 % 60, t % 60);
    if h > 0 {
        format!("{sign}{h}:{m:02}:{s:02}")
    } else {
        format!("{sign}{m}:{s:02}")
    }
}

/// "+10 s" / "-30 s" for a seek ripple.
pub(super) fn ripple_label(forward: bool, count: u32, step: f64) -> String {
    let secs = (f64::from(count.max(1)) * step).round() as i64;
    format!("{}{secs} s", if forward { '+' } else { '-' })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn screen() -> Rect {
        Rect::from_min_size(Pos2::ZERO, egui::vec2(1200., 600.))
    }

    fn tap(g: &mut Gestures, x: f32, t: f64) -> Option<Gesture> {
        g.press(egui::pos2(x, 300.), t, screen());
        g.release(t + 0.08)
    }

    #[test]
    fn zones_split_the_picture_in_thirds() {
        let r = screen();
        assert_eq!(Zone::of(r, egui::pos2(100., 10.)), Zone::Left);
        assert_eq!(Zone::of(r, egui::pos2(600., 10.)), Zone::Centre);
        assert_eq!(Zone::of(r, egui::pos2(1100., 10.)), Zone::Right);
    }

    #[test]
    fn a_single_tap_toggles_at_once() {
        let mut g = Gestures::default();
        // Reported on release, without waiting out the double-tap window.
        assert_eq!(tap(&mut g, 600., 1.0), Some(Gesture::Tap));
        assert!(!g.pressing());
        // A centre double tap is just two taps.
        assert_eq!(tap(&mut g, 600., 1.2), Some(Gesture::Tap));
        // Taps far apart in time are separate taps, also on the sides.
        assert_eq!(tap(&mut g, 100., 5.0), Some(Gesture::Tap));
        assert_eq!(tap(&mut g, 100., 6.0), Some(Gesture::Tap));
    }

    #[test]
    fn double_taps_on_the_sides_seek_and_quick_taps_add_up() {
        let mut g = Gestures::default();
        assert_eq!(tap(&mut g, 100., 1.0), Some(Gesture::Tap));
        assert_eq!(
            tap(&mut g, 120., 1.2),
            Some(Gesture::SeekTap {
                forward: false,
                count: 1
            })
        );
        assert!(g.in_run(1.4));
        assert_eq!(
            tap(&mut g, 110., 1.45),
            Some(Gesture::SeekTap {
                forward: false,
                count: 2
            })
        );
        // The run ends after the window: the next tap is a plain tap again.
        assert!(!g.in_run(3.0));
        assert_eq!(tap(&mut g, 110., 3.0), Some(Gesture::Tap));

        let mut g = Gestures::default();
        assert_eq!(tap(&mut g, 1100., 1.0), Some(Gesture::Tap));
        assert_eq!(
            tap(&mut g, 1100., 1.25),
            Some(Gesture::SeekTap {
                forward: true,
                count: 1
            })
        );
        // A tap on the other side during a run does not continue it.
        assert_eq!(tap(&mut g, 100., 1.4), Some(Gesture::Tap));
    }

    #[test]
    fn taps_in_different_thirds_are_not_a_double_tap() {
        let mut g = Gestures::default();
        assert_eq!(tap(&mut g, 100., 1.0), Some(Gesture::Tap));
        assert_eq!(tap(&mut g, 1100., 1.1), Some(Gesture::Tap));
    }

    #[test]
    fn a_long_press_is_nothing() {
        let mut g = Gestures::default();
        g.press(egui::pos2(600., 300.), 1.0, screen());
        assert_eq!(g.release(1.8), None);
    }

    #[test]
    fn a_horizontal_drag_scrubs_and_commits_on_release() {
        let mut g = Gestures::default();
        g.press(egui::pos2(600., 300.), 1.0, screen());
        // Inside the slop: still a possible tap.
        assert_eq!(g.moved(egui::pos2(608., 302.)), None);
        assert_eq!(g.dragging(), None);
        let Some(Gesture::Drag { kind, amount, done }) = g.moved(egui::pos2(900., 310.)) else {
            panic!("a drag")
        };
        assert_eq!((kind, done), (DragKind::Scrub, false));
        assert!((amount - 0.25).abs() < 1e-6);
        // Later vertical movement does not change what the drag is.
        let Some(Gesture::Drag { kind, .. }) = g.moved(egui::pos2(900., 500.)) else {
            panic!()
        };
        assert_eq!(kind, DragKind::Scrub);
        g.moved(egui::pos2(300., 500.));
        assert_eq!(
            g.release(2.0),
            Some(Gesture::Drag {
                kind: DragKind::Scrub,
                amount: -0.25,
                done: true
            })
        );
        // A drag never leaves a tap behind for a double tap.
        assert_eq!(tap(&mut g, 100., 2.1), Some(Gesture::Tap));
    }

    #[test]
    fn vertical_drags_set_volume_on_the_right_and_brightness_on_the_left() {
        let mut g = Gestures::default();
        g.press(egui::pos2(1000., 400.), 1.0, screen());
        let Some(Gesture::Drag { kind, amount, .. }) = g.moved(egui::pos2(1002., 250.)) else {
            panic!()
        };
        assert_eq!(kind, DragKind::Volume);
        assert!((amount - 0.25).abs() < 1e-6, "up is positive");
        assert!(matches!(
            g.release(1.5),
            Some(Gesture::Drag {
                kind: DragKind::Volume,
                done: true,
                ..
            })
        ));

        g.press(egui::pos2(200., 200.), 3.0, screen());
        let Some(Gesture::Drag { kind, amount, .. }) = g.moved(egui::pos2(200., 500.)) else {
            panic!()
        };
        assert_eq!(kind, DragKind::Brightness);
        assert!((amount + 0.5).abs() < 1e-6, "down is negative");
    }

    #[test]
    fn cancel_abandons_a_drag_and_one_press_is_followed_at_a_time() {
        let mut g = Gestures::default();
        g.press(egui::pos2(600., 300.), 1.0, screen());
        // A second finger does not restart the press.
        g.press(egui::pos2(10., 10.), 1.1, screen());
        g.moved(egui::pos2(900., 300.));
        assert_eq!(g.cancel(), Some(DragKind::Scrub));
        assert_eq!(g.release(1.3), None);
        assert_eq!(g.cancel(), None);
    }

    #[test]
    fn scrubs_map_to_seconds_and_clamp_to_the_film() {
        assert_eq!(scrub_seconds(0.5, 3600.), 60.);
        assert_eq!(scrub_seconds(1., 40.), 40.);
        assert_eq!(scrub_seconds(0.5, 0.), 60.);
        assert_eq!(scrub_seconds(f32::NAN, 3600.), 0.);
        assert_eq!(scrub_target(30., -0.5, 3600.), 0.);
        assert_eq!(scrub_target(3590., 0.5, 3600.), 3600.);
        assert_eq!(scrub_target(100., 0.25, 3600.), 130.);
    }

    #[test]
    fn volume_and_brightness_follow_the_drag_and_clamp() {
        assert_eq!(drag_volume(0.5, 0.25, 1.5), 0.75);
        assert_eq!(drag_volume(0.5, -1., 1.5), 0.);
        assert_eq!(drag_volume(1.4, 1., 1.5), 1.5);
        // Held at 100 % near it.
        assert_eq!(drag_volume(0.8, 0.21, 1.5), 1.);
        assert_eq!(drag_volume(f64::NAN, 0., 1.5), 1.);
        assert_eq!(drag_brightness(1., -0.5), 0.625);
        assert_eq!(drag_brightness(1., -2.), BRIGHTNESS_MIN);
        assert_eq!(drag_brightness(0.3, 5.), BRIGHTNESS_MAX);
        assert_eq!(drag_brightness(f32::NAN, 0.), BRIGHTNESS_MAX);
    }

    #[test]
    fn labels_are_signed_and_short() {
        assert_eq!(signed_clock(42.), "+0:42");
        assert_eq!(signed_clock(-15.2), "-0:15");
        assert_eq!(signed_clock(3725.), "+1:02:05");
        assert_eq!(signed_clock(0.), "+0:00");
        assert_eq!(ripple_label(true, 1, 10.), "+10 s");
        assert_eq!(ripple_label(false, 3, 10.), "-30 s");
        assert_eq!(ripple_label(false, 0, 10.), "-10 s");
    }

    /// Regression: pulling the status bar down over a film turned its volume down.
    #[test]
    fn a_swipe_from_the_edge_is_the_systems() {
        let rect = Rect::from_min_size(Pos2::ZERO, egui::vec2(900., 400.));
        let drag = |from: Pos2, to: Pos2| {
            let mut g = Gestures::default();
            g.press(from, 0., rect);
            let moved = g.moved(to);
            // Moving on makes nothing of it either, and lifting is no tap.
            assert!(moved.is_some() || g.moved(to + egui::vec2(9., 9.)).is_none());
            (moved.is_some(), g.release(0.1).is_some())
        };
        let at = |x: f32, y: f32| egui::pos2(x, y);
        for (from, to) in [
            (at(700., 4.), at(700., 160.)),
            (at(200., 396.), at(200., 240.)),
            (at(3., 200.), at(120., 200.)),
            (at(897., 200.), at(700., 200.)),
        ] {
            assert_eq!(drag(from, to), (false, false), "{from:?}");
        }
        // Along the top a drag still moves the film, and down the side it sets the volume.
        assert_eq!(drag(at(400., 10.), at(600., 12.)), (true, true));
        assert_eq!(drag(at(890., 200.), at(890., 100.)), (true, true));
    }
}
