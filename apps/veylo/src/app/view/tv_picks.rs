//! Picks on a television: Channels with Picks' own shelves, and Rate, where the titles come
//! one at a time to be liked or passed over. Rate opens only from its own pill beside Play
//! (never where the remote starts), and Left or Right vote only as a fresh press made once the
//! card has been on screen a moment: a stray, early or held press never casts a vote, and
//! Up takes the last one back.
use super::tv_home::{fact_line, unit, Shelf, HEADLINE, LEFT, SAFE_X};
use super::tv_kit::TvKey;
use super::*;

/// How long a card is on screen before Left or Right count.
const STEADY: f64 = 0.45;
/// How long a rated card takes to leave.
const LEAVE: f64 = 0.28;
/// The card, in 1080p pixels.
const CARD: Vec2 = vec2(360., 540.);
const CARD_TOP: f32 = 214.;
/// The two votes' orbs.
const VOTE: f32 = 132.;
/// The most titles one Rate holds.
const MOST: usize = 60;

/// Rate's state while it is open.
pub(in crate::app) struct Rate {
    films: Vec<Film>,
    at: usize,
    /// When the card on show arrived.
    since: f64,
    /// What was done, in order: the card and 1 liked, -1 not for me, 0 skipped.
    done: Vec<(usize, i8)>,
    /// The card leaving: which, which way (-1 left, 1 right, 0 down), since when.
    leaving: Option<(usize, i8, f64)>,
}
/// What a press asks of Rate.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(in crate::app) enum RateOut {
    /// 1 like, -1 not for me.
    Vote(i8),
    Skip,
    Undo,
    Open,
}
/// What `key` does; `steady` once the card has been on screen long enough to vote on, `end`
/// past the last card.
pub(in crate::app) fn read(key: TvKey, steady: bool, end: bool) -> Option<RateOut> {
    Some(match key {
        TvKey::Up => RateOut::Undo,
        _ if end => return None,
        TvKey::Left if steady => RateOut::Vote(-1),
        TvKey::Right if steady => RateOut::Vote(1),
        TvKey::Down => RateOut::Skip,
        TvKey::Ok => RateOut::Open,
        _ => return None,
    })
}
/// Whether the film is among the well-known titles at the top of the catalogs.
fn popular(app: &App) -> HashSet<String> {
    app.rows
        .values()
        .flat_map(|(_, r)| r.iter().take(10))
        .map(|m| m.key())
        .collect()
}
impl App {
    /// Picks' shelves: the best first, the shortlist, then the pool seen from a few sides.
    pub(super) fn picks_shelves(&self, pool: &[Film]) -> Vec<Shelf> {
        let mut out: Vec<(String, Vec<Film>, usize)> = Vec::new();
        out.push((
            word!("Top picks").into(),
            pool.iter().take(30).cloned().collect(),
            1,
        ));
        out.push((
            word!("Your shortlist").into(),
            self.duel.shortlist.clone(),
            1,
        ));
        for liked in self.library.iter().filter(|f| f.liked > 0).take(3) {
            let mut near: Vec<(usize, Film)> = pool
                .iter()
                .filter(|m| !same(m, liked))
                .map(|m| {
                    let shared = m.genres.iter().filter(|g| liked.genres.contains(g)).count();
                    (shared, m.clone())
                })
                .filter(|(n, _)| *n > 0)
                .collect();
            // Stable: the pool's own order among titles as near as each other.
            near.sort_by_key(|(n, _)| std::cmp::Reverse(*n));
            out.push((
                tr!("Because you liked {}", liked.name),
                near.into_iter().map(|(_, m)| m).take(20).collect(),
                4,
            ));
        }
        let take = |f: &dyn Fn(&Film) -> bool| -> Vec<Film> {
            pool.iter().filter(|m| f(m)).take(30).cloned().collect()
        };
        out.push((
            word!("Under 2 hours").into(),
            take(&|m| discovery::short(m)),
            4,
        ));
        out.push((
            word!("Before 2000").into(),
            take(&|m| m.first_year().is_some_and(|y| y < 2000)),
            4,
        ));
        let known = popular(self);
        out.push((
            word!("Off the beaten path").into(),
            take(&|m| !known.contains(&m.key())),
            4,
        ));
        let mut names = HashSet::new();
        out.into_iter()
            .filter(|(name, films, least)| films.len() >= *least && names.insert(name.clone()))
            .map(|(name, films, _)| Shelf {
                name,
                films,
                wide: false,
            })
            .collect()
    }
    /// Open Rate on the picks not yet liked or passed over.
    pub(super) fn tv_rate_open(&mut self, ctx: &Context) {
        let pool = self
            .programme
            .as_ref()
            .map(|p| p.pool.clone())
            .unwrap_or_default();
        let films: Vec<Film> = pool
            .into_iter()
            .filter(|m| self.known(m).liked == 0)
            .take(MOST)
            .collect();
        self.tv.rate = Some(Rate {
            films,
            at: 0,
            since: ctx.input(|i| i.time),
            done: Vec::new(),
            leaving: None,
        });
    }
    /// Do what a press asked of Rate.
    fn rate_apply(&mut self, out: RateOut, now: f64) {
        let Some(rate) = self.tv.rate.as_ref() else {
            return;
        };
        let at = rate.at;
        let film = rate.films.get(at).cloned();
        match out {
            RateOut::Vote(v) => {
                let Some(m) = film else { return };
                let liked = self.known(&m).liked;
                if liked != i64::from(v) {
                    self.change(&m, if v > 0 { Change::Like } else { Change::Dislike });
                }
                self.rate_step(at, v, now);
            }
            RateOut::Skip => {
                if film.is_some() {
                    self.rate_step(at, 0, now);
                }
            }
            RateOut::Open => {
                if let Some(m) = film {
                    self.open(m);
                }
            }
            RateOut::Undo => {
                let Some(&(i, v)) = rate.done.last() else {
                    return;
                };
                let m = rate.films[i].clone();
                if v != 0 {
                    // A vote still on its way is taken back once it lands (press again).
                    if self.pending.contains(&m.key()) {
                        return;
                    }
                    if self.known(&m).liked == i64::from(v) {
                        // `change` turns the same vote off again.
                        self.change(&m, if v > 0 { Change::Like } else { Change::Dislike });
                    }
                }
                if let Some(rate) = self.tv.rate.as_mut() {
                    rate.done.pop();
                    rate.at = i;
                    rate.since = now;
                    rate.leaving = None;
                }
            }
        }
    }
    fn rate_step(&mut self, at: usize, v: i8, now: f64) {
        if let Some(rate) = self.tv.rate.as_mut() {
            rate.done.push((at, v));
            rate.leaving = Some((at, v, now));
            rate.at = at + 1;
            rate.since = now;
        }
    }
    /// Draw Rate. `keys` is false while something over it has the remote.
    pub(super) fn tv_rate(&mut self, ui: &mut Ui, screen: Rect, keys: bool) {
        let ctx = ui.ctx().clone();
        let u = unit(&ctx);
        let now = ctx.input(|i| i.time);
        let still = self.reduce_motion || self.software_ui;
        // Rate reads the remote itself; no widget holds the focus (so Left never opens the
        // spine from here).
        if keys {
            self.tv.keys.claim();
            if let Some(f) = ctx.memory(|m| m.focused()) {
                ctx.memory_mut(|m| m.surrender_focus(f));
            }
        }
        let presses = if keys {
            self.tv.keys.take_fresh(&ctx)
        } else {
            Vec::new()
        };
        let (steady, end) = match &self.tv.rate {
            Some(r) => (now - r.since >= STEADY, r.at >= r.films.len()),
            None => return,
        };
        if !steady {
            let since = self.tv.rate.as_ref().map_or(now, |r| r.since);
            ctx.request_repaint_after(Duration::from_secs_f64(STEADY - (now - since)));
        }
        // One thing a frame: two presses in one frame never make two votes.
        if let Some(out) = presses.into_iter().find_map(|k| read(k, steady, end)) {
            self.rate_apply(out, now);
        }
        let Some(rate) = self.tv.rate.as_ref() else {
            return;
        };
        let films = rate.films.clone();
        let (at, since, leaving, rated) = (
            rate.at,
            rate.since,
            rate.leaving,
            rate.done.iter().filter(|(_, v)| *v != 0).count(),
        );
        let p = ui.painter_at(screen);
        let at_px = |x: f32, y: f32| pos2(screen.left() + x * u, screen.top() + y * u);
        let lamp = self.accent;
        // The room: the card's picture, quieter than on the shelves.
        let shown = films.get(at).or(films.last()).cloned();
        if let Some(m) = &shown {
            self.tv_room(&ctx, &p, screen, m, now, still, &HEADLINE);
        }
        p.rect_filled(screen, 0, C::from_black_alpha(110));
        // The heading.
        p.text(
            at_px(LEFT, 112.),
            Align2::LEFT_CENTER,
            tr!("Rate titles"),
            head(44. * u),
            WHITE,
        );
        p.text(
            at_px(LEFT, 160.),
            Align2::LEFT_CENTER,
            tr!("Each one sharpens your picks."),
            strong(24. * u),
            white(0.72),
        );
        if !films.is_empty() {
            let count = if rated == 0 {
                tr!("{} to rate", films.len())
            } else {
                tr!("{rated} rated")
            };
            p.text(
                at_px(1920. - SAFE_X, 112.),
                Align2::RIGHT_CENTER,
                count,
                strong(24. * u),
                white(0.72),
            );
        }
        let centre = 960.;
        let card =
            |dx: f32| Rect::from_min_size(at_px(centre - CARD.x / 2. + dx, CARD_TOP), CARD * u);
        // The card leaving, off the way it was sent.
        let gone = leaving.filter(|(_, _, t0)| !still && now - t0 < LEAVE);
        if let Some((i, dir, t0)) = gone {
            ctx.request_repaint();
            let e = ease_out(((now - t0) / LEAVE) as f32);
            if let Some(m) = films.get(i) {
                let r = if dir == 0 {
                    card(0.).translate(vec2(0., 160. * u * e))
                } else {
                    card(dir as f32 * 620. * e)
                };
                let mut q = p.clone();
                q.multiply_opacity(1. - e);
                self.tv_card(&ctx, &q, r, m, false, 0., lamp, u);
            }
        }
        if end {
            let y = CARD_TOP + CARD.y / 2.;
            let (title, line) = if films.is_empty() {
                (
                    tr!("Nothing to rate right now"),
                    tr!("New picks arrive as your catalogs load."),
                )
            } else {
                (
                    tr!("That\u{2019}s all for now"),
                    tr!("Your picks have been updated."),
                )
            };
            p.text(
                at_px(centre, y - 30.),
                Align2::CENTER_CENTER,
                title,
                head(44. * u),
                WHITE,
            );
            p.text(
                at_px(centre, y + 30.),
                Align2::CENTER_CENTER,
                line,
                strong(26. * u),
                white(0.72),
            );
        } else if let Some(m) = films.get(at) {
            // The card on show, arriving.
            let e = if still {
                1.
            } else {
                ease_out(((now - since) / 0.2).min(1.) as f32)
            };
            if e < 1. {
                ctx.request_repaint();
            }
            let r = card(0.);
            let mut q = p.clone();
            q.multiply_opacity(e);
            self.tv_card(&ctx, &q, r, m, false, 1., lamp, u);
            let open = ui.interact(r, Id::unique("tv-rate-card"), Sense::click());
            if open.clicked_by(PointerButton::Primary) {
                self.rate_apply(RateOut::Open, now);
            }
            // The name and facts under it.
            let name = limited(&p, &m.title(), head(36. * u), WHITE, 900. * u, 1);
            let ny = at_px(0., CARD_TOP + CARD.y + 48.).y;
            p.galley(
                pos2(at_px(centre, 0.).x - name.size().x / 2., ny),
                name,
                WHITE,
            );
            let (rating, rest) = fact_line(m, None);
            let mut facts: Vec<String> = rating
                .map(|r| format!("\u{2605} {r}"))
                .into_iter()
                .collect();
            facts.extend(rest);
            p.text(
                at_px(centre, CARD_TOP + CARD.y + 118.),
                Align2::CENTER_CENTER,
                facts.join("  \u{b7}  "),
                strong(24. * u),
                white(0.72),
            );
            // The votes either side.
            let flash = |dir: i8| {
                leaving
                    .filter(|(_, d, t0)| *d == dir && now - t0 < LEAVE + 0.1)
                    .map_or(0., |(_, _, t0)| 1. - ((now - t0) / (LEAVE + 0.1)) as f32)
            };
            let ready = if steady { 1. } else { 0.5 };
            let side = CARD.x / 2. + 130. + VOTE / 2.;
            let y = CARD_TOP + CARD.y / 2.;
            for (dir, icon, label) in [
                (-1_i8, &icons::THUMB_DOWN, tr!("Not for me")),
                (1, &icons::THUMB_UP, tr!("Like")),
            ] {
                let c = at_px(centre + dir as f32 * side, y);
                let hit = Rect::from_center_size(c, Vec2::splat(VOTE * u));
                let resp = ui.interact(hit, Id::unique(("tv-rate-vote", dir)), Sense::click());
                let lit = flash(dir).max(if resp.hovered() { 0.25 } else { 0. });
                vote_orb(&p, c, icon, label, dir, lit, ready, u);
                if steady && resp.clicked_by(PointerButton::Primary) {
                    self.rate_apply(RateOut::Vote(dir), now);
                }
            }
        }
        // What the keys do, along the foot.
        let hints: &[(&str, &str)] = if end {
            &[(UP, tr!("Undo")), (tr!("Back"), tr!("Done"))]
        } else {
            &[
                ("OK", tr!("Details")),
                (DOWN, tr!("Skip")),
                (UP, tr!("Undo")),
                (tr!("Back"), tr!("Done")),
            ]
        };
        key_hints(&p, at_px(centre, 1000.), hints, u);
    }
}
/// A vote's orb: glass, the arrow that casts it on the outside, its name under it. `lit`
/// lights it (pearl) as it casts; `ready` dims it before the card is steady.
#[allow(clippy::too_many_arguments)]
fn vote_orb(
    p: &Painter,
    c: Pos2,
    icon: &'static icons::Icon,
    label: &str,
    dir: i8,
    lit: f32,
    ready: f32,
    u: f32,
) {
    let d = VOTE * u;
    let r = Rect::from_center_size(c, Vec2::splat(d));
    let mut p = p.clone();
    p.multiply_opacity(ready);
    shadow(&p, r, d / 2., C::from_black_alpha(120), 18, 4);
    p.circle_filled(c, d / 2., glass(C::BLACK, 0.55).lerp_to_gamma(WHITE, lit));
    rim(&p, r, d / 2., edge(), sheen(), 1. - lit);
    let ink = white(0.92).lerp_to_gamma(C::BLACK, lit);
    icons::paint(
        &p,
        Rect::from_center_size(c, Vec2::splat(52. * u)),
        icon,
        ink,
        lit > 0.5,
    );
    // The arrow that casts it, on the outside.
    let a = c + vec2(dir as f32 * (d / 2. + 34. * u), 0.);
    let turn = if dir < 0 { std::f32::consts::PI } else { 0. };
    tv_kit::chevron(&p, a, turn, white(0.8), u * 1.4);
    p.text(
        c + vec2(0., d / 2. + 30. * u),
        Align2::CENTER_CENTER,
        label,
        strong(24. * u),
        white(0.9),
    );
}
/// The arrow keys' caps in [`key_hints`] (the fonts have no arrow glyphs).
const UP: &str = "\u{1}up";
const DOWN: &str = "\u{1}down";
/// Key caps and what they do, in a row centred on `c`.
fn key_hints(p: &Painter, c: Pos2, hints: &[(&str, &str)], u: f32) {
    let font = strong(22. * u);
    let parts: Vec<_> = hints
        .iter()
        .map(|(k, what)| {
            let arrow = *k == UP || *k == DOWN;
            let kg = p.layout_no_wrap(
                if arrow {
                    String::new()
                } else {
                    (*k).to_owned()
                },
                font.clone(),
                C::BLACK,
            );
            let wg = p.layout_no_wrap((*what).to_owned(), font.clone(), white(0.8));
            (kg, wg, *k)
        })
        .collect();
    let cap = |kg: &std::sync::Arc<egui::Galley>| (kg.size().x + 20. * u).max(40. * u);
    let gap = 40. * u;
    let total: f32 = parts
        .iter()
        .map(|(kg, wg, _)| cap(kg) + 10. * u + wg.size().x)
        .sum::<f32>()
        + gap * (parts.len().saturating_sub(1)) as f32;
    let mut x = c.x - total / 2.;
    for (kg, wg, k) in parts {
        let w = cap(&kg);
        let r = Rect::from_min_size(pos2(x, c.y - 18. * u), vec2(w, 36. * u));
        p.rect_filled(r, 8. * u, white(0.88));
        if k == UP || k == DOWN {
            let turn = if k == UP { -1. } else { 1. } * std::f32::consts::FRAC_PI_2;
            tv_kit::chevron(p, r.center(), turn, C::BLACK, u * 0.9);
        } else {
            p.galley(r.center() - kg.size() / 2., kg, C::BLACK);
        }
        x = r.right() + 10. * u;
        p.galley(pos2(x, c.y - wg.size().y / 2.), wg.clone(), white(0.8));
        x += wg.size().x + gap;
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn a_vote_needs_a_steady_card_and_never_comes_from_ok_or_down() {
        // Before the card has been on screen a moment, Left and Right do nothing.
        assert_eq!(read(TvKey::Left, false, false), None);
        assert_eq!(read(TvKey::Right, false, false), None);
        assert_eq!(read(TvKey::Left, true, false), Some(RateOut::Vote(-1)));
        assert_eq!(read(TvKey::Right, true, false), Some(RateOut::Vote(1)));
        // OK opens the title, Down skips: neither votes.
        assert_eq!(read(TvKey::Ok, true, false), Some(RateOut::Open));
        assert_eq!(read(TvKey::Down, true, false), Some(RateOut::Skip));
        for k in [TvKey::Play, TvKey::Menu, TvKey::PrevPage, TvKey::NextPage] {
            assert_eq!(read(k, true, false), None);
        }
        // Past the last card only Undo is left.
        assert_eq!(read(TvKey::Right, true, true), None);
        assert_eq!(read(TvKey::Up, true, true), Some(RateOut::Undo));
    }
}
