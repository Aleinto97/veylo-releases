//! The television's shared pieces. Every TV page is a fixed composition (a picture or plain
//! black, a block of information on the left, and one list the remote moves through), so they
//! share how the remote is read and how the common parts are drawn:
//!
//! - [`Remote`]: the keys as they were pressed: repeats known, one thing after the other.
//! - [`Keys`]: the remote taken from egui on a page that moves its own focus.
//! - [`TvPanel`]: the drawer on the right where every choice opens (never a dropdown).
//! - [`big_row`], [`orb`], [`season_row`], [`episode_card`]: the ten-foot controls.
//!
//! Sizes are 1080p pixels times `u` (see `tv_home::unit`).
use super::tv_home::{unit, SAFE_X, SAFE_Y};
use super::*;

/// A remote press, as a TV page reads it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(in crate::app) enum TvKey {
    Up,
    Down,
    Left,
    Right,
    Ok,
    /// CH- / Page Up.
    PrevPage,
    /// CH+ / Page Down.
    NextPage,
    /// The remote's Play/Pause.
    Play,
    /// The remote's Menu key.
    Menu,
}
impl TvKey {
    fn of(key: Key) -> Option<Self> {
        Some(match key {
            Key::ArrowUp => Self::Up,
            Key::ArrowDown => Self::Down,
            Key::ArrowLeft => Self::Left,
            Key::ArrowRight => Self::Right,
            Key::Enter => Self::Ok,
            Key::PageUp => Self::PrevPage,
            Key::PageDown => Self::NextPage,
            k if k == crate::MEDIA_PLAY => Self::Play,
            k if k == crate::MENU_KEY => Self::Menu,
            _ => return None,
        })
    }
}
/// The remote, taken from egui for a page that moves its own focus. A page claims it while it
/// draws ([`Keys::claim`]); the next frame's `raw_input_hook` then takes the keys before egui
/// reads them ([`Keys::hook`]), so egui's own arrow travel and Enter-clicks never run under it.
/// Back is never taken: the app's Back chain closes panels and pages in one place.
#[derive(Default)]
pub(in crate::app) struct Keys {
    claimed: bool,
    /// What the remote is on has actions of its own, which holding OK (or MENU) opens.
    menu: bool,
    /// The presses and whether each is the key held down repeating.
    presses: Vec<(TvKey, bool)>,
    pass: u64,
}
impl Keys {
    /// This frame's page reads the remote itself.
    pub fn claim(&mut self) {
        self.claimed = true;
    }
    /// What the remote is on has a menu.
    pub fn has_menu(&mut self) {
        self.menu = true;
    }
    /// Whether what the remote was on last frame had a menu, asked once a frame.
    pub fn take_menu(&mut self) -> bool {
        std::mem::take(&mut self.menu)
    }
    /// Take the claimed keys out of the frame's input. Returns whether any was taken.
    pub fn hook(&mut self, ctx: &Context, raw: &mut RawInput) -> bool {
        self.presses.clear();
        if !std::mem::take(&mut self.claimed) {
            return false;
        }
        let mut taken = false;
        raw.events.retain(|e| match e {
            Event::Key {
                key,
                pressed,
                repeat,
                modifiers,
                ..
            } if modifiers.is_none() => match TvKey::of(*key) {
                Some(k) => {
                    taken = true;
                    if *pressed {
                        self.presses.push((k, *repeat));
                    }
                    false
                }
                None => true,
            },
            _ => true,
        });
        self.pass = ctx.cumulative_pass_nr();
        if taken {
            ctx.request_repaint();
        }
        taken
    }
    /// The presses taken for this pass; an older pass's are dropped, never replayed.
    pub fn take(&mut self, ctx: &Context) -> Vec<TvKey> {
        self.take_all(ctx).into_iter().map(|(k, _)| k).collect()
    }
    /// The presses taken for this pass, leaving out a held key's repeats: for a choice a
    /// key held a moment too long must not make twice.
    pub fn take_fresh(&mut self, ctx: &Context) -> Vec<TvKey> {
        self.take_all(ctx)
            .into_iter()
            .filter_map(|(k, repeat)| (!repeat).then_some(k))
            .collect()
    }
    /// The presses taken for this pass, each with whether it is a held key's repeat.
    pub fn take_all(&mut self, ctx: &Context) -> Vec<(TvKey, bool)> {
        let presses = std::mem::take(&mut self.presses);
        if self.pass == ctx.cumulative_pass_nr() {
            presses
        } else {
            Vec::new()
        }
    }
}

/// The remote's keys before anything reads them: which are down, so that a held one's repeats are
/// known for what they are (egui-winit sends them as new presses), and one thing after the other.
#[derive(Default)]
pub(in crate::app) struct Remote {
    /// The keys that are down, and when each last said so.
    down: std::collections::HashMap<Key, f64>,
    /// Pressed after what this frame does: the next one's.
    later: Vec<Event>,
}
/// Does something where the remote is, instead of moving it.
fn acts(key: Key) -> bool {
    matches!(key, Key::Enter | Key::Escape) || key == crate::MEDIA_PLAY || key == crate::MENU_KEY
}
impl Remote {
    /// A repeat comes sooner than this after the one before (Android's first after 400 ms,
    /// X11's after 660). Later, the release was lost on the way and it is a new press.
    const REPEAT: f64 = 0.9;
    /// Marks the presses that are a held key repeating. A key that acts does so once however
    /// long it is held: a Back held a moment must not walk out of the player, the page and the app.
    /// Runs in `raw_input_hook` whatever is on the screen, before anything takes a key.
    pub fn follow(&mut self, now: f64, events: &mut Vec<Event>) {
        events.retain_mut(|e| match e {
            Event::Key {
                key,
                pressed,
                repeat,
                ..
            } => {
                let was = self.down.remove(key);
                *repeat = *pressed && was.is_some_and(|t| now - t < Self::REPEAT);
                if *pressed {
                    self.down.insert(*key, now);
                }
                !(*repeat && acts(*key))
            }
            _ => true,
        });
    }
    /// A frame moves the remote or acts where it is, never both: a slow one gathers a whole run
    /// of presses (Right and OK, OK twice), and each is meant for what the one before it left.
    /// What comes after waits for the next frame. Returns whether anything does.
    pub fn in_turn(&mut self, events: &mut Vec<Event>) -> bool {
        let mut all = std::mem::take(&mut self.later);
        all.append(events);
        let (mut moved, mut acted) = (false, false);
        let end = all.iter().position(|e| {
            let Event::Key {
                key, pressed: true, ..
            } = e
            else {
                return false;
            };
            let acts = acts(*key);
            if acted || acts && moved {
                return true;
            }
            (moved, acted) = (moved || !acts, acts);
            false
        });
        if let Some(end) = end {
            self.later = all.split_off(end);
        }
        *events = all;
        !self.later.is_empty()
    }
    /// These wait for the next frame, before what waits already.
    pub fn wait(&mut self, events: Vec<Event>) {
        self.later.splice(0..0, events);
    }
    /// Something else has the screen: what was pressed on the page means nothing there. Only what
    /// was let go is still said, or it would seem held for ever.
    pub fn forget(&mut self, events: &mut Vec<Event>) {
        let let_go = |e: &Event| {
            matches!(
                e,
                Event::Key { pressed: false, .. } | Event::PointerButton { pressed: false, .. }
            )
        };
        events.splice(0..0, self.later.drain(..).filter(let_go));
    }
}

/// What a big row ends with.
#[derive(Clone, Debug, PartialEq)]
pub(in crate::app) enum RowEnd {
    None,
    /// A choice in a list: ticked when it is the current one.
    Check(bool),
}
/// One big row: a label, an optional line under it, chips before it and an end.
#[derive(Clone, Debug, PartialEq)]
pub(in crate::app) struct Row {
    pub label: String,
    pub sub: String,
    /// Short tags shown as chips before the label (a source's quality and HDR).
    pub chips: Vec<String>,
    pub end: RowEnd,
    /// Shown dimmed and skipped by OK.
    pub enabled: bool,
}
impl Row {
    pub fn new(label: impl Into<String>) -> Self {
        Self {
            label: label.into(),
            sub: String::new(),
            chips: vec![],
            end: RowEnd::None,
            enabled: true,
        }
    }
    pub fn sub(mut self, sub: impl Into<String>) -> Self {
        self.sub = sub.into();
        self
    }
    pub fn end(mut self, end: RowEnd) -> Self {
        self.end = end;
        self
    }
    pub fn chips(mut self, chips: Vec<String>) -> Self {
        self.chips = chips;
        self
    }
    #[cfg(test)]
    pub fn enabled(mut self, on: bool) -> Self {
        self.enabled = on;
        self
    }
    /// How tall the row stands, in 1080p pixels.
    pub fn height(&self) -> f32 {
        if self.sub.is_empty() {
            84.
        } else {
            104.
        }
    }
}
/// A big row in `r`. Focused, it turns pearl with black ink: the one bright thing on the
/// screen, as the spine's lit entry.
pub(in crate::app) fn big_row(p: &Painter, r: Rect, row: &Row, lit: f32, lamp: C, u: f32) {
    let radius = 20. * u;
    let lit = lit.clamp(0., 1.);
    let fill = white(0.07).lerp_to_gamma(WHITE, lit);
    p.rect_filled(r, radius, fill);
    if lit < 0.99 {
        p.rect_stroke(
            r,
            radius,
            Stroke::new(1.0_f32, white(0.1 * (1. - lit))),
            StrokeKind::Inside,
        );
    }
    let fade = if row.enabled { 1. } else { 0.45 };
    let ink = white(0.92 * fade).lerp_to_gamma(C::from_black_alpha((255. * fade) as u8), lit);
    let soft = GREY.lerp_to_gamma(C::from_black_alpha((170. * fade) as u8), lit);
    let mut x = r.left() + 28. * u;
    for chip in &row.chips {
        let g = p.layout_no_wrap(chip.clone(), strong(20. * u), C::BLACK);
        let c = Rect::from_min_size(
            pos2(x, r.center().y - 16. * u),
            vec2(g.size().x + 20. * u, 32. * u),
        );
        let (bg, fg) = if lit > 0.5 {
            (C::BLACK, WHITE)
        } else {
            (WHITE, C::BLACK)
        };
        p.rect_filled(c, 16. * u, bg);
        p.text(c.center(), Align2::CENTER_CENTER, chip, strong(20. * u), fg);
        x = c.right() + 10. * u;
    }
    if !row.chips.is_empty() {
        x += 8. * u;
    }
    // The end first, so the label knows its room.
    let right = r.right() - 28. * u;
    let mut end_left = right;
    match &row.end {
        RowEnd::None => {}
        RowEnd::Check(on) => {
            if *on {
                icons::paint(
                    p,
                    Rect::from_center_size(
                        pos2(right - 16. * u, r.center().y),
                        Vec2::splat(32. * u),
                    ),
                    &icons::CHECK,
                    if lit > 0.5 { C::BLACK } else { lamp },
                    true,
                );
            }
            end_left = right - 44. * u;
        }
    }
    let room = (end_left - x - 12. * u).max(40. * u);
    let title = one(p, &row.label, strong(26. * u), ink, room);
    if row.sub.is_empty() {
        p.galley(pos2(x, r.center().y - title.size().y / 2.), title, ink);
    } else {
        let sub = one(p, &row.sub, FontId::proportional(21. * u), soft, room);
        let h = title.size().y + 4. * u + sub.size().y;
        let y = r.center().y - h / 2.;
        let th = title.size().y;
        p.galley(pos2(x, y), title, ink);
        p.galley(pos2(x, y + th + 4. * u), sub, soft);
    }
}
/// The drawer on the right where a TV page's choices open: a title, a line under it and big
/// rows. Up and Down move (the list slides under a still focus once it is longer than the
/// drawer), OK chooses, Back closes it (the app's Back chain drops the panel), as a click beside
/// it does.
pub(in crate::app) struct TvPanel {
    pub title: String,
    pub note: String,
    pub rows: Vec<Row>,
    pub at: usize,
    /// When it opened, for the slide in.
    pub since: Option<f64>,
    /// Waiting for its rows ("Checking your providers…").
    pub waiting: bool,
    /// Of which list its rows were made, where that may have thousands.
    pub of: u64,
}
/// What a panel was asked this frame.
#[derive(Debug, PartialEq)]
pub(in crate::app) enum PanelOut {
    Chosen(usize),
    /// A click beside the drawer: it goes, and nothing else happens.
    Closed,
}
/// The drawer's width, in 1080p pixels.
pub(in crate::app) const PANEL_W: f32 = 760.;
impl TvPanel {
    pub fn new(title: impl Into<String>, rows: Vec<Row>) -> Self {
        Self {
            title: title.into(),
            note: String::new(),
            rows,
            at: 0,
            since: None,
            waiting: false,
            of: 0,
        }
    }
    /// Starts on the row that is ticked, if any.
    pub fn at_current(mut self) -> Self {
        if let Some(i) = self
            .rows
            .iter()
            .position(|r| matches!(r.end, RowEnd::Check(true)))
        {
            self.at = i;
        }
        self
    }
    /// Move by the remote's presses; returns what was asked. Pure, so tests can drive it.
    pub fn step(&mut self, keys: &[TvKey]) -> Option<PanelOut> {
        let n = self.rows.len();
        let mut out = None;
        for k in keys {
            match k {
                TvKey::Up if self.at > 0 => self.at -= 1,
                TvKey::Down if self.at + 1 < n => self.at += 1,
                TvKey::PrevPage => self.at = self.at.saturating_sub(6),
                TvKey::NextPage => self.at = (self.at + 6).min(n.saturating_sub(1)),
                TvKey::Ok if self.rows.get(self.at).is_some_and(|r| r.enabled) => {
                    out = Some(PanelOut::Chosen(self.at));
                }
                _ => {}
            }
        }
        out
    }
    /// Draw the drawer over the screen and read the remote (or a pointer's click).
    pub fn show(&mut self, ctx: &Context, id: Id, keys: &[TvKey], lamp: C) -> Option<PanelOut> {
        let mut out = self.step(keys);
        let screen = ctx.content_rect();
        let u = unit(ctx);
        let now = ctx.input(|i| i.time);
        let since = *self.since.get_or_insert(now);
        let t = if still(ctx) {
            1.
        } else {
            ease_out(((now - since) / 0.2).clamp(0., 1.) as f32)
        };
        if t < 1. {
            ctx.request_repaint();
        }
        let w = PANEL_W * u;
        let drawer = Rect::from_min_max(
            pos2(screen.right() - w * t, screen.top()),
            pos2(screen.right() - w * t + w, screen.bottom()),
        );
        egui::Area::new(id)
            .order(Order::Foreground)
            .fixed_pos(screen.min)
            .constrain(false)
            .show(ctx, |ui| {
                ui.set_clip_rect(screen);
                // The page beneath takes no pointer, nor does the drawer between its rows.
                let beside = chrome::scrim(ui, screen, "tv-panel-scrim");
                let _ = ui.interact(drawer, id.with("drawer"), Sense::click());
                if beside.clicked() {
                    out = Some(PanelOut::Closed);
                }
                let p = ui.painter();
                // The page steps back behind a scrim; the drawer is near-black glass.
                p.rect_filled(screen, 0., C::from_black_alpha((150. * t) as u8));
                shadow(p, drawer, 0., C::from_black_alpha(200), 40, 0);
                p.rect_filled(drawer, 0., C::from_rgb(14, 14, 16));
                p.vline(
                    drawer.left(),
                    drawer.y_range(),
                    Stroke::new(1.0_f32, white(0.1)),
                );
                let left = drawer.left() + 48. * u;
                let right = drawer.right() - SAFE_X * u;
                let mut y = screen.top() + (SAFE_Y + 24.) * u;
                let title = limited(p, &self.title, head(40. * u), WHITE, right - left, 2);
                let th = title.size().y;
                p.galley(pos2(left, y), title, WHITE);
                y += th + 6. * u;
                if !self.note.is_empty() {
                    let note = limited(
                        p,
                        &self.note,
                        FontId::proportional(22. * u),
                        GREY,
                        right - left,
                        2,
                    );
                    let nh = note.size().y;
                    p.galley(pos2(left, y), note, GREY);
                    y += nh;
                }
                y += 28. * u;
                if self.rows.is_empty() {
                    let text = if self.waiting {
                        tr!("Checking your providers…")
                    } else if self.note.is_empty() {
                        tr!("Nothing to choose here.")
                    } else {
                        ""
                    };
                    p.text(
                        pos2(left, y + 20. * u),
                        Align2::LEFT_TOP,
                        text,
                        FontId::proportional(24. * u),
                        GREY,
                    );
                    if self.waiting {
                        ctx.request_repaint_after(std::time::Duration::from_millis(250));
                    }
                    return;
                }
                // The list slides so the focused row stays in view, a third of the way down
                // once the rows run past the drawer.
                let gap = 12. * u;
                let tops: Vec<f32> = self
                    .rows
                    .iter()
                    .scan(0., |acc, r| {
                        let top = *acc;
                        *acc += r.height() * u + gap;
                        Some(top)
                    })
                    .collect();
                let total = tops.last().copied().unwrap_or(0.)
                    + self.rows.last().map_or(0., |r| r.height() * u);
                let room = screen.bottom() - SAFE_Y * u - y;
                let at = self.at.min(self.rows.len() - 1);
                let want = (tops[at] - room / 3.).clamp(0., (total - room).max(0.));
                let scroll = glide(ctx, id.with("scroll"), want, 0.14);
                let list = Rect::from_min_max(
                    pos2(drawer.left(), y),
                    pos2(drawer.right(), screen.bottom() - SAFE_Y * u + 8. * u),
                );
                let lp = p.with_clip_rect(list.intersect(screen));
                for (i, row) in self.rows.iter().enumerate() {
                    let top = y + tops[i] - scroll;
                    let r =
                        Rect::from_min_size(pos2(left, top), vec2(right - left, row.height() * u));
                    if r.bottom() < list.top() || r.top() > list.bottom() {
                        continue;
                    }
                    let resp = ui.interact(r.intersect(list), id.with(i), Sense::click());
                    resp.widget_info(|| WidgetInfo::labeled(Role::Button, row.enabled, &row.label));
                    if resp.hovered() && ui.input(|i| i.pointer.delta() != Vec2::ZERO) {
                        self.at = i;
                    }
                    let lit = come_up(ctx, id.with(("lit", i)), i == at, 0.1);
                    big_row(&lp, r, row, lit, lamp, u);
                    if resp.clicked_by(PointerButton::Primary) && row.enabled {
                        out = Some(PanelOut::Chosen(i));
                    }
                }
                // The list goes into the dark where there is more of it.
                let dark = C::from_rgb(14, 14, 16);
                let edge = 72. * u;
                if scroll > 1. {
                    let r = list.with_max_y(list.top() + edge);
                    art::gradient(&lp, r, dark, C::TRANSPARENT, true);
                }
                if total - scroll > room + 1. {
                    let r = list.with_min_y(list.bottom() - edge);
                    art::gradient(&lp, r, C::TRANSPARENT, dark, true);
                }
            });
        out
    }
}

/// A round action for a TV page: glass at rest, pearl with black ink in the light (which the
/// caller brings: see `tv_light`). Its name shows under it only while it has the focus. `on`
/// tints the icon with the lamp (saved, liked) and fills it, and `answer` is how it says so when
/// it was just pressed. Returns where it stands when lit.
#[allow(clippy::too_many_arguments)]
pub(in crate::app) fn orb(
    p: &Painter,
    c: Pos2,
    icon: &'static icons::Icon,
    label: &str,
    lit: f32,
    on: bool,
    answer: Option<(Reward, f32)>,
    lamp: C,
    u: f32,
) -> Rect {
    const GROWN: f32 = 1.06;
    let d = ORB * u * (1. + (GROWN - 1.) * lit);
    let r = Rect::from_center_size(c, Vec2::splat(d));
    shadow(p, r, d / 2., C::from_black_alpha(120), 16, 4);
    p.circle_filled(c, d / 2., glass(C::BLACK, 0.55).lerp_to_gamma(WHITE, lit));
    if lit < 0.99 {
        rim(p, r, d / 2., edge(), sheen(), 1. - lit);
    }
    let ink = if on && lit < 0.5 {
        lamp
    } else {
        white(0.92).lerp_to_gamma(C::BLACK, lit)
    };
    let at = Rect::from_center_size(c, Vec2::splat(34. * u));
    match answer {
        Some(answer) => reward::paint(p, at, d / 2., icon, ink, on, answer, lamp),
        None => icons::paint(p, at, icon, ink, on),
    }
    if lit > 0.01 && !label.is_empty() {
        let g = p.layout_no_wrap(label.to_owned(), strong(22. * u), white(0.92 * lit));
        p.galley(
            pos2(c.x - g.size().x / 2., r.bottom() + 14. * u),
            g,
            white(0.92 * lit),
        );
    }
    Rect::from_center_size(c, Vec2::splat(ORB * GROWN * u))
}
/// [`orb`] with its name at its right, where something stands right under it.
pub(in crate::app) fn orb_beside(
    p: &Painter,
    c: Pos2,
    icon: &'static icons::Icon,
    label: &str,
    lit: f32,
    lamp: C,
    u: f32,
) -> Rect {
    let r = orb(p, c, icon, "", lit, false, None, lamp, u);
    if lit > 0.01 {
        p.text(
            c + vec2((ORB / 2. + 20.) * u, 0.),
            Align2::LEFT_CENTER,
            label,
            strong(24. * u),
            white(0.92 * lit),
        );
    }
    r
}
/// The orbs' size, in 1080p pixels.
pub(in crate::app) const ORB: f32 = 76.;
/// How much larger an episode's, a clip's or a person's card stands in the light, and the
/// rounding of its corners.
pub(in crate::app) const CARD_GROWN: f32 = 1.08;
pub(in crate::app) const CARD_CORNER: f32 = 14.;

/// The most seasons shown on either side of the one on show.
const SEASONS_BESIDE: usize = 6;
/// The season selector in the Episodes header: the season on show in a chip, the numbers of the
/// others on either side of it, fainter as they are farther. `at` is where the chip stands among
/// them, on its way when it is not whole. Returns the chip and every number's place.
pub(in crate::app) fn season_row(
    p: &Painter,
    left_mid: Pos2,
    order: &[i64],
    current: usize,
    label: &str,
    lit: f32,
    u: f32,
) -> (Rect, Vec<(usize, Rect)>) {
    let mut spots = vec![];
    let mut x = left_mid.x;
    let font = strong(24. * u);
    let beside = |x: f32, i: usize, spots: &mut Vec<(usize, Rect)>| {
        let away = i.abs_diff(current) as f32;
        let ink = white((0.74 - 0.1 * away).max(0.16));
        let word = match order[i] {
            s if s <= 0 => tr!("S##specials").to_owned(),
            s => s.to_string(),
        };
        let g = p.layout_no_wrap(word, font.clone(), ink);
        let w = g.size().x;
        let r = Rect::from_min_size(pos2(x, left_mid.y - 26. * u), vec2(w.max(18. * u), 52. * u));
        p.galley(
            pos2(r.center().x - w / 2., left_mid.y - g.size().y / 2.),
            g,
            ink,
        );
        spots.push((i, r));
        r.right() + 24. * u
    };
    for i in current.saturating_sub(SEASONS_BESIDE)..current {
        x = beside(x, i, &mut spots);
    }
    let g = p.layout_no_wrap(label.to_owned(), strong(26. * u), WHITE);
    let r = Rect::from_min_size(
        pos2(x, left_mid.y - 26. * u),
        vec2(g.size().x + 56. * u, 52. * u),
    );
    p.rect_filled(r, 26. * u, white(0.1).lerp_to_gamma(WHITE, lit));
    if lit < 0.99 {
        rim(p, r, 26. * u, edge(), sheen(), 1. - lit);
    }
    crate::roll::paint(
        p,
        Id::unique("tv-season"),
        r.center(),
        Align2::CENTER_CENTER,
        label,
        &strong(26. * u),
        WHITE.lerp_to_gamma(C::BLACK, lit),
    );
    x = r.right() + 24. * u;
    for i in current + 1..(current + 1 + SEASONS_BESIDE).min(order.len()) {
        x = beside(x, i, &mut spots);
    }
    (r, spots)
}

/// A landscape episode card: the still, "E3" and the title over a shade at its foot, the
/// runtime, and how far it has been watched. Focused (`lift` 1) it stands larger, in the light.
#[allow(clippy::too_many_arguments)]
pub(in crate::app) fn episode_card(
    p: &Painter,
    r: Rect,
    still: Option<&egui::TextureHandle>,
    tag: &str,
    title: &str,
    runtime: &str,
    progress: f32,
    seen: bool,
    lift: f32,
    lamp: C,
    u: f32,
) {
    let scale = 1. + (CARD_GROWN - 1.) * ease_out(lift);
    let r = Rect::from_center_size(r.center(), r.size() * scale);
    let radius = CARD_CORNER * u;
    art::seat(p, r, radius, (C::from_black_alpha(110), 18, 6), still);
    if let Some(tex) = still {
        art::cover(p, r, tex, radius.round() as u8);
    }
    let clip = p.with_clip_rect(r.intersect(p.clip_rect()));
    // Dark enough under the words that a still's own lettering never reads through.
    let veil = Rect::from_min_max(pos2(r.left(), r.top() + r.height() * 0.2), r.max);
    art::gradient(
        &clip,
        veil,
        C::from_black_alpha(0),
        C::from_black_alpha(250),
        true,
    );
    let room = r.width() - 28. * u;
    let name = one(p, title, head(22. * u), WHITE, room);
    let line = [tag, runtime]
        .into_iter()
        .filter(|t| !t.is_empty())
        .collect::<Vec<_>>()
        .join(" · ");
    let bottom = r.bottom() - 22. * u;
    let ly = if line.is_empty() {
        bottom
    } else {
        let sub = one(p, &line, strong(20. * u), white(0.8), room);
        let ly = bottom - sub.size().y;
        p.galley(pos2(r.left() + 14. * u, ly), sub, white(0.8));
        ly - 2. * u
    };
    p.galley(pos2(r.left() + 14. * u, ly - name.size().y), name, WHITE);
    if seen && progress <= 0.01 {
        let c = pos2(r.right() - 26. * u, r.top() + 26. * u);
        p.circle_filled(c, 16. * u, C::from_black_alpha(170));
        icons::paint(
            p,
            Rect::from_center_size(c, Vec2::splat(20. * u)),
            &icons::CHECK,
            WHITE,
            true,
        );
    }
    if progress > 0.01 {
        let track = Rect::from_min_max(
            r.left_bottom() + vec2(14. * u, -12. * u),
            r.right_bottom() + vec2(-14. * u, -7. * u),
        );
        p.rect_filled(track, 2. * u, white(0.25));
        let mut lit = track;
        lit.set_width(track.width() * progress.clamp(0., 1.));
        p.rect_filled(lit, 2. * u, lamp);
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
}

/// A setting's choice asked of the television's panel: the row's key, its name, the options
/// (key, name) and the current key.
#[derive(Clone, Default)]
pub(in crate::app) struct ChoiceAsk {
    pub key: String,
    pub title: String,
    pub options: Vec<(String, String)>,
    pub current: String,
}
const ASK: &str = "tv-choice-ask";
const DONE: &str = "tv-choice-done";
/// Open the choice panel for a row (it shows from the next frame).
pub(in crate::app) fn ask_choice(ctx: &Context, ask: ChoiceAsk) {
    ctx.data_mut(|d| d.insert_temp(Id::unique(ASK), ask));
}
/// The choice asked for this frame, once.
pub(in crate::app) fn take_ask(ctx: &Context) -> Option<ChoiceAsk> {
    ctx.data_mut(|d| d.remove_temp::<ChoiceAsk>(Id::unique(ASK)))
}
/// The panel chose `value` for the row `key`.
pub(in crate::app) fn choose(ctx: &Context, key: &str, value: String) {
    ctx.data_mut(|d| d.insert_temp(Id::unique(DONE), (key.to_owned(), value)));
}
/// What the panel chose for the row `key`, once.
pub(in crate::app) fn take_choice(ctx: &Context, key: &str) -> Option<String> {
    let id = Id::unique(DONE);
    let done = ctx.data(|d| d.get_temp::<(String, String)>(id))?;
    (done.0 == key).then(|| {
        ctx.data_mut(|d| d.remove_temp::<(String, String)>(id));
        done.1
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn a_panel_moves_within_its_rows_and_never_chooses_a_dimmed_one() {
        let rows = vec![
            Row::new("One"),
            Row::new("Two").enabled(false),
            Row::new("Three").end(RowEnd::Check(true)),
        ];
        let mut p = TvPanel::new("Pick", rows).at_current();
        assert_eq!(p.at, 2);
        assert_eq!(p.step(&[TvKey::Down]), None);
        assert_eq!(p.at, 2);
        assert_eq!(p.step(&[TvKey::Up, TvKey::Ok]), None);
        assert_eq!(p.at, 1);
        assert_eq!(p.step(&[TvKey::Up, TvKey::Ok]), Some(PanelOut::Chosen(0)));
        assert_eq!(p.step(&[TvKey::NextPage]), None);
        assert_eq!(p.at, 2);
    }
    #[test]
    fn keys_are_taken_only_when_claimed_and_only_for_their_pass() {
        let ctx = Context::default();
        let mut k = Keys::default();
        let mut raw = RawInput {
            events: vec![key(Key::ArrowDown, true), key(Key::Escape, true)],
            ..Default::default()
        };
        assert!(!k.hook(&ctx, &mut raw));
        assert_eq!(raw.events.len(), 2);
        k.claim();
        assert!(k.hook(&ctx, &mut raw));
        // Back stays with the app's Back chain.
        assert_eq!(raw.events.len(), 1);
        assert_eq!(k.take(&ctx), vec![TvKey::Down]);
        assert!(k.take(&ctx).is_empty());
    }
    fn key(key: Key, pressed: bool) -> Event {
        Event::Key {
            key,
            physical_key: None,
            pressed,
            repeat: false,
            modifiers: Modifiers::NONE,
        }
    }
    #[test]
    fn a_held_back_is_one_press() {
        let mut remote = Remote::default();
        let mut presses = |at: f64, events: &[bool]| {
            let mut events: Vec<Event> = events.iter().map(|p| key(Key::Escape, *p)).collect();
            remote.follow(at, &mut events);
            let down = |e: &&Event| matches!(e, Event::Key { pressed: true, .. });
            events.iter().filter(down).count()
        };
        // Held for two seconds, let go, and pressed twice more, quickly.
        assert_eq!(presses(0., &[true]), 1);
        let held: usize = (0..32)
            .map(|i| presses(0.4 + f64::from(i) * 0.05, &[true]))
            .sum();
        assert_eq!(held, 0);
        assert_eq!(presses(2., &[false, true]), 1);
        assert_eq!(presses(2.1, &[false]), 0);
        assert_eq!(presses(2.15, &[true, false, true]), 2);
        // A release that never came (the window lost the keys) costs no press.
        assert_eq!(presses(4., &[true]), 1);
    }
    #[test]
    fn a_held_keys_repeats_are_left_out_of_fresh_presses() {
        let ctx = Context::default();
        let (mut remote, mut k) = (Remote::default(), Keys::default());
        let mut now = 0.;
        // One frame; `ours` when the page claimed the remote, else the menu takes every key.
        let mut frame = |ours: bool, mut events: Vec<Event>| {
            now += 0.05;
            remote.follow(now, &mut events);
            if ours {
                k.claim();
            } else {
                events.clear();
            }
            let mut raw = RawInput {
                events,
                ..Default::default()
            };
            k.hook(&ctx, &mut raw);
            k.take_fresh(&ctx)
        };
        let (down, up) = (
            || key(Key::ArrowRight, true),
            || key(Key::ArrowRight, false),
        );
        // Held: the first press counts, the repeats do not.
        assert_eq!(frame(true, vec![down()]), vec![TvKey::Right]);
        assert!(frame(true, vec![down()]).is_empty());
        // Down even while something else took the keys: still a repeat.
        assert!(frame(false, vec![down()]).is_empty());
        assert!(frame(true, vec![down()]).is_empty());
        // Let go and pressed again: new.
        assert_eq!(frame(true, vec![up(), down()]), vec![TvKey::Right]);
        // Regression: let go while the menu had the keys, the next press was taken for a repeat.
        assert!(frame(false, vec![up()]).is_empty());
        assert_eq!(frame(true, vec![down()]), vec![TvKey::Right]);
    }
    /// Regression: OK pressed twice in a slow frame typed one letter, and OK and Right in one
    /// pressed the button that Right had gone to.
    #[test]
    fn a_frame_moves_or_acts_and_the_rest_waits_its_turn() {
        let mut remote = Remote::default();
        let ok = || [key(Key::Enter, true), key(Key::Enter, false)];
        let right = || key(Key::ArrowRight, true);
        let mut all = vec![right(), right()];
        all.extend(ok());
        all.extend(ok());
        all.push(right());
        let mut frames = vec![];
        loop {
            let more = remote.in_turn(&mut all);
            frames.push(std::mem::take(&mut all));
            if !more {
                break;
            }
        }
        let [moves, one, two, last] = &frames[..] else {
            panic!("{frames:?}");
        };
        assert_eq!((moves, last), (&vec![right(), right()], &vec![right()]));
        assert_eq!((&one[..], &two[..]), (&ok()[..], &ok()[..]));
        // The player took the screen meanwhile: nothing is pressed there, nothing stays held.
        let mut all: Vec<Event> = ok()
            .into_iter()
            .chain([right(), key(Key::ArrowRight, false)])
            .collect();
        assert!(remote.in_turn(&mut all));
        all.clear();
        remote.forget(&mut all);
        assert_eq!(all, [key(Key::ArrowRight, false)]);
        assert!(!remote.in_turn(&mut all));
    }
    /// Regression: a click between two rows of a drawer pressed the switch that lay under it.
    #[test]
    fn a_drawer_keeps_the_pointer_from_its_page() {
        let ctx = Context::default();
        setup(&ctx);
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920., 1080.));
        let mut panel = TvPanel::new("Pick", vec![Row::new("One")]);
        // A click there: whether the page's button took it, and what the drawer says.
        let mut click = |at: Pos2| {
            let (mut under, mut out) = (false, None);
            for pressed in [None, Some(true), Some(false)] {
                let mut events = vec![Event::PointerMoved(at)];
                events.extend(pressed.map(|pressed| Event::PointerButton {
                    pos: at,
                    button: PointerButton::Primary,
                    pressed,
                    modifiers: Modifiers::NONE,
                }));
                let input = RawInput {
                    screen_rect: Some(screen),
                    events,
                    ..Default::default()
                };
                crate::run_headless(&ctx, input, |ui| {
                    under |= ui
                        .interact(screen, Id::unique("page"), Sense::click())
                        .clicked();
                    let said = panel.show(ui.ctx(), Id::unique("drawer"), &[], WHITE);
                    out = said.or(out.take());
                });
            }
            (under, out)
        };
        click(pos2(100., 900.));
        // On the drawer, under its one row; on its row; beside it.
        assert_eq!(click(pos2(1600., 900.)), (false, None));
        assert_eq!(click(pos2(1600., 200.)), (false, Some(PanelOut::Chosen(0))));
        assert_eq!(click(pos2(100., 900.)), (false, Some(PanelOut::Closed)));
    }
}
