//! Touch scrolling for the pages, the way Android lists scroll.
//!
//! egui's own drag-to-scroll gives a drag to the innermost scroll area under the finger,
//! so a vertical swipe that starts on a shelf of posters only tries to move the shelf
//! and the page stays put; it scrolls by any small jitter that should have been a tap; and
//! its fling slows at a constant rate and stops dead. Here, instead:
//!
//! * a finger that moves less than [`SLOP`] is still a tap: egui sees the press and the
//!   release as they were;
//! * past the slop the gesture locks to the axis it mostly moved along, egui's press is
//!   released (no tap, no hover trail), and the finger's travel on that axis becomes
//!   smooth wheel scrolling at the point where it went down. egui hands a wheel delta to
//!   the innermost area that can scroll that way, so a vertical swipe over a shelf moves
//!   the page and a sideways one moves the shelf;
//! * on lift the gesture keeps its speed and glides, slowing exponentially as Android's
//!   lists do, and stops cleanly: the velocity is exactly zero, the pointer goes, and no
//!   further frames are asked for. A glide that reaches the end of its list stops there,
//!   and a finger put down on a moving list catches it without tapping what is under it.
//!
//! A gesture egui already owns (a slider, selecting text, a popup's own scroll) is left
//! alone, and the player bypasses all of this for its own gestures.
use egui::{
    Context, Event, Modifiers, MouseWheelUnit, PointerButton, Pos2, RawInput, Rect, TouchId,
    TouchPhase, Vec2,
};

/// How far a finger may wander (points) and still tap: Android's touch slop, 8 dp.
pub(crate) const SLOP: f32 = 8.;
/// Slower than this on lift (points/s) and the list just stops.
const FLING_MIN: f32 = 60.;
/// The fastest a fling starts.
const FLING_MAX: f32 = 9000.;
/// Exponential slowing per second, with a constant brake under it so the tail is short.
const DECAY: f32 = 2.4;
const BRAKE: f32 = 300.;
/// Below this a glide has finished.
const STOP: f32 = 18.;
/// A glide at least this fast is caught by a finger rather than tapped through.
const CATCH: f32 = 120.;
/// The finger's speed is read over the last tenth of a second of travel…
const WINDOW: f64 = 0.1;
/// …and is zero if it rested this long before lifting.
const RESTED: f64 = 0.06;
/// The longest step a glide takes in one frame (after a stall).
const MAX_STEP: f32 = 1. / 20.;
/// egui applies a point wheel delta at once only when it is shorter than 8 points.
const WHEEL_PIECE: f32 = 7.5;

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Axis {
    X,
    Y,
}
impl Axis {
    fn of(v: Vec2, axis: Axis) -> f32 {
        match axis {
            Axis::X => v.x,
            Axis::Y => v.y,
        }
    }
    fn vec(self, along: f32) -> Vec2 {
        match self {
            Axis::X => Vec2::new(along, 0.),
            Axis::Y => Vec2::new(0., along),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum State {
    Idle,
    /// A finger is down but still inside the slop: a tap so far. `caught` when it landed
    /// on a gliding list, which it stops instead of tapping.
    Pending {
        id: TouchId,
        origin: Pos2,
        caught: bool,
    },
    /// egui owns this gesture.
    Passthrough {
        id: TouchId,
    },
    /// The finger scrolls along `axis`; the wheel is aimed at `anchor`.
    Scrolling {
        id: TouchId,
        axis: Axis,
        anchor: Pos2,
        last: Pos2,
    },
    /// The finger has lifted and the list glides on.
    Gliding {
        axis: Axis,
        velocity: f32,
        at: f64,
    },
}

const SWIPED: &str = "touch-swiped";
/// The swipe a finger finished this frame on a page: where it went down and how far it
/// travelled, for gestures that act on a whole swipe (turning the featured film).
pub(crate) fn swiped(ctx: &Context) -> Option<(Pos2, Vec2)> {
    ctx.data(|d| d.get_temp(egui::Id::unique(SWIPED)))
}

pub(crate) struct TouchScroller {
    state: State,
    /// Recent (time, position along the axis) of the scrolling finger, one per frame.
    samples: Vec<(f64, f32)>,
    /// When the scrolling finger last actually moved.
    moved_at: f64,
    /// The release egui-winit sends after a lift this gesture already answered for.
    swallow_release: bool,
    /// A glide stopped after the frame: the pointer still has to go.
    gone: bool,
    /// Events were made up this frame (so they are not taken for a mouse).
    injected: bool,
    /// A scrolling finger lifted this frame: where it went down and how far it went.
    swiped: Option<(Pos2, Vec2)>,
    /// `swiped` is in the context's data and has to be taken out again.
    published: bool,
    /// What does not move with the page (the bars over it): a tap there is a tap, whatever still
    /// glides beneath.
    pub(crate) fixed: Vec<Rect>,
}
impl Default for TouchScroller {
    fn default() -> Self {
        Self {
            state: State::Idle,
            samples: Vec::new(),
            moved_at: 0.,
            swallow_release: false,
            gone: false,
            injected: false,
            swiped: None,
            published: false,
            fixed: Vec::new(),
        }
    }
}
impl TouchScroller {
    /// Another page is shown: what glided on the one before does not scroll it.
    pub(crate) fn stop(&mut self) {
        if matches!(self.state, State::Gliding { .. }) {
            self.state = State::Idle;
            self.gone = true;
        }
    }
    /// For `App::raw_input_hook`, on pages only.
    pub(crate) fn hook(&mut self, ctx: &Context, raw: &mut RawInput) {
        let now = raw.time.unwrap_or_else(|| ctx.input(|i| i.time));
        // A press on something that drags (a slider, a text field, a popup's scroll)
        // was handed to it by egui on an earlier frame.
        let owned = ctx.dragged_id().is_some();
        let events = std::mem::take(&mut raw.events);
        raw.events = self.process(events, now, owned);
        self.publish(ctx);
    }
    fn publish(&mut self, ctx: &Context) {
        let id = egui::Id::unique(SWIPED);
        if let Some(s) = self.swiped {
            ctx.data_mut(|d| d.insert_temp(id, s));
        } else if self.published {
            ctx.data_mut(|d| {
                d.remove_temp::<(Pos2, Vec2)>(id);
            });
        }
        self.published = self.swiped.is_some();
    }
    /// The player is up: its own gestures read the raw touches. Anything in flight ends.
    pub(crate) fn reset(&mut self, ctx: &Context, events: &mut Vec<Event>) {
        if matches!(self.state, State::Scrolling { .. } | State::Gliding { .. }) || self.gone {
            events.push(Event::PointerGone);
        }
        if self.published {
            self.swiped = None;
            self.publish(ctx);
        }
        *self = Self::default();
    }
    /// Whether the next frame is needed (a glide, or the pointer still to clear).
    pub(crate) fn needs_frame(&self) -> bool {
        matches!(self.state, State::Gliding { .. }) || self.gone
    }
    /// Whether this frame's wheel and pointer events are the scroller's own.
    pub(crate) fn synthetic(&self) -> bool {
        self.injected
            || !matches!(
                self.state,
                State::Idle | State::Pending { .. } | State::Passthrough { .. }
            )
    }
    /// After the frame: a glide whose wheel nothing took has reached the end of its list.
    pub(crate) fn after_frame(&mut self, unconsumed: Vec2) {
        if let State::Gliding { axis, .. } = self.state {
            if Axis::of(unconsumed, axis).abs() > 0.01 {
                self.state = State::Idle;
                self.gone = true;
            }
        }
    }

    /// The frame's input with the scrolling gesture translated (see the module notes).
    pub(crate) fn process(&mut self, events: Vec<Event>, now: f64, owned: bool) -> Vec<Event> {
        self.injected = false;
        self.swiped = None;
        let mut out = Vec::with_capacity(events.len() + 4);
        if std::mem::take(&mut self.gone) {
            self.push(&mut out, Event::PointerGone);
        }
        for e in events {
            match e {
                Event::Touch { id, phase, pos, .. } => {
                    out.push(e);
                    self.touch(&mut out, id, phase, pos, now, owned);
                }
                Event::PointerMoved(_) | Event::PointerGone => {
                    if self.passes(&e) {
                        out.push(e);
                    }
                }
                Event::PointerButton { pressed, .. } => {
                    if !pressed && std::mem::take(&mut self.swallow_release) {
                        continue;
                    }
                    if self.passes(&e) {
                        out.push(e);
                    }
                }
                e => out.push(e),
            }
        }
        self.glide(&mut out, now);
        out
    }
    fn passes(&self, e: &Event) -> bool {
        match self.state {
            State::Idle | State::Passthrough { .. } => true,
            State::Pending { caught, .. } => !(caught && matches!(e, Event::PointerButton { .. })),
            State::Scrolling { .. } | State::Gliding { .. } => false,
        }
    }
    fn push(&mut self, out: &mut Vec<Event>, e: Event) {
        self.injected = true;
        out.push(e);
    }
    /// Smooth wheel scrolling: egui applies point deltas under 8 points at once, so a
    /// longer one goes in equal pieces.
    fn wheel(&mut self, out: &mut Vec<Event>, axis: Axis, along: f32) {
        if along == 0. || !along.is_finite() {
            return;
        }
        let n = (along.abs() / WHEEL_PIECE).ceil().max(1.);
        let piece = axis.vec(along / n);
        for _ in 0..n as usize {
            self.push(
                out,
                Event::MouseWheel {
                    unit: MouseWheelUnit::Point,
                    delta: piece,
                    modifiers: Modifiers::NONE,
                    phase: egui::TouchPhase::Move,
                    source: egui::MouseWheelSource::Unknown,
                },
            );
        }
    }
    fn sample(&mut self, now: f64, at: f32) {
        match self.samples.last_mut() {
            Some(last) if last.0 == now => last.1 = at,
            _ => self.samples.push((now, at)),
        }
        let old = now - WINDOW * 2.;
        if self.samples.len() > 16 || self.samples.first().is_some_and(|s| s.0 < old) {
            self.samples.retain(|s| s.0 >= old);
        }
    }
    /// The finger's speed along the axis when it lifted, points per second.
    fn speed(&self, now: f64) -> f32 {
        if now - self.moved_at > RESTED {
            return 0.;
        }
        let recent: Vec<_> = self
            .samples
            .iter()
            .filter(|s| s.0 >= now - WINDOW)
            .collect();
        let (Some(a), Some(b)) = (recent.first(), recent.last()) else {
            return 0.;
        };
        let dt = (b.0 - a.0) as f32;
        if dt < 0.008 {
            return 0.;
        }
        ((b.1 - a.1) / dt).clamp(-FLING_MAX, FLING_MAX)
    }
    fn touch(
        &mut self,
        out: &mut Vec<Event>,
        id: TouchId,
        phase: TouchPhase,
        pos: Pos2,
        now: f64,
        owned: bool,
    ) {
        match (self.state, phase) {
            (State::Idle | State::Gliding { .. }, TouchPhase::Start) => {
                let glides = matches!(self.state, State::Gliding { velocity, .. } if velocity.abs() >= CATCH);
                let caught = glides && !self.fixed.iter().any(|r| r.contains(pos));
                self.state = State::Pending {
                    id,
                    origin: pos,
                    caught,
                };
                self.samples.clear();
            }
            (
                State::Pending {
                    id: own,
                    origin,
                    caught,
                },
                TouchPhase::Move,
            ) if own == id => {
                let d = pos - origin;
                if d.length() <= SLOP {
                    return;
                }
                if owned {
                    self.state = State::Passthrough { id };
                    return;
                }
                let axis = if d.y.abs() >= d.x.abs() {
                    Axis::Y
                } else {
                    Axis::X
                };
                // egui sees the finger leave the slop, so the press cannot click, then the
                // press is let go and the pointer parks where the finger went down: the
                // wheel scrolls whatever is there.
                self.push(out, Event::PointerMoved(pos));
                if !caught {
                    self.push(
                        out,
                        Event::PointerButton {
                            pos,
                            button: PointerButton::Primary,
                            pressed: false,
                            modifiers: Modifiers::NONE,
                        },
                    );
                }
                self.push(out, Event::PointerMoved(origin));
                // Like Android, scrolling starts from here: the slop is not jumped over.
                self.state = State::Scrolling {
                    id,
                    axis,
                    anchor: origin,
                    last: pos,
                };
                self.samples.clear();
                self.sample(now, Axis::of(pos.to_vec2(), axis));
                self.moved_at = now;
            }
            (
                State::Scrolling {
                    id: own,
                    axis,
                    anchor,
                    last,
                },
                TouchPhase::Move | TouchPhase::End,
            ) if own == id => {
                let along = Axis::of(pos - last, axis);
                if along != 0. {
                    self.wheel(out, axis, along);
                    self.moved_at = now;
                }
                self.sample(now, Axis::of(pos.to_vec2(), axis));
                self.state = State::Scrolling {
                    id,
                    axis,
                    anchor,
                    last: pos,
                };
                if phase == TouchPhase::End {
                    self.swallow_release = true;
                    self.swiped = Some((anchor, pos - anchor));
                    let velocity = self.speed(now);
                    if velocity.abs() >= FLING_MIN {
                        self.state = State::Gliding {
                            axis,
                            velocity,
                            at: now,
                        };
                    } else {
                        self.state = State::Idle;
                        self.push(out, Event::PointerGone);
                    }
                }
            }
            (State::Scrolling { id: own, .. }, TouchPhase::Cancel) if own == id => {
                self.state = State::Idle;
                self.push(out, Event::PointerGone);
            }
            (
                State::Pending {
                    id: own, caught, ..
                },
                TouchPhase::End | TouchPhase::Cancel,
            ) if own == id => {
                // A tap (egui's release follows), or the catch of a glide (nothing to tap).
                self.swallow_release = caught;
                self.state = State::Idle;
            }
            (State::Passthrough { id: own }, TouchPhase::End | TouchPhase::Cancel) if own == id => {
                self.state = State::Idle;
            }
            _ => {}
        }
    }
    /// One frame of a glide.
    fn glide(&mut self, out: &mut Vec<Event>, now: f64) {
        let State::Gliding { axis, velocity, at } = self.state else {
            return;
        };
        let dt = ((now - at) as f32).clamp(0., MAX_STEP);
        if dt <= 0. {
            return;
        }
        let mut next = velocity * (-DECAY * dt).exp();
        let left = next.abs() - BRAKE * dt;
        next = if left <= STOP {
            0.
        } else {
            left.copysign(velocity)
        };
        self.wheel(out, axis, (velocity + next) * 0.5 * dt);
        if next == 0. {
            self.state = State::Idle;
            self.push(out, Event::PointerGone);
        } else {
            self.state = State::Gliding {
                axis,
                velocity: next,
                at: now,
            };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::pos2;

    const FINGER: TouchId = TouchId(7);

    /// What egui-winit sends for one touch phase (the touch, then the emulated pointer).
    fn finger(phase: TouchPhase, pos: Pos2) -> Vec<Event> {
        let touch = Event::Touch {
            device_id: egui::TouchDeviceId(0),
            id: FINGER,
            phase,
            pos,
            force: None,
        };
        let button = |pressed| Event::PointerButton {
            pos,
            button: PointerButton::Primary,
            pressed,
            modifiers: Modifiers::NONE,
        };
        match phase {
            TouchPhase::Start => vec![touch, Event::PointerMoved(pos), button(true)],
            TouchPhase::Move => vec![touch, Event::PointerMoved(pos)],
            TouchPhase::End => vec![touch, button(false), Event::PointerGone],
            TouchPhase::Cancel => vec![touch, Event::PointerGone],
        }
    }
    fn wheel(events: &[Event]) -> Vec2 {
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
                _ => None,
            })
            .fold(Vec2::ZERO, |a, b| a + b)
    }
    fn releases(events: &[Event]) -> usize {
        events
            .iter()
            .filter(|e| matches!(e, Event::PointerButton { pressed: false, .. }))
            .count()
    }
    fn presses(events: &[Event]) -> usize {
        events
            .iter()
            .filter(|e| matches!(e, Event::PointerButton { pressed: true, .. }))
            .count()
    }
    /// Swipes from `from` by `by` over `frames` frames of 1/60 s starting at `t`, then lifts.
    fn swipe(
        s: &mut TouchScroller,
        t: &mut f64,
        from: Pos2,
        by: Vec2,
        frames: usize,
    ) -> Vec<Event> {
        let mut all = s.process(finger(TouchPhase::Start, from), *t, false);
        for i in 1..=frames {
            *t += 1. / 60.;
            let at = from + by * (i as f32 / frames as f32);
            all.extend(s.process(finger(TouchPhase::Move, at), *t, false));
        }
        all.extend(s.process(finger(TouchPhase::End, from + by), *t, false));
        all
    }

    #[test]
    fn a_tap_within_the_slop_reaches_egui_untouched() {
        let mut s = TouchScroller::default();
        let a = pos2(100., 300.);
        let mut seen = s.process(finger(TouchPhase::Start, a), 1., false);
        // Jitter just inside 8 points.
        seen.extend(s.process(
            finger(TouchPhase::Move, a + Vec2::new(5., -5.5)),
            1.02,
            false,
        ));
        seen.extend(s.process(
            finger(TouchPhase::End, a + Vec2::new(5., -5.5)),
            1.04,
            false,
        ));
        let expected: Vec<Event> = [
            finger(TouchPhase::Start, a),
            finger(TouchPhase::Move, a + Vec2::new(5., -5.5)),
            finger(TouchPhase::End, a + Vec2::new(5., -5.5)),
        ]
        .concat();
        assert_eq!(seen, expected);
        assert_eq!(wheel(&seen), Vec2::ZERO);
        assert!(!s.needs_frame() && !s.synthetic());
    }

    #[test]
    fn a_vertical_swipe_on_a_shelf_locks_to_the_page_axis() {
        let mut s = TouchScroller::default();
        let a = pos2(200., 500.);
        let mut t = 1.;
        let mut seen = s.process(finger(TouchPhase::Start, a), t, false);
        t += 1. / 60.;
        // Mostly down, a little sideways: the vertical axis.
        let first = s.process(finger(TouchPhase::Move, a + Vec2::new(4., 12.)), t, false);
        // The press is released past the slop (so nothing clicks), the pointer parks
        // where the finger went down, and the finger's own pointer moves are dropped.
        assert_eq!(releases(&first), 1);
        assert!(matches!(first.last(), Some(Event::PointerMoved(p)) if *p == a));
        assert_eq!(
            first
                .iter()
                .filter(|e| matches!(e, Event::PointerMoved(_)))
                .count(),
            2
        );
        seen.extend(first);
        for i in 2..=6 {
            t += 1. / 60.;
            let frame = s.process(
                finger(
                    TouchPhase::Move,
                    a + Vec2::new(4. + 3. * i as f32, 12. * i as f32),
                ),
                t,
                false,
            );
            assert!(!frame
                .iter()
                .any(|e| matches!(e, Event::PointerMoved(_) | Event::PointerButton { .. })));
            seen.extend(frame);
        }
        let d = wheel(&seen);
        assert_eq!(d.x, 0., "sideways travel never reaches the shelf");
        assert!((d.y - 60.).abs() < 1e-3, "{d:?}");
        assert!(s.synthetic());
    }

    #[test]
    fn a_sideways_swipe_locks_to_the_shelf_axis() {
        let mut s = TouchScroller::default();
        let mut t = 2.;
        let seen = swipe(&mut s, &mut t, pos2(300., 400.), Vec2::new(-120., 20.), 6);
        let d = wheel(&seen);
        assert_eq!(d.y, 0.);
        assert!(d.x < -90., "{d:?}");
        // The whole swipe is reported for the frame the finger lifts.
        assert_eq!(s.swiped, Some((pos2(300., 400.), Vec2::new(-120., 20.))));
        s.process(Vec::new(), t + 0.01, false);
        assert_eq!(s.swiped, None);
        assert_eq!(presses(&seen), 1);
        assert_eq!(releases(&seen), 1, "the finger's own release is swallowed");
    }

    #[test]
    fn a_fling_glides_slows_and_settles_to_exactly_zero_frames() {
        let mut s = TouchScroller::default();
        let mut t = 1.;
        let seen = swipe(&mut s, &mut t, pos2(200., 800.), Vec2::new(0., -400.), 8);
        assert!(s.needs_frame(), "a quick lift glides");
        let lifted = wheel(&seen).y;
        let State::Gliding { velocity: v0, .. } = s.state else {
            panic!("{:?}", s.state)
        };
        assert!(v0 < -2000., "{v0}");
        let mut travel = 0.;
        let mut last_step = f32::INFINITY;
        let mut frames = 0;
        let mut gone = false;
        while s.needs_frame() {
            t += 1. / 120.;
            frames += 1;
            let out = s.process(Vec::new(), t, false);
            let step = wheel(&out).y;
            assert!(step <= 0., "never turns back");
            assert!(step.abs() <= last_step + 1e-3, "always slowing");
            last_step = step.abs();
            travel += step;
            gone |= out.iter().any(|e| matches!(e, Event::PointerGone));
            assert!(frames < 600, "a glide ends");
        }
        assert!(gone, "the pointer goes when the glide ends");
        assert_eq!(s.state, State::Idle);
        assert!(travel < -500. && travel > -2500., "{travel} after {lifted}");
        // Idle: no frames asked for and nothing made up.
        let quiet = s.process(Vec::new(), t + 1., false);
        assert!(quiet.is_empty() && !s.needs_frame() && !s.synthetic());
    }

    #[test]
    fn a_slow_or_rested_lift_does_not_glide() {
        let mut s = TouchScroller::default();
        let mut t = 1.;
        let a = pos2(100., 100.);
        let mut seen = s.process(finger(TouchPhase::Start, a), t, false);
        t += 0.1;
        seen.extend(s.process(finger(TouchPhase::Move, a + Vec2::new(0., 60.)), t, false));
        // The finger rests, then lifts.
        t += 0.2;
        seen.extend(s.process(finger(TouchPhase::End, a + Vec2::new(0., 60.)), t, false));
        assert!(!s.needs_frame());
        assert!(matches!(seen.last(), Some(Event::PointerGone)));
        assert_eq!(releases(&seen), 1);
    }

    #[test]
    fn a_finger_on_a_gliding_list_catches_it_without_tapping() {
        let mut s = TouchScroller::default();
        let mut t = 1.;
        swipe(&mut s, &mut t, pos2(200., 800.), Vec2::new(0., -400.), 8);
        t += 1. / 60.;
        s.process(Vec::new(), t, false);
        assert!(s.needs_frame());
        let at = pos2(220., 500.);
        t += 1. / 60.;
        let mut seen = s.process(finger(TouchPhase::Start, at), t, false);
        assert!(!s.needs_frame(), "the glide stops under the finger");
        t += 0.05;
        seen.extend(s.process(finger(TouchPhase::End, at), t, false));
        assert_eq!(presses(&seen) + releases(&seen), 0, "nothing is tapped");
        assert_eq!(wheel(&seen), Vec2::ZERO);
    }

    /// Regression: with a list still gliding, the first tap on the bottom bar or on Back was lost.
    #[test]
    fn a_tap_on_a_bar_over_a_gliding_list_is_a_tap() {
        let mut s = TouchScroller::default();
        let mut t = 1.;
        swipe(&mut s, &mut t, pos2(200., 800.), Vec2::new(0., -400.), 8);
        s.fixed = vec![Rect::from_min_size(pos2(0., 840.), Vec2::new(400., 60.))];
        let at = pos2(220., 870.);
        t += 1. / 60.;
        let mut seen = s.process(finger(TouchPhase::Start, at), t, false);
        t += 0.05;
        seen.extend(s.process(finger(TouchPhase::End, at), t, false));
        assert_eq!((presses(&seen), releases(&seen)), (1, 1));
        assert!(!s.needs_frame(), "and the list stands still");
    }

    #[test]
    fn a_glide_does_not_go_on_in_another_page() {
        let mut s = TouchScroller::default();
        let mut t = 1.;
        swipe(&mut s, &mut t, pos2(200., 800.), Vec2::new(0., -400.), 8);
        s.stop();
        t += 1. / 60.;
        assert_eq!(s.process(Vec::new(), t, false), vec![Event::PointerGone]);
        assert!(!s.needs_frame());
    }

    #[test]
    fn a_glide_stops_at_the_end_of_its_list() {
        let mut s = TouchScroller::default();
        let mut t = 1.;
        swipe(&mut s, &mut t, pos2(200., 800.), Vec2::new(0., -400.), 8);
        t += 1. / 60.;
        let out = s.process(Vec::new(), t, false);
        // Nothing took the wheel this frame.
        s.after_frame(wheel(&out));
        assert!(s.needs_frame(), "one more frame clears the pointer");
        t += 1. / 60.;
        let out = s.process(Vec::new(), t, false);
        assert_eq!(out, vec![Event::PointerGone]);
        assert!(!s.needs_frame());
    }

    #[test]
    fn a_gesture_egui_owns_is_left_alone() {
        let mut s = TouchScroller::default();
        let a = pos2(50., 50.);
        let events = [
            finger(TouchPhase::Start, a),
            finger(TouchPhase::Move, a + Vec2::new(40., 0.)),
            finger(TouchPhase::Move, a + Vec2::new(80., 3.)),
            finger(TouchPhase::End, a + Vec2::new(80., 3.)),
        ];
        let mut seen = Vec::new();
        for (i, e) in events.iter().enumerate() {
            seen.extend(s.process(e.clone(), 1. + i as f64 / 60., true));
        }
        assert_eq!(seen, events.concat());
        assert!(!s.needs_frame() && !s.synthetic());
    }

    #[test]
    fn the_player_reset_ends_a_glide_and_passes_input_through() {
        let mut s = TouchScroller::default();
        let mut t = 1.;
        swipe(&mut s, &mut t, pos2(200., 800.), Vec2::new(0., -400.), 8);
        assert!(s.needs_frame());
        let ctx = Context::default();
        let mut events = finger(TouchPhase::Start, pos2(10., 10.));
        s.reset(&ctx, &mut events);
        assert!(matches!(events.last(), Some(Event::PointerGone)));
        assert!(!s.needs_frame() && !s.synthetic());
        // Reset from idle adds nothing.
        let mut events = finger(TouchPhase::Move, pos2(10., 10.));
        let before = events.clone();
        s.reset(&ctx, &mut events);
        assert_eq!(events, before);
    }

    #[test]
    fn a_second_finger_does_not_steal_the_gesture() {
        let mut s = TouchScroller::default();
        let a = pos2(100., 400.);
        s.process(finger(TouchPhase::Start, a), 1., false);
        s.process(
            finger(TouchPhase::Move, a + Vec2::new(0., 30.)),
            1.02,
            false,
        );
        let other = Event::Touch {
            device_id: egui::TouchDeviceId(0),
            id: TouchId(9),
            phase: TouchPhase::Start,
            pos: pos2(300., 300.),
            force: None,
        };
        let out = s.process(vec![other.clone()], 1.03, false);
        assert_eq!(out, vec![other]);
        assert!(matches!(s.state, State::Scrolling { id: FINGER, .. }));
    }
}
