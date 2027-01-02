//! The television's title page, for a film or a series. Like Channels it never scrolls: the
//! title's picture fills the screen, its logo, facts, synopsis and actions sit at the upper
//! left, and one channel at a time runs along the bottom (Episodes, Trailers, Cast, More
//! like this), switched in place with Up/Down or CH+/CH-. Sources open from their orb.
//!
//! Play has the remote when the page opens. Like and Not for me sit at the end of the action
//! row, so they are reached only by walking to them.
use super::details::{episode_progress_fraction, lead_trailer};
use super::tv_home::{grown, tv_pill, tv_pill_width, unit, FOCUS_SCALE, HEADLINE, LEFT};
use super::tv_kit::{episode_card, orb, season_row, TvKey, CARD_CORNER, CARD_GROWN, ORB};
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
            Chan::Episodes => tr!("Episodes"),
            Chan::Trailers => tr!("Trailers"),
            Chan::Cast => tr!("Cast and director"),
            Chan::Similar => tr!("More like this"),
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
    /// What stands there. A page learns of its trailers, its episodes and its people one after the
    /// other, and each can put something before what the remote is on.
    on: On,
    /// The season on show, once chosen (else the one with the next episode).
    season: Option<i64>,
    /// The episode the Episodes row was put on by itself.
    placed: Option<String>,
    /// The viewer went along that row, or to another season: it stays where they left it.
    browsed: bool,
    /// When the page opened: an OK or Play this soon after is the press that opened it
    /// arriving twice, never a choice.
    opened: f64,
    /// The film is on this device, as it was known at this revision of the downloads.
    here: Option<(u64, bool)>,
}
/// What the remote is on, by name.
#[derive(Default)]
struct On {
    act: Option<Act>,
    chan: Option<Chan>,
    cards: HashMap<Chan, String>,
}
impl TitleNav {
    /// Nothing has been remembered yet (no title page since the last one closed).
    pub fn is_fresh(&self) -> bool {
        self.key.is_empty()
    }
    /// Finds what the remote was on among what the page has now; of what is gone, it keeps the
    /// place.
    fn settle(
        &mut self,
        acts: &[Act],
        chans: &[(Chan, usize)],
        find: impl Fn(Chan, &str) -> Option<usize>,
    ) {
        let act = self.on.act.and_then(|a| acts.iter().position(|x| *x == a));
        self.act = act.unwrap_or(self.act).min(acts.len().saturating_sub(1));
        let chan = self
            .on
            .chan
            .and_then(|c| chans.iter().position(|x| x.0 == c));
        self.chan = chan.unwrap_or(self.chan).min(chans.len().saturating_sub(1));
        for (chan, name) in &self.on.cards {
            if let Some(i) = find(*chan, name) {
                self.cards.insert(*chan, i);
            }
        }
    }
    /// Remembers what the remote is on. Not the first row, nor the first card of one, before the
    /// viewer has been there: what comes first later is then it.
    fn stand(
        &mut self,
        acts: &[Act],
        chans: &[(Chan, usize)],
        name: impl Fn(Chan, usize) -> Option<String>,
    ) {
        self.on.act = acts.get(self.act).copied();
        let there = self.spot != Spot::Actions;
        let chan = chans.get(self.chan).map(|c| c.0);
        self.on.chan = chan.filter(|_| there || self.chan > 0);
        let Some(chan) = chan else {
            return;
        };
        let card = self.cards.get(&chan).copied().unwrap_or(0);
        if card > 0 || self.spot == Spot::Cards {
            if let Some(name) = name(chan, card) {
                self.on.cards.insert(chan, name);
            }
        }
    }
    /// A pointer, or the page itself, takes the remote there.
    fn go_to_act(&mut self, i: usize) {
        (self.spot, self.act, self.on.act) = (Spot::Actions, i, None);
    }
    fn go_to_chan(&mut self, i: usize) {
        (self.spot, self.chan, self.on.chan) = (Spot::Cards, i, None);
    }
    fn go_to_card(&mut self, chan: Chan, i: usize) {
        self.cards.insert(chan, i);
        self.on.cards.remove(&chan);
    }
    /// Whether the Episodes row is to be put on `next`, the episode that comes next now: it is
    /// another one than the row was put on, and the viewer has not moved along it since.
    fn goes_on_to(&mut self, next: Option<&str>) -> bool {
        let Some(next) = next.filter(|n| !self.browsed && self.placed.as_deref() != Some(n)) else {
            return false;
        };
        self.placed = Some(next.to_owned());
        self.season = None;
        true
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
    Menu,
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
    let along = |nav: &TitleNav| chans.get(nav.chan).is_some_and(|c| c.0 == Chan::Episodes);
    let selector = |nav: &TitleNav| {
        seasons && nav.chan == 0 && chans.first().is_some_and(|c| c.0 == Chan::Episodes)
    };
    match (nav.spot, key) {
        (_, TvKey::Ok) => return Ask::Activate,
        (_, TvKey::Play) => return Ask::Play,
        (Spot::Cards, TvKey::Menu) => return Ask::Menu,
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
            nav.browsed |= along(nav);
            set_card(nav, c - 1);
        }
        (Spot::Cards, TvKey::Right) => {
            let len = chans.get(nav.chan).map_or(0, |c| c.1);
            let c = card(nav);
            nav.browsed |= along(nav);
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
fn act_id(i: usize) -> Id {
    Id::unique(("tv-title-act", i))
}
fn card_id(c: Chan, i: usize) -> Id {
    Id::unique(("tv-title-card", c.name(), i))
}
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
        let (cta, cta_episode) = self.play_of(m, &f);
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
        let all = t.map_or(&[][..], |t| &t.episodes);
        let (stands, next_ep) = stage::up_next(&f, all, self.seen.of(&page.key));
        let next_id = next_ep.map(|e| e.id.as_str());
        let place = self.tv.title.goes_on_to(next_id);
        let season = self
            .tv
            .title
            .season
            .filter(|s| order.contains(s))
            .or(stands.filter(|s| order.contains(s)))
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
        if !page.faces.is_empty() {
            chans.push((Chan::Cast, page.faces.len()));
        }
        if !similar.is_empty() {
            chans.push((Chan::Similar, similar.len()));
        }
        // The Episodes row stands on the next episode to watch: when the page opens, and when the
        // viewer comes back from the ones that were played.
        if place {
            if let Some(i) = list.iter().position(|e| Some(e.id.as_str()) == next_id) {
                self.tv.title.go_to_card(Chan::Episodes, i);
            }
        }
        let seasons = order.len() > 1;
        // ---- The remote, on what it was on (see `On`).
        let name_of = |chan: Chan, i: usize| -> Option<&str> {
            match chan {
                Chan::Episodes => list.get(i).map(|e| e.id.as_str()),
                Chan::Trailers => page.clips.get(i).map(|c| c.id.as_str()),
                Chan::Cast => page.faces.get(i).map(|f| f.0.as_str()),
                Chan::Similar => similar.get(i).map(|m| m.id.as_str()),
            }
        };
        self.tv.title.settle(&acts, &chans, |chan, name| {
            let len = chans.iter().find(|c| c.0 == chan)?.1;
            (0..len).find(|i| name_of(chan, *i) == Some(name))
        });
        // The pointer went from over a button or a card: the remote goes on from it.
        if let Some(i) = (0..acts.len()).find(|i| self.tv_dropped(&ctx, act_id(*i))) {
            self.tv.title.go_to_act(i);
        } else if let Some((c, len)) = chans.get(self.tv.title.chan).copied() {
            if let Some(i) = (0..len).find(|i| self.tv_dropped(&ctx, card_id(c, *i))) {
                self.tv.title.spot = Spot::Cards;
                self.tv.title.go_to_card(c, i);
            }
        }
        let mut ask = vec![];
        let was = self.tv.title.chan;
        if keys {
            let early = now - self.tv.title.opened < OPEN_GUARD;
            for (k, again) in self.tv.keys.take_all(&ctx) {
                if early && matches!(k, TvKey::Ok | TvKey::Play) {
                    continue;
                }
                let a = step(&mut self.tv.title, acts.len(), &chans, seasons, k);
                // (Run back along the row with Left held, the remote stops at its start.)
                if a != Ask::None && !(again && a == Ask::Spine) {
                    ask.push(a);
                }
            }
            self.tv.keys.claim();
            // A number key goes straight to its row, as on Home.
            if let Some(row) = tv_dial::asked(&ctx).filter(|r| *r < chans.len()) {
                self.tv.title.go_to_chan(row);
            }
        }
        if self.tv.title.chan != was {
            self.tv.channels.dial.show(now);
        }
        let nav = &mut self.tv.title;
        if chans.is_empty() {
            nav.spot = Spot::Actions;
        }
        if nav.spot == Spot::Season && !seasons {
            nav.spot = Spot::Cards;
        }
        nav.stand(&acts, &chans, |chan, i| name_of(chan, i).map(str::to_owned));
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
        self.tv_room(&ctx, &p, screen, m, now, still, &HEADLINE, true);
        tv_light::ground(&p);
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
        let pointing = self.tv_pointing(&ctx);
        // Where a film's download stands: its button says so, and stops it.
        let coming = backend::active_downloads();
        let coming = coming.into_iter().find(|d| !series && same(&d.media, &f));
        if coming.as_ref().is_some_and(|d| d.failed().is_none()) {
            ctx.request_repaint_after(Duration::from_secs(1));
        }
        let revision = backend::downloads_revision();
        if !series && self.tv.title.here.is_none_or(|(r, _)| r != revision) {
            let here = backend::list_downloads().iter().any(|d| same(&d.media, &f));
            self.tv.title.here = Some((revision, here));
        }
        let here = self.tv.title.here.is_some_and(|(_, here)| here);
        let coming_now = coming.as_ref().map(tv_library::coming_words);
        let mut clicked: Option<usize> = None;
        self.motion
            .stay(&p, format!("{label} {}", m.key()), play_rect.min);
        for (i, a) in acts.iter().enumerate() {
            if i == 1 {
                self.motion.mark(&p, Part::Words(1));
            }
            let r = rects[i];
            let id = act_id(i);
            let resp = ui.interact(r, id, Sense::click());
            let (icon, name, on): (&'static icons::Icon, &str, bool) = match a {
                // Only its words are painted.
                Act::Play => (&icons::CLAPPER, label.as_str(), false),
                Act::Save => (
                    &icons::BOOKMARK,
                    if f.saved {
                        tr!("Saved##title")
                    } else {
                        tr!("Save")
                    },
                    f.saved,
                ),
                Act::Trailer => (&icons::CLAPPER, tr!("Trailer"), false),
                Act::Watched if series => {
                    let all = self.series_watched(&f, &page);
                    (
                        &icons::CHECK,
                        if all {
                            tr!("Series watched")
                        } else {
                            tr!("Mark series watched")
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
                        tr!("Watched##title")
                    } else {
                        tr!("Already watched")
                    },
                    f.watched,
                ),
                Act::Download => match &coming_now {
                    Some(words) => (&icons::DOWNLOAD, words, true),
                    None if here => (&icons::DOWNLOAD, tr!("On this device"), true),
                    None => (&icons::DOWNLOAD, tr!("Download best source"), false),
                },
                Act::Sources => (&icons::LAYERS, tr!("Choose a source"), false),
                Act::Like => (&icons::THUMB_UP, tr!("Like"), f.liked > 0),
                Act::Dislike => (&icons::THUMB_DOWN, tr!("Not for me"), f.liked < 0),
            };
            resp.widget_info(|| WidgetInfo::labeled(Role::Button, true, name));
            let focused = (spot == Spot::Actions && act == i && !pointing && keys)
                || (pointing && resp.hovered());
            let lit = if still {
                f32::from(u8::from(focused))
            } else {
                ctx.animate_bool_with_time(id.with("lit"), focused, 0.12)
            };
            if *a == Act::Play {
                tv_pill(&p, r, name, lamp, focused, false, u);
            } else {
                let kind = match a {
                    Act::Save => Some(Reward::Drop),
                    Act::Like => Some(Reward::Sparks),
                    Act::Dislike => Some(Reward::Sink),
                    Act::Watched => Some(Reward::Tick),
                    _ => None,
                };
                let answer = kind.and_then(|k| {
                    let of = id.with((m.key(), "turned on"));
                    Some((k, reward::since_on(&ctx, of, on)?))
                });
                let r = orb(&p, r.center(), icon, name, lit, on, answer, lamp, u);
                if focused {
                    tv_light::rest(&p, r, r.height() / 2., lamp);
                }
            }
            if resp.clicked_by(PointerButton::Primary) {
                clicked = Some(i);
            }
        }
        // ---- The channel: its name (and the season selector), its neighbours, its row.
        self.motion.mark(&p, Part::Words(2));
        let mut season_click: Option<i32> = None;
        let mut card_click: Option<usize> = None;
        let mut card_under: Option<usize> = None;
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
                    tr!("Specials").to_owned()
                } else {
                    tr!("Season {s}")
                };
                let i = order.iter().position(|o| Some(*o) == season).unwrap_or(0);
                let on = spot == Spot::Season && keys && !pointing;
                let lit = f32::from(u8::from(on));
                let from = pos2(at(LEFT, 0.).x + name_w + 28. * u, name_mid);
                let (chip, others) = season_row(&rp, from, order, i, &label, lit, u);
                if on {
                    tv_light::rest(&p, chip, 26. * u, WHITE);
                }
                // A pointer goes to the season it clicks.
                for (to, r) in others {
                    let id = Id::unique(("tv-title-season", to));
                    let r = r.expand2(vec2(10. * u, 0.));
                    if ui
                        .interact(r, id, Sense::click())
                        .clicked_by(PointerButton::Primary)
                    {
                        season_click = Some(to as i32 - i as i32);
                    }
                }
            }
            // The channel below, named under the row as on Home.
            let ci = self.tv.title.chan;
            if let Some((next, _)) = chans.get(ci + 1) {
                let g = p.layout_no_wrap(next.name().to_owned(), strong(24. * u), white(0.7));
                let gx = at(LEFT, 0.).x;
                let cy = at(0., ROW_TOP + card_size(c).y + 46.).y;
                // A pointer goes there by a click on the name.
                let hit = Rect::from_min_max(
                    pos2(gx - 20. * u, cy - 30. * u),
                    pos2(gx + g.size().x + 20. * u, cy + 30. * u),
                );
                if ui
                    .interact(hit, Id::unique("tv-title-channel"), Sense::click())
                    .clicked_by(PointerButton::Primary)
                {
                    chan_click = Some(ci + 1);
                }
                p.galley(pos2(gx, cy - g.size().y / 2.), g, white(0.7));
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
            let people = &page.faces;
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
                let id = card_id(c, i);
                let resp = ui.interact(r, id, Sense::click());
                let on = spot == Spot::Cards && i == card && keys && !pointing;
                let hot = on || (pointing && resp.hovered());
                if hot {
                    card_under = Some(i);
                }
                let lift = if still {
                    f32::from(u8::from(hot))
                } else {
                    ctx.animate_bool_with_time(id.with("lift"), hot, 0.15)
                };
                let mut cp = rp.clone();
                cp.multiply_opacity(fade_l);
                // The light keeps the row's first place while the cards run under it.
                let light = |glow: C, scale: f32| {
                    if hot {
                        let x = LEFT + (i as f32 - card as f32) * (size.x + GAP);
                        let seat = Rect::from_min_size(at(x, ROW_TOP), size * u);
                        tv_light::rest(&p, grown(seat, scale), CARD_CORNER * u, glow);
                    }
                };
                let here = i == card && !pointing && spot == Spot::Cards;
                let from = motion::painted(&ctx, p.layer_id());
                match c {
                    Chan::Episodes => {
                        let ep = list[i];
                        resp.widget_info(|| {
                            WidgetInfo::labeled(Role::Button, true, tr!("Play {}", ep.label()))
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
                            tr!("Episode {}", ep.number)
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
                        light(lamp, CARD_GROWN);
                    }
                    Chan::Trailers => {
                        let clip = page.clips.get(i);
                        let name = clip_name(&page.clips, i);
                        resp.widget_info(|| {
                            WidgetInfo::labeled(Role::Button, true, tr!("Play {name}"))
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
                        light(lamp, CARD_GROWN);
                    }
                    Chan::Cast => {
                        let (name, role, photo) = &people[i];
                        resp.widget_info(|| WidgetInfo::labeled(Role::Button, true, name.clone()));
                        let tex = photo
                            .as_deref()
                            .and_then(|url| self.art.get(&ctx, url, 342))
                            .map(|(t, _)| t);
                        let pane = person_card(&cp, r, tex, name, role, lift, u);
                        light(lamp, CARD_GROWN);
                        let who = watched::person_query(name);
                        let opens = who.as_deref().unwrap_or(name);
                        if hot || here || self.motion.awaits(|| opens.to_owned()) {
                            self.motion.card(&p, opens, pane, from);
                        }
                    }
                    Chan::Similar => {
                        let s = similar[i].clone();
                        resp.widget_info(|| {
                            WidgetInfo::labeled(Role::Button, true, s.title().into_owned())
                        });
                        let on_show = self.tv_card(&ctx, &cp, r, &s, false, lift, lamp, u);
                        light(on_show.glow, FOCUS_SCALE);
                        if hot || here || self.motion.awaits(|| s.key()) {
                            self.motion.card(&p, &s.key(), on_show.pane, from);
                        }
                    }
                }
                if resp.clicked_by(PointerButton::Primary) {
                    card_click = Some(i);
                }
            }
        }
        // ---- What was asked.
        let on_similar = chan.is_some_and(|c| c.0 == Chan::Similar) && card_under.is_some();
        if on_similar {
            self.tv.keys.has_menu();
        }
        if let Some(i) = clicked {
            self.tv.title.go_to_act(i);
            ask.push(Ask::Activate);
        }
        if let Some(d) = season_click {
            self.tv.title.spot = Spot::Season;
            ask.push(Ask::Season(d));
        }
        if let Some(i) = chan_click {
            self.tv.title.go_to_chan(i);
            ctx.request_repaint();
        }
        let mut card = card;
        if let Some(i) = card_click {
            card = i;
            self.tv.title.spot = Spot::Cards;
            if let Some((c, _)) = chan {
                self.tv.title.go_to_card(c, i);
            }
            ask.push(Ask::Activate);
        }
        // What the light is on: under the pointer, or where the remote is among the cards.
        let lit = chan.map(|c| c.0).zip(card_under);
        let mut season_at = order.iter().position(|o| Some(*o) == season).unwrap_or(0) as i32;
        for a in ask {
            match a {
                Ask::None => {}
                Ask::Spine => self.tv.channels.open_spine = true,
                Ask::Season(d) => {
                    let i = season_at + d;
                    if let Some(s) = usize::try_from(i).ok().and_then(|i| order.get(i)) {
                        season_at = i;
                        let first = episodes
                            .iter()
                            .filter(|e| e.season == *s)
                            .position(|e| next_ep.is_some_and(|n| n.id == e.id))
                            .unwrap_or(0);
                        let nav = &mut self.tv.title;
                        (nav.season, nav.browsed) = (Some(*s), true);
                        nav.go_to_card(Chan::Episodes, first);
                    }
                }
                Ask::Menu => {
                    if let Some(s) = card_under
                        .filter(|_| on_similar)
                        .and_then(|i| similar.get(i))
                    {
                        self.tv_menu_open(s.clone(), "");
                    }
                }
                // The remote's Play plays the card in the light, else the title.
                Ask::Play => match lit {
                    Some((Chan::Similar, i)) if i < similar.len() => {
                        self.play_here(&similar[i], None);
                    }
                    Some((Chan::Trailers, i)) if i < page.clips.len() => {
                        self.play_trailer(f.title().into(), page.clips.clone(), i);
                    }
                    lit => {
                        let ep = lit.filter(|(c, _)| *c == Chan::Episodes);
                        let ep = ep.and_then(|(_, i)| list.get(i)).map(|e| e.id.clone());
                        self.tv.title.browsed = false;
                        self.play_here(&f, ep.or(cta_episode.clone()));
                    }
                },
                Ask::Activate => match self.tv.title.spot {
                    Spot::Actions => {
                        let a = acts[self.tv.title.act.min(acts.len() - 1)];
                        match (a, &coming) {
                            (Act::Download, Some(job)) => {
                                let a = match job.failed() {
                                    Some(_) => tv_library::Act::RetryDownload,
                                    None => tv_library::Act::StopDownload,
                                };
                                let job = tv_library::Saved::Coming(job.clone());
                                self.tv_do(&ctx, a, f.clone(), Some(job));
                            }
                            _ => self.tv_title_act(a, m, &f, &page, cta_episode.clone()),
                        }
                    }
                    Spot::Season => {
                        self.tv.title.spot = Spot::Cards;
                    }
                    Spot::Cards => match chan.map(|c| c.0) {
                        Some(Chan::Episodes) => {
                            if let Some(ep) = list.get(card) {
                                // Back from it, the row goes on to the one that comes next then.
                                self.tv.title.browsed = false;
                                self.play_here(m, Some(ep.id.clone()));
                            }
                        }
                        Some(Chan::Trailers) => {
                            if page.clips.is_empty() {
                                if let Some(link) = page.trailer.clone() {
                                    self.open_video(link, format!("{} · Trailer", f.title()));
                                }
                            } else {
                                self.play_trailer(f.title().into(), page.clips.clone(), card);
                            }
                        }
                        Some(Chan::Cast) => {
                            if let Some((name, _, photo)) = page.faces.get(card) {
                                self.go_to_person(name, photo.clone());
                            }
                        }
                        Some(Chan::Similar) => {
                            if let Some(s) = similar.get(card) {
                                self.go_to_title(s.clone());
                            }
                        }
                        None => {}
                    },
                },
            }
        }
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
            Act::Play => {
                self.tv.title.browsed = false;
                self.play_here(f, episode);
            }
            Act::Save => self.change(f, Change::Saved),
            Act::Trailer => {
                if !page.clips.is_empty() {
                    self.play_any_trailer(
                        f.title().into(),
                        page.clips.clone(),
                        lead_trailer(&page.clips),
                    );
                } else if let Some(link) = page.trailer.clone() {
                    self.open_video(link, format!("{} · Trailer", f.title()));
                }
            }
            Act::Watched if is_episodic(&m.kind) => self.mark_series(m),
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
pub(super) fn clip_name(clips: &[TrailerClip], i: usize) -> String {
    // A bare "1" says nothing: such a clip goes by its kind.
    fn called(c: &TrailerClip) -> &str {
        if c.name.chars().any(char::is_alphabetic) {
            &c.name
        } else if c.kind.is_empty() {
            tr!("Trailer")
        } else {
            say(&c.kind)
        }
    }
    let Some(name) = clips.get(i).map(called) else {
        return tr!("Trailer").to_owned();
    };
    let same = |c: &&TrailerClip| called(c) == name;
    if clips.iter().filter(same).count() < 2 {
        return name.to_owned();
    }
    format!("{name} {}", clips[..=i].iter().filter(same).count())
}
/// A cast card: the portrait (or initials), the name and the part over a shade at its foot.
pub(super) fn person_card(
    p: &Painter,
    r: Rect,
    photo: Option<egui::TextureHandle>,
    name: &str,
    role: &str,
    lift: f32,
    u: f32,
) -> Pane {
    let r = grown(r, 1. + (CARD_GROWN - 1.) * ease_out(lift));
    let radius = CARD_CORNER * u;
    shadow(p, r, radius, C::from_black_alpha(110), 18, 6);
    p.rect_filled(r, radius, SEAT);
    match &photo {
        Some(tex) => art::face(p, r, tex, radius.round() as u8),
        None => {
            p.text(
                pos2(r.center().x, r.top() + r.height() * 0.38),
                Align2::CENTER_CENTER,
                tv_place::initials(name),
                head(48. * u),
                white(0.5),
            );
        }
    }
    let clip = p.with_clip_rect(r.intersect(p.clip_rect()));
    tv_search::foot_shade(&clip, r, 0.45, C::from_black_alpha(235), radius);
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
    Pane {
        rect: r,
        radius,
        picture: photo,
        keep: FACE,
        soft: false,
    }
}
/// A source in the TV drawer.
fn source_row(s: &backend::Source) -> super::tv_kit::Row {
    let file = s.filename.rsplit(['/', '\\']).next().unwrap_or_default();
    let file = file.trim();
    let mut chips: Vec<String> = s.quality.iter().map(|q| q.to_string()).collect();
    chips.extend(s.hdr.map(str::to_owned));
    if s.label.contains("Atmos") {
        chips.push("Atmos".into());
    }
    // Only the file's name and traits: an add-on's label, URL and headers can carry secrets and
    // never reach the screen.
    super::tv_kit::Row::new(if file.is_empty() { tr!("Stream") } else { file })
        .sub(super::details::source_facts(s).join(" · "))
        .chips(chips)
}
/// What a portrait's crop keeps: the upper part, where the face is (`art::face`).
pub(super) const FACE: Vec2 = vec2(0.5, 0.18);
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
        let count = items.as_ref().map_or(0, Vec::len);
        let waiting = items.is_none();
        let title = match &episode {
            Some(tag) => format!("{} · {tag}", media.title()),
            None => media.title().into_owned(),
        };
        let note = if waiting {
            String::new()
        } else if count == 0 {
            let none = tr!("None of your providers has a stream for this title now.");
            self.silence().unwrap_or_else(|| none.to_owned())
        } else {
            let count = if count == 1 {
                tr!("{count} source")
            } else {
                tr!("{count} sources")
            };
            let checking = tr!("Checking your providers…");
            let more = self.more_sources.then_some(checking);
            let more = more.map(str::to_owned).or_else(|| self.silence());
            count + &more.map_or(String::new(), |s| format!(" \u{b7} {s}"))
        };
        let panel = self
            .tv
            .sources
            .get_or_insert_with(|| super::tv_kit::TvPanel::new("", vec![]));
        panel.title = title;
        panel.note = note;
        panel.waiting = waiting;
        // (Some films have two thousand of them: they are written down once.)
        if panel.of != self.sources_listed {
            panel.of = self.sources_listed;
            panel.rows = match items {
                // Nothing found is no dead end.
                Some(none) if none.is_empty() => [tr!("Try again"), tr!("Open Providers")]
                    .map(super::tv_kit::Row::new)
                    .into(),
                _ => items.iter().flatten().map(source_row).collect(),
            };
        }
        let keys = self.tv.keys.take(ctx);
        self.tv.keys.claim();
        let out = panel.show(ctx, Id::unique("tv-sources"), &keys, self.accent);
        if out == Some(super::tv_kit::PanelOut::Closed) {
            self.sources = None;
            self.tv.sources = None;
        } else if let Some(super::tv_kit::PanelOut::Chosen(i)) = out {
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

    /// Regression: with the remote on "Choose a source" the trailers arrived, the buttons moved
    /// along, and OK marked the whole series watched.
    #[test]
    fn the_remote_stays_on_its_button_when_others_arrive_before_it() {
        let nothing = |_: Chan, _: &str| None;
        let unnamed = |_: Chan, _: usize| None;
        let before = [Act::Play, Act::Save, Act::Watched, Act::Sources, Act::Like];
        let mut nav = TitleNav::default();
        for _ in 0..3 {
            step(&mut nav, before.len(), &[], false, TvKey::Right);
        }
        nav.stand(&before, &[], unnamed);
        assert_eq!(before[nav.act], Act::Sources);
        let after = [&before[..2], &[Act::Trailer], &before[2..]].concat();
        nav.settle(&after, &[], nothing);
        assert_eq!(after[nav.act], Act::Sources);
        // The button itself is gone: the one in its place.
        nav.stand(&after, &[], unnamed);
        nav.settle(&before[..3], &[], nothing);
        assert_eq!(nav.act, 2);
    }
    #[test]
    fn the_remote_stays_on_its_row_and_card_when_others_arrive_before_them() {
        let people = ["Anna", "Bruno", "Carla"];
        let with_director = ["Zoe", "Anna", "Bruno", "Carla"];
        let name = |of: &[&str], chan, i: usize| {
            (chan == Chan::Cast)
                .then(|| of.get(i).map(|n| n.to_string()))
                .flatten()
        };
        let first = [(Chan::Cast, 3), (Chan::Similar, 9)];
        let mut nav = TitleNav::default();
        // Before the remote goes there the first row is on show, whichever that is.
        nav.stand(&[Act::Play], &first, |c, i| name(&people, c, i));
        let all = [
            (Chan::Episodes, 8),
            (Chan::Trailers, 2),
            (Chan::Cast, 4),
            (Chan::Similar, 9),
        ];
        nav.settle(&[Act::Play], &all, |_, _| None);
        assert_eq!(nav.chan, 0);
        // On the second person of the cast.
        let mut nav = TitleNav::default();
        walk(&mut nav, &first, false, &[TvKey::Down, TvKey::Right]);
        nav.stand(&[Act::Play], &first, |c, i| name(&people, c, i));
        nav.settle(&[Act::Play], &all, |c, n| {
            (c == Chan::Cast)
                .then(|| with_director.iter().position(|p| *p == n))
                .flatten()
        });
        assert_eq!((nav.chan, nav.cards[&Chan::Cast]), (2, 2));
    }
    /// Regression: back from an evening that ended in the next season, the row stood on that
    /// season's ninth episode, and OK played it.
    #[test]
    fn the_episodes_row_goes_on_with_the_viewer() {
        let mut nav = TitleNav::default();
        assert!(!nav.goes_on_to(None));
        assert!(nav.goes_on_to(Some("tt1:1:9")));
        assert!(!nav.goes_on_to(Some("tt1:1:9")));
        nav.season = Some(1);
        assert!(nav.goes_on_to(Some("tt1:2:1")) && nav.season.is_none());
        // Along the row, or in another season, it is where the viewer took it.
        let chans = [(Chan::Episodes, 10), (Chan::Cast, 5)];
        walk(
            &mut nav,
            &chans,
            false,
            &[TvKey::Down, TvKey::Down, TvKey::Right],
        );
        assert!(!nav.browsed, "the cast is no episode");
        assert!(nav.goes_on_to(Some("tt1:2:2")));
        walk(&mut nav, &chans, false, &[TvKey::Up, TvKey::Right]);
        assert!(nav.browsed && !nav.goes_on_to(Some("tt1:2:3")));
        // An episode played from it takes it along again.
        nav.browsed = false;
        assert!(nav.goes_on_to(Some("tt1:2:3")));
    }
}
