//! Mouse wheel and trackpad scrolling for the pages on a desktop.
//!
//! egui moves 40 points per wheel notch (`line_scroll_speed`) and eases each notch
//! in over a tenth of a second on its own, which feels slow on long pages. Here instead:
//!
//! * a notch ([`MouseWheelUnit::Line`]) is worth [`LINE`] points and glides in with a
//!   snappy exponential ease ([`EASE`] per second). Turning the wheel the other way drops
//!   what was still to come on that axis, so a reversal answers at once. The glide stops
//!   at exactly zero and asks for no further frames; under reduce motion a notch moves
//!   the whole way in one frame;
//! * a trackpad's point deltas already carry the OS's own momentum, so they are only
//!   made [`TRACKPAD`] times longer, with no easing added;
//! * everything goes to egui as point deltas shorter than 8 points, which egui applies
//!   at once (see `touch`), so nothing is smoothed twice. Shift still scrolls sideways.
//!
//! Ctrl/Cmd+wheel (zoom) and page-unit deltas pass untouched, the player bypasses all of
//! this, and the touch scroller's own synthetic wheel deltas never reach it (the hook
//! runs before the touch scroller makes them).
use egui::{Event, Modifiers, MouseWheelUnit, RawInput, Vec2};

/// Points per wheel notch (egui's desktop default is 40).
pub(crate) const LINE: f32 = 90.;
/// How much longer a trackpad's own scrolling is made.
pub(crate) const TRACKPAD: f32 = 1.5;
/// Exponential ease of a notch's glide, per second.
const EASE: f32 = 18.;
/// Under this (points) the rest of a glide is applied in one step and it ends.
const SETTLE: f32 = 0.5;
/// The longest step a glide takes in one frame (after a stall), and the first step's.
const MAX_STEP: f32 = 1. / 20.;
const FIRST_STEP: f32 = 1. / 60.;
/// A spun wheel queues at most this far ahead on an axis.
const MAX_QUEUE: f32 = 2400.;
/// egui applies a point wheel delta at once only when it is shorter than 8 points.
const WHEEL_PIECE: f32 = 7.5;

#[derive(Default)]
pub(crate) struct WheelScroller {
    /// What the wheel still has to scroll, already turned sideways for Shift.
    remaining: Vec2,
    /// When the glide last stepped.
    at: f64,
    /// The glide emitted deltas this frame.
    stepped: bool,
}
impl WheelScroller {
    /// For `App::raw_input_hook`, on pages only, before the touch scroller.
    pub(crate) fn hook(&mut self, raw: &mut RawInput, now: f64, reduce_motion: bool) {
        let events = std::mem::take(&mut raw.events);
        raw.events = self.process(events, now, reduce_motion);
    }
    /// The player is up, or a new page opened: nothing left over scrolls it.
    pub(crate) fn reset(&mut self) {
        *self = Self::default();
    }
    /// Whether the next frame is needed (a notch still gliding in).
    pub(crate) fn needs_frame(&self) -> bool {
        self.remaining != Vec2::ZERO
    }
    /// After the frame: a glide whose wheel nothing took has reached the end of its list
    /// (or is over nothing that scrolls) and stops.
    pub(crate) fn after_frame(&mut self, unconsumed: Vec2) {
        if !std::mem::take(&mut self.stepped) {
            return;
        }
        for d in 0..2 {
            if unconsumed[d].abs() > 0.01 && self.remaining[d] != 0. {
                self.remaining[d] = 0.;
            }
        }
    }

    /// The frame's input with the wheel translated (see the module notes).
    pub(crate) fn process(
        &mut self,
        events: Vec<Event>,
        now: f64,
        reduce_motion: bool,
    ) -> Vec<Event> {
        self.stepped = false;
        let idle = self.remaining == Vec2::ZERO;
        let mut out = Vec::with_capacity(events.len());
        for e in events {
            match e {
                Event::MouseWheel {
                    unit,
                    delta,
                    modifiers,
                    phase,
                    source,
                } if !zooms(modifiers) => match unit {
                    MouseWheelUnit::Line => {
                        let d = sideways(delta * LINE, modifiers);
                        self.cancel_reversed(d);
                        if reduce_motion {
                            pieces(&mut out, d);
                        } else {
                            self.remaining = (self.remaining + d)
                                .clamp(Vec2::splat(-MAX_QUEUE), Vec2::splat(MAX_QUEUE));
                        }
                    }
                    MouseWheelUnit::Point => {
                        let d = sideways(delta * TRACKPAD, modifiers);
                        self.cancel_reversed(d);
                        pieces(&mut out, d);
                    }
                    MouseWheelUnit::Page => out.push(Event::MouseWheel {
                        unit,
                        delta,
                        modifiers,
                        phase,
                        source,
                    }),
                },
                e => out.push(e),
            }
        }
        if idle && self.remaining != Vec2::ZERO {
            // The first step lands in the frame the notch came in.
            self.at = now - FIRST_STEP as f64;
        }
        self.glide(&mut out, now);
        out
    }
    /// Wheel turned the other way: what was still to come that way goes.
    fn cancel_reversed(&mut self, d: Vec2) {
        for i in 0..2 {
            if d[i] != 0. && self.remaining[i] != 0. && d[i].signum() != self.remaining[i].signum()
            {
                self.remaining[i] = 0.;
            }
        }
    }
    /// One frame of a glide.
    fn glide(&mut self, out: &mut Vec<Event>, now: f64) {
        if self.remaining == Vec2::ZERO {
            return;
        }
        let dt = ((now - self.at) as f32).clamp(0., MAX_STEP);
        if dt <= 0. {
            return;
        }
        self.at = now;
        let mut step = self.remaining * (1. - (-EASE * dt).exp());
        let mut left = self.remaining - step;
        for i in 0..2 {
            if self.remaining[i].abs() < SETTLE {
                step[i] = self.remaining[i];
                left[i] = 0.;
            }
        }
        self.remaining = left;
        self.stepped = true;
        pieces(out, step);
    }
}

fn zooms(m: Modifiers) -> bool {
    m.ctrl || m.command || m.mac_cmd
}
/// Shift scrolls sideways, as egui does it.
fn sideways(d: Vec2, m: Modifiers) -> Vec2 {
    if m.shift {
        Vec2::new(d.x + d.y, 0.)
    } else {
        d
    }
}
/// `d` as point deltas egui applies at once.
fn pieces(out: &mut Vec<Event>, d: Vec2) {
    let len = d.length();
    if len == 0. || !len.is_finite() {
        return;
    }
    let n = (len / WHEEL_PIECE).ceil().max(1.);
    let piece = d / n;
    for _ in 0..n as usize {
        out.push(Event::MouseWheel {
            unit: MouseWheelUnit::Point,
            delta: piece,
            modifiers: Modifiers::NONE,
            phase: egui::TouchPhase::Move,
            source: egui::MouseWheelSource::Unknown,
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn notch(y: f32, modifiers: Modifiers) -> Event {
        Event::MouseWheel {
            unit: MouseWheelUnit::Line,
            delta: Vec2::new(0., y),
            modifiers,
            phase: egui::TouchPhase::Move,
            source: egui::MouseWheelSource::Unknown,
        }
    }
    fn pad(delta: Vec2) -> Event {
        Event::MouseWheel {
            unit: MouseWheelUnit::Point,
            delta,
            modifiers: Modifiers::NONE,
            phase: egui::TouchPhase::Move,
            source: egui::MouseWheelSource::Unknown,
        }
    }
    /// The total of the point deltas egui will apply at once.
    fn applied(events: &[Event]) -> Vec2 {
        events
            .iter()
            .filter_map(|e| match e {
                Event::MouseWheel {
                    delta,
                    unit: MouseWheelUnit::Point,
                    modifiers,
                    ..
                } => {
                    assert_eq!(*modifiers, Modifiers::NONE);
                    assert!(delta.length() < 8., "egui must apply it at once: {delta:?}");
                    Some(*delta)
                }
                Event::MouseWheel { .. } => panic!("unsmoothed wheel left: {e:?}"),
                _ => None,
            })
            .fold(Vec2::ZERO, |a, b| a + b)
    }
    /// Runs frames at 1/60 s until the glide settles; the total travel and frame count.
    fn settle(s: &mut WheelScroller, t: &mut f64) -> (Vec2, usize) {
        let mut travel = Vec2::ZERO;
        let mut frames = 0;
        while s.needs_frame() {
            *t += 1. / 60.;
            frames += 1;
            travel += applied(&s.process(Vec::new(), *t, false));
            assert!(frames < 120, "a glide ends");
        }
        (travel, frames)
    }

    #[test]
    fn a_notch_scrolls_far_and_glides_in_quickly() {
        let mut s = WheelScroller::default();
        let mut t = 1.;
        // egui-winit: wheel down is a negative line.
        let first = applied(&s.process(vec![notch(-1., Modifiers::NONE)], t, false));
        assert!(first.y < -15., "the first step lands at once: {first:?}");
        assert!(s.needs_frame());
        let (rest, frames) = settle(&mut s, &mut t);
        let total = first + rest;
        assert!((total.y + LINE).abs() < 1e-3, "{total:?}");
        assert_eq!(total.x, 0.);
        assert!(frames <= 30, "settles within half a second: {frames}");
    }

    #[test]
    fn a_glide_settles_to_exactly_zero_and_idles() {
        let mut s = WheelScroller::default();
        let mut t = 1.;
        s.process(vec![notch(-3., Modifiers::NONE)], t, false);
        let mut last = f32::INFINITY;
        while s.needs_frame() {
            t += 1. / 60.;
            let step = applied(&s.process(Vec::new(), t, false)).y.abs();
            assert!(
                step <= last + 1e-3 || step <= SETTLE,
                "always slowing (the last snap is under half a point)"
            );
            last = step;
        }
        assert_eq!(s.remaining, Vec2::ZERO);
        let quiet = s.process(Vec::new(), t + 1., false);
        assert!(
            quiet.is_empty() && !s.needs_frame(),
            "no idle frames: {quiet:?}"
        );
    }

    #[test]
    fn turning_back_drops_the_rest_at_once() {
        let mut s = WheelScroller::default();
        let mut t = 1.;
        s.process(vec![notch(-4., Modifiers::NONE)], t, false);
        t += 1. / 60.;
        s.process(Vec::new(), t, false);
        assert!(s.remaining.y < -100.);
        t += 1. / 60.;
        let back = applied(&s.process(vec![notch(1., Modifiers::NONE)], t, false));
        assert!(back.y > 0., "the very next step goes the new way: {back:?}");
        let (rest, _) = settle(&mut s, &mut t);
        assert!(
            ((back + rest).y - LINE).abs() < 1e-3,
            "only the new notch is left: {:?}",
            back + rest
        );
    }

    #[test]
    fn reduce_motion_moves_the_whole_notch_in_one_frame() {
        let mut s = WheelScroller::default();
        let out = s.process(vec![notch(-2., Modifiers::NONE)], 1., true);
        assert!((applied(&out).y + 2. * LINE).abs() < 1e-3);
        assert!(!s.needs_frame());
    }

    #[test]
    fn shift_scrolls_sideways() {
        let mut s = WheelScroller::default();
        let mut t = 1.;
        let first = applied(&s.process(vec![notch(-1., Modifiers::SHIFT)], t, false));
        let (rest, _) = settle(&mut s, &mut t);
        let total = first + rest;
        assert_eq!(total.y, 0.);
        assert!((total.x + LINE).abs() < 1e-3, "{total:?}");
        let pad_out = applied(&s.process(
            vec![Event::MouseWheel {
                unit: MouseWheelUnit::Point,
                delta: Vec2::new(0., 4.),
                modifiers: Modifiers::SHIFT,
                phase: egui::TouchPhase::Move,
                source: egui::MouseWheelSource::Unknown,
            }],
            t,
            false,
        ));
        assert_eq!(pad_out, Vec2::new(4. * TRACKPAD, 0.));
    }

    #[test]
    fn a_trackpad_is_faster_with_no_added_latency() {
        let mut s = WheelScroller::default();
        let out = s.process(vec![pad(Vec2::new(3., -20.))], 1., false);
        let d = applied(&out);
        assert!(
            (d - Vec2::new(3., -20.) * TRACKPAD).length() < 1e-3,
            "{d:?}"
        );
        assert!(!s.needs_frame(), "nothing left for later frames");
    }

    #[test]
    fn ctrl_or_cmd_wheel_zoom_passes_untouched() {
        let mut s = WheelScroller::default();
        let events = vec![
            notch(1., Modifiers::CTRL),
            notch(-1., Modifiers::COMMAND),
            Event::MouseWheel {
                unit: MouseWheelUnit::Point,
                delta: Vec2::new(0., 30.),
                modifiers: Modifiers::CTRL,
                phase: egui::TouchPhase::Move,
                source: egui::MouseWheelSource::Unknown,
            },
            Event::MouseWheel {
                unit: MouseWheelUnit::Page,
                delta: Vec2::new(0., 1.),
                modifiers: Modifiers::NONE,
                phase: egui::TouchPhase::Move,
                source: egui::MouseWheelSource::Unknown,
            },
        ];
        assert_eq!(s.process(events.clone(), 1., false), events);
        assert!(!s.needs_frame());
    }

    #[test]
    fn a_glide_stops_at_the_end_of_its_list() {
        let mut s = WheelScroller::default();
        let out = s.process(vec![notch(-2., Modifiers::NONE)], 1., false);
        // Nothing took the wheel this frame.
        s.after_frame(applied(&out));
        assert!(!s.needs_frame());
        // A frame with no glide of ours leaves a fresh notch alone.
        s.process(vec![notch(-1., Modifiers::NONE)], 2., true);
        s.after_frame(Vec2::new(0., -5.));
        assert!(!s.needs_frame());
    }

    #[test]
    fn reset_drops_a_leftover_glide() {
        let mut s = WheelScroller::default();
        s.process(vec![notch(-5., Modifiers::NONE)], 1., false);
        assert!(s.needs_frame());
        s.reset();
        assert!(!s.needs_frame());
        assert!(s.process(Vec::new(), 1.1, false).is_empty());
    }

    #[test]
    fn the_touch_scrollers_own_wheel_is_never_boosted() {
        // The wheel hook runs first; the touch scroller then adds its synthetic deltas,
        // which pass through untouched.
        let mut wheel = WheelScroller::default();
        let mut touch = crate::touch::TouchScroller::default();
        let finger = |phase, y: f32| Event::Touch {
            device_id: egui::TouchDeviceId(0),
            id: egui::TouchId(1),
            phase,
            pos: egui::pos2(100., y),
            force: None,
        };
        let mut seen = Vec::new();
        for (i, (phase, y)) in [
            (egui::TouchPhase::Start, 300.),
            (egui::TouchPhase::Move, 330.),
            (egui::TouchPhase::Move, 390.),
        ]
        .into_iter()
        .enumerate()
        {
            let t = 1. + i as f64 / 60.;
            let events = wheel.process(vec![finger(phase, y)], t, false);
            seen.extend(touch.process(events, t, false));
        }
        // 60 points of finger travel past the slop, exactly as the finger moved.
        assert!(
            (applied(&seen).y - 60.).abs() < 1e-3,
            "{:?}",
            applied(&seen)
        );
        assert!(!wheel.needs_frame());
    }
}
