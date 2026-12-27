//! The television's confirmation: a card in the middle of the screen with two big buttons,
//! the safe one (Keep, Cancel) focused. Left and Right move between them, OK answers once the
//! card has been up a moment (so the press that opened it, or one right after, never
//! confirms), and Back is always the safe answer.
//!
//! Anything may ask ([`ask`]): the card shows from the next frame and the asker reads the
//! answer with [`take_answer`] under its own key.
use super::tv_home::unit;
use super::tv_kit::TvKey;
use super::*;

/// How long the card is up before OK answers.
const STEADY: f64 = 0.35;
/// The card's width, in 1080p pixels.
const WIDTH: f32 = 860.;

/// What a confirmation asks.
#[derive(Clone, Default)]
pub(in crate::app) struct Ask {
    /// Who asked: the answer comes back under it.
    pub key: String,
    pub title: String,
    pub note: String,
    /// The action's button ("Delete") and the safe one ("Keep").
    pub yes: String,
    pub no: String,
}
impl Ask {
    pub fn new(key: impl Into<String>, title: impl Into<String>, yes: impl Into<String>) -> Self {
        Self {
            key: key.into(),
            title: title.into(),
            yes: yes.into(),
            no: tr!("Cancel").into(),
            ..Default::default()
        }
    }
    pub fn note(mut self, note: impl Into<String>) -> Self {
        self.note = note.into();
        self
    }
    pub fn no(mut self, no: impl Into<String>) -> Self {
        self.no = no.into();
        self
    }
}
/// The open card.
pub(in crate::app) struct Confirm {
    pub ask: Ask,
    /// 0 the safe button, 1 the action.
    pub at: usize,
    pub since: f64,
}
impl Confirm {
    /// What the presses do: `Some(true)` confirmed, `Some(false)` declined.
    pub fn step(&mut self, keys: &[TvKey], steady: bool) -> Option<bool> {
        for k in keys {
            match k {
                TvKey::Left => self.at = 0,
                TvKey::Right => self.at = 1,
                TvKey::Ok if steady => return Some(self.at == 1),
                _ => {}
            }
        }
        None
    }
}
const ASK: &str = "tv-confirm-ask";
const ANSWER: &str = "tv-confirm-answer";
/// Ask on a television (the card shows from the next frame).
pub(in crate::app) fn ask(ctx: &Context, ask: Ask) {
    ctx.data_mut(|d| d.insert_temp(Id::unique(ASK), ask));
}
fn answer(ctx: &Context, key: &str, yes: bool) {
    ctx.data_mut(|d| d.insert_temp(Id::unique(ANSWER), (key.to_owned(), yes)));
}
/// The answer to what `key` asked, once.
pub(in crate::app) fn take_answer(ctx: &Context, key: &str) -> Option<bool> {
    let id = Id::unique(ANSWER);
    let (k, yes) = ctx.data(|d| d.get_temp::<(String, bool)>(id))?;
    (k == key).then(|| {
        ctx.data_mut(|d| d.remove::<(String, bool)>(id));
        yes
    })
}
impl App {
    /// Back on the card: the safe answer.
    pub(super) fn tv_confirm_back(&mut self, ctx: &Context) -> bool {
        match self.tv.confirm.take() {
            Some(c) => {
                answer(ctx, &c.ask.key, false);
                true
            }
            None => false,
        }
    }
    /// The card, over everything else.
    pub(super) fn tv_confirm(&mut self, ctx: &Context) {
        let now = ctx.input(|i| i.time);
        if let Some(a) = ctx.data_mut(|d| d.remove_temp::<Ask>(Id::unique(ASK))) {
            self.tv.confirm = Some(Confirm {
                ask: a,
                at: 0,
                since: now,
            });
        }
        if self.tv.confirm.is_none() {
            return;
        }
        let keys = self.tv.keys.take_fresh(ctx);
        self.tv.keys.claim();
        let Some(c) = self.tv.confirm.as_mut() else {
            return;
        };
        let steady = now - c.since >= STEADY;
        if !steady {
            ctx.request_repaint_after(Duration::from_secs_f64(STEADY - (now - c.since)));
        }
        let mut out = c.step(&keys, steady);
        let screen = ctx.content_rect();
        let u = unit(ctx);
        let ask = c.ask.clone();
        let mut at = c.at;
        egui::Area::new(Id::unique("tv-confirm"))
            .order(Order::Foreground)
            .fixed_pos(screen.min)
            .constrain(false)
            .show(ctx, |ui| {
                ui.set_clip_rect(screen);
                // The page beneath takes no pointer while the card is up.
                let _ = ui.interact(screen, Id::unique("tv-confirm-scrim"), Sense::click());
                let p = ui.painter().clone();
                p.rect_filled(screen, 0., C::from_black_alpha(190));
                let pad = 56. * u;
                let inner = WIDTH * u - pad * 2.;
                let mut job = heading(&ask.title, head(40. * u), WHITE);
                job.wrap.max_width = inner;
                let title = p.layout_job(job);
                let note = (!ask.note.is_empty())
                    .then(|| p.layout(ask.note.clone(), strong(26. * u), white(0.72), inner));
                let button_h = 84. * u;
                let h = pad
                    + title.size().y
                    + note.as_ref().map_or(0., |n| 16. * u + n.size().y)
                    + 44. * u
                    + button_h
                    + pad;
                let card = Rect::from_center_size(screen.center(), vec2(WIDTH * u, h));
                let radius = 32. * u;
                shadow(&p, card, radius, C::from_black_alpha(160), 40, 12);
                p.rect_filled(card, radius, C::from_rgba_unmultiplied(22, 23, 28, 250));
                rim(&p, card, radius, edge(), sheen(), 1.);
                let mut y = card.top() + pad;
                let x = card.left() + pad;
                let th = title.size().y;
                p.galley(pos2(x, y), title, WHITE);
                y += th;
                if let Some(n) = note {
                    y += 16. * u;
                    let nh = n.size().y;
                    p.galley(pos2(x, y), n, white(0.72));
                    y += nh;
                }
                y += 44. * u;
                let gap = 24. * u;
                let w = (inner - gap) / 2.;
                for (i, label) in [(0, &ask.no), (1, &ask.yes)] {
                    let r =
                        Rect::from_min_size(pos2(x + i as f32 * (w + gap), y), vec2(w, button_h));
                    let resp = ui.interact(r, Id::unique(("tv-confirm-button", i)), Sense::click());
                    // A pointer that moves takes the light with it, as in the drawers.
                    if resp.hovered() && ui.input(|i| i.pointer.delta() != Vec2::ZERO) {
                        at = i;
                    }
                    let on = c.at == i;
                    let fill = if on { WHITE } else { white(0.08) };
                    p.rect_filled(r, button_h / 2., fill);
                    let ink = match (on, i) {
                        (true, _) => C::BLACK,
                        (false, 1) => C::from_rgb(255, 128, 118),
                        _ => white(0.92),
                    };
                    p.text(
                        r.center(),
                        Align2::CENTER_CENTER,
                        label,
                        strong(28. * u),
                        ink,
                    );
                    if on {
                        tv_light::rest(&p, r, button_h / 2., WHITE);
                    }
                    if resp.clicked_by(PointerButton::Primary) {
                        out = Some(i == 1);
                    }
                }
                tv_light::show(&p, u, 1.);
            });
        if at != c.at {
            c.at = at;
            ctx.request_repaint();
        }
        if let Some(yes) = out {
            self.tv.confirm = None;
            answer(ctx, &ask.key, yes);
            ctx.request_repaint();
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn the_safe_answer_is_focused_and_ok_answers_only_once_steady() {
        let mut c = Confirm {
            ask: Ask::new("k", "Delete?", "Delete"),
            at: 0,
            since: 0.,
        };
        // OK at once on the focused safe button: nothing yet, then No.
        assert_eq!(c.step(&[TvKey::Ok], false), None);
        assert_eq!(c.step(&[TvKey::Ok], true), Some(false));
        // Right then OK confirms; an early OK after Right does not.
        assert_eq!(c.step(&[TvKey::Right, TvKey::Ok], false), None);
        assert_eq!(c.at, 1);
        assert_eq!(c.step(&[TvKey::Ok], true), Some(true));
        // Up, Down and the rest neither move nor answer.
        c.at = 0;
        assert_eq!(c.step(&[TvKey::Up, TvKey::Down, TvKey::Menu], true), None);
        assert_eq!(c.at, 0);
    }
}
