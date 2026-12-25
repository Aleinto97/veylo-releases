//! The small answers to a press that keeps something: sparks in the film's own colour for a like, a
//! bookmark that drops into its place, a tick that draws itself, a thumb that sinks. They start
//! once the press has already done its work, and never repeat by themselves.
use crate::{
    glass::{still, WHITE},
    icons::{self, Icon},
};
use egui::{pos2, vec2, Color32 as C, Context, Id, Painter, Pos2, Rect, Stroke, Vec2};
use std::f32::consts::{PI, TAU};

/// How a control answers when it is turned on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Reward {
    Sparks,
    Drop,
    Tick,
    Sink,
}
/// Seconds the longest of them takes.
const TAKES: f32 = 0.8;
const SPARKS: usize = 16;

#[derive(Clone, Copy)]
struct Seen {
    on: bool,
    since: f64,
}
/// Seconds since the control `id` was turned on under the viewer's eyes. None when it was on
/// already as the page opened, when it is off, and once its answer is over.
pub(crate) fn since_on(ctx: &Context, id: Id, on: bool) -> Option<f32> {
    let now = ctx.input(|i| i.time);
    let was = ctx.data(|d| d.get_temp::<Seen>(id));
    let seen = match was {
        Some(s) if s.on == on => s,
        _ => {
            let turned = was.is_some() && on;
            let since = if turned { now } else { f64::NEG_INFINITY };
            let seen = Seen { on, since };
            ctx.data_mut(|d| d.insert_temp(id, seen));
            seen
        }
    };
    let t = (now - seen.since) as f32;
    if !on || still(ctx) || t >= TAKES {
        return None;
    }
    ctx.request_repaint();
    Some(t)
}

fn out(t: f32) -> f32 {
    1. - (1. - t.clamp(0., 1.)).powi(3)
}
/// A number between 0 and 1 that is always the same for `n`.
fn chance(n: usize) -> f32 {
    let x = (n as f32 * 127.1 + 311.7).sin() * 43_758.547;
    x - x.floor()
}
/// The scale of something struck: down, past its size, and home.
fn spring(t: f32, down: f32, up: f32) -> f32 {
    if t < 0.09 {
        egui::lerp(1.0..=down, out(t / 0.09))
    } else if t < 0.24 {
        egui::lerp(down..=up, out((t - 0.09) / 0.15))
    } else {
        egui::lerp(up..=1.0, out((t - 0.24) / 0.26))
    }
}
/// `q` scaled by `by` and turned by `turn` about `c`.
fn about(q: Pos2, c: Pos2, by: Vec2, turn: f32) -> Pos2 {
    let v = (q - c) * by;
    let (s, co) = turn.sin_cos();
    c + vec2(v.x * co - v.y * s, v.x * s + v.y * co)
}

/// The control's icon in `r`, `t` seconds into its answer; `radius` is the control's own.
#[allow(clippy::too_many_arguments)]
pub(crate) fn paint(
    p: &Painter,
    r: Rect,
    radius: f32,
    icon: &'static Icon,
    ink: C,
    solid: bool,
    (reward, t): (Reward, f32),
    lamp: C,
) {
    let c = r.center();
    let unit = radius / 38.;
    match reward {
        Reward::Sparks => {
            sparks(p, c, radius, t, lamp);
            let by = Vec2::splat(spring(t, 0.7, 1.28));
            let turn = -0.24 * (PI * (t / 0.4).clamp(0., 1.)).sin();
            icons::paint_as(p, r, icon, ink, solid, 1., |q| about(q, c, by, turn));
        }
        Reward::Drop => {
            // It falls as things do, lands, gives a little and stands. In the film's colour on
            // its way, for it comes from outside the control; in the control's once it is there.
            const LANDS: f32 = 0.24;
            let fall = (t / LANDS).clamp(0., 1.);
            let high = -radius * 2.6 * (1. - fall * fall);
            let give = (PI * ((t - LANDS) / 0.24).clamp(0., 1.)).sin();
            let by = vec2(1. + 0.18 * give, 1. - 0.24 * give);
            let foot = pos2(c.x, r.bottom());
            let there = ((t - LANDS * 0.75) / 0.12).clamp(0., 1.);
            let ink = lamp.lerp_to_gamma(ink, there);
            let ink = ink.gamma_multiply((t / 0.06).clamp(0., 1.));
            icons::paint_as(p, r, icon, ink, solid, 1., |q| {
                about(q, foot, by, 0.) + vec2(0., high)
            });
        }
        Reward::Tick => {
            let drawn = out(t / 0.42);
            icons::paint_as(p, r, icon, ink, solid, drawn, |q| q);
            let wave = (t / 0.5).clamp(0., 1.);
            if t > 0.18 && wave < 1. {
                let ring = lamp.gamma_multiply(0.5 * (1. - wave));
                let far = radius * (1. + 0.4 * out((t - 0.18) / 0.32));
                p.circle_stroke(c, far, Stroke::new(2.5 * unit, ring));
            }
        }
        Reward::Sink => {
            let down = 7. * unit * (PI * (t / 0.36).clamp(0., 1.)).sin();
            icons::paint_as(p, r, icon, ink, solid, 1., |q| q + vec2(0., down));
        }
    }
}
/// Sparks around a control of `radius` at `c`, `t` seconds after it was struck.
pub(crate) fn sparks(p: &Painter, c: Pos2, radius: f32, t: f32, lamp: C) {
    let t = t - 0.08;
    if !(0. ..0.7).contains(&t) {
        return;
    }
    let unit = radius / 38.;
    let wave = out(t / 0.45);
    if wave < 1. {
        let ring = lamp.gamma_multiply(0.55 * (1. - wave));
        let wide = Stroke::new((7. * (1. - wave) + 0.5) * unit, ring);
        p.circle_stroke(c, radius * (0.9 + 1.1 * wave), wide);
    }
    for i in 0..SPARKS {
        let turn = TAU * (i as f32 + 0.6 * chance(i)) / SPARKS as f32;
        let far = radius * (2.1 + 1.9 * chance(i + 40));
        let along = egui::lerp(radius * 0.8..=far, out(t / 0.6));
        let left = 1. - (t / 0.7);
        let size = (4. + 5.5 * chance(i + 80)) * unit * left.sqrt();
        let ink = lamp.lerp_to_gamma(WHITE, 0.55 * chance(i + 120));
        // Each falls a little as it goes out.
        let at = c + vec2(turn.cos(), turn.sin()) * along + vec2(0., 60. * unit * t * t);
        p.circle_filled(at, size, ink.gamma_multiply((left * 1.6).min(1.)));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_press_under_the_eye_is_answered() {
        let ctx = Context::default();
        let (liked, other) = (Id::unique("like a"), Id::unique("like b"));
        let mut at = 0.;
        let mut look = |id: Id, on: bool, after: f64| {
            at += after;
            let input = egui::RawInput {
                time: Some(at),
                ..Default::default()
            };
            let mut t = None;
            crate::run_headless(&ctx, input, |ui| t = since_on(ui.ctx(), id, on));
            t
        };
        // Liked before: opening its page is no occasion.
        assert_eq!(look(other, true, 0.), None);
        assert_eq!(look(liked, false, 0.1), None);
        // Pressed.
        assert_eq!(look(liked, true, 0.1), Some(0.));
        let later = look(liked, true, 0.3).unwrap();
        assert!((later - 0.3).abs() < 1e-3);
        assert_eq!(look(liked, true, 2.), None);
        // Taken back, and given again.
        assert_eq!(look(liked, false, 0.1), None);
        assert_eq!(look(liked, true, 0.1), Some(0.));
        // Nothing moves when still.
        crate::glass::set_still(&ctx, true);
        assert_eq!(look(liked, true, 0.1), None);
    }
    #[test]
    fn a_struck_icon_comes_home() {
        assert_eq!(spring(0., 0.7, 1.3), 1.);
        assert!(spring(0.09, 0.7, 1.3) < 0.75 && spring(0.24, 0.7, 1.3) > 1.25);
        assert!((spring(TAKES, 0.7, 1.3) - 1.).abs() < 1e-3);
    }
}
