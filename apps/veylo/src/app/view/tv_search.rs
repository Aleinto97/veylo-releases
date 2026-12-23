//! The television's Search. The left third is a keyboard for the remote: a grid of big keys
//! (a–z, 0–9, space, delete, clear, and one that opens the system keyboard for voice and
//! other input). The right two thirds answer as you type: recent searches while nothing is
//! typed, then the results in channels by kind (Films, Series…) that slide under a fixed
//! focus. Back clears what is typed, then leaves (see `chrome::view`).
use super::tv_home::{unit, LEFT, SAFE_X};
use super::tv_kit::{big_row, Row, RowEnd, TvKey};
use super::*;
use std::collections::HashMap;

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
    /// The answer on the right: a result row, or the recent searches.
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
    /// The row of the answer, and the card on each row (by the row's name).
    row: usize,
    cards: HashMap<&'static str, usize>,
    /// The system keyboard had the words at the end of the last frame.
    pub typing: bool,
    /// A recent search was chosen: its first results take the remote.
    follow: bool,
}
impl SearchNav {
    /// The words changed: their results are read from the first card again.
    pub(super) fn restart(&mut self) {
        self.row = 0;
        self.cards.clear();
        self.follow = false;
    }
    /// The answer of this frame: `rows` of results, or `waiting` for them.
    fn answered(&mut self, rows: bool, waiting: bool) {
        if self.follow && !waiting {
            self.follow = false;
            if rows {
                self.zone = Zone::Answer;
                self.row = 0;
            }
        }
    }
}
/// What a press asks beyond moving.
#[derive(Debug, PartialEq)]
enum Ask {
    None,
    Type(Cap),
    /// OK on the answer where the remote is.
    Choose,
    Spine,
}
/// One press on the keyboard and an answer of `rows` (each its length). Pure.
fn step(nav: &mut SearchNav, rows: &[usize], key: TvKey) -> Ask {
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
                    nav.row = nav.row.min(rows.len() - 1);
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
        (Zone::Answer, TvKey::Up | TvKey::PrevPage) if nav.row > 0 => nav.row -= 1,
        (Zone::Answer, TvKey::Down | TvKey::NextPage) if nav.row + 1 < rows.len() => nav.row += 1,
        _ => {}
    }
    Ask::None
}
/// The answer on the right of the page.
enum Answer {
    /// Nothing typed: the recent searches.
    Recent(Vec<String>),
    /// Result rows: a name and the titles.
    Rows(Vec<(&'static str, Films)>),
    /// A line instead (waiting, nothing found).
    Line(String, String),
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
/// The right pane, 1080p pixels.
const PANE: f32 = 760.;
const KEY_W: f32 = 84.;
const KEY_H: f32 = 68.;
const KEY_GAP: f32 = 10.;
const KEYS_TOP: f32 = 210.;
const POSTER: Vec2 = vec2(176., 264.);
const CARD_GAP: f32 = 28.;
/// From one result row to the next.
const ROW_STEP: f32 = 372.;
/// The focused row's name.
const ROW_NAME: f32 = 230.;
/// The id of the words, also the system keyboard's field.
pub(in crate::app) fn field_id() -> Id {
    Id::unique("tv-search-field")
}
impl App {
    /// The television's Search, in place of the scrolling page.
    pub(super) fn tv_search(&mut self, ui: &mut Ui, screen: Rect, keys: bool) {
        let ctx = ui.ctx().clone();
        let u = unit(&ctx);
        let still = still(&ctx);
        let lamp = self.accent;
        let at = |x: f32, y: f32| pos2(screen.left() + x * u, screen.top() + y * u);
        let p = ui.painter_at(screen);
        p.rect_filled(screen, 0., C::from_gray(8));
        // ---- What the right side answers.
        let typed = !self.query.trim().is_empty();
        let answer = if !typed {
            Answer::Recent(self.history.queries.iter().take(7).cloned().collect())
        } else if self.results.is_empty() {
            if self.searching || self.search_debounce.is_some() {
                Answer::Line("Searching…".into(), "Results come as you type.".into())
            } else if self.submitted.is_empty() {
                Answer::Line(String::new(), String::new())
            } else {
                Answer::Line(
                    format!("Nothing found for “{}”", self.query.trim()),
                    "Check the spelling, or add a provider in Settings › Providers.".into(),
                )
            }
        } else {
            let page = self.shelves(ui);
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
            let rows: Vec<(&'static str, Films)> = if groups.iter().all(Vec::is_empty) {
                // Vibe results are one ranked row.
                vec![("Results", page.shown.clone())]
            } else {
                ["Films", "Series", "Anime", "More"]
                    .into_iter()
                    .zip(groups)
                    .filter(|(_, g)| !g.is_empty())
                    .collect()
            };
            Answer::Rows(rows)
        };
        let lens: Vec<usize> = match &answer {
            Answer::Recent(q) if !q.is_empty() => vec![1; q.len()],
            Answer::Rows(r) => r.iter().map(|(_, f)| f.len()).collect(),
            _ => vec![],
        };
        self.tv.search.answered(
            matches!(answer, Answer::Rows(_)),
            self.searching || self.search_debounce.is_some(),
        );
        // ---- The remote, unless the system keyboard has the words.
        let typing = ctx.memory(|m| m.has_focus(field_id()));
        let mut asks = vec![];
        if keys && !typing && !self.tv.pointer.on {
            for k in self.tv.keys.take(&ctx) {
                let nav = &mut self.tv.search;
                let a = match (&answer, nav.zone, k) {
                    // Across a result row; Left from its first card back to the keys.
                    (Answer::Rows(rows), Zone::Answer, TvKey::Left | TvKey::Right) => {
                        let name = rows[nav.row.min(rows.len() - 1)].0;
                        let len = rows[nav.row.min(rows.len() - 1)].1.len();
                        let c = nav.cards.entry(name).or_default();
                        if k == TvKey::Right {
                            *c = (*c + 1).min(len.saturating_sub(1));
                        } else if *c == 0 {
                            nav.zone = Zone::Keys;
                        } else {
                            *c -= 1;
                        }
                        Ask::None
                    }
                    (Answer::Recent(_), Zone::Answer, TvKey::Left) => {
                        nav.zone = Zone::Keys;
                        Ask::None
                    }
                    _ => step(nav, &lens, k),
                };
                if a != Ask::None {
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
                self.tv.search.zone = Zone::Keys;
                self.query_edited();
            }
        }
        let nav = &mut self.tv.search;
        if lens.is_empty() {
            nav.zone = Zone::Keys;
        }
        nav.row = nav.row.min(lens.len().saturating_sub(1));
        let zone = nav.zone;
        let pointer = self.tv.pointer.on;
        let lit_page = keys && !typing && !pointer;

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
                    RichText::new("Films and series")
                        .size(34. * u)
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
            let id = Id::unique(("tv-search-key", i));
            let resp = ui.interact(r, id, Sense::click());
            let on = lit_page && zone == Zone::Keys && self.tv.search.key == i;
            let hot = on || (pointer && resp.hovered());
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
                        "Space",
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
                    Cap::Space => "Space".into(),
                    Cap::Delete => "Delete".into(),
                    Cap::Clear => "Clear".into(),
                    Cap::System => "System keyboard".into(),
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
        let note = match caps[self.tv.search.key.min(caps.len() - 1)].0 {
            Cap::System if zone == Zone::Keys => "OK opens the system keyboard, for voice too",
            Cap::Clear if zone == Zone::Keys => "OK clears the search",
            _ => "Results update as you type",
        };
        p.text(
            at(LEFT, KEYS_TOP + 7. * (KEY_H + KEY_GAP) + 18.),
            Align2::LEFT_TOP,
            note,
            strong(22. * u),
            white(0.55),
        );

        // ---- The answer.
        let x0 = PANE;
        let right = 1920. - SAFE_X;
        let mut choose: Option<Film> = None;
        let mut run: Option<String> = None;
        let on_answer = lit_page && zone == Zone::Answer;
        match &answer {
            Answer::Recent(queries) => {
                p.text(
                    at(x0, 96.),
                    Align2::LEFT_TOP,
                    "Recent searches",
                    head(34. * u),
                    WHITE,
                );
                if queries.is_empty() {
                    p.text(
                        at(x0, 160.),
                        Align2::LEFT_TOP,
                        "Type a title with the keys at the left.",
                        strong(24. * u),
                        white(0.6),
                    );
                }
                let mut y = 168.;
                for (i, q) in queries.iter().enumerate() {
                    let row = Row::new(q.clone()).end(RowEnd::Chevron);
                    let r = Rect::from_min_size(at(x0, y), vec2(right - x0, row.height()) * u);
                    let resp = ui.interact(r, Id::unique(("tv-search-recent", i)), Sense::click());
                    let on = on_answer && self.tv.search.row == i;
                    let lit = f32::from(u8::from(on || (pointer && resp.hovered())));
                    big_row(&p, r, &row, lit, lamp, u);
                    if resp.clicked_by(PointerButton::Primary)
                        || (on && asks.contains(&Ask::Choose))
                    {
                        run = Some(q.clone());
                    }
                    y += row.height() + 10.;
                }
            }
            Answer::Line(head_line, sub) => {
                p.text(
                    at(x0, 96.),
                    Align2::LEFT_TOP,
                    head_line,
                    head(34. * u),
                    WHITE,
                );
                p.text(
                    at(x0, 150.),
                    Align2::LEFT_TOP,
                    sub,
                    strong(24. * u),
                    white(0.6),
                );
            }
            Answer::Rows(rows) => {
                let count = rows.iter().map(|r| r.1.len()).sum::<usize>();
                p.text(
                    at(x0, 96.),
                    Align2::LEFT_TOP,
                    format!(
                        "{count} {} for “{}”",
                        if count == 1 { "result" } else { "results" },
                        self.query.trim()
                    ),
                    head(34. * u),
                    WHITE,
                );
                // The rows slide up under a focus that stays on the first.
                let focus_row = self.tv.search.row as f32;
                let shift = glide(&ctx, Id::unique("tv-search-rows"), focus_row, 0.2);
                let clip = Rect::from_min_max(at(x0 - 40., 150.), screen.max);
                for (ri, (name, films)) in rows.iter().enumerate() {
                    let dy = (ri as f32 - shift) * ROW_STEP;
                    if dy < -ROW_STEP || dy > 1080. {
                        continue;
                    }
                    let fade = (1. + (ri as f32 - shift)).clamp(0., 1.);
                    let mut rp = p.with_clip_rect(clip.intersect(p.clip_rect()));
                    rp.multiply_opacity(fade);
                    rp.text(
                        at(x0, ROW_NAME + dy),
                        Align2::LEFT_CENTER,
                        *name,
                        head(30. * u),
                        WHITE,
                    );
                    let card = self.tv.search.cards.get(name).copied().unwrap_or(0);
                    let card = card.min(films.len().saturating_sub(1));
                    let offset = glide(
                        &ctx,
                        Id::unique(("tv-search-row", *name)),
                        card as f32,
                        0.15,
                    );
                    let first = (offset.floor() as usize).saturating_sub(1);
                    let row_clip = Rect::from_min_max(at(x0 - 40., 0.), screen.max);
                    let cp_base = rp.with_clip_rect(row_clip.intersect(rp.clip_rect()));
                    for (i, f) in films.iter().enumerate().skip(first) {
                        let x = x0 + (i as f32 - offset) * (POSTER.x + CARD_GAP);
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
                        let r = Rect::from_min_size(at(x, ROW_NAME + 36. + dy), POSTER * u);
                        let id = Id::unique(("tv-search-card", *name, i));
                        let resp = ui.interact(r, id, Sense::click());
                        let on = on_answer && ri == self.tv.search.row && i == card;
                        let hot = on || (pointer && resp.hovered());
                        let lift = if still {
                            f32::from(u8::from(hot))
                        } else {
                            ctx.animate_bool_with_time(id.with("lift"), hot, 0.15)
                        };
                        let mut cp = cp_base.clone();
                        cp.multiply_opacity(fade_l);
                        resp.widget_info(|| {
                            WidgetInfo::labeled(Role::Button, true, f.name.clone())
                        });
                        self.tv_card(&ctx, &cp, r, f, false, lift, lamp, u);
                        if resp.clicked_by(PointerButton::Primary)
                            || (on && asks.contains(&Ask::Choose))
                        {
                            choose = Some(f.clone());
                        }
                    }
                }
            }
        }
        // ---- What was asked.
        for a in asks {
            match a {
                Ask::Type(cap) => typed_key = Some(cap),
                Ask::Spine => self.tv.channels.open_spine = true,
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
        if let Some(q) = run {
            self.run(&q);
            self.tv.search.zone = Zone::Keys;
            self.tv.search.follow = true;
        }
        if let Some(f) = choose {
            // Searches run as they are typed: the one that found something is worth keeping.
            backend::remember_query(&mut self.history, self.query.trim());
            self.open(f);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn walk(nav: &mut SearchNav, rows: &[usize], keys: &[TvKey]) -> Vec<Ask> {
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
        nav.answered(true, false);
        assert_eq!(nav.zone, Zone::Answer);
        assert_eq!(walk(&mut nav, &[3], &[TvKey::Ok]), vec![Ask::Choose]);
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
            ..Default::default()
        };
        nav.cards.insert("Films", 6);
        nav.restart();
        assert!(nav.row == 0 && nav.cards.is_empty());
    }
    #[test]
    fn the_edges_lead_to_the_spine_and_the_answer() {
        let mut nav = SearchNav::default();
        assert_eq!(walk(&mut nav, &[], &[TvKey::Left]), vec![Ask::Spine]);
        // Nothing to the right yet: the remote stays on the keys.
        walk(&mut nav, &[], &[TvKey::Right; 6]);
        assert_eq!((nav.zone, caps()[nav.key].0), (Zone::Keys, Cap::Char('f')));
        walk(&mut nav, &[4, 2], &[TvKey::Right]);
        assert_eq!(nav.zone, Zone::Answer);
        walk(&mut nav, &[4, 2], &[TvKey::Down, TvKey::Down]);
        assert_eq!(nav.row, 1);
        assert_eq!(walk(&mut nav, &[4, 2], &[TvKey::Ok]), vec![Ask::Choose]);
    }
}
