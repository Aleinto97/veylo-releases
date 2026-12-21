//! The dial: the television's shelves as numbered channels, down the right of the room.
//! Changing shelf (or arriving on a page) brings up their names with the current one lit, so
//! Up and Down are never blind; a moment later it settles into a column of dots that still
//! says how many there are and where you are. A remote's number keys go straight to a shelf.
use super::tv_home::{unit, SAFE_X};
use super::*;

/// How long the names stay after the last change, and how long they take to come and go.
const STAY: f64 = 1.6;
/// On arriving at a page: a little longer, to be read.
const GREET: f64 = 2.6;
const FADE: f32 = 0.2;
/// The dial's middle (the lit name), the step between names, and how many show either side.
const MIDDLE: f32 = 300.;
const STEP: f32 = 58.;
const REACH: f32 = 4.;
/// The column of dots.
const DOT_STEP: f32 = 20.;

/// When the names go: none, or the time they stay until.
#[derive(Default)]
pub(in crate::app) struct Dial {
    until: f64,
    page: Option<Page>,
}
impl Dial {
    pub(super) fn show(&mut self, now: f64) {
        self.until = self.until.max(now + STAY);
    }
    /// The page on show: arriving on another one greets with its names.
    pub(super) fn arrive(&mut self, page: Page, now: f64) {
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
/// How strongly a name `away` steps from the lit one shows.
fn presence(away: f32) -> f32 {
    (1. - away.abs() / (REACH + 0.6)).clamp(0., 1.)
}
impl App {
    /// Draw the dial for `names` with `at` lit. Returns the shelf the pointer clicked.
    pub(super) fn tv_dial(
        &mut self,
        ui: &mut Ui,
        screen: Rect,
        names: &[&str],
        at: usize,
        still: bool,
    ) -> Option<usize> {
        if names.len() < 2 {
            return None;
        }
        let ctx = ui.ctx().clone();
        let u = unit(&ctx);
        let now = ctx.input(|i| i.time);
        let place = |x: f32, y: f32| pos2(screen.left() + x * u, screen.top() + y * u);
        let right = 1920. - SAFE_X;
        let pointed = self.tv.pointer.on
            && ctx
                .input(|i| i.pointer.hover_pos())
                .is_some_and(|p| p.x > place(1400., 0.).x && p.y < place(0., 560.).y);
        let left = self.tv.channels.dial.until - now;
        let shown = left > 0. || pointed;
        if left > 0. {
            ctx.request_repaint_after(Duration::from_secs_f64(left));
        }
        let names_in = if still {
            f32::from(u8::from(shown))
        } else {
            ctx.animate_bool_with_time(Id::unique("tv-dial"), shown, FADE)
        };
        let lamp = self.accent;
        let p = ui.painter_at(screen);
        // At rest: a dot a shelf, the current one a short bar in the picture's colour.
        if names_in < 0.99 {
            let mut p = p.clone();
            p.multiply_opacity(1. - names_in);
            let top = MIDDLE - (names.len() - 1) as f32 * DOT_STEP / 2.;
            for i in 0..names.len() {
                let c = place(right - 6., top + i as f32 * DOT_STEP);
                let size = if i == at { vec2(8., 26.) } else { vec2(8., 8.) } * u;
                let r = Rect::from_center_size(c, size);
                p.rect_filled(r.expand(2. * u), 6. * u, C::from_black_alpha(90));
                let ink = if i == at { WHITE } else { white(0.45) };
                p.rect_filled(r, 4. * u, ink);
            }
        }
        if names_in < 0.01 {
            return None;
        }
        let mut p = p;
        p.multiply_opacity(names_in);
        // The room steps back behind the names, and only there.
        let ground = Rect::from_min_max(place(1100., 0.), place(1920., 620.));
        art::sheet(&p, ground, &[0., 0.5, 1.], &[0., 0.75, 1.], None, |x, y| {
            let across = art::ramp(&[(0., 0.), (0.5, 0.62), (1., 0.86)], x);
            let down = art::ramp(&[(0., 1.), (0.75, 1.), (1., 0.)], y);
            C::from_black_alpha((across * down * 255.).round() as u8)
        });
        let turned = if still {
            at as f32
        } else {
            glide(&ctx, Id::unique("tv-dial-at"), at as f32, 0.16)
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
            p.multiply_opacity(if lit { 1. } else { 0.25 + 0.6 * alpha });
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
            if pointed {
                let row = Rect::from_min_max(
                    pos2(text.x - 16. * u, number.y - STEP * u / 2.),
                    pos2(number.x + 10. * u, number.y + STEP * u / 2.),
                );
                if ui
                    .interact(row, Id::unique(("tv-dial-row", i)), Sense::click())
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
    fn arriving_greets_once_and_a_change_keeps_the_names_up() {
        let mut d = Dial::default();
        d.arrive(Page::Home, 10.);
        assert_eq!(d.until, 10. + GREET);
        d.arrive(Page::Home, 20.);
        assert_eq!(d.until, 10. + GREET);
        d.show(20.);
        assert_eq!(d.until, 20. + STAY);
        d.arrive(Page::Library, 30.);
        assert_eq!(d.until, 30. + GREET);
    }
}
