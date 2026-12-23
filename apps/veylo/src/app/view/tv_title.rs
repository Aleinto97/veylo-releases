//! The television's title page, for a film or a series. Like Channels it never scrolls: the
//! title's picture fills the screen, its logo, facts, synopsis and actions sit at the upper
//! left, and one channel at a time runs along the bottom (Episodes, Trailers, Cast, More
//! like this), switched in place with Up/Down or CH+/CH-. Sources open from their orb.
//!
//! Play has the remote when the page opens. Like and Not for me sit at the end of the action
//! row, so they are reached only by walking to them.
use super::details::{episode_progress_fraction, lead_trailer};
use super::tv_home::{tv_pill, tv_pill_width, unit, LEFT};
use super::tv_kit::{episode_card, orb, season_chip, TvKey, ORB};
use super::*;
use std::collections::HashMap;

/// Where the remote is on a title page.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(in crate::app) enum Spot {
    #[default]
    Actions,
    /// The Episodes channel's season selector.
    Season,
    Cards,
}
/// The channels a title page can have, in their order.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(in crate::app) enum Chan {
    Episodes,
    Trailers,
    Cast,
    Similar,
}
impl Chan {
    fn name(self) -> &'static str {
        match self {
            Chan::Episodes => "Episodes",
            Chan::Trailers => "Trailers",
            Chan::Cast => "Cast",
            Chan::Similar => "More like this",
        }
    }
}
/// The actions, in the row's order.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Act {
    Play,
    Save,
    Trailer,
    Watched,
    Download,
    Sources,
    Like,
    Dislike,
}
/// The remote's place on the open title page; a new title starts on Play.
#[derive(Default)]
pub(in crate::app) struct TitleNav {
    key: String,
    pub spot: Spot,
    act: usize,
    chan: usize,
    cards: HashMap<Chan, usize>,
    /// The season on show, once chosen (else the one with the next episode).
    season: Option<i64>,
    /// The episode the page opened on was placed.
    placed: bool,
    /// When the page opened: an OK or Play this soon after is the press that opened it
    /// arriving twice, never a choice.
    opened: f64,
}
/// A title page the viewer went on from (to a title like it, or to a person's), kept as it was:
/// Back returns to it, one page at a time, instead of dropping the whole way there.
pub(in crate::app) struct Step {
    page: Page,
    film: Film,
    nav: TitleNav,
    meta: Option<Arc<TitleMeta>>,
    similar: Arc<Films>,
    /// The search it went on to; `None` for another title's page.
    search: Option<String>,
}
/// The most pages Back returns through.
const TRAIL: usize = 20;
impl TitleNav {
    /// Nothing has been remembered yet (no title page since the last one closed).
    pub fn is_fresh(&self) -> bool {
        self.key.is_empty()
    }
}
/// What a press asks of the page beyond moving.
#[derive(Debug, PartialEq)]
enum Ask {
    None,
    /// OK where the remote is.
    Activate,
    /// The season selector moved by this much.
    Season(i32),
    /// The remote's Play.
    Play,
    Spine,
}
/// One remote press on the page's layout: `acts` actions, the channels' lengths, and whether
/// the first channel has a season selector. Pure, so tests can walk it.
fn step(
    nav: &mut TitleNav,
    acts: usize,
    chans: &[(Chan, usize)],
    seasons: bool,
    key: TvKey,
) -> Ask {
    let card = |nav: &TitleNav| {
        chans
            .get(nav.chan)
            .map_or(0, |(c, _)| nav.cards.get(c).copied().unwrap_or(0))
    };
    let set_card = |nav: &mut TitleNav, v: usize| {
        if let Some((c, _)) = chans.get(nav.chan) {
            nav.cards.insert(*c, v);
        }
    };
    let selector = |nav: &TitleNav| {
        seasons && nav.chan == 0 && chans.first().is_some_and(|c| c.0 == Chan::Episodes)
    };
    match (nav.spot, key) {
        (_, TvKey::Ok) => return Ask::Activate,
        (_, TvKey::Play) => return Ask::Play,
        (Spot::Actions, TvKey::Left) => {
            if nav.act == 0 {
                return Ask::Spine;
            }
            nav.act -= 1;
        }
        (Spot::Actions, TvKey::Right) => nav.act = (nav.act + 1).min(acts.saturating_sub(1)),
        (Spot::Actions, TvKey::Down | TvKey::NextPage) if !chans.is_empty() => {
            nav.chan = 0;
            nav.spot = if selector(nav) {
                Spot::Season
            } else {
                Spot::Cards
            };
        }
        (Spot::Season, TvKey::Left) => return Ask::Season(-1),
        (Spot::Season, TvKey::Right) => return Ask::Season(1),
        (Spot::Season, TvKey::Up | TvKey::PrevPage) => nav.spot = Spot::Actions,
        (Spot::Season, TvKey::Down) => nav.spot = Spot::Cards,
        (Spot::Season, TvKey::NextPage) if chans.len() > 1 => {
            nav.chan = 1;
            nav.spot = Spot::Cards;
        }
        (Spot::Cards, TvKey::Left) => {
            let c = card(nav);
            if c == 0 {
                return Ask::Spine;
            }
            set_card(nav, c - 1);
        }
        (Spot::Cards, TvKey::Right) => {
            let len = chans.get(nav.chan).map_or(0, |c| c.1);
            let c = card(nav);
            set_card(nav, (c + 1).min(len.saturating_sub(1)));
        }
        (Spot::Cards, TvKey::Up) => {
            if selector(nav) {
                nav.spot = Spot::Season;
            } else if nav.chan == 0 {
                nav.spot = Spot::Actions;
            } else {
                nav.chan -= 1;
            }
        }
        (Spot::Cards, TvKey::PrevPage) => {
            if nav.chan == 0 {
                nav.spot = Spot::Actions;
            } else {
                nav.chan -= 1;
            }
        }
        (Spot::Cards, TvKey::Down | TvKey::NextPage) if nav.chan + 1 < chans.len() => {
            nav.chan += 1;
        }
        _ => {}
    }
    Ask::None
}
/// Channel sizes on the title page, 1080p pixels: shorter than Home's so the actions fit.
const ROW_TOP: f32 = 676.;
const NAME_Y: f32 = 628.;
const EPISODE: Vec2 = vec2(416., 234.);
const PERSON: Vec2 = vec2(192., 270.);
const POSTER: Vec2 = vec2(188., 282.);
const GAP: f32 = 28.;
/// Seconds after a title page opens in which OK and Play are not taken.
const OPEN_GUARD: f64 = 0.4;
fn card_size(c: Chan) -> Vec2 {
    match c {
        Chan::Episodes => EPISODE,
        Chan::Trailers => EPISODE,
        Chan::Cast => PERSON,
        Chan::Similar => POSTER,
    }
}
impl App {
    /// The television's title page, in place of the scrolling one.
    pub(super) fn tv_title(&mut self, ui: &mut Ui, screen: Rect, m: &Film, keys: bool) {
        let ctx = ui.ctx().clone();
        let u = unit(&ctx);
        let now = ctx.input(|i| i.time);
        let still = still(&ctx);
        let f = self.known(m);
        let page = self.sections(&ctx, m);
        let meta = self.meta.clone();
        let t = meta.as_deref();
        let lamp = self.accent;
        let at = |x: f32, y: f32| pos2(screen.left() + x * u, screen.top() + y * u);
        // A new title starts on Play.
        let key = m.key();
        if self.tv.title.key != key {
            self.tv.title = TitleNav {
                key,
                opened: now,
                ..Default::default()
            };
        }
        // ---- What the page holds.
        let series = is_episodic(&m.kind);
        let (cta, cta_episode) = stage::series_primary_cta(m, &f, t);
        let mut acts = vec![Act::Play, Act::Save];
        if !page.clips.is_empty() || page.trailer.is_some() {
            acts.push(Act::Trailer);
        }
        acts.push(Act::Watched);
        if m.kind == "movie" {
            acts.push(Act::Download);
        }
        if m.kind == "movie" || cta_episode.is_some() {
            acts.push(Act::Sources);
        }
        acts.push(Act::Like);
        acts.push(Act::Dislike);
        let episodes: Vec<&backend::Episode> = t.map_or(vec![], |t| t.episodes.iter().collect());
        let order = &page.seasons;
        // The season on show: the one chosen, else the next episode's.
        let next_ep = cta_episode
            .as_deref()
            .and_then(|id| episodes.iter().find(|e| e.id == id).copied());
        let season = self
            .tv
            .title
            .season
            .filter(|s| order.contains(s))
            .or(next_ep.map(|e| e.season))
            .or(order.first().copied());
        let list: Vec<&backend::Episode> = season.map_or(vec![], |s| {
            episodes.iter().filter(|e| e.season == s).copied().collect()
        });
        let similar = self.similar.clone();
        let mut chans: Vec<(Chan, usize)> = vec![];
        if series && !list.is_empty() {
            chans.push((Chan::Episodes, list.len()));
        }
        // The clips the theatre plays, else the one trailer link.
        let trailers = if page.clips.is_empty() {
            usize::from(page.trailer.is_some())
        } else {
            page.clips.len()
        };
        if trailers > 0 {
            chans.push((Chan::Trailers, trailers));
        }
        if !page.people.is_empty() {
            chans.push((Chan::Cast, page.people.len()));
        }
        if !similar.is_empty() {
            chans.push((Chan::Similar, similar.len()));
        }
        // The next episode to watch has the Episodes channel's focus at first.
        if !self.tv.title.placed && !list.is_empty() {
            self.tv.title.placed = true;
            if let Some(i) = next_ep.and_then(|n| list.iter().position(|e| e.id == n.id)) {
                self.tv.title.cards.insert(Chan::Episodes, i);
            }
        }
        let seasons = order.len() > 1;
        // ---- The remote.
        let mut ask = vec![];
        let was = self.tv.title.chan;
        if keys && !self.tv.pointer.on {
            let early = now - self.tv.title.opened < OPEN_GUARD;
            for k in self.tv.keys.take(&ctx) {
                if early && matches!(k, TvKey::Ok | TvKey::Play) {
                    continue;
                }
                let a = step(&mut self.tv.title, acts.len(), &chans, seasons, k);
                if a != Ask::None {
                    ask.push(a);
                }
            }
            self.tv.keys.claim();
            // A number key goes straight to its row, as on Home.
            let row = ctx.input(|i| {
                i.events.iter().rev().find_map(|e| match e {
                    Event::Key {
                        key, pressed: true, ..
                    } => super::tv_dial::shelf_for(*key),
                    _ => None,
                })
            });
            if let Some(row) = row.filter(|r| *r < chans.len()) {
                self.tv.title.spot = Spot::Cards;
                self.tv.title.chan = row;
            }
        }
        if self.tv.title.chan != was {
            self.tv.channels.dial.show(now);
        }
        let nav = &mut self.tv.title;
        nav.act = nav.act.min(acts.len() - 1);
        nav.chan = nav.chan.min(chans.len().saturating_sub(1));
        if chans.is_empty() {
            nav.spot = Spot::Actions;
        }
        if nav.spot == Spot::Season && !seasons {
            nav.spot = Spot::Cards;
        }
        let spot = nav.spot;
        let act = nav.act;
        let chan = chans.get(nav.chan).copied();
        let card = chan.map_or(0, |(c, len)| {
            nav.cards
                .get(&c)
                .copied()
                .unwrap_or(0)
                .min(len.saturating_sub(1))
        });
        // ---- The room and the headline.
        let p = ui.painter_at(screen);
        self.tv_room(&ctx, &p, screen, m, now, still);
        let y = self.tv_headline(&ctx, &p, screen, m, t, 84., 3, false);
        // ---- The actions: Play, then the orbs.
        let row_y = y + 34. * u;
        let mut label = cta.clone();
        if backend::in_progress(&f) {
            if let Some(left) = backend::remaining_label(&f) {
                label = format!("{label} · {left}");
            }
        }
        let play_rect = Rect::from_min_size(
            pos2(at(LEFT, 0.).x, row_y),
            vec2(tv_pill_width(&p, &label, u), 72. * u),
        );
        let mut x = play_rect.right() + (28. + ORB / 2.) * u;
        let mut rects = vec![play_rect];
        for _ in 1..acts.len() {
            rects.push(Rect::from_center_size(
                pos2(x, play_rect.center().y),
                Vec2::splat(ORB * u),
            ));
            x += (ORB + 26.) * u;
        }
        let pointer = self.tv.pointer.on;
        let mut clicked: Option<usize> = None;
        for (i, a) in acts.iter().enumerate() {
            let r = rects[i];
            let id = Id::unique(("tv-title-act", i));
            let resp = ui.interact(r, id, Sense::click());
            let (icon, name, on): (&'static icons::Icon, &str, bool) = match a {
                Act::Play => (&icons::PLAY, label.as_str(), false),
                Act::Save => (
                    &icons::BOOKMARK,
                    if f.saved { "Saved" } else { "Save" },
                    f.saved,
                ),
                Act::Trailer => (&icons::CLAPPER, "Trailer", false),
                Act::Watched if series => {
                    let all = self.series_watched(&f, &page);
                    (
                        &icons::CHECK,
                        if all {
                            "Series watched"
                        } else {
                            "Mark series watched"
                        },
                        all,
                    )
                }
                Act::Watched => (
                    if f.watched {
                        &icons::CHECK
                    } else {
                        &icons::EYE_OFF
                    },
                    if f.watched {
                        "Watched"
                    } else {
                        "Already watched"
                    },
                    f.watched,
                ),
                Act::Download => (&icons::DOWNLOAD, "Download best source", false),
                Act::Sources => (&icons::LAYERS, "Choose a source", false),
                Act::Like => (&icons::THUMB_UP, "Like", f.liked > 0),
                Act::Dislike => (&icons::THUMB_DOWN, "Not for me", f.liked < 0),
            };
            resp.widget_info(|| WidgetInfo::labeled(Role::Button, true, name));
            let focused = (spot == Spot::Actions && act == i && !pointer && keys)
                || (pointer && resp.hovered());
            let lit = if still {
                f32::from(u8::from(focused))
            } else {
                ctx.animate_bool_with_time(id.with("lit"), focused, 0.12)
            };
            if *a == Act::Play {
                tv_pill(&p, r, name, lamp, lit > 0.5, false, u);
                if lit > 0.01 {
                    super::tv_home::tv_ring(&p, r, r.height() / 2., u, lit);
                }
            } else {
                orb(&p, r.center(), icon, name, lit, on, lamp, u);
            }
            if resp.clicked_by(PointerButton::Primary) {
                clicked = Some(i);
            }
        }
        // ---- The channel: its name (and the season selector), its neighbours, its row.
        let mut season_click: Option<i32> = None;
        let mut card_click: Option<usize> = None;
        let mut chan_click: Option<usize> = None;
        if let Some((c, len)) = chan {
            let shift = glide(
                &ctx,
                Id::unique(("tv-title-chan", m.key())),
                self.tv.title.chan as f32,
                0.2,
            );
            let off = self.tv.title.chan as f32 - shift;
            let fade = (1. - off.abs()).clamp(0., 1.);
            let dy = off * 70. * u;
            let mut rp = p.clone();
            rp.multiply_opacity(fade.max(0.2));
            let name_mid = at(LEFT, NAME_Y).y + dy;
            let name = rp.layout_no_wrap(c.name().to_owned(), head(32. * u), WHITE);
            let name_w = name.size().x;
            rp.galley(
                pos2(at(LEFT, 0.).x, name_mid - name.size().y / 2.),
                name,
                WHITE,
            );
            if c == Chan::Episodes && seasons {
                let s = season.unwrap_or(1);
                let label = if s <= 0 {
                    "Specials".to_owned()
                } else {
                    format!("Season {s}")
                };
                let i = order.iter().position(|o| Some(*o) == season).unwrap_or(0);
                let lit = f32::from(u8::from(spot == Spot::Season && keys && !pointer));
                let r = season_chip(
                    &rp,
                    pos2(at(LEFT, 0.).x + name_w + 28. * u, name_mid),
                    &label,
                    lit,
                    i > 0,
                    i + 1 < order.len(),
                    u,
                );
                // A pointer steps the season from either half of the chip.
                let resp = ui.interact(r, Id::unique("tv-title-season"), Sense::click());
                if resp.clicked_by(PointerButton::Primary) {
                    let right = ctx
                        .input(|i| i.pointer.interact_pos())
                        .is_some_and(|p| p.x > r.center().x);
                    season_click = Some(if right { 1 } else { -1 });
                }
            }
            // The channel below, named under the row as on Home.
            let ci = self.tv.title.chan;
            if let Some((next, _)) = chans.get(ci + 1) {
                let g = p.layout_no_wrap(next.name().to_owned(), strong(24. * u), white(0.7));
                let gx = at(LEFT + 32., 0.).x;
                let cy = at(0., ROW_TOP + card_size(c).y + 46.).y;
                // A pointer goes there by a click on the name.
                let hit = Rect::from_min_max(
                    pos2(gx - 44. * u, cy - 30. * u),
                    pos2(gx + g.size().x + 20. * u, cy + 30. * u),
                );
                if ui
                    .interact(hit, Id::unique("tv-title-channel"), Sense::click())
                    .clicked_by(PointerButton::Primary)
                {
                    chan_click = Some(ci + 1);
                }
                p.galley(pos2(gx, cy - g.size().y / 2.), g, white(0.7));
                let tip = pos2(gx - 20. * u, cy);
                super::tv_kit::chevron(&p, tip, std::f32::consts::FRAC_PI_2, white(0.7), u);
            }
            // Every channel's name, always at the upper right.
            let names: Vec<&str> = chans.iter().map(|c| c.0.name()).collect();
            let of = Id::unique(("tv-dial", m.key()));
            if let Some(i) = self.tv_dial(ui, screen, of, &names, ci, still) {
                chan_click = Some(i);
            }
            // The row slides under a focus that keeps the first place.
            let size = card_size(c);
            let offset = glide(
                &ctx,
                Id::unique(("tv-title-row", m.key(), c.name())),
                card as f32,
                0.15,
            );
            let first = (offset.floor() as usize).saturating_sub(1);
            let clip = Rect::from_min_max(at(LEFT - 60., 0.), screen.max);
            let rp = rp.with_clip_rect(clip);
            let people = &page.people;
            for i in first..len {
                let x = LEFT + (i as f32 - offset) * (size.x + GAP);
                if x > 1920. + 40. {
                    break;
                }
                let fade_l = if (i as f32) < offset {
                    (1. - (offset - i as f32)).clamp(0., 1.)
                } else {
                    1.
                };
                if fade_l <= 0.01 {
                    continue;
                }
                let r = Rect::from_min_size(at(x, ROW_TOP) + vec2(0., dy), size * u);
                let id = Id::unique(("tv-title-card", c.name(), i));
                let resp = ui.interact(r, id, Sense::click());
                let on = spot == Spot::Cards && i == card && keys && !pointer;
                let hot = on || (pointer && resp.hovered());
                let lift = if still {
                    f32::from(u8::from(hot))
                } else {
                    ctx.animate_bool_with_time(id.with("lift"), hot, 0.15)
                };
                let mut cp = rp.clone();
                cp.multiply_opacity(fade_l);
                match c {
                    Chan::Episodes => {
                        let ep = list[i];
                        resp.widget_info(|| {
                            WidgetInfo::labeled(Role::Button, true, format!("Play {}", ep.label()))
                        });
                        let still_tex = (!ep.thumbnail.is_empty())
                            .then(|| self.art.get(&ctx, &ep.thumbnail, 640))
                            .flatten()
                            .map(|(t, _)| t);
                        let ep_map = (self.episode_progress.0 == page.key)
                            .then_some(&self.episode_progress.1);
                        let up = next_ep.is_some_and(|n| n.id == ep.id);
                        let fallback = if up && backend::in_progress(&f) {
                            backend::progress_fraction(&f) as f32
                        } else {
                            0.
                        };
                        let prog = episode_progress_fraction(ep_map, ep).unwrap_or(fallback);
                        let seen = self.seen.has(&page.key, &ep.id);
                        let title = if ep.title.trim().is_empty() {
                            format!("Episode {}", ep.number)
                        } else {
                            ep.title.clone()
                        };
                        let runtime = t.map_or("", |t| t.runtime.as_str());
                        episode_card(
                            &cp,
                            r,
                            still_tex.as_ref(),
                            &format!("E{}", ep.number),
                            &title,
                            runtime,
                            prog,
                            seen,
                            lift,
                            lamp,
                            u,
                        );
                    }
                    Chan::Trailers => {
                        let clip = page.clips.get(i);
                        let name = clip_name(&page.clips, i);
                        resp.widget_info(|| {
                            WidgetInfo::labeled(Role::Button, true, format!("Play {name}"))
                        });
                        let tex = clip
                            .and_then(|c| self.art.get(&ctx, &c.thumbnail(), 480))
                            .map(|(t, _)| t);
                        // The kind only when the name does not already say it.
                        let kind = clip
                            .map(|c| c.kind.as_str())
                            .filter(|k| !name.to_lowercase().starts_with(&k.to_lowercase()))
                            .unwrap_or("");
                        episode_card(
                            &cp,
                            r,
                            tex.as_ref(),
                            kind,
                            &name,
                            "",
                            0.,
                            false,
                            lift,
                            lamp,
                            u,
                        );
                    }
                    Chan::Cast => {
                        let (name, role, photo) = &people[i];
                        resp.widget_info(|| WidgetInfo::labeled(Role::Button, true, name.clone()));
                        let tex = photo
                            .as_deref()
                            .and_then(|url| self.art.get(&ctx, url, 342))
                            .map(|(t, _)| t);
                        person_card(&cp, r, tex.as_ref(), name, role, lift, u);
                    }
                    Chan::Similar => {
                        let s = similar[i].clone();
                        resp.widget_info(|| {
                            WidgetInfo::labeled(Role::Button, true, s.name.clone())
                        });
                        self.tv_card(&ctx, &cp, r, &s, false, lift, lamp, u);
                    }
                }
                if resp.clicked_by(PointerButton::Primary) {
                    card_click = Some(i);
                }
            }
        }
        // ---- What was asked.
        if let Some(i) = clicked {
            self.tv.title.spot = Spot::Actions;
            self.tv.title.act = i;
            ask.push(Ask::Activate);
        }
        if let Some(d) = season_click {
            self.tv.title.spot = Spot::Season;
            ask.push(Ask::Season(d));
        }
        if let Some(i) = chan_click {
            self.tv.title.spot = Spot::Cards;
            self.tv.title.chan = i;
            ctx.request_repaint();
        }
        if let Some(i) = card_click {
            self.tv.title.spot = Spot::Cards;
            if let Some((c, _)) = chan {
                self.tv.title.cards.insert(c, i);
            }
            ask.push(Ask::Activate);
        }
        for a in ask {
            let nav = &self.tv.title;
            match a {
                Ask::None => {}
                Ask::Spine => self.tv.channels.open_spine = true,
                Ask::Season(d) => {
                    let i = order.iter().position(|o| Some(*o) == season).unwrap_or(0) as i32 + d;
                    if let Some(s) = usize::try_from(i).ok().and_then(|i| order.get(i)) {
                        self.tv.title.season = Some(*s);
                        let first = episodes
                            .iter()
                            .filter(|e| e.season == *s)
                            .position(|e| next_ep.is_some_and(|n| n.id == e.id))
                            .unwrap_or(0);
                        self.tv.title.cards.insert(Chan::Episodes, first);
                    }
                }
                Ask::Play => {
                    // The remote's Play: the focused episode, else the title.
                    let ep = (nav.spot == Spot::Cards
                        && chan.is_some_and(|c| c.0 == Chan::Episodes))
                    .then(|| list.get(card).map(|e| e.id.clone()))
                    .flatten();
                    let ep = ep.or(cta_episode.clone());
                    self.play(&f, ep, false);
                }
                Ask::Activate => match nav.spot {
                    Spot::Actions => {
                        let a = acts[nav.act.min(acts.len() - 1)];
                        self.tv_title_act(a, m, &f, &page, cta_episode.clone());
                    }
                    Spot::Season => {
                        self.tv.title.spot = Spot::Cards;
                    }
                    Spot::Cards => match chan.map(|c| c.0) {
                        Some(Chan::Episodes) => {
                            if let Some(ep) = list.get(card) {
                                self.play(m, Some(ep.id.clone()), false);
                            }
                        }
                        Some(Chan::Trailers) => {
                            if page.clips.is_empty() {
                                if let Some(link) = page.trailer.clone() {
                                    self.open_video(link, format!("{} · Trailer", f.name));
                                }
                            } else {
                                self.play_trailer(f.name.clone(), page.clips.clone(), card);
                            }
                        }
                        Some(Chan::Cast) => {
                            if let Some((name, _, _)) = page.people.get(card) {
                                let name = name.clone();
                                let step = self.tv_step(m);
                                // Going to Search is still the same way on.
                                let trail = std::mem::take(&mut self.tv.trail);
                                self.find_person(&name);
                                self.tv.trail = trail;
                                self.tv_went_on(step, Some(self.query.clone()));
                            }
                        }
                        Some(Chan::Similar) => {
                            if let Some(s) = similar.get(card) {
                                let step = self.tv_step(m);
                                self.open(s.clone());
                                self.tv_went_on(step, None);
                            }
                        }
                        None => {}
                    },
                },
            }
        }
    }
    /// This title's page as it stands, to come back to.
    fn tv_step(&mut self, m: &Film) -> Step {
        Step {
            page: self.page,
            film: m.clone(),
            nav: std::mem::take(&mut self.tv.title),
            meta: self.meta.clone(),
            similar: self.similar.clone(),
            search: None,
        }
    }
    fn tv_went_on(&mut self, step: Step, search: Option<String>) {
        if self.tv.trail.len() >= TRAIL {
            self.tv.trail.remove(0);
        }
        self.tv.trail.push(Step { search, ..step });
    }
    /// Back to the title page this one (or this person's search) was reached from. `false`
    /// when it was not reached from one.
    pub(super) fn tv_step_back(&mut self) -> bool {
        let here = self.detail.is_some();
        let from_title = self.tv.trail.last().is_some_and(|s| match &s.search {
            None => here,
            // Another search typed since is a place of its own.
            Some(q) => !here && self.page == Page::Search && *q == self.query,
        });
        if !from_title {
            return false;
        }
        let mut trail = std::mem::take(&mut self.tv.trail);
        let Some(step) = trail.pop() else {
            return false;
        };
        if step.search.is_some() {
            self.clear_search();
            self.nav(step.page);
        }
        self.open(step.film);
        // Its facts are here already: the page stands as it was left.
        self.meta = step.meta;
        self.similar = step.similar;
        self.tv.title = step.nav;
        self.tv.trail = trail;
        true
    }
    /// Whether every regular episode of a series is marked watched.
    fn series_watched(&self, f: &Film, page: &details::Sections) -> bool {
        self.seen
            .of(&page.key)
            .is_some_and(|s| page.regular.all_in(s))
            || (page.regular.aired.is_empty() && f.watched)
    }
    fn tv_title_act(
        &mut self,
        a: Act,
        m: &Film,
        f: &Film,
        page: &details::Sections,
        episode: Option<String>,
    ) {
        match a {
            Act::Play => self.play(f, episode, false),
            Act::Save => self.change(f, Change::Saved),
            Act::Trailer => {
                if !page.clips.is_empty() {
                    self.play_any_trailer(
                        f.name.clone(),
                        page.clips.clone(),
                        lead_trailer(&page.clips),
                    );
                } else if let Some(link) = page.trailer.clone() {
                    self.open_video(link, format!("{} · Trailer", f.name));
                }
            }
            Act::Watched if is_episodic(&m.kind) => {
                if page.regular.aired.is_empty() {
                    self.notify(page.regular.nothing());
                } else {
                    let (ids, watched) = page.regular.press(self.series_watched(f, page));
                    self.mark_episodes(f, ids, watched);
                }
            }
            Act::Watched => self.change(f, Change::Watched),
            Act::Download => self.play(f, None, true),
            Act::Sources => {
                let video = if is_episodic(&m.kind) {
                    episode
                } else {
                    Some(f.id.clone())
                };
                if let Some(v) = video {
                    self.choose_source(f.clone(), v);
                }
            }
            Act::Like => self.change(f, Change::Like),
            Act::Dislike => self.change(f, Change::Dislike),
        }
    }
}
/// A clip's name; the ones that share theirs ("Trailer", again and again) are numbered.
fn clip_name(clips: &[TrailerClip], i: usize) -> String {
    // A bare "1" says nothing: such a clip goes by its kind.
    fn called(c: &TrailerClip) -> &str {
        if c.name.chars().any(char::is_alphabetic) {
            &c.name
        } else if c.kind.is_empty() {
            "Trailer"
        } else {
            &c.kind
        }
    }
    let Some(name) = clips.get(i).map(called) else {
        return "Trailer".to_owned();
    };
    let same = |c: &&TrailerClip| called(c) == name;
    if clips.iter().filter(same).count() < 2 {
        return name.to_owned();
    }
    format!("{name} {}", clips[..=i].iter().filter(same).count())
}
/// A cast card: the portrait (or initials), the name and the part over a shade at its foot.
fn person_card(
    p: &Painter,
    r: Rect,
    photo: Option<&egui::TextureHandle>,
    name: &str,
    role: &str,
    lift: f32,
    u: f32,
) {
    let r = Rect::from_center_size(r.center(), r.size() * (1. + 0.08 * ease_out(lift)));
    let radius = 14. * u;
    shadow(p, r, radius, C::from_black_alpha(110), 18, 6);
    p.rect_filled(r, radius, SEAT);
    match photo {
        Some(tex) => art::cover(p, r, tex, radius.round() as u8),
        None => {
            let initials: String = name
                .split_whitespace()
                .filter_map(|w| w.chars().next())
                .take(2)
                .collect();
            p.text(
                pos2(r.center().x, r.top() + r.height() * 0.38),
                Align2::CENTER_CENTER,
                initials,
                head(48. * u),
                white(0.5),
            );
        }
    }
    let clip = p.with_clip_rect(r.intersect(p.clip_rect()));
    let veil = Rect::from_min_max(pos2(r.left(), r.top() + r.height() * 0.45), r.max);
    art::gradient(
        &clip,
        veil,
        C::from_black_alpha(0),
        C::from_black_alpha(235),
        true,
    );
    let room = r.width() - 20. * u;
    let n = limited(p, name, strong(21. * u), WHITE, room, 2);
    let role_g = one(p, role, FontId::proportional(20. * u), white(0.7), room);
    let rh = if role.is_empty() { 0. } else { role_g.size().y };
    let y = r.bottom() - 12. * u - rh - n.size().y;
    let nh = n.size().y;
    p.galley(pos2(r.left() + 10. * u, y), n, WHITE);
    if !role.is_empty() {
        p.galley(pos2(r.left() + 10. * u, y + nh), role_g, white(0.7));
    }
    p.rect_stroke(
        r,
        radius,
        Stroke::new(1.0_f32, edge().lerp_to_gamma(white(0.5), lift)),
        StrokeKind::Inside,
    );
    let dim = 0.3 * (1. - lift);
    if dim > 0.005 {
        p.rect_filled(r, radius, C::from_black_alpha((dim * 255.).round() as u8));
    }
    if lift > 0.01 {
        super::tv_home::tv_ring(p, r, radius, u, lift);
    }
}
impl App {
    /// The sources of a film or episode in the TV drawer: each stream as a big row with its
    /// quality and HDR as the provider gives them, its size and provider. OK plays it; Back
    /// closes the drawer (the Back chain drops `self.sources`).
    pub(super) fn tv_sources(&mut self, ctx: &Context) {
        let Some((video, items)) = &self.sources else {
            self.tv.sources = None;
            return;
        };
        let Some(media) = self.detail.clone() else {
            return;
        };
        let episode = self
            .meta
            .as_ref()
            .and_then(|t| t.episodes.iter().find(|e| &e.id == video))
            .map(|e| e.label());
        let mut rows: Vec<super::tv_kit::Row> = items
            .iter()
            .flatten()
            .map(|s| {
                let file = s
                    .filename
                    .rsplit(['/', '\\'])
                    .next()
                    .unwrap_or_default()
                    .trim();
                let mut chips: Vec<String> = s.quality.iter().map(|q| q.to_string()).collect();
                chips.extend(s.hdr.map(str::to_owned));
                if s.label.contains("Atmos") {
                    chips.push("Atmos".into());
                }
                let mut facts = vec![];
                if let Some(v) = s.size_bytes {
                    facts.push(format!("{:.1} GB", v as f64 / 1e9));
                }
                if let Some(codec) = s.video_codec {
                    facts.push(
                        match codec {
                            "avc" => "H.264",
                            "hevc" => "HEVC",
                            "av1" => "AV1",
                            other => other,
                        }
                        .to_owned(),
                    );
                }
                if s.pack {
                    facts.push("Season pack".into());
                }
                if !s.addon.trim().is_empty() {
                    facts.push(s.addon.trim().to_owned());
                }
                // Only the file's name and traits: an add-on's label, URL and headers can
                // carry secrets and never reach the screen.
                super::tv_kit::Row::new(if file.is_empty() { "Stream" } else { file })
                    .sub(facts.join(" · "))
                    .chips(chips)
            })
            .collect();
        let count = rows.len();
        let waiting = items.is_none();
        let title = match &episode {
            Some(tag) => format!("{} · {tag}", media.name),
            None => media.name.clone(),
        };
        let note = if waiting {
            String::new()
        } else if count == 0 {
            "None of your providers has a stream for this title now.".to_owned()
        } else {
            format!("{count} {}", if count == 1 { "source" } else { "sources" })
        };
        // Nothing found is no dead end.
        if !waiting && count == 0 {
            rows = ["Try again", "Open Providers"]
                .map(super::tv_kit::Row::new)
                .into();
        }
        let panel = self
            .tv
            .sources
            .get_or_insert_with(|| super::tv_kit::TvPanel::new("", vec![]));
        panel.title = title;
        panel.note = note;
        panel.rows = rows;
        panel.waiting = waiting;
        let keys = if self.tv.pointer.on {
            vec![]
        } else {
            self.tv.keys.take(ctx)
        };
        self.tv.keys.claim();
        let out = panel.show(ctx, Id::unique("tv-sources"), &keys, self.accent);
        if let Some(super::tv_kit::PanelOut::Chosen(i)) = out {
            let video = video.clone();
            if let Some(source) = items.as_ref().and_then(|l| l.get(i)).cloned() {
                self.play_source(&media, Some(video), false, Some(source));
                self.sources = None;
                self.tv.sources = None;
            } else if i == 0 {
                self.tv.sources = None;
                self.choose_source(media, video);
            } else {
                self.tv_open_providers();
            }
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    fn walk(
        nav: &mut TitleNav,
        chans: &[(Chan, usize)],
        seasons: bool,
        keys: &[TvKey],
    ) -> Vec<Ask> {
        keys.iter()
            .map(|k| step(nav, 8, chans, seasons, *k))
            .collect()
    }
    #[test]
    fn play_has_the_remote_and_the_votes_are_last_in_the_row() {
        let mut nav = TitleNav::default();
        assert_eq!((nav.spot, nav.act), (Spot::Actions, 0));
        walk(&mut nav, &[], false, &[TvKey::Right; 20]);
        // Like and Not for me are the last two: twenty presses stop on the last.
        assert_eq!(nav.act, 7);
        assert_eq!(
            walk(&mut nav, &[], false, &[TvKey::Up, TvKey::Down]),
            vec![Ask::None, Ask::None]
        );
        assert_eq!(nav.spot, Spot::Actions);
    }
    #[test]
    fn a_series_goes_actions_season_episodes_and_back_up() {
        let chans = [(Chan::Episodes, 10), (Chan::Trailers, 3), (Chan::Cast, 5)];
        let mut nav = TitleNav::default();
        walk(&mut nav, &chans, true, &[TvKey::Down]);
        assert_eq!(nav.spot, Spot::Season);
        assert_eq!(
            walk(&mut nav, &chans, true, &[TvKey::Right]),
            vec![Ask::Season(1)]
        );
        walk(
            &mut nav,
            &chans,
            true,
            &[TvKey::Down, TvKey::Right, TvKey::Right],
        );
        assert_eq!((nav.spot, nav.cards[&Chan::Episodes]), (Spot::Cards, 2));
        walk(&mut nav, &chans, true, &[TvKey::Down, TvKey::Down]);
        assert_eq!(nav.chan, 2);
        walk(&mut nav, &chans, true, &[TvKey::Up, TvKey::Up]);
        assert_eq!((nav.chan, nav.spot), (0, Spot::Cards));
        walk(&mut nav, &chans, true, &[TvKey::Up, TvKey::Up]);
        assert_eq!(nav.spot, Spot::Actions);
    }
    #[test]
    fn left_from_the_first_control_asks_for_the_spine() {
        let chans = [(Chan::Cast, 3)];
        let mut nav = TitleNav::default();
        assert_eq!(
            walk(&mut nav, &chans, false, &[TvKey::Left]),
            vec![Ask::Spine]
        );
        walk(&mut nav, &chans, false, &[TvKey::Down]);
        assert_eq!(nav.spot, Spot::Cards);
        assert_eq!(
            walk(&mut nav, &chans, false, &[TvKey::Left]),
            vec![Ask::Spine]
        );
    }
    #[test]
    fn clips_that_share_a_name_or_have_none_are_numbered() {
        let clip = |name: &str, kind: &str| TrailerClip {
            id: String::new(),
            name: name.to_owned(),
            kind: kind.to_owned(),
        };
        let clips = [
            clip("Trailer", "Trailer"),
            clip("Making of", "Featurette"),
            clip("1", "Trailer"),
        ];
        let names: Vec<_> = (0..4).map(|i| clip_name(&clips, i)).collect();
        assert_eq!(names, ["Trailer 1", "Making of", "Trailer 2", "Trailer"]);
    }
}
