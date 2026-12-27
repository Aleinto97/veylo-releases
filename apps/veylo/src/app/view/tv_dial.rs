//! The dial: a page's rows as numbered channels, at the upper right of the room. Their names
//! always show with the current one lit, so it is always clear where the remote is and what Up
//! and Down lead to; the others stand out for a moment after a change, then step back a
//! little. A remote's number keys go straight to a row.
use super::tv_home::{unit, SAFE_X};
use super::*;

/// How long the names stand out after the last change, and how long they take to step back.
const STAY: f64 = 1.6;
/// On arriving at a page: a little longer, to be read.
const GREET: f64 = 2.6;
const FADE: f32 = 0.2;
/// What is left at rest of the other names, and of the shade behind them all.
const REST: f32 = 0.88;
/// The dial's middle (the lit name), the step between names, and how many show either side.
const MIDDLE: f32 = 300.;
const STEP: f32 = 58.;
const REACH: f32 = 4.;

/// The time the names stand out until.
#[derive(Default)]
pub(in crate::app) struct Dial {
    until: f64,
    page: Option<tv_home::Where>,
}
impl Dial {
    pub(super) fn show(&mut self, now: f64) {
        self.until = self.until.max(now + STAY);
    }
    /// The page on show: arriving on another one greets with its names.
    pub(super) fn arrive(&mut self, page: tv_home::Where, now: f64) {
        if self.page != Some(page) {
            self.page = Some(page);
            self.until = now + GREET;
        }
    }
}
/// The shelf a number key asks for: 1 is the first.
pub(super) fn shelf_for(key: Key) -> Option<usize> {
    [
        Key::Num1,
        Key::Num2,
        Key::Num3,
        Key::Num4,
        Key::Num5,
        Key::Num6,
        Key::Num7,
        Key::Num8,
        Key::Num9,
    ]
    .iter()
    .position(|k| *k == key)
}
/// The shelf a number key pressed this frame asks for.
pub(super) fn asked(ctx: &Context) -> Option<usize> {
    ctx.input(|i| {
        i.events.iter().rev().find_map(|e| match e {
            Event::Key {
                key, pressed: true, ..
            } => shelf_for(*key),
            _ => None,
        })
    })
}
/// How strongly a name `away` steps from the lit one shows.
fn presence(away: f32) -> f32 {
    (1. - away.abs() / (REACH + 0.6)).clamp(0., 1.)
}
impl App {
    /// Draw the dial of page `of` for `names` with `at` lit. Returns the row the pointer clicked.
    pub(super) fn tv_dial(
        &mut self,
        ui: &mut Ui,
        screen: Rect,
        of: Id,
        names: &[&str],
        at: usize,
        still: bool,
    ) -> Option<usize> {
        if names.is_empty() {
            return None;
        }
        let ctx = ui.ctx().clone();
        let u = unit(&ctx);
        let now = ctx.input(|i| i.time);
        let place = |x: f32, y: f32| pos2(screen.left() + x * u, screen.top() + y * u);
        let right = 1920. - SAFE_X;
        let pointer = self.tv_pointing(&ctx);
        let left = self.tv.channels.dial.until - now;
        let fresh = left > 0. || pointer;
        if left > 0. {
            ctx.request_repaint_after(Duration::from_secs_f64(left));
        }
        let fresh = if still {
            f32::from(u8::from(fresh))
        } else {
            ctx.animate_bool_with_time(Id::unique("tv-dial"), fresh, FADE)
        };
        let strength = egui::lerp(REST..=1., fresh);
        let lamp = self.accent;
        let p = ui.painter_at(screen);
        // The room steps back behind the names, and only there.
        let ground = Rect::from_min_max(place(1100., 0.), place(1920., 660.));
        art::sheet(&p, ground, &[0., 0.5, 1.], &[0., 0.75, 1.], None, |x, y| {
            let across = art::ramp(&[(0., 0.), (0.5, 0.66), (1., 0.86)], x);
            let down = art::ramp(&[(0., 1.), (0.72, 1.), (1., 0.)], y);
            C::from_black_alpha((across * down * strength * 255.).round() as u8)
        });
        let turned = if still {
            at as f32
        } else {
            glide(&ctx, of.with("tv-dial-at"), at as f32, 0.16)
        };
        let mut clicked = None;
        for (i, name) in names.iter().enumerate() {
            let away = i as f32 - turned;
            let alpha = presence(away);
            if alpha <= 0.01 {
                continue;
            }
            let lit = i == at;
            let y = MIDDLE + away * STEP;
            let mut p = p.clone();
            p.multiply_opacity(if lit {
                1.
            } else {
                (0.5 + 0.45 * alpha) * strength
            });
            let (font, ink) = if lit {
                (head(38. * u), WHITE)
            } else {
                (strong(26. * u), white(0.8))
            };
            let number = place(right, y);
            p.text(
                number,
                Align2::RIGHT_CENTER,
                (i + 1).to_string(),
                strong(if lit { 30. } else { 24. } * u),
                if lit { lamp } else { white(0.5) },
            );
            let g = limited(&p, name, font, ink, 520. * u, 1);
            let size = g.size();
            let text = pos2(number.x - 60. * u - size.x, number.y - size.y / 2.);
            p.galley(text, g, ink);
            if pointer {
                let row = Rect::from_min_max(
                    pos2(text.x - 16. * u, number.y - STEP * u / 2.),
                    pos2(number.x + 10. * u, number.y + STEP * u / 2.),
                );
                if ui
                    .interact(row, of.with(("tv-dial-row", i)), Sense::click())
                    .clicked()
                {
                    clicked = Some(i);
                }
            }
        }
        clicked
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn number_keys_name_the_shelves_from_one() {
        assert_eq!(shelf_for(Key::Num1), Some(0));
        assert_eq!(shelf_for(Key::Num9), Some(8));
        assert_eq!(shelf_for(Key::Num0), None);
        assert_eq!(shelf_for(Key::ArrowUp), None);
    }
    #[test]
    fn the_names_stay_inside_the_room_above_the_row() {
        const { assert!(MIDDLE - REACH * STEP > 54.) };
        const { assert!(MIDDLE + REACH * STEP < 560.) };
        assert_eq!(presence(0.), 1.);
        assert_eq!(presence(REACH + 1.), 0.);
    }
    #[test]
    fn arriving_greets_once_and_a_change_brings_the_names_out() {
        let mut d = Dial::default();
        d.arrive((Page::Home, 0), 10.);
        assert_eq!(d.until, 10. + GREET);
        d.arrive((Page::Home, 0), 20.);
        assert_eq!(d.until, 10. + GREET);
        d.show(20.);
        assert_eq!(d.until, 20. + STAY);
        d.arrive((Page::Library, 0), 30.);
        assert_eq!(d.until, 30. + GREET);
    }
}
