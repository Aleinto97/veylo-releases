//! Channels: the television's Home (and Library). The screen never scrolls. The focused
//! title fills the room behind the page, its name, facts and Play sit at the upper left, and
//! one shelf at a time runs along the bottom. Up and Down (and the remote's CH+ and CH-)
//! change the shelf in place; Left and Right slide the row under a focus that keeps the
//! first place, so the eye never has to hunt for it.
//!
//! Sizes are 1080p pixels (`u` points each), so the screen looks the same whatever density
//! the set reports: the TCL this was made on runs 1080p at 2.5 pixels per point.
use super::tv_kit::{orb_beside, TvKey, ORB};
use super::*;
use std::collections::HashMap;

/// One row of the Channels screen.
#[derive(Clone)]
pub(in crate::app) struct Shelf {
    /// Its English name, which is also its key (`say` it where it is shown).
    pub name: String,
    pub films: Films,
    /// Landscape cards (Continue watching) instead of posters.
    pub wide: bool,
}
/// Where the remote is on the screen.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(in crate::app) enum Zone {
    #[default]
    Cards,
    Play,
    /// Picks' Rate, right of Play: never where the remote starts.
    Rate,
    /// The card's actions, last in the row: what MENU opens, for the remotes without that key.
    More,
}
/// What a page's shelves were built from: a programme's build (or the library's and history's
/// revisions) and what else they depend on (see `tv_shelves`).
type Stamp = (u64, u64);
/// A screen of shelves: a section's, or a place's opened over it (its number; 0 for none).
pub(super) type Where = (Page, u64);
/// The Channels screen's own state, kept across frames and pages.
#[derive(Default)]
pub(in crate::app) struct Channels {
    /// The screen is on show and moves its own focus.
    pub active: bool,
    /// Where each page was left; the first time, on its cards.
    zone_of: HashMap<Where, Zone>,
    /// The shelf each page was left on, by name (shelves come and go as catalogs load), and
    /// where it stood, for when it is gone.
    shelf_of: HashMap<Where, (String, usize)>,
    /// Pages the remote has moved on. Until then a page stands on its first shelf, whichever
    /// that is: Continue watching loads after the catalogs and goes above them.
    moved: HashSet<Where>,
    /// The card each shelf was left on.
    card_of: HashMap<(Where, String), usize>,
    /// A shelf change in flight: the shelf left, the direction (1 down), when it began.
    switch: Option<(usize, f32, f64)>,
    /// The title the remote rests on and since when: the room follows it once it settles.
    resting: Option<(String, f64)>,
    /// The title the room shows, and on which page.
    stage: Option<Film>,
    stage_on: Option<Where>,
    /// The picture behind the room and what its crop keeps, and the one it is fading in over.
    picture: Option<(egui::TextureHandle, Vec2)>,
    under: Option<(egui::TextureHandle, Vec2, f64)>,
    /// When the picture came with nothing behind it: it rises out of the dark.
    risen: f64,
    /// Which way the remote went to the title the room now shows.
    went: Vec2,
    /// The pass the room was painted in last: a page without one leaves no picture to go on from.
    painted: u64,
    /// The room's picture hid all that lay under it then.
    covered: bool,
    /// The picture the room asked for last, and when it was first asked for.
    wanted: (String, f64),
    /// Shelves of the last frame, kept until the catalogs or the library change.
    shelves: Option<(Stamp, Page, Arc<Vec<Shelf>>)>,
    /// Ask the spine to open (Left from the first card or from Play).
    pub open_spine: bool,
    /// The rows' names at the upper right (see `tv_dial`).
    pub dial: super::tv_dial::Dial,
    /// The order "Picks for you" was shown in (see `steady`).
    picks_order: Vec<String>,
    /// The order the Library's Saved and Liked were shown in, while it is up (see `in_place`).
    kept_order: HashMap<&'static str, Vec<String>>,
    /// The words about the person on show were cut short: they can be read in full.
    cut: bool,
}
/// A room's picture that has not come after this is seen in small first.
const GLIMPSE: f64 = 0.06;
/// How long the remote rests on a card before the titles around it are looked up.
const AHEAD: f64 = 0.45;
/// How long the remote rests on a card before the room changes to it: quick presses
/// across a shelf do not load every picture on the way.
const SETTLE: f64 = 0.18;
/// How long the room takes to cross-fade to a new picture.
const FADE: f64 = 0.25;
/// How long the last title's picture may stand behind the next one while its own arrives.
const STALE: f64 = 1.;
/// How long a shelf takes to change.
const SWITCH: f64 = 0.2;
/// How long the row takes to slide one card.
const SLIDE: f32 = 0.15;
/// The focused card's size over the others.
pub(super) const FOCUS_SCALE: f32 = 1.08;
/// Where the content starts, right of the spine's icons.
pub(in crate::app) const LEFT: f32 = 144.;
/// The 5% the television may hide behind its frame (Google's 48 x 27 dp).
pub(in crate::app) const SAFE_X: f32 = 96.;
pub(in crate::app) const SAFE_Y: f32 = 54.;
/// Where the shelf's name sits, and the row under it.
const SHELF_NAME_Y: f32 = 596.;
const ROW_TOP: f32 = 650.;
/// Posters: about seven across. Landscape cards: under four, large enough to read from the sofa.
const POSTER: Vec2 = vec2(218., 327.);
const LANDSCAPE: Vec2 = vec2(464., 261.);
const GAP: f32 = 28.;

/// One 1080p pixel in points on this screen.
pub(in crate::app) fn unit(ctx: &Context) -> f32 {
    ctx.content_rect().height() / 1080.
}
/// The card size and step of a shelf.
fn card_size(wide: bool) -> Vec2 {
    if wide {
        LANDSCAPE
    } else {
        POSTER
    }
}
/// Where the card at `i` stands when the row has slid to `offset` (both in cards), in
/// 1080p pixels from the content's left edge.
fn card_x(i: usize, offset: f32, wide: bool) -> f32 {
    (i as f32 - offset) * (card_size(wide).x + GAP)
}
/// What a page has over its shelves, right of Play.
#[derive(Clone, Copy, Debug, Default)]
struct Over {
    /// Picks: Rate, beside Play.
    rate: bool,
    /// Somebody's page: who they are stands there, and only the rest of what is said of them can
    /// be asked for.
    person: bool,
}
/// Where a press leads from `(shelf, card, zone)`, given each shelf's length. `None` for one that
/// asks for the spine instead.
fn step(
    lens: &[usize],
    at: (usize, usize, Zone),
    press: TvKey,
    over: Over,
) -> Option<(usize, usize, Zone)> {
    let (shelf, card, zone) = at;
    let last = |s: usize| lens.get(s).copied().unwrap_or(0).saturating_sub(1);
    let to = |zone| (shelf, card, zone);
    Some(match (zone, press) {
        (Zone::Play, TvKey::Right) if over.person => at,
        (Zone::Play, TvKey::Right) if over.rate => to(Zone::Rate),
        (Zone::Play | Zone::Rate, TvKey::Right) => to(Zone::More),
        (Zone::More, TvKey::Left) if over.rate => to(Zone::Rate),
        (Zone::Rate | Zone::More, TvKey::Left) => to(Zone::Play),
        (Zone::Play, TvKey::Left) => return None,
        (Zone::Play | Zone::Rate | Zone::More, TvKey::Down | TvKey::NextPage) => to(Zone::Cards),
        (Zone::Play | Zone::Rate | Zone::More, _) => at,
        (Zone::Cards, TvKey::Left) if card == 0 => return None,
        (Zone::Cards, TvKey::Left) => (shelf, card - 1, zone),
        (Zone::Cards, TvKey::Right) => (shelf, (card + 1).min(last(shelf)), zone),
        (Zone::Cards, TvKey::Up) if shelf == 0 => to(Zone::Play),
        (Zone::Cards, TvKey::Up | TvKey::PrevPage) => (shelf.saturating_sub(1), card, zone),
        (Zone::Cards, TvKey::Down | TvKey::NextPage) => {
            ((shelf + 1).min(lens.len().saturating_sub(1)), card, zone)
        }
        (Zone::Cards, TvKey::Ok | TvKey::Play | TvKey::Menu) => at,
    })
}
/// The picks in a steady order: the pool is re-ranked as titles, progress and metadata
/// arrive in the first minute, and on a shelf that moves the remote's neighbours change
/// under it. Titles already shown keep their order; new ones join at the end.
fn steady(shown: &[String], mut films: Vec<Film>) -> Vec<Film> {
    if shown.is_empty() {
        return films;
    }
    let place: HashMap<&str, usize> = shown
        .iter()
        .enumerate()
        .map(|(i, k)| (k.as_str(), i))
        .collect();
    // A stable sort keeps the pool's own order among the new titles.
    films.sort_by_key(|m| place.get(m.key().as_str()).copied().unwrap_or(usize::MAX));
    films
}
/// The Library's newest first, but for the titles that were on the shelf already: a mark makes
/// one the newest, and the remote on it must not be taken to the front of the row.
fn in_place(shown: &mut Vec<String>, films: Vec<Film>) -> Vec<Film> {
    let (there, new): (Vec<Film>, Vec<Film>) =
        films.into_iter().partition(|m| shown.contains(&m.key()));
    let films: Vec<Film> = new.into_iter().chain(steady(shown, there)).collect();
    *shown = films.iter().map(|m| m.key()).collect();
    films
}
/// Each title once, however many add-ons list it.
fn once(films: impl Iterator<Item = Film>) -> Vec<Film> {
    let mut seen: HashSet<(String, String)> = HashSet::new();
    films
        .filter(|m| seen.insert((m.kind.clone(), m.id.clone())))
        .collect()
}
impl Channels {
    /// Build the shelves again on the next frame (what they hold changed out of sight).
    pub(in crate::app) fn rebuild(&mut self) {
        self.shelves = None;
    }
    /// The room's picture hides the whole screen: nothing under it needs to be drawn.
    pub(super) fn covers(&self, ctx: &Context) -> bool {
        self.covered && ctx.cumulative_pass_nr() <= self.painted + 1
    }
    /// Back on Home: return to the first card of the first shelf. `false` when already there.
    pub(in crate::app) fn home(&mut self, first: Option<&str>) -> bool {
        let Some(first) = first else {
            return false;
        };
        const HOME: Where = (Page::Home, 0);
        if self.zone_of.insert(HOME, Zone::Cards).unwrap_or_default() != Zone::Cards {
            return true;
        }
        let at_first = self.shelf_of.get(&HOME).is_none_or(|(s, _)| s == first)
            && self
                .card_of
                .get(&(HOME, first.to_owned()))
                .is_none_or(|c| *c == 0);
        if at_first {
            return false;
        }
        self.shelf_of.insert(HOME, (first.to_owned(), 0));
        self.card_of.insert((HOME, first.to_owned()), 0);
        true
    }
}
/// The shelf the remote was left on: found by name, or, when that shelf is gone (a saved shelf
/// no live one replaced, a Library shelf emptied), the one that now stands where it stood.
fn remembered_shelf(shelves: &[Shelf], left: Option<&(String, usize)>) -> usize {
    left.map_or(0, |(name, at)| {
        shelves
            .iter()
            .position(|s| &s.name == name)
            .unwrap_or_else(|| (*at).min(shelves.len().saturating_sub(1)))
    })
}
/// The facts of a film on one line: the rating (drawn after an amber star), year, genre,
/// runtime, and what is left when it is under way.
/// `meta` fills in what the catalog's entry lacks (a search result knows little more than a year).
/// `known` is IMDb's rating where the title's details have come.
pub(super) fn fact_line(
    m: &Media,
    meta: Option<&TitleMeta>,
    known: Option<&str>,
) -> (Option<String>, Vec<String>) {
    let listed = m.raw.get("imdbRating").and_then(|v| v.as_str());
    let rating = [known, listed, meta.map(|t| t.rating.as_str())]
        .into_iter()
        .flatten()
        .find(|s| !s.is_empty())
        .map(str::to_owned);
    let mut rest = Vec::new();
    if let Some(y) = m.first_year() {
        rest.push(y.to_string());
    }
    if let Some(g) = m.genres.first().or(meta.and_then(|t| t.genres.first())) {
        rest.push(say(g).to_owned());
    }
    let runtime = m.raw["runtime"].as_str().filter(|s| !s.is_empty());
    let more = meta.map(|t| t.runtime.as_str()).filter(|s| !s.is_empty());
    if let Some(rt) = runtime.or(more) {
        rest.push(rt.to_owned());
    } else if m.kind == "series" {
        rest.push(tr!("Series").to_owned());
    }
    (rating, rest)
}
/// The key [`App::tv_back`] asks under.
#[cfg(feature = "webos")]
const LEAVING: &str = "leave";
/// How dark the room is behind the words, from the left edge to the right one: a headline's end
/// about the middle of the screen, a person's stand beside their portrait and go on much farther.
pub(super) const HEADLINE: [(f32, f32); 4] = [(0., 0.9), (0.3, 0.76), (0.6, 0.26), (1., 0.04)];
const BESIDE_PORTRAIT: [(f32, f32); 4] = [(0., 0.92), (0.5, 0.8), (0.76, 0.64), (1., 0.34)];

impl App {
    /// Leaves the app once the card [`Self::tv_back`] opened says so.
    #[cfg(feature = "webos")]
    pub(super) fn tv_leave(&self, ctx: &Context) {
        if tv_confirm::take_answer(ctx, LEAVING) == Some(true) {
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }
    }
    /// Something over the page has the remote: a menu, the sources sheet, the trailer
    /// theatre, the shortcuts or an add-on link's dialog.
    pub(in crate::app) fn tv_overlay(&self) -> bool {
        self.sources.is_some()
            || self.tv.choice.is_some()
            || self.tv.menu.is_some()
            || self.tv.confirm.is_some()
            || self.theatre.is_some()
            || self.shortcuts_open
            || self.in_full.is_some()
            || self.addon_link.is_some()
    }
    /// Back on a television once nothing is open over the page: a section goes Home; Home
    /// returns to its first card, then leaves the app.
    pub(super) fn tv_back(&mut self) {
        if self.page != Page::Home {
            self.go(Page::Home);
            return;
        }
        let first = match &self.tv.channels.shelves {
            Some((_, Page::Home, shelves)) => shelves.first().map(|s| s.name.clone()),
            _ => None,
        };
        let stepped_back = self.tv.channels.active && self.tv.channels.home(first.as_deref());
        // Already home and at the start: the remote's Back leaves the app, as on any TV app.
        #[cfg(target_os = "android")]
        if !stepped_back {
            crate::android::move_to_back();
        }
        // An LG television shows its last input then, often a black one: it asks first, and the
        // Backs that led here cannot answer.
        #[cfg(feature = "webos")]
        if !stepped_back {
            let ask =
                tv_confirm::Ask::new(LEAVING, tr!("Leave Veylo?"), tr!("Leave")).no(tr!("Stay"));
            tv_confirm::ask(&self.jobs.1, ask);
        }
        #[cfg(not(any(target_os = "android", feature = "webos")))]
        let _ = stepped_back;
    }
    /// The shelves the Channels screen shows for the page, or `None` when the page is not
    /// a Channels page or has nothing yet (the ordinary page shows its loading state).
    pub(super) fn tv_shelves(&mut self) -> Option<Arc<Vec<Shelf>>> {
        if self.page != Page::Library {
            self.tv.channels.kept_order.clear();
        }
        if self.detail.is_some() {
            return None;
        }
        if let Some(place) = &self.place {
            return (!place.shelves.is_empty()).then(|| place.shelves.clone());
        }
        if !matches!(self.page, Page::Home | Page::Library | Page::Picks) {
            return None;
        }
        let programme = if self.page != Page::Library {
            Some(match &self.programme {
                Some(p) => p.clone(),
                None => {
                    let built = Arc::new(self.build_programme());
                    self.programme = Some(built.clone());
                    built
                }
            })
        } else {
            None
        };
        // Shelves are rebuilt only when what they are made of changes: a new programme (each
        // build is numbered), the library or the history, the shortlist or the Library's options.
        let stamp = programme.as_ref().map_or(
            (
                self.library.revision() ^ self.viewing_history.revision().rotate_left(32),
                // A download that finished or was removed changes the Downloads shelf.
                self.tv.library.stamp() as u64 ^ backend::downloads_revision() << 8,
            ),
            |p| (p.build, self.duel.shortlist.len() as u64),
        );
        if let Some((was, page, shelves)) = &self.tv.channels.shelves {
            if *was == stamp && *page == self.page {
                return (!shelves.is_empty()).then(|| shelves.clone());
            }
        }
        let shelves = Arc::new(match programme {
            Some(p) if self.page == Page::Picks => self.picks_shelves(&p.pool),
            Some(p) => {
                let mut v = Vec::new();
                // What is under way comes first: one press on Play goes on with it.
                if !p.resume.is_empty() {
                    v.push(Shelf {
                        name: word!("Continue watching").into(),
                        films: p.resume.clone(),
                        wide: true,
                    });
                }
                if !p.pool.is_empty() {
                    let films = steady(&self.tv.channels.picks_order, p.pool.clone());
                    self.tv.channels.picks_order = films.iter().map(|m| m.key()).collect();
                    v.push(Shelf {
                        name: word!("Picks for you").into(),
                        films,
                        wide: false,
                    });
                }
                for (name, films) in &p.shelves {
                    v.push(Shelf {
                        name: name.clone(),
                        films: films.clone(),
                        wide: false,
                    });
                }
                v
            }
            None => self.library_shelves(),
        });
        self.tv.channels.shelves = Some((stamp, self.page, shelves.clone()));
        (!shelves.is_empty()).then_some(shelves)
    }
    /// The Library as shelves: what is under way, what was kept, liked and watched.
    fn library_shelves(&mut self) -> Vec<Shelf> {
        let going = self.going();
        let listed =
            |keep: &dyn Fn(&Media) -> bool| once(self.library.iter().filter(|m| keep(m)).cloned());
        let (saved, liked) = (listed(&|m| m.saved), listed(&|m| m.liked > 0));
        let history = self.viewing_history.iter();
        let watched = history.filter_map(|s| self.kept(&s.media.kind, &s.media.id));
        let watched = watched.filter(|m| !backend::in_progress(m)).cloned();
        let watched: Films = once(watched).into_iter().take(60).collect();
        // Those on their way first: they are the ones there is something to do about.
        let coming = backend::active_downloads().into_iter().map(|d| d.media);
        let here = backend::list_downloads()
            .into_iter()
            .map(|d| Arc::new(d.media));
        let downloads = once(coming.chain(here).map(|m| self.known(&m)));
        // A title that is marked stays where it is on its shelf.
        let mut kept =
            |name, films| in_place(self.tv.channels.kept_order.entry(name).or_default(), films);
        let (saved, liked) = (kept("Saved", saved), kept("Liked", liked));
        // Sort and filter (MENU): Continue watching keeps the order it was watched in.
        let o = self.tv.library;
        [
            (word!("Continue watching"), o.apply(going, true), true),
            (word!("Saved"), o.apply(saved, false), false),
            (word!("Liked"), o.apply(liked, false), false),
            (word!("Watched"), o.apply(watched, false), false),
            (tv_library::DOWNLOADS, o.apply(downloads, false), false),
        ]
        .into_iter()
        .filter(|(_, films, _)| !films.is_empty())
        .map(|(name, films, wide)| Shelf {
            name: name.into(),
            films,
            wide,
        })
        .collect()
    }
    /// Draw the Channels screen. `keys` is false while a sheet, a menu or the spine has
    /// the remote: the screen then neither moves nor takes the focus.
    pub(super) fn tv_channels(&mut self, ui: &mut Ui, screen: Rect, shelves: &[Shelf], keys: bool) {
        let ctx = ui.ctx().clone();
        let u = unit(&ctx);
        let page: Where = (self.page, self.place.as_ref().map_or(0, |p| p.id));
        // Somebody's page: who they are stands where a title's headline and actions do.
        let person = self.place.as_ref().and_then(|p| p.person()).cloned();
        let now = ctx.input(|i| i.time);
        let still = self.reduce_motion || self.software_ui;
        let pointing = self.tv_pointing(&ctx);
        // Where the remote was left on this page.
        let left = self
            .tv
            .channels
            .shelf_of
            .get(&page)
            .filter(|_| self.tv.channels.moved.contains(&page));
        let mut shelf = remembered_shelf(shelves, left);
        let card_at = |c: &Channels, s: usize| {
            c.card_of
                .get(&(page, shelves[s].name.clone()))
                .copied()
                .unwrap_or(0)
                .min(shelves[s].films.len().saturating_sub(1))
        };
        let mut card = card_at(&self.tv.channels, shelf);
        let mut zone = self
            .tv
            .channels
            .zone_of
            .get(&page)
            .copied()
            .unwrap_or_default();
        let over = Over {
            rate: self.on(Page::Picks),
            person: person.is_some(),
        };
        // Over a person's shelves there is something to press when their words were cut short.
        if over.person && !self.tv.channels.cut {
            zone = Zone::Cards;
        }
        let rate_id = Id::unique(("tv-rate", page));
        let more_id = Id::unique(("tv-more", page));
        let card_id =
            |s: usize, m: &Media| Id::unique(("tv-card", page, &shelves[s].name, m.key()));
        let play_id = Id::unique(("tv-play", page));
        // The focus egui holds (a click, the pointer leaving, a return from a title) wins.
        if let Some(f) = ctx.memory(|m| m.focused()) {
            if f == play_id {
                zone = Zone::Play;
            } else if f == rate_id && over.rate {
                zone = Zone::Rate;
            } else if f == more_id {
                zone = Zone::More;
            } else if let Some(i) = shelves[shelf]
                .films
                .iter()
                .position(|m| card_id(shelf, m) == f)
            {
                zone = Zone::Cards;
                // A remote nobody touched yet is on the first one, whatever came before the one
                // it was on (the series that go on are known a moment after the films).
                let i = if self.tv.channels.moved.contains(&page) {
                    i
                } else {
                    0
                };
                if i != card {
                    // The shelf changed under the remote (one that arrived later took a film
                    // this one listed too): the row stands where its film is, without a slide.
                    let row = Id::unique(("tv-row", page, &shelves[shelf].name));
                    glide(&ctx, row, i as f32, 0.);
                }
                card = i;
            }
        }
        // The pointer went from over a control: the remote goes on from it.
        if self.tv_dropped(&ctx, play_id) {
            zone = Zone::Play;
        } else if self.tv_dropped(&ctx, rate_id) {
            zone = Zone::Rate;
        } else if self.tv_dropped(&ctx, more_id) {
            zone = Zone::More;
        } else if let Some(i) =
            (shelves[shelf].films.iter()).position(|m| self.tv_dropped(&ctx, card_id(shelf, m)))
        {
            (zone, card) = (Zone::Cards, i);
            self.tv.channels.moved.insert(page);
        }
        self.tv.channels.dial.arrive(page, now);
        // What was asked where the remote is: OK, Play or MENU.
        let mut act = None;
        let was_at = (shelf, card);
        if keys {
            let lens: Vec<usize> = shelves.iter().map(|s| s.films.len()).collect();
            // A number key goes straight to its shelf.
            enum Ask {
                Key(TvKey, bool),
                Shelf(usize),
            }
            let number = tv_dial::asked(&ctx).filter(|to| *to < lens.len());
            let presses = self.tv.keys.take_all(&ctx).into_iter();
            self.tv.keys.claim();
            let asks = presses.map(|(key, again)| Ask::Key(key, again));
            let asks: Vec<Ask> = asks.chain(number.map(Ask::Shelf)).collect();
            if !asks.is_empty() {
                self.tv.channels.moved.insert(page);
            }
            for ask in asks {
                // Also at the ends, where nothing moves: the names say why.
                let along = matches!(ask, Ask::Key(TvKey::Left | TvKey::Right, _));
                if zone == Zone::Cards && !along {
                    self.tv.channels.dial.show(now);
                }
                let to = match ask {
                    Ask::Shelf(to) => Some((to, card, Zone::Cards)),
                    Ask::Key(key @ (TvKey::Ok | TvKey::Play | TvKey::Menu), _) => {
                        act = Some(key);
                        continue;
                    }
                    Ask::Key(key, again) => {
                        let to = step(&lens, (shelf, card, zone), key, over);
                        // (Run back along the row with Left held, the remote stops at its start.)
                        self.tv.channels.open_spine |= to.is_none() && !again;
                        to
                    }
                };
                let Some((s, c, z)) = to else {
                    continue;
                };
                if over.person && z != Zone::Cards && !self.tv.channels.cut {
                    continue;
                }
                if s != shelf {
                    // Each shelf keeps its own place.
                    self.tv
                        .channels
                        .card_of
                        .insert((page, shelves[shelf].name.clone()), c);
                    let dir = if s > shelf { 1. } else { -1. };
                    self.tv.channels.switch = (!still).then_some((shelf, dir, now));
                    shelf = s;
                    card = card_at(&self.tv.channels, s);
                } else {
                    card = c;
                }
                zone = z;
            }
        }
        let ok = act == Some(TvKey::Ok);
        let films = &shelves[shelf].films;
        card = card.min(films.len().saturating_sub(1));
        let focused = films[card].clone();
        // The last way the remote went, also when the room follows it a moment later.
        let went = {
            let id = Id::unique("tv-went");
            let sign = |to: usize, from: usize| (to as f32 - from as f32).signum();
            let now = match (shelf, card) {
                at if at == was_at => None,
                (s, _) if s != was_at.0 => Some(vec2(0., sign(s, was_at.0))),
                (_, c) => Some(vec2(sign(c, was_at.1), 0.)),
            };
            ctx.data_mut(|d| {
                let kept = d.get_temp_mut_or_default::<Vec2>(id);
                if let Some(way) = now {
                    *kept = way;
                }
                *kept
            })
        };
        // The room follows the remote once it rests.
        let key = focused.key();
        let resting = match &self.tv.channels.resting {
            Some((k, at)) if *k == key => *at,
            _ => {
                self.tv.channels.resting = Some((key.clone(), now));
                now
            }
        };
        // A page just opened shows its own title at once, never the last page's.
        let fresh = self.tv.channels.stage_on.replace(page) != Some(page);
        let settled = fresh || self.tv.channels.stage.is_none() || now - resting >= SETTLE;
        if zone == Zone::Cards {
            self.dwell(&ctx, &focused);
        }
        if settled {
            if self
                .tv
                .channels
                .stage
                .as_ref()
                .is_none_or(|s| s.key() != key)
            {
                self.tv.channels.stage = Some(focused.clone());
                self.tv.channels.went = went;
            }
        } else {
            ctx.request_repaint_after(Duration::from_secs_f64(SETTLE - (now - resting)));
        }
        let stage = self.tv.channels.stage.clone().unwrap_or(focused.clone());
        if now - resting >= AHEAD {
            self.look_ahead(&ctx, shelves, shelf, card);
        } else {
            ctx.request_repaint_after(Duration::from_secs_f64(AHEAD - (now - resting)));
        }
        let p = ui.painter_at(screen);
        let shade = if person.is_some() {
            &BESIDE_PORTRAIT
        } else {
            &HEADLINE
        };
        self.tv_room(
            &ctx,
            &p,
            screen,
            &stage,
            now,
            still,
            shade,
            person.is_none(),
        );
        tv_light::ground(&p);
        let lamp = self.accent;
        let at = |x: f32, y: f32| pos2(screen.left() + x * u, screen.top() + y * u);

        // ---- The title: logo or name, facts, two lines of synopsis, Play.
        let left = LEFT;
        let f = self.known(&stage);
        let mut y = at(0., 0.).y;
        match (&person, &self.place) {
            (Some(who), _) => {
                let more = Some((play_id, zone == Zone::Play && !pointing));
                let (cut, pressed) = self.tv_person(&ctx, ui, screen, who, more);
                self.tv.channels.cut = cut;
                if cut && (pressed || ok && zone == Zone::Play) {
                    self.in_full = Some(chrome::InFull {
                        title: who.name.clone(),
                        words: who.bio.clone(),
                        code: None,
                    });
                }
            }
            (None, place) => {
                self.motion.mark(&p, Part::Words(0));
                if let Some(name) = place.as_ref().map(|p| p.name().to_owned()) {
                    self.tv_kicker(&p, screen, &name);
                }
                let meta = self.stage_meta(&stage);
                y = self.tv_headline(&ctx, &p, screen, &stage, meta.as_deref(), 112., 2, true);
            }
        }
        y += 28. * u;
        if person.is_none() {
            let (label, episode) = self.play_of(&stage, &f);
            let name = format!("{label} {}", stage.key());
            self.motion.stay(&p, name, pos2(at(left, 0.).x, y));
            let wide = tv_pill_width(&p, &label, u);
            let wide = glide(&ctx, Id::unique("tv-play-width"), wide, 0.2);
            let play_rect = Rect::from_min_size(pos2(at(left, 0.).x, y), vec2(wide, 72. * u));
            let play = ui.interact(play_rect, play_id, Sense::click());
            play.widget_info(|| WidgetInfo::labeled(Role::Button, true, &label));
            tv_pill(
                &p,
                play_rect,
                &label,
                lamp,
                zone == Zone::Play && !pointing,
                pointing && play.hovered(),
                u,
            );
            if play.clicked() || ok && zone == Zone::Play {
                zone = Zone::Play;
                self.play_here(&f, episode.clone());
            }
            self.motion.mark(&p, Part::Words(1));
            let mut row_end = play_rect.right();
            // Picks: Rate, which opens the one-title-at-a-time rating (see `tv_picks`).
            if over.rate {
                let label = tr!("Rate titles");
                let r = Rect::from_min_size(
                    pos2(play_rect.right() + 24. * u, y),
                    vec2(tv_pill_width(&p, label, u), 72. * u),
                );
                let rate = ui.interact(r, rate_id, Sense::click());
                rate.widget_info(|| WidgetInfo::labeled(Role::Button, true, label));
                let lit = zone == Zone::Rate && !pointing;
                tv_glass_pill(&p, r, label, lit, pointing && rate.hovered(), u);
                if rate.clicked() || ok && zone == Zone::Rate {
                    zone = Zone::Rate;
                    self.tv_rate_open(&ctx);
                }
                row_end = r.right();
            }
            // The card's own actions (and the Library's order).
            let c = pos2(row_end + (24. + ORB / 2.) * u, play_rect.center().y);
            let hit = Rect::from_center_size(c, Vec2::splat(ORB * u));
            let more = ui.interact(hit, more_id, Sense::click());
            more.widget_info(|| WidgetInfo::labeled(Role::Button, true, tr!("More")));
            let on = match pointing {
                true => more.hovered(),
                false => zone == Zone::More,
            };
            let lit = f32::from(u8::from(on));
            let r = orb_beside(&p, c, &icons::MORE, tr!("More"), lit, lamp, u);
            if on {
                tv_light::rest(&p, r, r.height() / 2., lamp);
            }
            if more.clicked() || ok && zone == Zone::More {
                zone = Zone::More;
                self.tv_menu_open(focused.clone(), &shelves[shelf].name);
            }
        }

        // ---- The shelf: its name, its neighbours' names, the row.
        self.motion.mark(&p, Part::Words(2));
        let ease = |t: f64| ease_out((t / SWITCH) as f32);
        let switching = self
            .tv
            .channels
            .switch
            .filter(|(_, _, t0)| now - t0 < SWITCH);
        if switching.is_some() {
            ctx.request_repaint();
        } else {
            self.tv.channels.switch = None;
        }
        let mut rows: Vec<(usize, f32, f32)> = vec![(shelf, 0., 1.)];
        if let Some((from, dir, t0)) = switching {
            let e = ease(now - t0);
            rows[0] = (shelf, dir * 56. * (1. - e), e);
            if from < shelves.len() {
                rows.push((from, -dir * 56. * e, 1. - e));
            }
        }
        let mut open = (ok && zone == Zone::Cards).then(|| focused.clone());
        let mut jump: Option<usize> = None;
        // The card under the pointer, while one is in hand: Play and MENU are for it.
        let mut under: Option<Film> = None;
        // The Downloads shelf says of those on their way how far they have come.
        let library = self.on(Page::Library);
        let coming = match library && shelves[shelf].name == tv_library::DOWNLOADS {
            true => backend::active_downloads(),
            false => vec![],
        };
        if coming.iter().any(|d| d.failed().is_none()) {
            ctx.request_repaint_after(Duration::from_secs(1));
        }
        // A card the pointer clicked becomes the remote's card, so Back from its page lands on it.
        let mut clicked: Option<usize> = None;
        for &(s, dy, alpha) in &rows {
            let row = &shelves[s];
            let size = card_size(row.wide);
            let mut p = p.clone();
            p.multiply_opacity(alpha);
            // The shelf's name.
            let name = p.text(
                at(left, SHELF_NAME_Y + dy),
                Align2::LEFT_CENTER,
                say(&row.name),
                head(34. * u),
                WHITE,
            );
            // The headline is the person's: the title under the remote is named here.
            if let Some(m) = person
                .as_ref()
                .and(row.films.get(card))
                .filter(|_| s == shelf)
            {
                let line = [m.title().into_owned(), m.year.clone()]
                    .into_iter()
                    .filter(|w| !w.is_empty())
                    .collect::<Vec<_>>()
                    .join("  ·  ");
                let g = limited(&p, &line, strong(26. * u), white(0.74), 900. * u, 1);
                p.galley(
                    pos2(name.right() + 32. * u, name.center().y - g.size().y / 2.),
                    g,
                    white(0.74),
                );
            }
            let offset = if s == shelf {
                glide(
                    &ctx,
                    Id::unique(("tv-row", page, &row.name)),
                    card as f32,
                    SLIDE,
                )
            } else {
                card_at(&self.tv.channels, s) as f32
            };
            // Cards from the one leaving on the left to the first past the right edge.
            let first = (offset.floor() as usize).saturating_sub(1);
            let clip = Rect::from_min_max(at(left - 60., 0.), screen.max);
            let p = p.with_clip_rect(clip);
            for (i, m) in row.films.iter().enumerate().skip(first) {
                let x = left + card_x(i, offset, row.wide);
                if x > 1920. + 40. {
                    break;
                }
                // A card leaving on the left fades as it goes.
                let fade = if (i as f32) < offset {
                    (1. - (offset - i as f32)).clamp(0., 1.)
                } else {
                    1.
                };
                if fade <= 0.01 {
                    continue;
                }
                let r = Rect::from_min_size(at(x, ROW_TOP + dy), size * u);
                let id = card_id(s, m);
                let resp = (s == shelf).then(|| ui.interact(r, id, Sense::click()));
                if let Some(resp) = &resp {
                    resp.widget_info(|| {
                        WidgetInfo::labeled(Role::Button, true, m.title().into_owned())
                    });
                    if resp.clicked() {
                        open = Some(m.clone());
                        clicked = Some(i);
                    }
                }
                let on = s == shelf && i == card && zone == Zone::Cards && !pointing;
                let over_it = pointing && resp.as_ref().is_some_and(|r| r.hovered());
                if over_it {
                    under = Some(m.clone());
                }
                let hot = s == shelf && (on || over_it);
                let lift = if still {
                    if hot {
                        1.
                    } else {
                        0.
                    }
                } else {
                    ctx.animate_bool_with_time(id.with("tv-lift"), hot, SLIDE)
                };
                let mut p = p.clone();
                p.multiply_opacity(fade);
                let from = motion::painted(&ctx, p.layer_id());
                let card_on = self.tv_card(&ctx, &p, r, m, row.wide, lift, lamp, u);
                if s != shelf {
                    continue;
                }
                if let Some(job) = coming.iter().find(|d| same(&d.media, m)) {
                    tv_library::coming(&p, card_on.pane.rect, card_on.pane.radius, job, lamp, u);
                }
                if hot {
                    // The light keeps the row's first place while the cards run under it.
                    let x = left + card_x(i, card as f32, row.wide);
                    let seat = Rect::from_min_size(at(x, ROW_TOP), size * u);
                    let seat = grown(seat, FOCUS_SCALE);
                    tv_light::rest(&p, seat, card_on.pane.radius, card_on.glow);
                }
                let here = i == card && !pointing;
                if hot || here || self.motion.awaits(|| m.key()) {
                    self.motion.card(&p, &m.key(), card_on.pane, from);
                }
            }
            if s == shelf {
                // The next shelf, named under the row where the eye goes down to it.
                if let Some(next) = shelves.get(s + 1) {
                    let y = at(0., ROW_TOP + size.y + 46. + dy).y;
                    let x = at(left, 0.).x;
                    let g =
                        p.layout_no_wrap(say(&next.name).to_owned(), strong(24. * u), white(0.7));
                    let r =
                        Rect::from_min_max(pos2(x, y - 20. * u), pos2(x + g.size().x, y + 20. * u));
                    p.galley(pos2(x, y - g.size().y / 2.), g, white(0.7));
                    if ui
                        .interact(r, Id::unique(("tv-shelf-down", page)), Sense::click())
                        .clicked()
                    {
                        jump = Some(s + 1);
                    }
                }
            }
        }
        // Holding OK opens a card's menu where there is no key for it.
        if under.is_some() || !pointing && zone == Zone::Cards {
            self.tv.keys.has_menu();
        }
        self.motion.mark(&p, Part::Words(3));
        let names: Vec<&str> = shelves.iter().map(|s| say(&s.name)).collect();
        if let Some(to) = self.tv_dial(
            ui,
            screen,
            Id::unique(("tv-dial", page)),
            &names,
            shelf,
            still,
        ) {
            jump = Some(to);
            zone = Zone::Cards;
        }
        if clicked.is_some() || jump.is_some() {
            self.tv.channels.moved.insert(page);
        }
        if let Some(i) = clicked {
            card = i;
            zone = Zone::Cards;
        }
        if let Some(s) = jump.filter(|s| *s != shelf) {
            self.tv.channels.dial.show(now);
            self.tv
                .channels
                .card_of
                .insert((page, shelves[shelf].name.clone()), card);
            let dir = if s > shelf { 1. } else { -1. };
            self.tv.channels.switch = (!still).then_some((shelf, dir, now));
            shelf = s;
            card = card_at(&self.tv.channels, s);
            ctx.request_repaint();
        }
        // The focus follows the remote, unless something else has the keys.
        if keys && !self.tv.pointer.on {
            let want = match zone {
                Zone::Play => play_id,
                Zone::Rate => rate_id,
                Zone::More => more_id,
                Zone::Cards => card_id(shelf, &shelves[shelf].films[card]),
            };
            if ctx.memory(|m| m.focused()) != Some(want) {
                ctx.memory_mut(|m| m.request_focus(want));
            }
        }
        // Remember where the remote is.
        let c = &mut self.tv.channels;
        c.zone_of.insert(page, zone);
        c.shelf_of
            .insert(page, (shelves[shelf].name.clone(), shelf));
        c.card_of.insert((page, shelves[shelf].name.clone()), card);
        match (act, open) {
            // The remote's Play plays the card, or the title on show from the buttons over it.
            // (Which episode of a series: Play finds out.)
            (Some(TvKey::Play), _) => {
                let shown = if zone == Zone::Cards { focused } else { stage };
                self.play_here(&under.unwrap_or(shown), None);
            }
            (Some(TvKey::Menu), _) => {
                self.tv_menu_open(under.unwrap_or(focused), &shelves[shelf].name);
            }
            (_, Some(m)) => {
                // A finished download plays from this device.
                let download = library && shelves[shelf].name == tv_library::DOWNLOADS;
                if !(download && self.tv_play_download(&m)) {
                    self.open(m);
                }
            }
            _ => {}
        }
    }
    /// The title's headline at the upper left: its logo (or name) in a fixed slot so nothing
    /// below moves when it arrives, the facts line and `lines` of synopsis. Returns where the
    /// synopsis ends. `left_in_facts` adds "1 h 12 min left" to the facts when under way.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn tv_headline(
        &mut self,
        ctx: &Context,
        p: &Painter,
        screen: Rect,
        stage: &Film,
        meta: Option<&TitleMeta>,
        top: f32,
        lines: usize,
        left_in_facts: bool,
    ) -> f32 {
        let u = unit(ctx);
        let left = LEFT;
        let at = |x: f32, y: f32| pos2(screen.left() + x * u, screen.top() + y * u);
        let (mark, hold) = self.title_mark(ctx, stage, meta);
        let from = motion::painted(ctx, p.layer_id());
        let logo = mark.as_ref().map(egui::TextureHandle::id);
        let slot = vec2(640., 170.) * u;
        let mut y = at(0., top).y;
        // On its way to its page and back the title stays: only its place changes.
        let name = format!("title {}", stage.key());
        self.motion.stay(p, name, pos2(at(left, 0.).x, y));
        if hold {
            y += slot.y;
        } else if let Some(tex) = mark {
            let size = tex.resolution_vec2() * (slot / tex.resolution_vec2()).min_elem();
            // Held to the bottom of the slot, so the facts never move.
            let r = Rect::from_min_size(at(left, top) + vec2(0., slot.y - size.y), size);
            p.image(tex.id(), r, art::full(), C::WHITE);
            self.motion.name(p, stage.key(), r, from);
            y += slot.y;
        } else {
            let mut size = 72.;
            let name = loop {
                let mut job = heading(&stage.title(), display(size * u), WHITE);
                job.wrap.max_width = 900. * u;
                job.wrap.max_rows = 2;
                job.sections[0].format.line_height = Some((size * 1.02 * u).round());
                let g = p.layout_job(job);
                if (!g.elided && g.size().y <= slot.y) || size <= 48. {
                    break g;
                }
                size -= 4.;
            };
            p.galley(
                pos2(at(left, 0.).x, y + slot.y - name.size().y),
                name,
                WHITE,
            );
            y += slot.y;
        }
        y += 24. * u;
        let way = std::mem::take(&mut self.tv.channels.went);
        let what = Id::unique((stage.key(), logo, hold));
        self.motion.tell(p, 0, from, what, way, u);
        let from = motion::painted(ctx, p.layer_id());
        let f = self.known(stage);
        let extra = self.extra_shared(stage);
        let known = extra.as_deref().and_then(|a| a.rating.as_deref());
        let (rating, mut rest) = fact_line(stage, meta, known);
        if left_in_facts && backend::in_progress(&f) {
            if let Some(left) = backend::remaining_label(&f) {
                rest.push(left);
            }
        }
        let size = 26. * u;
        let mut x = at(left, 0.).x;
        let mid = y + 18. * u;
        if let Some(r) = &rating {
            icons::paint(
                p,
                Rect::from_center_size(pos2(x + 12. * u, mid), Vec2::splat(24. * u)),
                &icons::STAR,
                AMBER,
                true,
            );
            x += 32. * u;
            let g = p.layout_no_wrap(r.clone(), strong(size), WHITE);
            let w = g.size().x;
            p.galley(pos2(x, mid - g.size().y / 2.), g, WHITE);
            x += w;
        }
        for (i, word) in rest.iter().enumerate() {
            if i > 0 || rating.is_some() {
                p.circle_filled(pos2(x + 14. * u, mid), 2.5 * u, white(0.5));
                x += 28. * u;
            }
            let g = p.layout_no_wrap(word.clone(), strong(size), white(0.86));
            let w = g.size().x;
            p.galley(pos2(x, mid - g.size().y / 2.), g, white(0.86));
            x += w;
        }
        y += 36. * u + 14. * u;
        let what = Id::unique((stage.key(), rating.is_some(), rest.len()));
        self.motion.tell(p, 1, from, what, way, u);
        self.motion.mark(p, Part::Words(0));
        let from = motion::painted(ctx, p.layer_id());
        let synopsis = self.synopsis(ctx, stage, meta);
        if !synopsis.is_empty() {
            let body = copy(
                p,
                &synopsis,
                FontId::proportional(26. * u),
                SYNOPSIS,
                860. * u,
                lines,
                1.4,
            );
            p.galley(pos2(at(left, 0.).x, y), body, SYNOPSIS);
        }
        let what = Id::unique((stage.key(), synopsis.is_empty()));
        self.motion.tell(p, 2, from, what, way, u);
        y + lines as f32 * 36.4 * u
    }
    /// The room: the title's picture over the whole screen, cross-faded from the last one,
    /// shaded from the left (`across`, as far as there are words) and from below so the type and
    /// the shelf read on any frame. `opens`: it is the picture the page opens with, which grows
    /// out of the card that was pressed (see `motion`).
    #[allow(clippy::too_many_arguments)]
    pub(super) fn tv_room(
        &mut self,
        ctx: &Context,
        p: &Painter,
        screen: Rect,
        m: &Film,
        now: f64,
        still: bool,
        across: &[(f32, f32); 4],
        opens: bool,
    ) {
        self.motion.mark(p, Part::Room);
        let flight = self.motion.flight(screen, 0.).filter(|_| opens);
        // Decoded no wider than the screen: a 1080p set never holds a 4K picture. Along the
        // shelves it passes in a moment and a lighter one does; its own page has the full one.
        let most = if self.detail.is_some() { 1920. } else { 1280. };
        let wide = (screen.width() * ctx.pixels_per_point())
            .round()
            .clamp(960., most) as u32;
        let url = self.room_picture(ctx, m);
        let url = if self.art.unavailable(&url, wide) && !m.poster.is_empty() {
            m.poster.as_str()
        } else {
            &url
        };
        let c = &mut self.tv.channels;
        let pass = ctx.cumulative_pass_nr();
        if pass > c.painted + 1 {
            c.picture = None;
            c.under = None;
        }
        c.painted = pass;
        if c.wanted.0 != url {
            c.wanted = (url.to_owned(), now);
        }
        if let Some(card) = flight.as_ref().and_then(|f| f.card.clone()) {
            // The card's own picture grows, until the page's is there to come up over it.
            c.picture = card.picture.map(|t| (t, card.keep));
            c.under = None;
            c.risen = 0.;
        }
        let mut ready = self.art.get(ctx, url, wide);
        if ready.is_none() && now - c.wanted.1 > GLIMPSE {
            // Not here yet: the smallest copy (15 KB) comes at once, and sharpens when it does.
            ready = self.art.get(ctx, url, 300);
        }
        if flight.as_ref().is_some_and(|f| f.alone) {
            // The card's picture first.
        } else if let Some((tex, _)) = ready {
            if c.picture.as_ref().is_none_or(|(t, _)| t.id() != tex.id()) {
                let keep = vec2(self.art.scene(&tex).focus.x, 0.3);
                let old = c.picture.replace((tex, keep));
                if old.is_none() {
                    c.risen = now;
                }
                c.under = old.filter(|_| !still).map(|(t, f)| (t, f, now));
            }
        } else if c.picture.is_some() {
            // Never one title's picture behind another's name: with none of its own (or one
            // that is slow to come) the room goes dark.
            let waited = now - c.wanted.1;
            if self.art.unavailable(url, wide) || waited >= STALE {
                let old = c.picture.take();
                c.under = old.filter(|_| !still).map(|(t, f)| (t, f, now));
            } else {
                ctx.request_repaint_after(Duration::from_secs_f64(STALE - waited));
            }
        }
        // A finished fade lets the old picture go.
        if c.under.as_ref().is_some_and(|(_, _, t0)| now - t0 >= FADE) {
            c.under = None;
        }
        let scene = c
            .picture
            .as_ref()
            .map(|(t, _)| self.art.scene(t))
            .unwrap_or_default();
        self.accent = stage::ease(ctx, scene.lamp.unwrap_or(MIST));
        // The room's wash is the picture itself here.
        self.wash = None;
        let risen = still || (now - self.tv.channels.risen) >= FADE;
        let c = &mut self.tv.channels;
        c.covered = flight.is_none() && c.picture.is_some() && (risen || c.under.is_some());
        let (frame, corner) = flight.as_ref().map_or((screen, 0.), |f| (f.rect, f.radius));
        if let Some(f) = &flight {
            f.ground(p);
        }
        let up = flight.as_ref().map_or(1., |f| f.up);
        let draw = |p: &Painter, tex: &egui::TextureHandle, keep: Vec2, alpha: f32| {
            let uv = art::cover_uv(tex.aspect_ratio(), frame.aspect_ratio(), keep.x, keep.y);
            let alpha = alpha * up;
            if corner == 0. {
                // (The shades below are worked into it.)
                let ink = |_, _| white_alpha(alpha);
                return art::sheet(p, frame, &[0., 1.], &[0., 1.], Some((tex, uv)), ink);
            }
            p.add(
                egui::epaint::RectShape::filled(frame, corner, white_alpha(alpha))
                    .with_texture(tex.id(), uv),
            );
        };
        let c = &self.tv.channels;
        match (&c.picture, &c.under) {
            (Some((tex, focus)), Some((old, old_focus, t0))) => {
                draw(p, old, *old_focus, 1.);
                draw(p, tex, *focus, ease_out(((now - t0) / FADE) as f32));
                ctx.request_repaint();
            }
            (Some((tex, focus)), None) => {
                let up = if still { 1. } else { (now - c.risen) / FADE };
                draw(p, tex, *focus, ease_out(up as f32));
                if up < 1. {
                    ctx.request_repaint();
                }
            }
            (None, Some((old, old_focus, t0))) => {
                let gone = ease_out(((now - t0) / FADE) as f32);
                draw(p, old, *old_focus, 1. - gone);
                ctx.request_repaint();
            }
            _ => {}
        }
        if opens {
            let (picture, keep) = c.picture.clone().unzip();
            self.motion.hero(Pane {
                rect: screen,
                radius: 0.,
                picture,
                keep: keep.unwrap_or_default(),
                soft: false,
            });
        }
        self.motion.mark(p, Part::Shade);
        let shade = |a: f32| C::from_black_alpha((a.clamp(0., 1.) * 255.).round() as u8);
        let stops = across.map(|(x, _)| x);
        art::sheet(p, screen, &stops, &[0., 1.], None, |x, _| {
            shade(art::ramp(across, x))
        });
        let down = [(0., 0.3), (0.16, 0.), (0.46, 0.), (0.6, 0.6), (1., 0.94)];
        art::sheet(
            p,
            screen,
            &[0., 1.],
            &[0., 0.16, 0.46, 0.6, 1.],
            None,
            |_, y| shade(art::ramp(&down, y)),
        );
    }
    /// The picture behind a title: TMDB's where it is known, for it comes at any size, else
    /// Cinemeta's, which weighs two or three times as much. Empty for the moment the title's
    /// details may still name it.
    fn room_picture(&mut self, ctx: &Context, m: &Film) -> String {
        let own = m.backdrop();
        if own.is_empty() || own.starts_with("https://image.tmdb.org/") {
            return own.to_owned();
        }
        if let Some(b) = self.extra_shared(m).and_then(|a| a.backdrop.clone()) {
            return b;
        }
        let since = self
            .titled
            .as_ref()
            .filter(|(k, _)| k == film_key(&mut self.key_buf, m))
            .map_or(Duration::ZERO, |(_, at)| at.elapsed());
        if !self.extra_settled(m) && since < Duration::from_millis(600) {
            ctx.request_repaint_after(Duration::from_millis(60));
            return String::new();
        }
        own.to_owned()
    }
    /// The titles the remote may go to next, looked up before it does: their details, then their
    /// logos and the smallest of their pictures, 30 to 90 KB each, a few at a time.
    fn look_ahead(&mut self, ctx: &Context, shelves: &[Shelf], shelf: usize, card: usize) {
        const AT_ONCE: usize = 3;
        let row = &shelves[shelf].films;
        let there = |s: usize| {
            let films = &shelves.get(s)?.films;
            films.get(
                self.card_kept(&shelves[s].name)
                    .min(films.len().saturating_sub(1)),
            )
        };
        let near = [
            row.get(card + 1),
            there(shelf + 1),
            row.get(card + 2),
            card.checked_sub(1).and_then(|i| row.get(i)),
            shelf.checked_sub(1).and_then(there),
            row.get(card + 3),
            row.get(card + 4),
        ];
        let near: Vec<Film> = near.into_iter().flatten().cloned().collect();
        for m in near {
            if self.extras.values().filter(|e| e.art.is_none()).count() >= AT_ONCE {
                break;
            }
            let Some(art) = self.extra_shared(&m) else {
                continue;
            };
            if let Some(logo) = &art.logo {
                self.art.get(ctx, logo, art::LOGO_SIZE);
            }
            let own = Some(m.backdrop()).filter(|b| b.starts_with("https://image.tmdb.org/"));
            if let Some(b) = own.or(art.backdrop.as_deref()) {
                self.art.get(ctx, b, 300);
            }
        }
        // And the posters that come in next: along this shelf, and of the one below.
        const SEEN: usize = 8;
        let side = tv_poster_side(ctx);
        let wide = shelves[shelf].wide;
        let along = row.iter().filter(|_| !wide).skip(card + 1).take(SEEN + 4);
        let below = shelves.get(shelf + 1).filter(|next| !next.wide);
        let first = below.map_or(0, |next| self.card_kept(&next.name));
        let below = below.into_iter().flat_map(|next| &*next.films);
        for m in along.chain(below.skip(first).take(SEEN)) {
            self.art.ahead(m, side);
        }
    }
    /// The card a shelf of this page was left on.
    fn card_kept(&self, name: &str) -> usize {
        let page: Where = (self.page, self.place.as_ref().map_or(0, |p| p.id));
        let kept = self.tv.channels.card_of.get(&(page, name.to_owned()));
        kept.copied().unwrap_or(0)
    }
    /// A card: the artwork with rounded corners and a thin edge. Focused (`lift` 1), it
    /// stands 8% larger in the light (see `tv_light`); the rest are dimmed.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn tv_card(
        &mut self,
        ctx: &Context,
        p: &Painter,
        r: Rect,
        m: &Film,
        wide: bool,
        lift: f32,
        lamp: C,
        u: f32,
    ) -> Drawn {
        let r = grown(r, 1. + (FOCUS_SCALE - 1.) * ease_out(lift));
        let radius = 14. * u;
        let status = self.known(m);
        let shown = r.width() * ctx.pixels_per_point();
        let size = if shown <= 520. { 500 } else { 780 };
        // Where the viewer left it, before any picture of anybody else's.
        let left = wide.then(|| self.left_at(ctx, &status, size)).flatten();
        let next = self.next_up(&status).filter(|_| wide);
        let next = next.map(|n| n.picture.clone());
        let next = next.and_then(|n| self.art.get(ctx, &n, size));
        let art = if left.is_some() {
            None
        } else if next.is_some() {
            next
        } else if wide && !m.backdrop().is_empty() {
            self.art.get(ctx, m.backdrop(), size)
        } else {
            self.art.poster(ctx, m, tv_poster_side(ctx))
        };
        let glow = match (&left, &art) {
            (Some(left), _) => left.light,
            (_, Some((t, _))) => self.art.scene(t).lamp,
            _ => None,
        };
        let glow = glow.unwrap_or(lamp);
        // The rest of the row steps back: all of a card is painted as it is under that much dark.
        let dim = 0.3 * (1. - lift);
        let ink = |c: C| art::dimmed(c, dim);
        let picture = left.as_ref().map(|l| &l.picture);
        let picture = picture.or(art.as_ref().map(|(tex, _)| tex));
        art::seat(p, r, radius, (C::from_black_alpha(110), 18, 6), picture);
        // (A wide one has its name at the foot.)
        let side = tv_poster_side(ctx);
        let named = match wide {
            true => 0.,
            false => self.art.name_seen(ctx, m, side, picture),
        };
        if named > 0. {
            let mut job = heading(&m.title(), head(24. * u), white(0.6));
            job.wrap.max_width = (r.width() - 24. * u).max(24.);
            job.wrap.max_rows = 4;
            job.halign = Align::Center;
            let name = p.layout_job(job);
            p.galley_with_override_text_color(
                pos2(r.center().x, r.center().y - name.size().y * 0.5),
                name,
                ink(white(0.6 * named)),
            );
        }
        if let Some(left) = &left {
            left.paint(p, r, radius.round() as u8, dim);
        } else if let Some((tex, _)) = &art {
            art::cover_dim(p, r, tex, radius.round() as u8, dim);
        }
        if wide {
            // The name and how much is left, over a shade at the foot of the picture.
            let veil = Rect::from_min_max(pos2(r.left(), r.top() + r.height() * 0.38), r.max);
            art::gradient(
                &p.with_clip_rect(r.intersect(p.clip_rect())),
                veil,
                C::from_black_alpha(0),
                C::from_black_alpha(220),
                true,
            );
            let name = limited(p, &m.title(), head(30. * u), WHITE, r.width() - 40. * u, 1);
            let sub = self.goes_on(&status);
            let line = limited(
                p,
                &sub,
                strong(24. * u),
                white(0.82),
                r.width() - 40. * u,
                1,
            );
            let ly = r.bottom() - 26. * u - line.size().y;
            p.galley_with_override_text_color(
                pos2(r.left() + 20. * u, ly - name.size().y - 2. * u),
                name,
                ink(WHITE),
            );
            p.galley_with_override_text_color(pos2(r.left() + 20. * u, ly), line, ink(white(0.82)));
        }
        if backend::in_progress(&status) {
            let track = Rect::from_min_max(
                r.left_bottom() + vec2(14. * u, -10. * u),
                r.right_bottom() + vec2(-14. * u, -6. * u),
            );
            p.rect_filled(track, 2. * u, ink(white(0.25)));
            let mut lit = track;
            lit.set_width(track.width() * backend::progress_fraction(&status) as f32);
            p.rect_filled(lit, 2. * u, ink(lamp));
        }
        let line = ink(edge().lerp_to_gamma(white(0.5), lift));
        p.rect_stroke(r, radius, Stroke::new(1.0_f32, line), StrokeKind::Inside);
        Drawn {
            pane: Pane {
                rect: r,
                radius,
                picture: left.map(|l| l.picture).or(art.map(|(t, _)| t)),
                keep: Vec2::splat(0.5),
                soft: false,
            },
            glow,
        }
    }
}
/// The size a television's posters are fetched at: for one in the light.
fn tv_poster_side(ctx: &Context) -> u32 {
    art::poster_size(POSTER.y * FOCUS_SCALE * unit(ctx) * ctx.pixels_per_point())
}
/// A card as it was drawn: its picture where it stands, and the colour it lights the room with.
pub(super) struct Drawn {
    pub pane: Pane,
    pub glow: C,
}
/// `r` grown about its middle.
pub(super) fn grown(r: Rect, scale: f32) -> Rect {
    Rect::from_center_size(r.center(), r.size() * scale)
}
/// White at `alpha`, unmultiplied, for tinting a texture.
fn white_alpha(alpha: f32) -> C {
    C::from_white_alpha((alpha.clamp(0., 1.) * 255.).round() as u8)
}
/// The ten-foot focus: a 3 px pearl ring standing off the control, with a dark line
/// outside it so it reads on a bright picture too.
pub(in crate::app) fn tv_ring(p: &Painter, r: Rect, radius: f32, u: f32, alpha: f32) {
    let out = r.expand(4. * u);
    let a = alpha.clamp(0., 1.);
    p.rect_stroke(
        out,
        radius + 4. * u,
        Stroke::new(5. * u, C::from_black_alpha((140. * a) as u8)),
        StrokeKind::Outside,
    );
    p.rect_stroke(
        out,
        radius + 4. * u,
        Stroke::new(3. * u, WHITE.gamma_multiply(a)),
        StrokeKind::Outside,
    );
}
/// The width of a ten-foot pill for `label`: words and nothing else.
pub(in crate::app) fn tv_pill_width(p: &Painter, label: &str, u: f32) -> f32 {
    let g = p.layout_no_wrap(label.to_owned(), strong(28. * u), C::BLACK);
    (44. + 44.) * u + g.size().x
}
/// The ten-foot Play: the shared lamp pill (`glass::pill`, `Look::Accent`) drawn at 72 px.
pub(in crate::app) fn tv_pill(
    p: &Painter,
    r: Rect,
    label: &str,
    lamp: C,
    focused: bool,
    hovered: bool,
    u: f32,
) {
    let radius = r.height() / 2.;
    let r = if focused || hovered {
        Rect::from_center_size(r.center(), r.size() * 1.04)
    } else {
        r
    };
    shadow(
        p,
        r,
        radius,
        lamp.gamma_multiply(if focused { 0.16 } else { 0.28 }),
        30,
        10,
    );
    p.rect_filled(r, radius, lamp);
    rim(p, r, radius, C::TRANSPARENT, white(0.45), 1.);
    p.text(
        r.center(),
        Align2::CENTER_CENTER,
        label,
        strong(28. * u),
        on_lamp(lamp),
    );
    if focused || hovered {
        tv_light::rest(p, r, radius, lamp);
    }
}
/// A ten-foot pill beside Play for a lesser action: glass at rest, pearl when focused.
pub(in crate::app) fn tv_glass_pill(
    p: &Painter,
    r: Rect,
    label: &str,
    focused: bool,
    hovered: bool,
    u: f32,
) {
    let radius = r.height() / 2.;
    let r = if focused || hovered {
        Rect::from_center_size(r.center(), r.size() * 1.04)
    } else {
        r
    };
    shadow(p, r, radius, C::from_black_alpha(110), 20, 6);
    let fill = if focused {
        WHITE
    } else {
        glass(C::BLACK, 0.5).lerp_to_gamma(WHITE, if hovered { 0.12 } else { 0. })
    };
    p.rect_filled(r, radius, fill);
    if !focused {
        rim(p, r, radius, edge(), sheen(), 1.);
    }
    p.text(
        r.center(),
        Align2::CENTER_CENTER,
        label,
        strong(28. * u),
        if focused { C::BLACK } else { white(0.92) },
    );
    if focused || hovered {
        tv_light::rest(p, r, radius, WHITE);
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    fn film(n: u32) -> Film {
        Arc::new(
            Media::from_json(
                &veylo_base::json!({"id": format!("tt{n}"), "type": "movie", "name": format!("Film {n}"), "addon_url": "https://catalog.invalid"}),
                "",
            )
            .unwrap(),
        )
    }
    #[test]
    fn a_shelf_that_is_gone_leaves_the_remote_where_it_stood() {
        let shelf = |name: &str| Shelf {
            name: name.into(),
            films: vec![film(1)],
            wide: false,
        };
        let shelves = [shelf("Picks for you"), shelf("Trending"), shelf("New")];
        let left = |name: &str, at: usize| (name.to_owned(), at);
        assert_eq!(remembered_shelf(&shelves, None), 0);
        // Found by name, wherever it moved.
        assert_eq!(remembered_shelf(&shelves, Some(&left("New", 0))), 2);
        // A saved shelf no live one replaced: the shelf now in its place, not the first.
        assert_eq!(remembered_shelf(&shelves, Some(&left("Old saved", 1))), 1);
        assert_eq!(remembered_shelf(&shelves, Some(&left("Old saved", 7))), 2);
        assert_eq!(remembered_shelf(&[], Some(&left("Old saved", 3))), 0);
    }
    #[test]
    fn picks_already_shown_keep_their_place_and_new_ones_join_at_the_end() {
        let ids = |v: &[Film]| v.iter().map(|m| m.id.clone()).collect::<Vec<_>>();
        let first = steady(&[], vec![film(1), film(2), film(3)]);
        assert_eq!(ids(&first), ["tt1", "tt2", "tt3"]);
        let shown: Vec<String> = first.iter().map(|m| m.key()).collect();
        // The pool re-ranks, gains two titles and loses one.
        let next = steady(&shown, vec![film(5), film(3), film(4), film(1)]);
        assert_eq!(ids(&next), ["tt1", "tt3", "tt5", "tt4"]);
    }
    const PLAIN: Over = Over {
        rate: false,
        person: false,
    };
    const PICKS: Over = Over {
        rate: true,
        person: false,
    };
    #[test]
    fn rate_is_reached_only_from_play_and_only_on_picks() {
        // The remote starts on the cards; Rate is right of Play.
        assert_eq!(Zone::default(), Zone::Cards);
        let from = |zone, press, over| step(&[5, 5], (0, 2, zone), press, over);
        let at = |zone| Some((0, 2, zone));
        assert_eq!(from(Zone::Play, TvKey::Right, PICKS), at(Zone::Rate));
        assert_eq!(from(Zone::Play, TvKey::Right, PLAIN), at(Zone::More));
        assert_eq!(from(Zone::Rate, TvKey::Left, PICKS), at(Zone::Play));
        assert_eq!(from(Zone::Rate, TvKey::Down, PICKS), at(Zone::Cards));
        // More is last in the row on every page, and a step from Rate on Picks.
        assert_eq!(from(Zone::Rate, TvKey::Right, PICKS), at(Zone::More));
        assert_eq!(from(Zone::More, TvKey::Right, PICKS), at(Zone::More));
        assert_eq!(from(Zone::More, TvKey::Left, PICKS), at(Zone::Rate));
        assert_eq!(from(Zone::More, TvKey::Left, PLAIN), at(Zone::Play));
        assert_eq!(from(Zone::More, TvKey::Down, PLAIN), at(Zone::Cards));
        // No way onto Rate from the cards.
        use TvKey::{Left, Menu, Ok, Play, Right, Up};
        for press in [Up, Right, Left, Ok, Play, Menu] {
            let to = step(&[5, 5], (0, 0, Zone::Cards), press, PICKS);
            assert_ne!(to.map(|(_, _, z)| z), Some(Zone::Rate));
        }
        // Over a person's shelves there is one thing to press.
        let person = Over {
            person: true,
            ..PLAIN
        };
        assert_eq!(from(Zone::Play, TvKey::Right, person), at(Zone::Play));
    }
    /// Regression: CH- did nothing on Play, Rate and More, while it moves the shelves elsewhere.
    #[test]
    fn the_page_key_leads_from_the_buttons_to_the_shelf() {
        for zone in [Zone::Play, Zone::Rate, Zone::More] {
            let to = |press| step(&[5, 5], (0, 2, zone), press, PICKS);
            assert_eq!(to(TvKey::NextPage), Some((0, 2, Zone::Cards)));
            assert_eq!(to(TvKey::PrevPage), Some((0, 2, zone)));
        }
    }
    #[test]
    fn left_from_the_first_card_and_from_play_asks_for_the_spine() {
        let step = |at, press| step(&[5, 3], at, press, PLAIN);
        assert_eq!(step((0, 0, Zone::Cards), TvKey::Left), None);
        assert_eq!(step((1, 0, Zone::Play), TvKey::Left), None);
        assert_eq!(
            step((0, 2, Zone::Cards), TvKey::Left),
            Some((0, 1, Zone::Cards))
        );
    }
    #[test]
    fn up_from_the_first_shelf_lands_on_play_and_up_from_play_stays() {
        let step = |at, press| step(&[5, 3], at, press, PLAIN);
        assert_eq!(
            step((0, 2, Zone::Cards), TvKey::Up),
            Some((0, 2, Zone::Play))
        );
        assert_eq!(
            step((0, 2, Zone::Play), TvKey::Up),
            Some((0, 2, Zone::Play))
        );
        assert_eq!(
            step((0, 2, Zone::Play), TvKey::Down),
            Some((0, 2, Zone::Cards))
        );
    }
    #[test]
    fn right_stops_at_the_last_card_and_shelves_stop_at_the_ends() {
        let step = |shelf, card, press| {
            let to = step(&[2, 3], (shelf, card, Zone::Cards), press, PLAIN);
            to.map(|(s, c, z)| (s, c, z == Zone::Cards))
        };
        assert_eq!(step(0, 1, TvKey::Right), Some((0, 1, true)));
        assert_eq!(step(1, 0, TvKey::Down), Some((1, 0, true)));
        assert_eq!(step(1, 0, TvKey::NextPage), Some((1, 0, true)));
        assert_eq!(step(1, 0, TvKey::PrevPage), Some((0, 0, true)));
        // CH- from the first shelf does not leave the shelves for Play.
        assert_eq!(step(0, 0, TvKey::PrevPage), Some((0, 0, true)));
    }
    #[test]
    fn the_focused_card_keeps_the_first_place() {
        // Whatever card has the focus, it stands at the row's left edge once the row lands.
        for i in 0..6 {
            assert_eq!(card_x(i, i as f32, false), 0.);
            assert_eq!(card_x(i, i as f32, true), 0.);
        }
        assert_eq!(card_x(3, 2., false), POSTER.x + GAP);
    }
    #[test]
    fn about_seven_posters_and_under_four_landscape_cards_fit_across() {
        let room = 1920. - LEFT;
        let posters = room / (POSTER.x + GAP);
        let wide = room / (LANDSCAPE.x + GAP);
        assert!((6.5..7.5).contains(&posters), "{posters}");
        assert!((3.4..3.9).contains(&wide), "{wide}");
        // Everything interactive stays inside the 5% the set may hide.
        const { assert!(LEFT > SAFE_X) };
        const { assert!(ROW_TOP + POSTER.y * (1. + FOCUS_SCALE) / 2. < 1080. - SAFE_Y) };
    }
    /// Regression: a film marked in the Library went to the front of its row and took the remote
    /// with it; and the same title, listed by two add-ons, stopped the remote at its second card.
    #[test]
    fn a_marked_title_keeps_its_place_and_each_stands_once() {
        let ids = |v: &[Film]| v.iter().map(|m| m.id.clone()).collect::<Vec<_>>();
        let mut shown = vec![];
        let first = in_place(&mut shown, vec![film(1), film(2), film(3)]);
        assert_eq!(ids(&first), ["tt1", "tt2", "tt3"]);
        // The third was marked, a fourth kept, the first taken off.
        let next = in_place(&mut shown, vec![film(4), film(3), film(2)]);
        assert_eq!(ids(&next), ["tt4", "tt2", "tt3"]);
        assert_eq!(shown, [film(4).key(), film(2).key(), film(3).key()]);
        let mut twin = (*film(2)).clone();
        twin.addon_url = "https://other.invalid".into();
        let all = once([film(1), film(2), Arc::new(twin), film(3)].into_iter());
        assert_eq!(ids(&all), ["tt1", "tt2", "tt3"]);
    }
}
