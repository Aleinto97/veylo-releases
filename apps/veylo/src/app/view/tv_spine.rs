//! The spine: the television's navigation, an icon rail along the left edge in place of the
//! top bar. Left from the first card (or from the edge of a page) opens it: it widens with
//! the sections' names over a dark scrim, Up and Down go to the section above or below and
//! open it at once, and Right, Back or OK go back to the page. Last played sits under the
//! sections, one press below Search.
use super::tv_home::unit;
/// The rail's icons start at the overscan inset (48 px at 1080p); orbs round them.
const ICON_LEFT: f32 = 48.;
const ICON: f32 = 38.;
const ORB: f32 = 64.;
/// The rail's centre line.
const CX: f32 = ICON_LEFT + ICON / 2.;
/// From one entry to the next.
const STEP: f32 = 104.;
use super::*;

/// The sections, top to bottom.
pub(in crate::app) const SECTIONS: [(Page, &str, &icons::Icon); 5] = [
    (Page::Home, word!("Home"), &icons::HOUSE),
    (Page::Picks, word!("Picks"), &icons::SPARKLES),
    (Page::Library, word!("Library"), &icons::STACK),
    (Page::Settings, word!("Settings"), &icons::SLIDERS),
    (Page::Search, word!("Search"), &icons::SEARCH),
];
/// The rail's own state.
#[derive(Default)]
pub(in crate::app) struct Spine {
    /// Open: it has the remote.
    pub open: bool,
    /// The entry the remote is on (the sections, then Last played).
    at: usize,
    /// The page control the remote was on before the spine opened.
    back_to: Option<Id>,
    /// The page control the remote was last on, kept for `back_to`.
    page_focus: Option<Id>,
    /// Left was pressed on a page control (and the pass it was read in): when the focus
    /// has not moved one pass later, the page had nothing further left and the spine opens.
    left_from: Option<(Id, bool)>,
    /// OK on Last played, to act on in the frame.
    resume: bool,
}
/// An entry's focus id. The sections keep the ids the top bar used (`("navigation", name)`),
/// which is where `tvnav` sends Up from a page's top row.
fn entry_id(i: usize) -> Id {
    match SECTIONS.get(i) {
        Some((_, name, _)) => Id::unique(("navigation", *name)),
        None => Id::unique(("navigation", "last-played")),
    }
}
fn is_entry(id: Id) -> bool {
    (0..=SECTIONS.len()).any(|i| entry_id(i) == id)
}
/// The entry above or below `at` of `count`. The rail goes round: Search is two presses up from
/// Home, not four down through pages nobody asked for.
fn turn(at: usize, count: usize, up: bool) -> usize {
    (at + if up { count - 1 } else { 1 }) % count.max(1)
}
/// Where an entry sits at 1080p: centred down the left edge.
fn entry_y(i: usize, count: usize) -> f32 {
    let gap = if i >= SECTIONS.len() { 40. } else { 0. };
    540. - (count as f32 * STEP + if count > SECTIONS.len() { 40. } else { 0. }) / 2.
        + STEP / 2.
        + i as f32 * STEP
        + gap
}
impl App {
    fn spine_count(&self) -> usize {
        SECTIONS.len() + usize::from(self.last_played.is_some())
    }
    fn spine_here(&self) -> usize {
        SECTIONS
            .iter()
            .position(|(page, _, _)| *page == self.page)
            .unwrap_or(0)
    }
    /// Open the spine on the current section; `back_to` is where the remote returns.
    pub(super) fn tv_spine_open(&mut self, ctx: &Context, back_to: Option<Id>) {
        let here = self.spine_here();
        let s = &mut self.tv.spine;
        if s.open {
            return;
        }
        s.open = true;
        s.back_to = back_to;
        s.at = here;
        ctx.memory_mut(|m| m.request_focus(entry_id(self.tv.spine.at)));
        ctx.request_repaint();
    }
    /// Close it and give the remote back to the page.
    pub(super) fn tv_spine_close(&mut self, ctx: &Context) {
        let s = &mut self.tv.spine;
        if !s.open {
            return;
        }
        s.open = false;
        let back = s.back_to.take();
        let to = if self.on(Page::Search) {
            // The field takes the remote, as when Search is opened any other way.
            self.focus = true;
            None
        } else if self.tv.channels.active {
            // The Channels screen seats the focus itself.
            None
        } else {
            // The control it came from if it is still on the page, else the page's first.
            let stops = tvnav::stops(ctx);
            back.filter(|id| stops.iter().any(|s| s.id == *id))
                .or_else(|| tvnav::first(&stops))
        };
        ctx.memory_mut(|m| match to {
            Some(id) => m.request_focus(id),
            // Off the rail, or it would open again next frame.
            None => {
                if let Some(id) = m.focused().filter(|id| is_entry(*id)) {
                    m.surrender_focus(id);
                }
            }
        });
        ctx.request_repaint();
    }
    /// Read the remote for the spine. Runs in `raw_input_hook`. While the spine is open it
    /// takes the arrows, OK and Back; while closed it only watches Left on a page control.
    pub(in crate::app) fn tv_spine_keys(
        &mut self,
        ctx: &Context,
        raw: &mut RawInput,
        overlay: bool,
    ) {
        if !self.tv.spine.open {
            if overlay || self.tv.channels.active || ctx.egui_wants_keyboard_input() {
                return;
            }
            let left = raw.events.iter().any(|e| {
                matches!(
                    e,
                    Event::Key {
                        key: Key::ArrowLeft,
                        pressed: true,
                        modifiers,
                        ..
                    } if modifiers.is_none()
                )
            });
            if let Some(f) = ctx.memory(|m| m.focused()).filter(|_| left) {
                if !is_entry(f) {
                    self.tv.spine.left_from = Some((f, false));
                }
            }
            return;
        }
        let count = self.spine_count();
        let mut moves = Vec::new();
        raw.events.retain(|e| match e {
            Event::Key {
                key:
                    key @ (Key::ArrowUp
                    | Key::ArrowDown
                    | Key::ArrowLeft
                    | Key::ArrowRight
                    | Key::Enter
                    | Key::Escape),
                pressed,
                ..
            } => {
                if *pressed {
                    moves.push(*key);
                }
                false
            }
            _ => true,
        });
        for key in moves {
            match key {
                Key::ArrowUp | Key::ArrowDown => {
                    let at = self.tv.spine.at;
                    let to = turn(at, count, key == Key::ArrowUp);
                    self.tv.spine.at = to;
                    // A section opens as soon as the remote is on it.
                    if let Some((page, _, _)) = SECTIONS.get(to) {
                        if self.on(*page) {
                            self.motion.then = None;
                        } else {
                            self.go(*page);
                        }
                    }
                    ctx.memory_mut(|m| m.request_focus(entry_id(to)));
                }
                Key::Enter if self.tv.spine.at >= SECTIONS.len() => {
                    self.tv.spine.resume = true;
                    self.tv_spine_close(ctx);
                }
                Key::Enter if self.detail.is_some() || self.place.is_some() => {
                    // OK on the section already lit, from a title's page or a place: that section.
                    if let Some((page, _, _)) = SECTIONS.get(self.tv.spine.at) {
                        self.go(*page);
                    }
                    self.tv.spine.back_to = None;
                    self.tv_spine_close(ctx);
                }
                Key::ArrowRight | Key::Escape | Key::Enter => self.tv_spine_close(ctx),
                _ => {}
            }
        }
        ctx.request_repaint();
    }
    /// Draw the spine over the page and answer the pointer. `quiet` hides the closed rail
    /// (a title's page keeps its picture to the edge); it still opens from the remote.
    pub(super) fn tv_spine(&mut self, ctx: &Context, screen: Rect, quiet: bool) {
        let u = unit(ctx);
        let focused = ctx.memory(|m| m.focused());
        // The focus arrived on an entry from the page (Up from its top row): open.
        if let Some(f) = focused {
            if is_entry(f) {
                // Left from Settings' rows goes to its categories first, also from a row with
                // none of them beside it.
                let left = self.tv.spine.left_from.is_some();
                if !self.tv.spine.open && !(left && self.tv_settings_left(ctx, f)) {
                    let back = self.tv.spine.page_focus;
                    self.tv_spine_open(ctx, back);
                }
            } else {
                self.tv.spine.page_focus = Some(f);
            }
        }
        // Left on a page control that the page could not take further left.
        match self.tv.spine.left_from {
            Some((f, false)) => {
                self.tv.spine.left_from = Some((f, true));
                ctx.request_repaint();
            }
            Some((f, true)) => {
                self.tv.spine.left_from = None;
                if focused == Some(f) && !self.tv.spine.open && !self.tv_settings_left(ctx, f) {
                    self.tv_spine_open(ctx, Some(f));
                }
            }
            None => {}
        }
        if std::mem::take(&mut self.tv.spine.resume) {
            if let Some(last) = self.last_played.clone() {
                let current = self.known(&last);
                self.play(&current, None, false);
            }
        }
        if self.tv.channels.open_spine {
            self.tv.channels.open_spine = false;
            self.tv_spine_open(ctx, None);
        }
        let open = self.tv.spine.open;
        let pointer = self.tv.pointer.on;
        let count = self.spine_count();
        let here = self.spine_here();
        let lamp = self.accent;
        let settings_dot = self.has_settings_dot();
        let last = self.last_played.clone().map(|m| self.known(&m));
        let small = last.as_ref().and_then(|m| self.art.poster(ctx, m, 300));
        let small = small.map(|(t, _)| t);
        let mut go: Option<usize> = None;
        // The arrow over the rail shows its names, without taking the remote.
        let reach = if open { 440. } else { 140. };
        let hover = pointer
            && ctx
                .input(|i| i.pointer.hover_pos())
                .is_some_and(|p| p.x < screen.left() + reach * u);
        egui::Area::new(Id::unique("tv-spine"))
            .order(Order::Middle)
            .fixed_pos(screen.min)
            .constrain(false)
            .show(ctx, |ui| {
                ui.set_clip_rect(screen);
                let wide = ui.ctx().animate_bool_with_time(
                    Id::unique("tv-spine-open"),
                    open || hover,
                    0.18,
                );
                // On a title's page the closed rail goes, and comes back with the page under it.
                let rail = match still(ui.ctx()) {
                    true => f32::from(u8::from(!quiet)),
                    false => {
                        let id = Id::unique("tv-spine-rail");
                        ui.ctx().animate_bool_with_time(id, !quiet, 0.2)
                    }
                };
                let shown = rail.max(wide);
                if shown < 0.01 {
                    return;
                }
                ui.multiply_opacity(shown);
                let p = ui.painter();
                let shade = |a: f32| C::from_black_alpha((a.clamp(0., 1.) * 255.).round() as u8);
                // At rest a soft shade keeps the icons legible on a bright picture; open, the
                // names stand on solid ground (nothing of the page shows through them) and the
                // page steps back.
                // It ends where the page begins: over it, it dimmed the first letters and the
                // left edge of whatever was lit.
                let rest = [(0., 0.6), (0.035, 0.45), (0.075, 0.)];
                let scrim = [(0., 1.), (0.23, 1.), (0.36, 0.62), (0.8, 0.3), (1., 0.3)];
                art::sheet(
                    p,
                    screen,
                    &[0., 0.035, 0.075, 0.23, 0.36, 0.8, 1.],
                    &[0., 1.],
                    None,
                    |x, _| {
                        let calm = art::ramp(&rest, x);
                        shade(calm * (1. - wide) + art::ramp(&scrim, x) * wide)
                    },
                );
                let at = |x: f32, y: f32| pos2(screen.left() + x * u, screen.top() + y * u);
                // Veylo's mark above the rail.
                super::chrome::brand_mark(
                    p,
                    Rect::from_center_size(at(CX, 96.), Vec2::splat(56. * u)),
                    WHITE,
                );
                let x0 = CX - ORB / 2.;
                let reach = ORB + 300. * wide;
                for i in 0..count {
                    let cy = entry_y(i, count);
                    let r = Rect::from_min_size(at(x0, cy - ORB / 2.), vec2(reach, ORB) * u);
                    let id = entry_id(i);
                    let resp = ui.interact(r, id, Sense::click());
                    let lit = open && self.tv.spine.at == i;
                    let current = i == here && self.on(self.page);
                    let name = say(SECTIONS.get(i).map_or(word!("Last played"), |s| s.1));
                    resp.widget_info(|| {
                        WidgetInfo::selected(egui::Role::Button, true, current, name)
                    });
                    let hot = lit || (pointer && resp.hovered());
                    let ink = if hot {
                        C::BLACK
                    } else if current {
                        WHITE
                    } else {
                        white(0.68)
                    };
                    let radius = ORB / 2. * u;
                    if hot {
                        p.rect_filled(r, radius, WHITE);
                    } else if current {
                        p.rect_filled(r, radius, glass(lamp, 0.2));
                        rim(p, r, radius, edge(), sheen(), 1.);
                    }
                    let icon_at = at(CX, cy);
                    match SECTIONS.get(i) {
                        Some((page, _, icon)) => {
                            icons::paint(
                                p,
                                Rect::from_center_size(icon_at, Vec2::splat(ICON * u)),
                                icon,
                                ink,
                                hot || current,
                            );
                            if *page == Page::Settings && settings_dot {
                                p.circle_filled(icon_at + vec2(17., -16.) * u, 7.5 * u, BLACK);
                                p.circle_filled(icon_at + vec2(17., -16.) * u, 5.5 * u, AMBER);
                            }
                        }
                        None => {
                            // Last played: its picture in a ring of how far it has come.
                            let frac = last
                                .as_ref()
                                .map_or(0., |m| backend::progress_fraction(m) as f32);
                            p.circle_stroke(
                                icon_at,
                                22. * u,
                                Stroke::new(3. * u, ink.gamma_multiply(0.3)),
                            );
                            if frac > 0.01 {
                                let steps = 40;
                                let pts: Vec<Pos2> = (0..=steps)
                                    .map(|k| {
                                        let a = -std::f32::consts::FRAC_PI_2
                                            + std::f32::consts::TAU * frac * k as f32
                                                / steps as f32;
                                        icon_at + vec2(a.cos(), a.sin()) * 22. * u
                                    })
                                    .collect();
                                p.add(Shape::line(
                                    pts,
                                    Stroke::new(3. * u, if hot { C::BLACK } else { lamp }),
                                ));
                            }
                            chrome::round_picture(p, icon_at, 17. * u, small.as_ref());
                        }
                    }
                    if wide > 0.05 {
                        let tp = p.with_clip_rect(r.intersect(p.clip_rect()));
                        let mut tp = tp;
                        tp.multiply_opacity(wide);
                        let tx = at(x0 + ORB + 22., cy).x;
                        match (SECTIONS.get(i), &last) {
                            (Some(_), _) => {
                                tp.text(
                                    pos2(tx, r.center().y),
                                    Align2::LEFT_CENTER,
                                    name,
                                    strong(28. * u),
                                    ink,
                                );
                            }
                            (None, Some(m)) => {
                                let room = r.right() - tx - 20. * u;
                                let t = one(&tp, &m.title(), strong(24. * u), ink, room);
                                let next = self.next_up(m).map(|n| n.tag.as_str());
                                let line = one(
                                    &tp,
                                    &chrome::last_played_line(m, next),
                                    FontId::proportional(20. * u),
                                    if hot { C::from_black_alpha(190) } else { GREY },
                                    room,
                                );
                                let h = t.size().y + line.size().y;
                                let ty = r.center().y - h / 2.;
                                let th = t.size().y;
                                tp.galley(pos2(tx, ty), t, ink);
                                tp.galley(pos2(tx, ty + th), line, ink);
                            }
                            _ => {}
                        }
                    }
                    if resp.clicked() {
                        go = Some(i);
                    }
                }
            });
        if let Some(i) = go {
            match SECTIONS.get(i) {
                Some((page, _, _)) => {
                    self.tv.spine.open = false;
                    self.go(*page);
                }
                None => {
                    if let Some(m) = last {
                        self.play(&m, None, false);
                    }
                }
            }
        }
    }
}
#[cfg(test)]
mod tests {
    use super::super::tv_home::LEFT;
    use super::*;
    #[test]
    fn the_rail_sits_inside_the_safe_area_and_its_entries_do_not_touch() {
        for count in [5, 6] {
            let ys: Vec<f32> = (0..count).map(|i| entry_y(i, count)).collect();
            // Clear of the brand mark above and of the bottom inset.
            assert!(ys[0] - ORB / 2. > 96. + 28. + 16., "{ys:?}");
            assert!(ys[count - 1] + ORB / 2. < 1080. - 54., "{ys:?}");
            for w in ys.windows(2) {
                assert!(w[1] - w[0] >= ORB + 24., "{ys:?}");
            }
        }
        // The page starts a comfortable gap right of the closed rail's orbs.
        const { assert!(LEFT - (CX + ORB / 2.) >= 32.) };
    }
    #[test]
    fn the_rail_goes_round() {
        assert_eq!(turn(0, 6, true), 5);
        assert_eq!(turn(5, 6, true), 4);
        assert_eq!(turn(5, 6, false), 0);
        assert_eq!(turn(1, 5, false), 2);
    }
    #[test]
    fn the_sections_keep_the_bars_focus_ids() {
        assert_eq!(entry_id(0), Id::unique(("navigation", "Home")));
        assert_eq!(entry_id(4), Id::unique(("navigation", "Search")));
        assert!(is_entry(Id::unique(("navigation", "Settings"))));
        assert!(!is_entry(Id::unique("poster")));
    }
}
