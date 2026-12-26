//! Numbers that roll to what they become, digit by digit, instead of blinking: a time being
//! chosen, a season. Digits stand in cells of one width, so nothing beside them moves.
use crate::glass::still;
use egui::{pos2, vec2, Align2, Color32 as C, Context, FontId, Id, Painter, Rect, Vec2};

/// Seconds a digit takes, and how much later the one before it starts.
const TAKES: f32 = 0.26;
const LATER: f32 = 0.03;

#[derive(Clone, Default)]
struct Rolled {
    now: String,
    before: String,
    since: f64,
}
/// What the number `id` said before and how long ago it changed, once told what it says now.
fn turn(ctx: &Context, id: Id, text: &str) -> (String, f32) {
    let now = ctx.input(|i| i.time);
    ctx.data_mut(|d| {
        let r = d.get_temp_mut_or_default::<Rolled>(id);
        if r.now != text {
            r.before = std::mem::replace(&mut r.now, text.to_owned());
            r.since = now;
        }
        (r.before.clone(), (now - r.since) as f32)
    })
}
/// The same shape: only digits changed, in their places ("1:02:59" to "1:03:09").
fn same_shape(a: &str, b: &str) -> bool {
    a.len() == b.len()
        && a.bytes()
            .zip(b.bytes())
            .all(|(x, y)| x == y || (x.is_ascii_digit() && y.is_ascii_digit()))
}
/// The words and the digits of a text, in its order: each digit alone, the rest together.
fn parts(text: &str) -> Vec<&str> {
    let mut out = vec![];
    let mut from = 0;
    for (i, c) in text.char_indices() {
        if c.is_ascii_digit() {
            if from < i {
                out.push(&text[from..i]);
            }
            out.push(&text[i..i + 1]);
            from = i + 1;
        }
    }
    if from < text.len() {
        out.push(&text[from..]);
    }
    out
}

/// Paints `text` anchored at `at` and returns its size. When it is another number than the last
/// time `id` was painted, the digits that differ roll: up to a larger one, down to a smaller.
pub(crate) fn paint(
    p: &Painter,
    id: Id,
    at: egui::Pos2,
    anchor: Align2,
    text: &str,
    font: &FontId,
    ink: C,
) -> Vec2 {
    let ctx = p.ctx();
    let lay = |s: &str| p.layout_no_wrap(s.to_owned(), font.clone(), ink);
    // The display face is set tight, its digits too.
    let display = font.family == egui::FontFamily::Name("Display".into());
    let cell = lay("0").size() * vec2(if display { 0.92 } else { 1. }, 1.);
    let is_digit = |s: &str| s.len() == 1 && s.as_bytes()[0].is_ascii_digit();
    let pieces: Vec<_> = parts(text)
        .into_iter()
        .map(|s| {
            let g = lay(s);
            let wide = if is_digit(s) { cell.x } else { g.size().x };
            (s, g, wide)
        })
        .collect();
    let size = vec2(pieces.iter().map(|x| x.2).sum(), cell.y);
    let r = anchor.anchor_size(at, size);
    let (before, t) = turn(ctx, id, text);
    let digits = pieces.iter().filter(|x| is_digit(x.0)).count();
    let last = TAKES + LATER * digits as f32;
    let rolls = t < last && !still(ctx) && same_shape(&before, text);
    if rolls {
        ctx.request_repaint();
    }
    let up = if before.as_str() < text { 1. } else { -1. };
    let old = parts(&before);
    let (mut x, mut nth) = (r.left(), 0);
    for (i, (s, g, wide)) in pieces.into_iter().enumerate() {
        let middle = |g: &egui::Galley| x + (wide - g.size().x) / 2.;
        if is_digit(s) {
            nth += 1;
        }
        let was = old.get(i).copied().filter(|o| rolls && *o != s);
        match was {
            Some(was) => {
                // The last digit leads, as on a counter.
                let begun = t - LATER * (digits - nth) as f32;
                let e = 1. - (1. - (begun / TAKES).clamp(0., 1.)).powi(3);
                let window = Rect::from_min_size(pos2(x, r.top()), vec2(wide, size.y));
                let q = p.with_clip_rect(window.intersect(p.clip_rect()));
                let out = lay(was);
                let y = r.top() - up * size.y * e;
                let faint = ink.gamma_multiply(1. - e);
                q.galley_with_override_text_color(pos2(middle(&out), y), out.clone(), faint);
                let y = r.top() + up * size.y * (1. - e);
                q.galley_with_override_text_color(pos2(middle(&g), y), g, ink.gamma_multiply(e));
            }
            None => {
                p.galley(pos2(middle(&g), r.top()), g, ink);
            }
        }
        x += wide;
    }
    size
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_number_is_words_and_single_digits() {
        assert_eq!(parts("1:02"), ["1", ":", "0", "2"]);
        assert_eq!(parts("Stagione 12"), ["Stagione ", "1", "2"]);
        assert_eq!(parts("Speciali"), ["Speciali"]);
        assert!(parts("").is_empty());
    }
    #[test]
    fn only_a_number_that_keeps_its_shape_rolls() {
        assert!(same_shape("1:02:59", "1:03:09") && same_shape("Season 3", "Season 4"));
        assert!(!same_shape("59:59", "1:00:00") && !same_shape("Specials", "Season 1"));
        assert!(!same_shape("", "7"));
    }
    #[test]
    fn it_rolls_and_then_rests() {
        let ctx = Context::default();
        let id = Id::unique("n");
        let mut width = vec![];
        let mut shapes = |at: f64, text: &str| {
            let input = egui::RawInput {
                time: Some(at),
                ..Default::default()
            };
            let mut n = 0;
            crate::run_headless(&ctx, input, |ui| {
                let p = ui.painter();
                let font = FontId::proportional(20.);
                let size = paint(p, id, pos2(9., 9.), Align2::LEFT_TOP, text, &font, C::WHITE);
                width.push(size.x);
                n = 0;
                p.for_each_shape(|_| n += 1);
            });
            n
        };
        let rest = shapes(0., "0:59");
        assert_eq!(shapes(1., "0:59"), rest);
        // Two digits change: each shows the one it was as well.
        assert_eq!(shapes(2., "0:41"), rest + 2);
        assert_eq!(shapes(3., "0:41"), rest);
        assert!(
            width.iter().all(|w| *w == width[0]),
            "nothing beside it moves"
        );
    }
}
