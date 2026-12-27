//! Pointer mode for a remote without a gyroscope, the way an LG Magic Remote points: hold
//! OK to bring up an arrow at the focused control, steer it with the D-pad (slow at first
//! for precision, faster the longer a direction is held), press OK to click where it
//! points. Back, another long OK or ten seconds without input put it away, and the remote
//! goes on from the control under it, as it does once a television's own pointer goes.
//!
//! Everything here is input rewriting in `raw_input_hook`: the arrow is egui's own pointer
//! (`PointerMoved`, `PointerButton`, `MouseWheel`), so every widget hovers and clicks as it
//! does under a mouse.
use egui::{
    vec2, Color32 as C, Context, Event, Id, Key, LayerId, Modifiers, Order, Pos2, RawInput, Rect,
    Shape, Stroke, Vec2,
};

/// How long OK must be held to switch pointer mode.
pub(in crate::app) const LONG: f64 = 0.8;
/// How long the arrow waits for input before it goes away.
const IDLE: f64 = 10.;
/// A press that comes and goes moves the arrow this far (1080p pixels): fine aim.
const NUDGE: f32 = 12.;
/// Held, the arrow waits this long, then speeds up from `SLOW` to `FAST` px/s over `RAMP`.
const WAIT: f64 = 0.22;
const SLOW: f32 = 280.;
const FAST: f32 = 1900.;
const RAMP: f64 = 1.3;
/// A direction counts as released when nothing about it arrived for this long (a release
/// lost to a focus change must not leave the arrow drifting). Android repeats a held key
/// every 50 ms after 400 ms; X11 after about 600 ms.
const LOST: f64 = 0.9;
/// The arrow's height at 1080p.
const SIZE: f32 = 32.;

/// Left, right, up, down.
const DIRS: [(Key, Vec2); 4] = [
    (Key::ArrowLeft, vec2(-1., 0.)),
    (Key::ArrowRight, vec2(1., 0.)),
    (Key::ArrowUp, vec2(0., -1.)),
    (Key::ArrowDown, vec2(0., 1.)),
];

/// What holding OK does.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(in crate::app) enum Hold {
    /// Brings up the arrow.
    #[default]
    Arrow,
    /// Is the MENU key: the television has a pointer of its own.
    Menu,
    /// The same television, and nothing here has a menu: it is an OK like any other.
    Ok,
}
#[derive(Default)]
pub(in crate::app) struct Pointer {
    /// Pointer mode is on.
    pub on: bool,
    pub hold: Hold,
    pos: Pos2,
    /// A pointer is over the page, and has been moved since the last key.
    near: bool,
    /// The television's own pointer has been pressing here since this time.
    press: Option<(Pos2, f64)>,
    /// OK went down at this time and is held back until it comes up (or turns long).
    ok_since: Option<f64>,
    /// This press of OK already switched pointer mode: its release does nothing.
    long_done: bool,
    /// Each direction: held since, and the last time a press or repeat of it arrived.
    held: [Option<(f64, f64)>; 4],
    last_input: f64,
    last_frame: f64,
    /// A click went down last frame: it comes up this one.
    release: bool,
    /// The arrow went: nothing is under it any more, once its last click is over.
    gone: bool,
    /// The pointer just went from here: the remote goes on with whatever was under it.
    pub dropped_at: Option<Pos2>,
}
/// How far a pointer that presses may stray, in 1080p pixels.
const STRAYS: f32 = 24.;
/// How fast a direction held for `t` seconds moves the arrow, in 1080p pixels a second.
pub(in crate::app) fn speed(t: f64) -> f32 {
    if t < WAIT {
        return 0.;
    }
    let k = ((t - WAIT) / RAMP).clamp(0., 1.) as f32;
    SLOW + (FAST - SLOW) * k.powf(1.6)
}
impl Pointer {
    /// Rewrite this frame's input. Returns `true` when pointer mode was switched.
    /// `unit` is one 1080p pixel in points, `screen` the window in points.
    pub(in crate::app) fn hook(
        &mut self,
        ctx: &Context,
        raw: &mut RawInput,
        screen: Rect,
        unit: f32,
    ) -> bool {
        let now = raw.time.unwrap_or_else(|| ctx.input(|i| i.time));
        let mut out = Vec::with_capacity(raw.events.len() + 2);
        let mut switched = false;
        if std::mem::take(&mut self.release) {
            out.push(button(self.pos, false));
        }
        if std::mem::take(&mut self.gone) {
            out.push(Event::PointerGone);
        }
        let mut moved = false;
        for e in raw.events.drain(..) {
            match e {
                Event::Key {
                    key: Key::Enter,
                    pressed: true,
                    ..
                } => {
                    // Held back: a short press acts on release, a long one switches modes.
                    // Repeats while held say nothing new.
                    if self.ok_since.is_none() {
                        self.ok_since = Some(now);
                        self.long_done = false;
                    }
                    self.last_input = now;
                }
                Event::Key {
                    key: Key::Enter,
                    pressed: false,
                    modifiers,
                    physical_key,
                    ..
                } => match self.ok_since.take() {
                    Some(_) if self.long_done => {}
                    Some(_) if self.on => {
                        out.push(button(self.pos, true));
                        self.release = true;
                        ctx.request_repaint();
                    }
                    Some(_) => {
                        for pressed in [true, false] {
                            out.push(Event::Key {
                                key: Key::Enter,
                                physical_key,
                                pressed,
                                repeat: false,
                                modifiers,
                            });
                        }
                    }
                    None => out.push(e),
                },
                Event::Key {
                    key,
                    pressed,
                    modifiers,
                    ..
                } if self.on && modifiers == Modifiers::NONE => {
                    if let Some(d) = DIRS.iter().position(|(k, _)| *k == key) {
                        self.last_input = now;
                        if pressed {
                            match &mut self.held[d] {
                                Some((_, last)) => *last = now,
                                None => {
                                    self.held[d] = Some((now, now));
                                    self.pos += DIRS[d].1 * NUDGE * unit;
                                    moved = true;
                                }
                            }
                        } else {
                            self.held[d] = None;
                        }
                    } else if key == Key::Escape {
                        // Back puts the arrow away and goes no further.
                        if pressed {
                            self.off();
                            switched = true;
                        }
                    } else {
                        out.push(e);
                    }
                }
                Event::Key {
                    key, pressed: true, ..
                } if self.near && DIRS.iter().any(|(k, _)| *k == key) => {
                    // From the pointer to the keys: they go on from what it was over.
                    self.near = false;
                    self.dropped_at = Some(self.pos);
                    out.push(e);
                }
                Event::PointerMoved(p) => {
                    // A real mouse or an air mouse: the arrow is wherever it went.
                    self.pos = p;
                    self.near = true;
                    let strayed = |(from, _): &(Pos2, f64)| from.distance(p) > STRAYS * unit;
                    self.press = self.press.filter(|from| !strayed(from));
                    out.push(e);
                }
                Event::PointerGone => {
                    if std::mem::take(&mut self.near) {
                        self.dropped_at = Some(self.pos);
                    }
                    self.press = None;
                    out.push(e);
                }
                Event::PointerButton {
                    pos,
                    button: egui::PointerButton::Primary,
                    pressed,
                    ..
                } => {
                    self.press = (pressed && self.hold == Hold::Menu).then_some((pos, now));
                    out.push(e);
                }
                other => out.push(other),
            }
        }
        if let Some((pos, since)) = self.press {
            if now - since >= LONG {
                self.press = None;
                // It has been the menu's press: coming up it must not open the card as well, and
                // a press that strayed is no click.
                let aside = pos + Vec2::splat(4. * STRAYS * unit);
                out.extend([aside, self.pos].map(Event::PointerMoved));
                out.extend(menu());
                ctx.request_repaint();
            } else {
                ctx.request_repaint_after(std::time::Duration::from_secs_f64(LONG - (now - since)));
            }
        }
        if let Some(t) = self.ok_since.filter(|_| self.hold != Hold::Ok) {
            if !self.long_done && now - t >= LONG {
                self.long_done = true;
                if self.hold == Hold::Menu {
                    out.extend(menu());
                    ctx.request_repaint();
                    raw.events = out;
                    self.last_frame = now;
                    return false;
                }
                switched = true;
                if self.on {
                    self.off();
                } else {
                    self.on = true;
                    self.last_input = now;
                    self.held = Default::default();
                    // The arrow starts on the control the remote was on.
                    self.pos = ctx
                        .memory(|m| m.focused())
                        .and_then(|id| ctx.read_response(id))
                        .map_or(screen.center(), |r| r.rect.center());
                    moved = true;
                    if let Some(id) = ctx.memory(|m| m.focused()) {
                        ctx.memory_mut(|m| m.surrender_focus(id));
                    }
                }
            } else if !self.long_done {
                ctx.request_repaint_after(std::time::Duration::from_secs_f64(LONG - (now - t)));
            }
        }
        if self.on {
            let dt = (now - self.last_frame).clamp(0., 0.05) as f32;
            let mut push = Vec2::ZERO;
            for (d, (_, dir)) in DIRS.iter().enumerate() {
                let Some((since, last)) = self.held[d] else {
                    continue;
                };
                if now - last > LOST {
                    self.held[d] = None;
                    continue;
                }
                push += *dir * speed(now - since);
            }
            if push != Vec2::ZERO {
                self.pos += push * unit * dt;
                moved = true;
            }
            if self.held.iter().any(Option::is_some) {
                ctx.request_repaint();
            }
            let bounds = screen.shrink(2.);
            let was = self.pos;
            self.pos = self.pos.clamp(bounds.min, bounds.max);
            // Pushing against the top or bottom scrolls whatever is under the arrow.
            let edge = 10. * unit;
            if push.y != 0.
                && (was.y != self.pos.y
                    || (self.pos.y - bounds.top() < edge && push.y < 0.)
                    || (bounds.bottom() - self.pos.y < edge && push.y > 0.))
            {
                out.push(Event::MouseWheel {
                    unit: egui::MouseWheelUnit::Point,
                    delta: vec2(0., -push.y * unit * dt),
                    modifiers: Modifiers::NONE,
                    phase: egui::TouchPhase::Move,
                    source: egui::MouseWheelSource::Unknown,
                });
            }
            if moved {
                out.push(Event::PointerMoved(self.pos));
            }
            if now - self.last_input >= IDLE {
                self.off();
                switched = true;
            } else {
                ctx.request_repaint_after(std::time::Duration::from_secs_f64(
                    IDLE - (now - self.last_input),
                ));
            }
        }
        if self.gone {
            if self.release {
                ctx.request_repaint();
            } else {
                self.gone = false;
                out.push(Event::PointerGone);
            }
        }
        self.last_frame = now;
        raw.events = out;
        switched
    }
    /// Something else has the screen: whatever was held on the page is not held for it any more,
    /// and a click under way comes up.
    pub(in crate::app) fn forget(&mut self, events: &mut Vec<Event>) {
        self.ok_since = None;
        self.press = None;
        self.held = Default::default();
        if std::mem::take(&mut self.release) {
            events.insert(0, button(self.pos, false));
        }
    }
    fn off(&mut self) {
        if !self.on {
            return;
        }
        self.on = false;
        self.near = false;
        self.held = Default::default();
        self.dropped_at = Some(self.pos);
        self.gone = true;
    }
    /// The arrow, over everything.
    pub(in crate::app) fn paint(&self, ctx: &Context, unit: f32) {
        if !self.on {
            return;
        }
        let p = ctx.layer_painter(LayerId::new(Order::Debug, Id::unique("tv-pointer")));
        let s = SIZE * unit / 26.;
        let at = |x: f32, y: f32| self.pos + vec2(x * s, y * s);
        let outline = vec![
            at(0., 0.),
            at(0., 22.),
            at(5.5, 17.),
            at(9.5, 26.),
            at(13., 24.5),
            at(9., 15.5),
            at(16., 15.5),
        ];
        // A soft shadow, the two convex halves filled, and a dark outline round the whole.
        let shadow: Vec<Pos2> = outline.iter().map(|p| *p + vec2(1.5, 2.5) * s).collect();
        p.add(Shape::closed_line(
            shadow,
            Stroke::new(4. * s, C::from_black_alpha(70)),
        ));
        for part in [
            [at(0., 0.), at(0., 22.), at(5.5, 17.), at(16., 15.5)].to_vec(),
            [at(5.5, 17.), at(9.5, 26.), at(13., 24.5), at(9., 15.5)].to_vec(),
        ] {
            p.add(Shape::convex_polygon(part, C::WHITE, Stroke::NONE));
        }
        p.add(Shape::closed_line(
            outline,
            Stroke::new(2. * unit.max(0.5), C::from_rgb(12, 12, 14)),
        ));
    }
}
/// The MENU key, pressed and let go.
fn menu() -> [Event; 2] {
    [true, false].map(|pressed| Event::Key {
        key: crate::MENU_KEY,
        physical_key: None,
        pressed,
        repeat: false,
        modifiers: Modifiers::NONE,
    })
}
fn button(pos: Pos2, pressed: bool) -> Event {
    Event::PointerButton {
        pos,
        button: egui::PointerButton::Primary,
        pressed,
        modifiers: Modifiers::NONE,
    }
}
/// The one-time note of what holding OK does.
pub(in crate::app) const HINT: &str = if cfg!(feature = "webos") {
    word!("Hold OK on a title for more")
} else {
    word!("Hold OK to use a pointer")
};
const HINT_MARK: &str = if cfg!(feature = "webos") {
    "tv-hold-hint"
} else {
    "tv-pointer-hint"
};
/// Whether that note is still to be shown, and the mark that says it was (a file beside the
/// store, like Reduce motion's).
pub(in crate::app) fn hint_due() -> bool {
    !crate::backend::backend_data_dir().join(HINT_MARK).exists()
}
pub(in crate::app) fn hint_shown() {
    let _ = std::fs::write(crate::backend::backend_data_dir().join(HINT_MARK), b"1");
}
#[cfg(test)]
mod tests {
    use super::*;
    use egui::pos2;
    fn key(key: Key, pressed: bool) -> Event {
        Event::Key {
            key,
            physical_key: None,
            pressed,
            repeat: false,
            modifiers: Modifiers::NONE,
        }
    }
    fn frame(p: &mut Pointer, ctx: &Context, time: f64, events: Vec<Event>) -> (bool, Vec<Event>) {
        let mut raw = RawInput {
            time: Some(time),
            events,
            ..Default::default()
        };
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920., 1080.));
        let switched = p.hook(ctx, &mut raw, screen, 1.);
        (switched, raw.events)
    }
    #[test]
    fn a_held_ok_is_menu_where_the_television_has_its_own_pointer() {
        let ctx = Context::default();
        let mut p = Pointer {
            hold: Hold::Menu,
            ..Default::default()
        };
        assert!(frame(&mut p, &ctx, 0., vec![key(Key::Enter, true)])
            .1
            .is_empty());
        let (switched, events) = frame(&mut p, &ctx, LONG + 0.1, vec![]);
        assert!(!switched && !p.on);
        assert_eq!(events.len(), 2);
        assert!(
            matches!(events[0], Event::Key { key: k, pressed: true, .. } if k == crate::MENU_KEY)
        );
        // Letting go does nothing more; a short press is still OK.
        assert!(frame(&mut p, &ctx, 1.5, vec![key(Key::Enter, false)])
            .1
            .is_empty());
        frame(&mut p, &ctx, 2., vec![key(Key::Enter, true)]);
        assert_eq!(
            frame(&mut p, &ctx, 2.1, vec![key(Key::Enter, false)])
                .1
                .len(),
            2
        );
    }
    #[test]
    fn a_short_ok_acts_on_release_and_a_long_one_only_switches() {
        let ctx = Context::default();
        let mut p = Pointer::default();
        let (_, out) = frame(&mut p, &ctx, 1.0, vec![key(Key::Enter, true)]);
        assert!(out.is_empty(), "held back while down");
        let (switched, out) = frame(&mut p, &ctx, 1.2, vec![key(Key::Enter, false)]);
        assert!(!switched && !p.on);
        assert!(matches!(
            out[..],
            [
                Event::Key {
                    key: Key::Enter,
                    pressed: true,
                    ..
                },
                Event::Key {
                    key: Key::Enter,
                    pressed: false,
                    ..
                }
            ]
        ));
        // Held: repeats are swallowed, and at 0.8 s the arrow comes up without a click.
        frame(&mut p, &ctx, 2.0, vec![key(Key::Enter, true)]);
        frame(&mut p, &ctx, 2.5, vec![key(Key::Enter, true)]);
        let (switched, _) = frame(&mut p, &ctx, 2.81, vec![]);
        assert!(switched && p.on);
        let (_, out) = frame(&mut p, &ctx, 3.0, vec![key(Key::Enter, false)]);
        assert!(out
            .iter()
            .all(|e| !matches!(e, Event::Key { .. } | Event::PointerButton { .. })));
    }
    #[test]
    fn ok_clicks_where_the_arrow_points_and_back_puts_it_away() {
        let ctx = Context::default();
        let mut p = Pointer {
            on: true,
            pos: pos2(500., 400.),
            last_input: 0.,
            ..Default::default()
        };
        frame(&mut p, &ctx, 0.1, vec![key(Key::Enter, true)]);
        let (_, out) = frame(&mut p, &ctx, 0.2, vec![key(Key::Enter, false)]);
        assert!(out.iter().any(|e| matches!(e, Event::PointerButton { pressed: true, pos, .. } if *pos == pos2(500., 400.))));
        let (_, out) = frame(&mut p, &ctx, 0.25, vec![]);
        assert!(out
            .iter()
            .any(|e| matches!(e, Event::PointerButton { pressed: false, .. })));
        let (switched, out) = frame(&mut p, &ctx, 0.3, vec![key(Key::Escape, true)]);
        assert!(switched && !p.on);
        // Back went to the arrow, not the page, and nothing is lit where it was (regression: the
        // button there stayed lit for good).
        assert_eq!(out, [Event::PointerGone]);
        assert_eq!(p.dropped_at, Some(pos2(500., 400.)));
    }
    /// Regression: a slow press of Play on an LG was thrown away, for nothing there has a menu.
    #[test]
    fn a_held_ok_is_an_ok_where_nothing_has_a_menu() {
        let ctx = Context::default();
        let mut p = Pointer {
            hold: Hold::Ok,
            ..Default::default()
        };
        frame(&mut p, &ctx, 0., vec![key(Key::Enter, true)]);
        assert!(frame(&mut p, &ctx, LONG + 0.1, vec![]).1.is_empty());
        let (_, out) = frame(&mut p, &ctx, 1.5, vec![key(Key::Enter, false)]);
        assert_eq!(out, [key(Key::Enter, true), key(Key::Enter, false)]);
    }
    /// The Magic Remote's OK clicks: held on a card it is the card's menu, and then no click.
    #[test]
    fn a_click_held_on_a_card_is_its_menu() {
        let ctx = Context::default();
        let mut p = Pointer {
            hold: Hold::Menu,
            ..Default::default()
        };
        let on = pos2(700., 700.);
        frame(
            &mut p,
            &ctx,
            0.,
            vec![Event::PointerMoved(on), button(on, true)],
        );
        let (_, out) = frame(&mut p, &ctx, LONG + 0.1, vec![]);
        assert_eq!(out[2..], menu());
        assert!(
            matches!(out[..2], [Event::PointerMoved(a), Event::PointerMoved(b)] if a.distance(on) > 60. && b == on)
        );
        let (_, out) = frame(&mut p, &ctx, 1.2, vec![button(on, false)]);
        assert_eq!(out, [button(on, false)]);
        // Moved along while it presses, it is no press on that card.
        frame(&mut p, &ctx, 2., vec![button(on, true)]);
        frame(
            &mut p,
            &ctx,
            2.2,
            vec![Event::PointerMoved(on + vec2(80., 0.))],
        );
        assert!(frame(&mut p, &ctx, 3., vec![]).1.is_empty());
    }
    #[test]
    fn the_keys_go_on_from_what_the_pointer_was_over() {
        let ctx = Context::default();
        let mut p = Pointer::default();
        let on = pos2(700., 700.);
        frame(&mut p, &ctx, 0., vec![Event::PointerMoved(on)]);
        assert_eq!(p.dropped_at, None);
        frame(&mut p, &ctx, 0.1, vec![key(Key::ArrowRight, true)]);
        assert_eq!(p.dropped_at.take(), Some(on));
        // Once: the next arrow is only an arrow, and a pointer that goes was not in hand.
        frame(
            &mut p,
            &ctx,
            0.2,
            vec![key(Key::ArrowRight, true), Event::PointerGone],
        );
        assert_eq!(p.dropped_at, None);
        frame(&mut p, &ctx, 0.3, vec![Event::PointerMoved(on)]);
        frame(&mut p, &ctx, 0.4, vec![Event::PointerGone]);
        assert_eq!(p.dropped_at, Some(on));
    }
    /// Regression: an OK that went down on the page and came up in the player was still held when
    /// the film was over: the arrow came up by itself.
    #[test]
    fn an_ok_the_player_took_is_forgotten() {
        let ctx = Context::default();
        let mut p = Pointer::default();
        frame(&mut p, &ctx, 1., vec![key(Key::Enter, true)]);
        p.forget(&mut vec![]);
        assert!(!frame(&mut p, &ctx, 100., vec![]).0 && !p.on);
        // A click that was under way is let go.
        p.release = true;
        let mut events = vec![];
        p.forget(&mut events);
        assert_eq!(events, [button(p.pos, false)]);
    }
    #[test]
    fn the_arrow_starts_slow_and_speeds_up_while_held() {
        assert_eq!(speed(0.1), 0.);
        assert!(speed(0.3) < 400.);
        assert!(speed(0.8) > speed(0.4));
        assert_eq!(speed(5.), FAST);
        let ctx = Context::default();
        let mut p = Pointer {
            on: true,
            pos: pos2(500., 500.),
            ..Default::default()
        };
        frame(&mut p, &ctx, 0.0, vec![key(Key::ArrowRight, true)]);
        assert_eq!(p.pos.x, 500. + NUDGE, "a tap moves a little");
        let mut t = 0.;
        while t < 1.5 {
            t += 0.016;
            frame(&mut p, &ctx, t, vec![key(Key::ArrowRight, true)]);
        }
        assert!(p.pos.x > 1200., "held, it crosses the screen: {}", p.pos.x);
        frame(&mut p, &ctx, 1.6, vec![key(Key::ArrowRight, false)]);
        let x = p.pos.x;
        frame(&mut p, &ctx, 1.7, vec![]);
        assert_eq!(p.pos.x, x, "released, it stops");
    }
    #[test]
    fn ten_quiet_seconds_put_the_arrow_away() {
        let ctx = Context::default();
        let mut p = Pointer {
            on: true,
            pos: pos2(10., 10.),
            last_input: 1.,
            ..Default::default()
        };
        assert!(!frame(&mut p, &ctx, 10.9, vec![]).0);
        assert!(frame(&mut p, &ctx, 11.0, vec![]).0);
        assert!(!p.on);
    }
}
