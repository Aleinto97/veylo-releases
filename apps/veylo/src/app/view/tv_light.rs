//! The focus of a television's page as one light: it glides from control to control and takes the
//! shape of each, instead of going out on one and coming on on the next. Along a row it stays
//! where it is and the cards run under it.
use super::motion::swift;
use super::*;
use egui::layers::ShapeIdx;

/// Seconds it takes from one control to the next, and to come on or go out.
const GLIDE: f64 = 0.26;
const FADE: f32 = 0.12;

/// What the light rests on.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Spot {
    rect: Rect,
    radius: f32,
    /// The colour of its glow: the picture's under it.
    glow: C,
}
impl Default for Spot {
    fn default() -> Self {
        Self {
            rect: Rect::ZERO,
            radius: 0.,
            glow: C::WHITE,
        }
    }
}
#[derive(Clone, Copy, Default)]
struct Light {
    /// The control with the focus, as this frame's page said.
    wanted: Option<Spot>,
    /// Where the glow goes: under the page's controls.
    ground: Option<usize>,
    from: Spot,
    to: Spot,
    since: f64,
    lit: f32,
    clock: f64,
}
/// Where the light is `t` (0..1) of the way from `a` to `b`: the edge it moves towards leads and
/// the other follows, so it stretches on the way and closes on its place.
fn on_the_way(a: &Spot, b: &Spot, t: f32) -> Spot {
    let (lead, follow) = (swift(t), ease_out(t));
    let side = |from: (f32, f32), to: (f32, f32)| {
        let ahead = to.0 + to.1 > from.0 + from.1;
        let (low, high) = if ahead {
            (follow, lead)
        } else {
            (lead, follow)
        };
        (
            egui::lerp(from.0..=to.0, low),
            egui::lerp(from.1..=to.1, high),
        )
    };
    let x = side(
        (a.rect.left(), a.rect.right()),
        (b.rect.left(), b.rect.right()),
    );
    let y = side(
        (a.rect.top(), a.rect.bottom()),
        (b.rect.top(), b.rect.bottom()),
    );
    Spot {
        rect: Rect::from_min_max(pos2(x.0, y.0), pos2(x.1, y.1)),
        radius: egui::lerp(a.radius..=b.radius, lead),
        glow: a.glow.lerp_to_gamma(b.glow, lead),
    }
}
fn key(p: &Painter) -> Id {
    Id::unique(("tv-light", p.layer_id()))
}
fn edit(p: &Painter, f: impl FnOnce(&mut Light)) {
    p.ctx()
        .data_mut(|d| f(d.get_temp_mut_or_default::<Light>(key(p))));
}
/// The glow goes here: over the room, under everything painted from here on.
pub(in crate::app) fn ground(p: &Painter) {
    let at = p.add(Shape::Noop).0;
    edit(p, |l| l.ground = Some(at));
}
/// The control with the focus says where it stands once it is at rest.
pub(in crate::app) fn rest(p: &Painter, rect: Rect, radius: f32, glow: C) {
    edit(p, |l| l.wanted = Some(Spot { rect, radius, glow }));
}
/// Paint the light over the page; `strength` is how far the page itself has arrived.
pub(in crate::app) fn show(p: &Painter, u: f32, strength: f32) {
    let ctx = p.ctx();
    let now = ctx.input(|i| i.time);
    let calm = still(ctx);
    let mut l = ctx.data(|d| d.get_temp::<Light>(key(p)).unwrap_or_default());
    let dt = (now - l.clock).clamp(0., 0.05) as f32;
    l.clock = now;
    let here = |l: &Light| on_the_way(&l.from, &l.to, ((now - l.since) / GLIDE) as f32);
    let wanted = l.wanted.take();
    if let Some(want) = wanted {
        let moved = (want.rect.min - l.to.rect.min).length() > 0.5
            || (want.rect.max - l.to.rect.max).length() > 0.5;
        if moved {
            // Out, it comes on where it is wanted; lit, it goes there.
            l.from = if l.lit < 0.05 || calm { want } else { here(&l) };
            l.since = now;
        } else if want.glow != l.to.glow {
            let at = here(&l);
            if now - l.since >= GLIDE {
                l.from = at;
                l.since = now;
            }
        }
        l.to = want;
    }
    let step = if calm { 1. } else { dt / FADE };
    l.lit = if wanted.is_some() {
        (l.lit + step).min(1.)
    } else {
        (l.lit - step).max(0.)
    };
    let moving = now - l.since < GLIDE && !calm;
    let fading = l.lit > 0. && l.lit < 1.;
    if moving || fading {
        ctx.request_repaint();
    }
    let spot = if calm { l.to } else { here(&l) };
    let a = l.lit * strength;
    let ground = l.ground.take();
    ctx.data_mut(|d| d.insert_temp(key(p), l));
    if a <= 0.01 || !spot.rect.is_positive() {
        return;
    }
    if let Some(at) = ground {
        // A halo, not a filled one: nothing shows through it on the way from control to control.
        // A pale one shines more than a coloured one: it is held back.
        let [r, g, b, _] = spot.glow.to_array().map(f32::from);
        let (most, least) = (r.max(g).max(b), r.min(g).min(b));
        let vivid = (most - least) / most.max(1.);
        let strength = egui::lerp(0.22..=0.62, vivid.min(1.)) * a;
        let halo = Stroke::new(12. * u, spot.glow.gamma_multiply(strength));
        let out = 4. * u;
        p.set(
            ShapeIdx(at),
            egui::epaint::RectShape::stroke(
                spot.rect.expand(out),
                spot.radius + out,
                halo,
                StrokeKind::Middle,
            )
            .with_blur_width(30. * u),
        );
    }
    tv_home::tv_ring(p, spot.rect, spot.radius, u, a);
}
/// Another page: it comes on there anew.
pub(in crate::app) fn forget(p: &Painter) {
    edit(p, |l| *l = Light::default());
}

#[cfg(test)]
mod tests {
    use super::*;
    fn spot(x: f32, w: f32) -> Spot {
        Spot {
            rect: Rect::from_min_size(pos2(x, 100.), vec2(w, 60.)),
            radius: 30.,
            glow: C::WHITE,
        }
    }
    #[test]
    fn the_light_stretches_on_its_way_and_lands_on_the_control() {
        let (a, b) = (spot(0., 100.), spot(500., 80.));
        let half = on_the_way(&a, &b, 0.25).rect;
        assert!(half.width() > 130., "the leading edge is ahead: {half:?}");
        assert!(half.left() > 0. && half.right() < 580.);
        assert_eq!(on_the_way(&a, &b, 0.).rect, a.rect);
        assert_eq!(on_the_way(&a, &b, 1.).rect, b.rect);
        // Back the other way, the left edge leads.
        let back = on_the_way(&b, &a, 0.25).rect;
        assert!(back.width() > 130. && back.left() < 200., "{back:?}");
    }
}
