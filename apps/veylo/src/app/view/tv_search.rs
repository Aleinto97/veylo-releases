//! The television's Search. The left third is a keyboard for the remote: a grid of big keys
//! (a–z, 0–9, space, delete, clear, and one that opens the system keyboard for voice and
//! other input). The right two thirds answer every letter, in rows that slide under the remote.
//!
//! Before anything is typed: the recent searches, the genres as tiles and people to meet. Then
//! what the words mean: somebody, with their picture and what they do, and their films under
//! them; a genre ("commedia italiana anni 80") and its films; the titles of that name. A tile and
//! a person open a page of their own (see `app/places.rs`). Back returns to the keys, clears what
//! is typed, then leaves (see `chrome::view`).
use super::tv_home::{grown, unit, FOCUS_SCALE, LEFT, SAFE_X, SAFE_Y};
use super::tv_kit::{TvKey, CARD_CORNER, CARD_GROWN};
use super::*;
use crate::app::finder::{films_with, work_name};
use crate::atlas::{self, Browse, Person, Theme};
use std::{borrow::Cow, collections::HashMap};

/// One key of the remote's keyboard.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Cap {
    Char(char),
    Space,
    Delete,
    Clear,
    /// Opens the system keyboard (voice, an IME, a keyboard on the remote).
    System,
}
/// Columns of the keyboard.
const COLS: usize = 6;
/// The keys with their row, first column and width in columns.
fn caps() -> Vec<(Cap, usize, usize, usize)> {
    let mut v = vec![];
    for (i, c) in ('a'..='z').chain('1'..='9').chain(['0']).enumerate() {
        v.push((Cap::Char(c), i / COLS, i % COLS, 1));
    }
    let last = 36 / COLS;
    v.push((Cap::Space, last, 0, 2));
    v.push((Cap::Delete, last, 2, 2));
    v.push((Cap::Clear, last, 4, 1));
    v.push((Cap::System, last, 5, 1));
    v
}
/// Where the remote is on the page.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(in crate::app) enum Zone {
    #[default]
    Keys,
    /// The rows on the right.
    Answer,
}
/// The remote's place on Search.
#[derive(Default)]
pub(in crate::app) struct SearchNav {
    pub zone: Zone,
    /// The key with the remote.
    key: usize,
    /// The column Up and Down keep to.
    col: usize,
    /// The row of the answer and its name: rows come and go above it while an answer completes.
    row: usize,
    row_key: Cow<'static, str>,
    /// The card on each row, by the row's name.
    cards: HashMap<Cow<'static, str>, usize>,
    /// The system keyboard had the words at the end of the last frame.
    pub typing: bool,
    /// A recent search was chosen: its first results take the remote.
    follow: bool,
    /// The films of the person under the remote, kept while it is on them.
    work: Option<(Person, Films)>,
}
impl SearchNav {
    /// The words changed: their results are read from the first card again, and the remote is
    /// back on the keys (a letter typed on a keyboard moves it there).
    pub(super) fn restart(&mut self) {
        self.zone = Zone::Keys;
        self.row = 0;
        self.row_key = Cow::Borrowed("");
        self.cards.clear();
        self.follow = false;
    }
    /// Back: from the rows to the keys. `false` when it was on them already.
    pub(super) fn back_to_keys(&mut self) -> bool {
        std::mem::take(&mut self.zone) == Zone::Answer
    }
    /// The answer of this frame: whether it has `rows` for the words, or is still `waiting` for
    /// them. The first ones take the remote: the slowest add-on can take half a minute.
    fn answered(&mut self, rows: bool, waiting: bool) {
        if self.follow && (rows || !waiting) {
            self.follow = false;
            if rows {
                self.zone = Zone::Answer;
                self.row = 0;
                self.row_key = Cow::Borrowed("");
            }
        }
    }
    /// Up or Down meant for the rows while the keys have the remote: the rows take it, where they
    /// were left.
    fn enter_rows(&mut self, rows: &[Slot], key: TvKey) -> bool {
        let enters =
            self.zone == Zone::Keys && matches!(key, TvKey::Up | TvKey::Down) && !rows.is_empty();
        if enters {
            self.zone = Zone::Answer;
            go_to(self, rows, self.row.min(rows.len() - 1));
        }
        enters
    }
    fn card(&self, row: &str) -> usize {
        self.cards.get(row).copied().unwrap_or(0)
    }
    /// Find the row the remote was on among this frame's.
    fn settle(&mut self, rows: &[Slot]) {
        if rows.is_empty() {
            self.zone = Zone::Keys;
        }
        // Until the remote has been on a row, the first one is it, whichever that is.
        if !self.row_key.is_empty() {
            if let Some(i) = rows.iter().position(|r| r.key == self.row_key) {
                self.row = i;
            }
        }
        self.row = self.row.min(rows.len().saturating_sub(1));
    }
}
/// A row as the remote sees it.
#[derive(Clone, Debug)]
struct Slot {
    key: Cow<'static, str>,
    len: usize,
    /// One line of a grid: the column is kept from line to line.
    grid: bool,
}
/// What a press asks beyond moving.
#[derive(Debug, PartialEq)]
enum Ask {
    None,
    Type(Cap),
    /// OK on the answer where the remote is.
    Choose,
    /// The remote's Play and MENU there.
    Play,
    Menu,
    Spine,
}
/// One press on the keyboard and an answer of `rows`. Pure.
fn step(nav: &mut SearchNav, rows: &[Slot], key: TvKey) -> Ask {
    if std::mem::take(&mut nav.follow) && key == TvKey::Ok {
        // A second OK while the recent search is on its way is meant for its results.
        nav.follow = true;
        return Ask::None;
    }
    let caps = caps();
    let cap = caps[nav.key.min(caps.len() - 1)];
    let (_, row, col, span) = cap;
    let find = |r: usize, c: usize| {
        caps.iter()
            .position(|k| k.1 == r && (k.2..k.2 + k.3).contains(&c))
    };
    let last_row = caps.iter().map(|k| k.1).max().unwrap_or(0);
    match (nav.zone, key) {
        (Zone::Keys, TvKey::Ok) => return Ask::Type(cap.0),
        (Zone::Keys, TvKey::Left) => {
            if col == 0 {
                return Ask::Spine;
            }
            if let Some(i) = find(row, col - 1) {
                nav.key = i;
                nav.col = caps[i].2;
            }
        }
        (Zone::Keys, TvKey::Right) => {
            if col + span >= COLS {
                if !rows.is_empty() {
                    nav.zone = Zone::Answer;
                    go_to(nav, rows, nav.row.min(rows.len() - 1));
                }
            } else if let Some(i) = find(row, col + span) {
                nav.key = i;
                nav.col = caps[i].2;
            }
        }
        (Zone::Keys, TvKey::Up) if row > 0 => {
            if let Some(i) = find(row - 1, nav.col) {
                nav.key = i;
            }
        }
        (Zone::Keys, TvKey::Down) if row < last_row => {
            if let Some(i) = find(row + 1, nav.col) {
                nav.key = i;
            }
        }
        (Zone::Answer, TvKey::Ok) => return Ask::Choose,
        (Zone::Answer, TvKey::Play) => return Ask::Play,
        (Zone::Answer, TvKey::Menu) => return Ask::Menu,
        (Zone::Answer, TvKey::Left | TvKey::Right) => {
            let Some(row) = rows.get(nav.row) else {
                return Ask::None;
            };
            let card = nav.cards.entry(row.key.clone()).or_default();
            *card = (*card).min(row.len.saturating_sub(1));
            if key == TvKey::Right {
                *card = (*card + 1).min(row.len.saturating_sub(1));
            } else if *card == 0 {
                nav.zone = Zone::Keys;
            } else {
                *card -= 1;
            }
        }
        (Zone::Answer, TvKey::Up | TvKey::PrevPage) if nav.row > 0 => {
            go_to(nav, rows, nav.row - 1);
        }
        (Zone::Answer, TvKey::Down | TvKey::NextPage) if nav.row + 1 < rows.len() => {
            go_to(nav, rows, nav.row + 1);
        }
        _ => {}
    }
    Ask::None
}
/// The remote goes to row `to`; between two lines of a grid it keeps its column.
fn go_to(nav: &mut SearchNav, rows: &[Slot], to: usize) {
    let (from, next) = (rows.get(nav.row), &rows[to]);
    if let Some(from) = from.filter(|f| f.grid && next.grid) {
        let col = nav.card(&from.key).min(next.len.saturating_sub(1));
        nav.cards.insert(next.key.clone(), col);
    }
    nav.row = to;
    nav.row_key = next.key.clone();
}

/// A genre's tile.
struct Tile {
    name: String,
    picture: Option<String>,
    opens: Opens,
}
#[derive(Clone)]
enum Opens {
    Theme(&'static Theme),
    Asked(Browse),
}
impl Tile {
    /// The name of the page it opens.
    fn opens_name(&self) -> &str {
        match &self.opens {
            Opens::Theme(_) => &self.name,
            Opens::Asked(b) => &b.name,
        }
    }
    fn of(theme: &'static Theme) -> Self {
        Self {
            name: say(theme.name).to_owned(),
            picture: Some(theme.backdrop()),
            opens: Opens::Theme(theme),
        }
    }
}
/// What a row of the answer holds.
enum Cards {
    /// Recent searches.
    Words(Vec<String>),
    Tiles(Vec<Tile>),
    People(Vec<Person>),
    Films(Films),
}
struct Line {
    /// The remote's place on the row is kept under this name.
    key: Cow<'static, str>,
    /// Said above it; empty for the next line of a grid.
    name: String,
    cards: Cards,
    grid: bool,
}
impl Line {
    fn new(key: impl Into<Cow<'static, str>>, name: impl Into<String>, cards: Cards) -> Self {
        Self {
            key: key.into(),
            name: name.into(),
            cards,
            grid: false,
        }
    }
    fn len(&self) -> usize {
        match &self.cards {
            Cards::Words(w) => w.len(),
            Cards::Tiles(t) => t.len(),
            Cards::People(p) => p.len(),
            Cards::Films(f) => f.len(),
        }
    }
    fn slot(&self) -> Slot {
        Slot {
            key: self.key.clone(),
            len: self.len(),
            grid: self.grid,
        }
    }
    /// The room its name takes above the cards.
    fn head(&self) -> f32 {
        if self.name.is_empty() {
            0.
        } else {
            NAME
        }
    }
    fn card_height(&self) -> f32 {
        match self.cards {
            Cards::Words(_) => PILL,
            Cards::Tiles(_) => TILE.y,
            Cards::People(_) => FACE.y,
            Cards::Films(_) => POSTER.y,
        }
    }
    /// From its top to the next row's.
    fn height(&self) -> f32 {
        self.head() + self.card_height() + if self.grid { TILE_GAP } else { ROW_GAP }
    }
}
/// Tiles in lines of three, the first under `name`.
fn grid(key: &str, name: &str, themes: &[&'static Theme]) -> Vec<Line> {
    let lines = themes.chunks(TILES_ACROSS);
    let count = lines.len();
    lines
        .enumerate()
        .map(|(i, line)| Line {
            key: format!("{key}{i}").into(),
            name: if i == 0 {
                name.to_owned()
            } else {
                String::new()
            },
            cards: Cards::Tiles(line.iter().copied().map(Tile::of).collect()),
            // The last line of one grid stands apart from what follows it.
            grid: i + 1 < count,
        })
        .collect()
}
const DIGITS: [Key; 10] = [
    Key::Num0,
    Key::Num1,
    Key::Num2,
    Key::Num3,
    Key::Num4,
    Key::Num5,
    Key::Num6,
    Key::Num7,
    Key::Num8,
    Key::Num9,
];
/// The right pane, 1080p pixels: from here to the safe area's edge.
const PANE: f32 = 760.;
const ROOM: f32 = 1920. - SAFE_X - PANE;
/// Where its first row begins.
const TOP: f32 = 86.;
const KEY_W: f32 = 84.;
const KEY_H: f32 = 68.;
const KEY_GAP: f32 = 10.;
const KEYS_TOP: f32 = 210.;
/// A row's name over its cards.
const NAME: f32 = 58.;
const ROW_GAP: f32 = 44.;
const POSTER: Vec2 = vec2(176., 264.);
const FACE: Vec2 = vec2(176., 248.);
const CARD_GAP: f32 = 28.;
const PILL: f32 = 60.;
const PILL_GAP: f32 = 16.;
const TILES_ACROSS: usize = 3;
const TILE_GAP: f32 = 22.;
const TILE: Vec2 = vec2((ROOM - TILE_GAP * 2.) / 3., 150.);
/// The genres shown before the people: the ones most looked for.
const FIRST_TILES: usize = 12;
/// People to meet before anything is typed.
const FACES: usize = 24;
/// The id of the words, also the system keyboard's field.
pub(in crate::app) fn field_id() -> Id {
    Id::unique("tv-search-field")
}
fn key_id(i: usize) -> Id {
    Id::unique(("tv-search-key", i))
}
fn card_id(row: &str, i: usize) -> Id {
    Id::unique(("tv-search-card", row, i))
}
/// Whether an arrow pressed in the words leads out of them: up or down always, along them from
/// either end.
fn leaves_the_words(ctx: &Context, words: &str) -> bool {
    let pressed = |key| ctx.input(|i| i.key_pressed(key));
    if pressed(Key::ArrowUp) || pressed(Key::ArrowDown) {
        return true;
    }
    let state = egui::text_edit::TextEditState::load(ctx, field_id());
    let caret = state.and_then(|s| s.chosen).map_or(0, |c| c.at.index);
    pressed(Key::ArrowLeft) && caret == 0
        || pressed(Key::ArrowRight) && caret >= words.chars().count()
}
/// How far a row of cards has slid once card `at` is under the remote: the card takes the first
/// place, until the row's end is on screen.
fn slide(cards: &[(f32, f32)], at: usize) -> f32 {
    let end = cards.last().map_or(0., |(x, w)| x + w);
    cards
        .get(at)
        .map_or(0., |(x, _)| x.min((end - ROOM).max(0.)))
}
impl App {
    /// The rows before anything is typed.
    fn tv_search_idle(&self) -> Vec<Line> {
        let mut lines = vec![];
        let asked = |q: &&String| !self.history.vibes.contains(*q);
        let words: Vec<String> = self
            .history
            .queries
            .iter()
            .filter(asked)
            .take(8)
            .cloned()
            .collect();
        if !words.is_empty() {
            lines.push(Line::new(
                "recent",
                tr!("Recent searches"),
                Cards::Words(words),
            ));
        }
        let themes: Vec<&'static Theme> = atlas::themes().collect();
        let (first, rest) = themes.split_at(FIRST_TILES.min(themes.len()));
        lines.extend(grid("genres", tr!("Genres"), first));
        if !self.faces.1.is_empty() {
            lines.push(Line::new(
                "faces",
                tr!("Actors and directors"),
                Cards::People(self.faces.1.to_vec()),
            ));
        }
        lines.extend(grid("themes", tr!("More genres and themes"), rest));
        lines
    }
    /// The rows that answer the words typed.
    fn tv_search_rows(&mut self, ui: &Ui) -> Vec<Line> {
        let answer = self.answer.clone();
        let page = self.shelves(ui);
        let mut lines = vec![];
        let people = |lines: &mut Vec<Line>, nav: &mut SearchNav| {
            if answer.people.is_empty() {
                return;
            }
            let at = nav.card("people").min(answer.people.len() - 1);
            lines.push(Line::new(
                "people",
                tr!("Actors and directors"),
                Cards::People(answer.people.clone()),
            ));
            // Under them, the films of the one with the remote.
            let who = answer.people[at];
            if nav.work.as_ref().is_none_or(|(p, _)| *p != who) {
                nav.work = Some((who, films_with(who)));
            }
            let films = nav.work.as_ref().map(|w| w.1.clone()).unwrap_or_default();
            if !films.is_empty() {
                let key = format!("work {}", who.item());
                lines.push(Line::new(key, work_name(who), Cards::Films(films)));
            }
        };
        // What the people asked for made together, or of the kind asked for, before the rest.
        let named = answer
            .asked
            .as_ref()
            .filter(|(b, _)| !b.people().is_empty());
        if let Some((asked, films)) = named {
            let films = Cards::Films(films.clone());
            lines.push(Line::new("asked", asked.name.clone(), films));
        }
        if answer.person_first {
            people(&mut lines, &mut self.tv.search);
        }
        let mut tiles: Vec<Tile> = vec![];
        if let Some((asked, films)) = answer.asked.as_ref().filter(|_| named.is_none()) {
            if asked.theme().is_none() {
                tiles.push(Tile {
                    name: asked.name.clone(),
                    picture: films.first().map(|m| m.background.clone()),
                    opens: Opens::Asked(asked.clone()),
                });
            }
        }
        let own = answer.asked.as_ref().and_then(|(a, _)| a.theme());
        tiles.extend(own.map(Tile::of));
        let others = answer.themes.iter().copied();
        tiles.extend(others.filter(|t| own != Some(*t)).map(Tile::of));
        if !tiles.is_empty() {
            lines.push(Line::new("genre", tr!("Genres"), Cards::Tiles(tiles)));
        }
        if let Some((asked, films)) = answer.asked.as_ref().filter(|_| named.is_none()) {
            lines.push(Line::new(
                "asked",
                asked.name.clone(),
                Cards::Films(films.clone()),
            ));
        }
        let mut groups = page.groups.clone();
        // The best match leads the row of its kind.
        if let Some(b) = &page.best {
            let slot = match b.kind.as_str() {
                "movie" => 0,
                "series" => 1,
                "anime" => 2,
                _ => 3,
            };
            groups[slot].insert(0, b.clone());
        }
        if answer.person_first {
            // A catalog answers a name with their films: those stand under them already.
            if let Some((_, work)) = &self.tv.search.work {
                let there: HashSet<&str> = work.iter().map(|m| m.id.as_str()).collect();
                for g in &mut groups {
                    g.retain(|m| !there.contains(m.id.as_str()));
                }
            }
        }
        // Vibe results are one ranked row.
        if groups.iter().all(Vec::is_empty) && !page.shown.is_empty() && self.vibe {
            groups[0] = page.shown.clone();
        }
        // The kind of the best answer first.
        let series_first = page.shown.first().is_some_and(|m| m.kind == "series");
        let [films, series, anime, more] = groups;
        let mut kinds = [
            ("films", tr!("Films"), films),
            ("series", tr!("Series"), series),
        ];
        if series_first {
            kinds.reverse();
        }
        // The words name titles of both kinds, or the other kind only has some of them in a name.
        let both = kinds[1].2.first().is_some_and(|m| answer.names(m));
        let [first, mut second] = kinds.map(|(key, name, films)| {
            (!films.is_empty()).then(|| Line::new(key, name, Cards::Films(films)))
        });
        lines.extend(first);
        if both {
            lines.extend(second.take());
        }
        if let Some(named) = &answer.named {
            let title = &named.title;
            if !named.like.is_empty() {
                let like = Cards::Films(named.like.clone());
                lines.push(Line::new("like", tr!("More like {title}"), like));
            }
            if answer.people.is_empty() && !named.people.is_empty() {
                let people = Cards::People(named.people.clone());
                lines.push(Line::new("made by", tr!("Who made {title}"), people));
            }
        }
        lines.extend(second);
        if !answer.person_first {
            people(&mut lines, &mut self.tv.search);
        }
        for (key, name, films) in [
            ("anime", tr!("Anime"), anime),
            ("more", page.other.as_str(), more),
        ] {
            if !films.is_empty() {
                lines.push(Line::new(key, name, Cards::Films(films)));
            }
        }
        lines
    }
    /// The television's Search, in place of the scrolling page.
    pub(super) fn tv_search(&mut self, ui: &mut Ui, screen: Rect, keys: bool) {
        let ctx = ui.ctx().clone();
        let u = unit(&ctx);
        let still = still(&ctx);
        let lamp = self.accent;
        let at = |x: f32, y: f32| pos2(screen.left() + x * u, screen.top() + y * u);
        let p = ui.painter_at(screen);
        self.motion.mark(&p, Part::Room);
        p.rect_filled(screen, 0., C::from_gray(8));
        tv_light::ground(&p);
        self.motion.mark(&p, Part::Words(0));
        self.meet_people();
        // ---- What the right side answers: rows, and a line over them when there is one to say.
        let typed = !self.query.trim().is_empty();
        let waiting = self.searching
            || self.search_debounce.is_some()
            || (typed && !self.vibe && self.answer.query != self.query.trim());
        let mut note: Option<(String, String)> = None;
        let mut lines = if typed {
            self.tv_search_rows(ui)
        } else {
            vec![]
        };
        if lines.is_empty() {
            let letters = self.query.trim().chars().count();
            if typed && letters > 1 {
                note = Some(if waiting {
                    (tr!("Searching…").into(), String::new())
                } else {
                    (
                        tr!("Nothing found for “{}”", self.query.trim()),
                        tr!("Check the spelling, or start from a genre.").into(),
                    )
                });
            }
            // One letter means nothing yet, and a search that found nothing is no dead end.
            if !waiting || letters < 2 {
                lines = self.tv_search_idle();
            }
        } else if let Some(read) = &self.answer.read_as {
            note = Some((tr!("Results for “{read}”"), String::new()));
        }
        let slots: Vec<Slot> = lines.iter().map(Line::slot).collect();
        self.tv.search.settle(&slots);
        let ours = match self.vibe {
            true => !self.searching,
            false => self.answer.query == self.query.trim(),
        };
        self.tv
            .search
            .answered(typed && ours && !lines.is_empty(), waiting);
        // The pointer went from over a key or a card: the remote goes on from it.
        if let Some(i) = (0..caps().len()).find(|i| self.tv_dropped(&ctx, key_id(*i))) {
            let nav = &mut self.tv.search;
            (nav.zone, nav.key, nav.col) = (Zone::Keys, i, caps()[i].2);
        } else if self.tv.pointer.dropped_at.is_some() {
            let cards = slots.iter().enumerate();
            let mut cards = cards.flat_map(|(row, s)| (0..s.len).map(move |i| (row, i)));
            let on = cards.find(|(row, i)| self.tv_dropped(&ctx, card_id(&slots[*row].key, *i)));
            if let Some((row, i)) = on {
                let nav = &mut self.tv.search;
                nav.cards.insert(slots[row].key.clone(), i);
                (nav.zone, nav.row, nav.row_key) = (Zone::Answer, row, slots[row].key.clone());
            }
        }
        // ---- The remote, unless the system keyboard has the words.
        let mut typing = ctx.memory(|m| m.has_focus(field_id()));
        if typing && leaves_the_words(&ctx, &self.query) {
            // Android puts its keyboard away by itself, with a Back the app never hears of: the
            // arrows then lead out of the words.
            ctx.memory_mut(|m| m.surrender_focus(field_id()));
            typing = false;
        }
        let mut asks = vec![];
        // An LG remote's wheel comes as Up and Down: turned over the rows, it is for them.
        let over_rows = ctx.input(|i| {
            let here = i.pointer.latest_pos().is_some_and(|p| p.x > at(PANE, 0.).x);
            here && i.pointer.time_since_last_movement() < 3.
        });
        if keys && !typing {
            for (k, again) in self.tv.keys.take_all(&ctx) {
                let nav = &mut self.tv.search;
                if over_rows && nav.enter_rows(&slots, k) {
                    continue;
                }
                let a = step(nav, &slots, k);
                // (Run back along the row with Left held, the remote stops at its start.)
                if a != Ask::None && !(again && a == Ask::Spine) {
                    asks.push(a);
                }
            }
            self.tv.keys.claim();
            // A keyboard, or the remote's number keys, types without the letters on screen.
            let typed = ctx.input_mut(|i| {
                let mut typed = String::new();
                // An LG remote's number keys come without the text they stand for.
                if !i.events.iter().any(|e| matches!(e, Event::Text(_))) {
                    for (n, key) in DIGITS.into_iter().enumerate() {
                        let times = i.count_and_consume_key(Modifiers::NONE, key);
                        typed.push_str(&n.to_string().repeat(times));
                    }
                }
                i.events.retain(|e| match e {
                    Event::Text(t) => {
                        typed.push_str(t);
                        false
                    }
                    _ => true,
                });
                let back = i.count_and_consume_key(Modifiers::NONE, Key::Backspace);
                (typed, back)
            });
            if !typed.0.is_empty() || typed.1 > 0 {
                for _ in 0..typed.1 {
                    self.query.pop();
                }
                self.query.push_str(&typed.0);
                self.query_edited();
            }
        }
        let zone = self.tv.search.zone;
        let pointing = self.tv_pointing(&ctx);
        let lit_page = keys && !typing && !pointing;

        // ---- The words, and the keyboard under them.
        let field = Rect::from_min_max(at(LEFT, 96.), at(LEFT + 6. * KEY_W + 5. * KEY_GAP, 172.));
        p.rect_filled(field, 18. * u, white(0.08));
        let rim_c = if typing { lamp } else { white(0.18) };
        p.rect_stroke(
            field,
            18. * u,
            Stroke::new(if typing { 3. } else { 1.5 } * u, rim_c),
            StrokeKind::Inside,
        );
        icons::paint(
            &p,
            Rect::from_center_size(
                pos2(field.left() + 38. * u, field.center().y),
                Vec2::splat(30. * u),
            ),
            &icons::SEARCH,
            white(0.7),
            false,
        );
        let words = Rect::from_min_max(
            pos2(field.left() + 72. * u, field.top() + 8. * u),
            pos2(field.right() - 20. * u, field.bottom() - 8. * u),
        );
        let mut inner = ui.new_child(UiBuilder::new().id_salt("tv-search-words").max_rect(words));
        let v = inner.visuals_mut();
        v.extreme_bg_color = C::TRANSPARENT;
        v.text_cursor.stroke = Stroke::new(2.0_f32, lamp);
        let before = self.query.clone();
        let resp = inner.add_sized(
            words.size(),
            TextEdit::singleline(&mut self.query)
                .id(field_id())
                .frame(egui::Frame::NONE)
                .align(egui::Align2::LEFT_CENTER)
                .font(FontId::proportional(34. * u))
                .text_color(WHITE)
                .desired_width(words.width())
                .hint_text(
                    RichText::new(tr!("Titles, people, genres"))
                        .size(32. * u)
                        .color(white(0.45)),
                ),
        );
        if self.query != before {
            self.query_edited();
        }
        // The system keyboard's Enter (or Back) hands the page back to the remote.
        if resp.lost_focus() {
            self.tv.search.zone = Zone::Keys;
        }
        self.tv.search.typing = resp.has_focus();
        let mut typed_key: Option<Cap> = None;
        let caps = caps();
        let cell = |row: usize, col: usize, span: usize| {
            let x = LEFT + col as f32 * (KEY_W + KEY_GAP);
            let y = KEYS_TOP + row as f32 * (KEY_H + KEY_GAP);
            let w = span as f32 * KEY_W + (span - 1) as f32 * KEY_GAP;
            Rect::from_min_size(at(x, y), vec2(w, KEY_H) * u)
        };
        for (i, (cap, row, col, span)) in caps.iter().enumerate() {
            let r = cell(*row, *col, *span);
            let id = key_id(i);
            let resp = ui.interact(r, id, Sense::click());
            let on = lit_page && zone == Zone::Keys && self.tv.search.key == i;
            let hot = on || (pointing && resp.hovered());
            let lift = if still {
                f32::from(u8::from(hot))
            } else {
                ctx.animate_bool_with_time(id.with("lit"), hot, 0.1)
            };
            let r = Rect::from_center_size(r.center(), r.size() * (1. + 0.06 * lift));
            let fill = white(0.09).lerp_to_gamma(WHITE, lift);
            p.rect_filled(r, 14. * u, fill);
            let ink = WHITE.lerp_to_gamma(C::BLACK, lift);
            let icon = |icon: &'static icons::Icon| {
                icons::paint(
                    &p,
                    Rect::from_center_size(r.center(), Vec2::splat(32. * u)),
                    icon,
                    ink,
                    false,
                );
            };
            match cap {
                Cap::Char(c) => {
                    p.text(
                        r.center(),
                        Align2::CENTER_CENTER,
                        c.to_string(),
                        strong(32. * u),
                        ink,
                    );
                }
                Cap::Space => {
                    p.text(
                        r.center(),
                        Align2::CENTER_CENTER,
                        tr!("Space"),
                        strong(24. * u),
                        ink,
                    );
                }
                Cap::Delete => icon(&icons::BACKSPACE),
                Cap::Clear => icon(&icons::CLOSE),
                Cap::System => icon(&icons::KEYBOARD),
            }
            resp.widget_info(|| {
                let name = match cap {
                    Cap::Char(c) => c.to_string(),
                    Cap::Space => tr!("Space").into(),
                    Cap::Delete => tr!("Delete").into(),
                    Cap::Clear => tr!("Clear").into(),
                    Cap::System => tr!("System keyboard").into(),
                };
                WidgetInfo::labeled(Role::Button, true, name)
            });
            if resp.clicked_by(PointerButton::Primary) {
                self.tv.search.key = i;
                self.tv.search.col = *col;
                typed_key = Some(*cap);
            }
        }
        // What the focused key does, under the keyboard.
        let hint = match caps[self.tv.search.key.min(caps.len() - 1)].0 {
            Cap::System if zone == Zone::Keys => tr!("OK opens the system keyboard, for voice too"),
            Cap::Clear if zone == Zone::Keys => tr!("OK clears the search"),
            _ => tr!("Try “italian comedy 80s” or an actor’s name"),
        };
        let hint = limited(&p, hint, strong(22. * u), white(0.55), field.width(), 2);
        p.galley(
            at(LEFT, KEYS_TOP + 7. * (KEY_H + KEY_GAP) + 18.),
            hint,
            white(0.55),
        );

        // ---- The answer, in rows that slide up until the remote's is the first.
        let mut chosen: Option<(usize, usize)> = None;
        // The film in the light: Play plays it, and holding OK opens its menu.
        let mut lit_film: Option<Film> = None;
        let mut top = 0.;
        let mut tops = vec![];
        if note.is_some() {
            top += 92.;
        }
        for line in &lines {
            tops.push(top);
            top += line.height();
        }
        let most = (top - ROW_GAP - (1080. - SAFE_Y - TOP)).max(0.);
        let row_at = self.tv.search.row;
        let want = if zone == Zone::Answer && row_at > 0 {
            tops.get(row_at).copied().unwrap_or(0.).min(most)
        } else {
            0.
        };
        let shift = glide(&ctx, Id::unique("tv-search-rows"), want, 0.2);
        self.motion.mark(&p, Part::Words(1));
        let pane = Rect::from_min_max(at(PANE - 40., 0.), screen.max);
        let p = p.with_clip_rect(pane.intersect(p.clip_rect()));
        if let Some((line, sub)) = &note {
            let mut p = p.clone();
            p.multiply_opacity((1. - shift / 92.).clamp(0., 1.));
            let g = limited(&p, line, head(34. * u), WHITE, ROOM * u, 1);
            p.galley(at(PANE, TOP - shift), g, WHITE);
            p.text(
                at(PANE, TOP + 48. - shift),
                Align2::LEFT_TOP,
                sub,
                strong(24. * u),
                white(0.6),
            );
        }
        for (ri, line) in lines.iter().enumerate() {
            let y = TOP + tops[ri] - shift;
            if y > 1080. || y + line.height() < 0. {
                continue;
            }
            // A row leaving at the top fades as it goes.
            let gone = ((shift - tops[ri]) / line.height()).clamp(0., 1.);
            if gone >= 0.98 {
                continue;
            }
            let mut rp = p.clone();
            rp.multiply_opacity(1. - gone);
            if !line.name.is_empty() {
                let g = limited(&rp, &line.name, head(30. * u), WHITE, ROOM * u, 1);
                rp.galley(at(PANE, y + 18.) - vec2(0., g.size().y / 2.), g, WHITE);
            }
            let y = y + line.head();
            // Where the row stands once it has slid up.
            let rest_y = TOP + tops[ri] - want + line.head();
            // Where each card stands, and how far the row has slid.
            let mut x = 0.;
            let places: Vec<(f32, f32)> = (0..line.len())
                .map(|i| {
                    let (w, gap) = match &line.cards {
                        Cards::Words(words) => (pill_width(&rp, &words[i], u), PILL_GAP),
                        Cards::Tiles(_) => (TILE.x, TILE_GAP),
                        Cards::People(_) => (FACE.x, CARD_GAP),
                        Cards::Films(_) => (POSTER.x, CARD_GAP),
                    };
                    let at = x;
                    x += w + gap;
                    (at, w)
                })
                .collect();
            let card = self
                .tv
                .search
                .card(&line.key)
                .min(line.len().saturating_sub(1));
            let rest = slide(&places, card);
            let slid = glide(&ctx, Id::unique(("tv-search-row", &line.key)), rest, 0.15);
            for (i, (place, w)) in places.iter().enumerate() {
                let x = place - slid;
                if x > ROOM + SAFE_X + 40. {
                    break;
                }
                let fade = (1. + x / w).clamp(0., 1.);
                if fade <= 0.01 {
                    continue;
                }
                let r = Rect::from_min_size(at(PANE + x, y), vec2(*w, line.card_height()) * u);
                let id = card_id(&line.key, i);
                let resp = ui.interact(r.intersect(pane), id, Sense::click());
                let on = lit_page && zone == Zone::Answer && ri == row_at && i == card;
                let hot = on || (pointing && resp.hovered());
                let lift = if still {
                    f32::from(u8::from(hot))
                } else {
                    ctx.animate_bool_with_time(id.with("lift"), hot, 0.15)
                };
                let mut cp = rp.clone();
                cp.multiply_opacity(fade);
                let light = |glow: C, scale: f32, corner: f32| {
                    if hot {
                        let min = at(PANE + place - rest, rest_y);
                        let seat = Rect::from_min_size(min, vec2(*w, line.card_height()) * u);
                        tv_light::rest(&p, grown(seat, scale), corner * u, glow);
                    }
                };
                let here = ri == row_at && i == card && zone == Zone::Answer && !pointing;
                let from = motion::painted(&ctx, p.layer_id());
                match &line.cards {
                    Cards::Words(words) => {
                        resp.widget_info(|| {
                            WidgetInfo::labeled(Role::Button, true, words[i].clone())
                        });
                        word_pill(&cp, r, &words[i], lift, u);
                        light(WHITE, WORD_GROWN, line.card_height() * WORD_GROWN / 2.);
                    }
                    Cards::Tiles(tiles) => {
                        let t = &tiles[i];
                        resp.widget_info(|| {
                            WidgetInfo::labeled(Role::Button, true, t.name.clone())
                        });
                        let tex = t
                            .picture
                            .as_deref()
                            .and_then(|url| self.art.get(&ctx, url, 480))
                            .map(|(t, _)| t);
                        let pane = genre_tile(&cp, r, tex, &t.name, lift, u);
                        light(MIST, TILE_GROWN, TILE_CORNER);
                        if hot || here || self.motion.awaits(|| t.opens_name().to_owned()) {
                            self.motion.card(&p, t.opens_name(), pane, from);
                        }
                    }
                    Cards::People(people) => {
                        let who = people[i];
                        resp.widget_info(|| {
                            let said = format!("{}, {}", who.name(), who.role().label());
                            WidgetInfo::labeled(Role::Button, true, said)
                        });
                        let tex = who
                            .portrait(330)
                            .and_then(|url| self.art.get(&ctx, &url, 342))
                            .map(|(t, _)| t);
                        let role = who.role().label();
                        let pane = tv_title::person_card(&cp, r, tex, who.name(), role, lift, u);
                        light(MIST, CARD_GROWN, CARD_CORNER);
                        if hot || here || self.motion.awaits(|| who.name().to_owned()) {
                            self.motion.card(&p, who.name(), pane, from);
                        }
                    }
                    Cards::Films(films) => {
                        let f = &films[i];
                        resp.widget_info(|| {
                            WidgetInfo::labeled(Role::Button, true, f.title().into_owned())
                        });
                        if on {
                            self.dwell(&ctx, f);
                        }
                        if hot {
                            lit_film = Some(f.clone());
                        }
                        let card_on = self.tv_card(&ctx, &cp, r, f, false, lift, lamp, u);
                        light(card_on.glow, FOCUS_SCALE, CARD_CORNER);
                        if hot || here || self.motion.awaits(|| f.key()) {
                            self.motion.card(&p, &f.key(), card_on.pane, from);
                        }
                    }
                }
                if resp.clicked_by(PointerButton::Primary) || (on && asks.contains(&Ask::Choose)) {
                    chosen = Some((ri, i));
                }
            }
        }
        // ---- What was asked.
        if lit_film.is_some() {
            self.tv.keys.has_menu();
        }
        for a in asks {
            match a {
                Ask::Type(cap) => typed_key = Some(cap),
                Ask::Spine => self.tv.channels.open_spine = true,
                Ask::Play => {
                    if let Some(f) = lit_film.take() {
                        self.play(&f, None, false);
                    }
                }
                Ask::Menu => {
                    if let Some(f) = lit_film.take() {
                        self.tv_menu_open(f, "");
                    }
                }
                Ask::Choose | Ask::None => {}
            }
        }
        match typed_key {
            Some(Cap::Char(c)) => {
                self.query.push(c);
                self.query_edited();
            }
            Some(Cap::Space) => {
                if !self.query.is_empty() && !self.query.ends_with(' ') {
                    self.query.push(' ');
                }
            }
            Some(Cap::Delete) => {
                if self.query.pop().is_some() {
                    self.query_edited();
                }
            }
            Some(Cap::Clear) => self.clear_search(),
            Some(Cap::System) => {
                ctx.memory_mut(|m| m.request_focus(field_id()));
            }
            None => {}
        }
        if let Some((row, card)) = chosen {
            let line = &lines[row];
            // A pointer's choice is where the remote goes on from.
            let nav = &mut self.tv.search;
            nav.zone = Zone::Answer;
            nav.row = row;
            nav.row_key = line.key.clone();
            nav.cards.insert(line.key.clone(), card);
            match &line.cards {
                Cards::Words(q) => {
                    let q = q[card].clone();
                    self.run(&q);
                    self.tv.search.follow = true;
                }
                Cards::Tiles(tiles) => {
                    let page = match &tiles[card].opens {
                        Opens::Theme(t) => t.browse(),
                        Opens::Asked(b) => b.clone(),
                    };
                    self.open_genre(page);
                }
                Cards::People(people) => {
                    if typed {
                        backend::remember_query(&mut self.history, people[card].name(), false);
                    }
                    self.open_known(people[card]);
                }
                Cards::Films(films) => {
                    self.open(films[card].clone());
                }
            }
        }
    }
    /// Choose the people Search shows before anything is typed: the ones behind what the library
    /// holds come first.
    pub(super) fn meet_people(&mut self) {
        let revision = self.library.revision();
        if self.faces.0 == Some(revision) {
            return;
        }
        self.faces.0 = Some(revision);
        let kept = self.library.clone();
        let jobs = self.jobs.clone();
        if let Ok(rt) = backend::runtime() {
            rt.spawn_blocking(move || {
                jobs.post(Msg::Faces(atlas::faces(&kept, FACES)));
                atlas::warm();
            });
        }
    }
}
fn pill_width(p: &Painter, words: &str, u: f32) -> f32 {
    let g = limited(p, words, strong(26. * u), WHITE, 420. * u, 1);
    (g.size().x / u).ceil() + 34. + 30. + 12. + 34.
}
/// A recent search.
fn word_pill(p: &Painter, r: Rect, words: &str, lift: f32, u: f32) {
    let r = grown(r, 1. + (WORD_GROWN - 1.) * ease_out(lift));
    let radius = r.height() / 2.;
    p.rect_filled(r, radius, white(0.09).lerp_to_gamma(WHITE, lift));
    if lift < 0.5 {
        rim(p, r, radius, edge(), sheen(), 1.);
    }
    let ink = white(0.92).lerp_to_gamma(C::BLACK, lift);
    let icon = pos2(r.left() + (34. + 15.) * u, r.center().y);
    icons::paint(
        p,
        Rect::from_center_size(icon, Vec2::splat(28. * u)),
        &icons::HISTORY,
        ink.gamma_multiply(0.8),
        false,
    );
    let g = limited(p, words, strong(26. * u), ink, 420. * u, 1);
    let x = r.left() + (34. + 30. + 12.) * u;
    p.galley(pos2(x, r.center().y - g.size().y / 2.), g, ink);
}
/// Shade that gathers toward the foot of a rounded card, from `from` of its height down, and
/// keeps to its corners.
pub(super) fn foot_shade(p: &Painter, r: Rect, from: f32, shade: C, radius: f32) {
    let foot = Rect::from_min_max(pos2(r.left(), r.top() + r.height() * from), r.max);
    let corner = radius.round() as u8;
    let round = CornerRadius {
        nw: 0,
        ne: 0,
        sw: corner,
        se: corner,
    };
    let last = foot.bottom() - radius;
    art::gradient(p, foot.with_max_y(last), C::TRANSPARENT, shade, true);
    p.rect_filled(foot.with_min_y(last), round, shade);
}
/// A genre's tile: a picture that carries it, its name over a shade at the foot.
pub(super) fn genre_tile(
    p: &Painter,
    r: Rect,
    picture: Option<egui::TextureHandle>,
    name: &str,
    lift: f32,
    u: f32,
) -> Pane {
    let r = grown(r, 1. + (TILE_GROWN - 1.) * ease_out(lift));
    let radius = TILE_CORNER * u;
    art::seat(
        p,
        r,
        radius,
        (C::from_black_alpha(110), 18, 6),
        picture.as_ref(),
    );
    // Dark enough for white type on any frame; the lit one shows more of its picture.
    let dark = 118. - 60. * lift;
    match &picture {
        Some(tex) => art::cover_dim(p, r, tex, radius.round() as u8, dark / 255.),
        None => {
            p.rect_filled(r, radius, C::from_black_alpha(dark as u8));
        }
    }
    let clip = p.with_clip_rect(r.intersect(p.clip_rect()));
    foot_shade(&clip, r, 0.4, C::from_black_alpha(150), radius);
    let g = limited(p, name, head(29. * u), WHITE, r.width() - 40. * u, 2);
    p.galley(
        pos2(r.left() + 20. * u, r.bottom() - 16. * u - g.size().y),
        g,
        WHITE,
    );
    p.rect_stroke(
        r,
        radius,
        Stroke::new(1.0_f32, edge().lerp_to_gamma(white(0.5), lift)),
        StrokeKind::Inside,
    );
    Pane {
        rect: r,
        radius,
        picture,
        keep: Vec2::splat(0.5),
        soft: false,
    }
}
/// How much larger a recent search and a genre's tile stand in the light.
const WORD_GROWN: f32 = 1.05;
const TILE_GROWN: f32 = 1.06;
const TILE_CORNER: f32 = 16.;

#[cfg(test)]
mod tests {
    use super::*;
    fn rows(lens: &[usize]) -> Vec<Slot> {
        let slot = |(i, len): (usize, &usize)| Slot {
            key: format!("row {i}").into(),
            len: *len,
            grid: false,
        };
        lens.iter().enumerate().map(slot).collect()
    }
    fn walk(nav: &mut SearchNav, rows: &[Slot], keys: &[TvKey]) -> Vec<Ask> {
        keys.iter()
            .map(|k| step(nav, rows, *k))
            .filter(|a| *a != Ask::None)
            .collect()
    }
    #[test]
    fn the_keyboard_walks_by_columns_and_types() {
        let mut nav = SearchNav::default();
        assert_eq!(
            walk(&mut nav, &[], &[TvKey::Ok]),
            vec![Ask::Type(Cap::Char('a'))]
        );
        walk(&mut nav, &[], &[TvKey::Right, TvKey::Right, TvKey::Down]);
        assert_eq!(caps()[nav.key].0, Cap::Char('i'));
        // Down to the last row lands on the wide key under the column.
        walk(&mut nav, &[], &[TvKey::Down; 8]);
        assert_eq!(caps()[nav.key].0, Cap::Delete);
        walk(&mut nav, &[], &[TvKey::Right, TvKey::Right]);
        assert_eq!(caps()[nav.key].0, Cap::System);
        // Up keeps the column it came down.
        walk(&mut nav, &[], &[TvKey::Up]);
        assert_eq!(caps()[nav.key].0, Cap::Char('0'));
    }
    #[test]
    fn a_chosen_recent_search_hands_the_remote_to_its_results() {
        let mut nav = SearchNav {
            follow: true,
            ..Default::default()
        };
        // Still on its way: another OK types nothing.
        nav.answered(false, true);
        assert_eq!(walk(&mut nav, &[], &[TvKey::Ok]), vec![]);
        // Regression: the titles were on screen, and the remote waited for the slowest add-on.
        nav.answered(true, true);
        assert_eq!(nav.zone, Zone::Answer);
        assert_eq!(walk(&mut nav, &rows(&[3]), &[TvKey::Ok]), vec![Ask::Choose]);
        // An arrow in the meantime keeps the remote where the viewer took it.
        let mut nav = SearchNav {
            follow: true,
            ..Default::default()
        };
        walk(&mut nav, &[], &[TvKey::Down]);
        nav.answered(true, false);
        assert_eq!(nav.zone, Zone::Keys);
    }
    #[test]
    fn new_words_start_at_the_first_card() {
        let mut nav = SearchNav {
            row: 1,
            zone: Zone::Answer,
            ..Default::default()
        };
        nav.cards.insert("films".into(), 6);
        nav.restart();
        assert!(nav.row == 0 && nav.cards.is_empty() && nav.zone == Zone::Keys);
    }
    #[test]
    fn the_edges_lead_to_the_spine_and_the_answer() {
        let mut nav = SearchNav::default();
        assert_eq!(walk(&mut nav, &[], &[TvKey::Left]), vec![Ask::Spine]);
        // Nothing to the right yet: the remote stays on the keys.
        walk(&mut nav, &[], &[TvKey::Right; 6]);
        assert_eq!((nav.zone, caps()[nav.key].0), (Zone::Keys, Cap::Char('f')));
        let two = rows(&[4, 2]);
        walk(&mut nav, &two, &[TvKey::Right]);
        assert_eq!(nav.zone, Zone::Answer);
        walk(&mut nav, &two, &[TvKey::Down, TvKey::Down]);
        assert_eq!(nav.row, 1);
        assert_eq!(walk(&mut nav, &two, &[TvKey::Ok]), vec![Ask::Choose]);
        // Left from a row's first card is the way back to the keys, on every row.
        walk(&mut nav, &two, &[TvKey::Right, TvKey::Right, TvKey::Right]);
        assert_eq!(nav.card("row 1"), 1, "a row ends at its last card");
        walk(&mut nav, &two, &[TvKey::Left, TvKey::Left]);
        assert_eq!(nav.zone, Zone::Keys);
    }
    #[test]
    fn a_wheel_turned_over_the_rows_is_for_them() {
        let mut nav = SearchNav::default();
        let two = rows(&[4, 2]);
        assert!(!nav.enter_rows(&two, TvKey::Ok) && !nav.enter_rows(&[], TvKey::Down));
        assert!(nav.enter_rows(&two, TvKey::Down));
        assert_eq!((nav.zone, nav.row), (Zone::Answer, 0));
        // There already: the next notch moves.
        assert!(!nav.enter_rows(&two, TvKey::Down));
        walk(&mut nav, &two, &[TvKey::Down]);
        assert_eq!(nav.row, 1);
    }
    #[test]
    fn a_grid_keeps_the_column_and_other_rows_their_own_card() {
        let mut lines = rows(&[5, 3, 3, 2, 6]);
        for l in &mut lines[1..4] {
            l.grid = true;
        }
        let mut nav = SearchNav {
            zone: Zone::Answer,
            ..Default::default()
        };
        walk(&mut nav, &lines, &[TvKey::Right, TvKey::Right, TvKey::Down]);
        assert_eq!((nav.row, nav.card("row 1")), (1, 0));
        walk(&mut nav, &lines, &[TvKey::Right, TvKey::Right, TvKey::Down]);
        assert_eq!((nav.row, nav.card("row 2")), (2, 2));
        // A shorter line gives its last tile.
        walk(&mut nav, &lines, &[TvKey::Down]);
        assert_eq!((nav.row, nav.card("row 3")), (3, 1));
        walk(&mut nav, &lines, &[TvKey::Down]);
        assert_eq!((nav.row, nav.card("row 4")), (4, 0));
        walk(&mut nav, &lines, &[TvKey::Up; 4]);
        assert_eq!((nav.row, nav.card("row 0")), (0, 2));
    }
    #[test]
    fn a_row_that_arrives_above_the_remote_does_not_take_its_place() {
        let mut nav = SearchNav::default();
        let two = rows(&[4, 2]);
        nav.settle(&two);
        walk(&mut nav, &two, &[TvKey::Right; 6]);
        walk(&mut nav, &two, &[TvKey::Down]);
        let mut three = two.clone();
        three.insert(
            0,
            Slot {
                key: "new".into(),
                len: 3,
                grid: false,
            },
        );
        nav.settle(&three);
        assert_eq!((nav.row, &*nav.row_key), (2, "row 1"));
        // It is gone: the remote stays near where it was; nothing at all: back to the keys.
        nav.settle(&two[..1]);
        assert_eq!((nav.row, nav.zone), (0, Zone::Answer));
        nav.settle(&[]);
        assert_eq!(nav.zone, Zone::Keys);
    }
    #[test]
    fn a_row_slides_until_its_end_is_on_screen() {
        let cards: Vec<(f32, f32)> = (0..10).map(|i| (i as f32 * 204., 176.)).collect();
        assert_eq!(slide(&cards, 0), 0.);
        assert_eq!(slide(&cards, 2), 408.);
        assert_eq!(slide(&cards, 9), 9. * 204. + 176. - ROOM);
        // One that fits does not move.
        assert_eq!(slide(&cards[..4], 3), 0.);
        // Three tiles fill the pane exactly.
        let line = TILE.x * 3. + TILE_GAP * 2.;
        assert!((line - ROOM).abs() < 0.5);
    }

    /// Regression: with Android's keyboard put away the arrows stayed in the words, and the
    /// remote seemed dead.
    #[test]
    fn the_arrows_lead_out_of_the_words() {
        let ctx = Context::default();
        let words = "ab".to_owned();
        let frame = |events: Vec<Event>| {
            let input = egui::RawInput {
                events,
                ..Default::default()
            };
            let mut out = false;
            crate::run_headless(&ctx, input, |ui| {
                out = leaves_the_words(ui.ctx(), &words);
                ui.add(TextEdit::singleline(&mut words.clone()).id(field_id()));
            });
            out
        };
        let press = |key| {
            vec![Event::Key {
                key,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: Modifiers::NONE,
            }]
        };
        ctx.memory_mut(|m| m.request_focus(field_id()));
        frame(vec![]);
        assert!(frame(press(Key::ArrowDown)) && frame(press(Key::ArrowUp)));
        // Up went to the start of the words: Left leads out there, Right goes along them first.
        assert!(frame(press(Key::ArrowLeft)));
        assert!(!frame(press(Key::ArrowRight)) && !frame(press(Key::ArrowRight)));
        assert!(frame(press(Key::ArrowRight)));
    }
}
