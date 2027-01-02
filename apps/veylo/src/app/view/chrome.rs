//! The navigation is laid out in window space. Only the picture scrolls behind it.
use super::collection::account_view;
use super::*;

/// The sections, in the order the bar shows them. Search is an orb of its own.
const LINKS: [(Page, &str, &icons::Icon); 4] = [
    (Page::Home, word!("Home"), &icons::HOUSE),
    (Page::Picks, word!("Picks"), &icons::SPARKLES),
    (Page::Library, word!("Library"), &icons::STACK),
    (Page::Settings, word!("Settings"), &icons::SLIDERS),
];
/// The phone's bottom bar (`< 600 px`): all five sections (hidden on Title Details & keyboard up).
const DOCK: [(Page, &str, &icons::Icon); 5] = [
    (Page::Home, word!("Home"), &icons::HOUSE),
    (Page::Picks, word!("Picks"), &icons::SPARKLES),
    (Page::Search, word!("Search"), &icons::SEARCH),
    (Page::Library, word!("Library"), &icons::STACK),
    (Page::Settings, word!("Settings"), &icons::SLIDERS),
];
/// Amber notification dot with a thin dark halo so it stays crisp over glass or solid fills.
fn paint_badge_dot(p: &Painter, at: Pos2) {
    p.circle_filled(at, 4.8, BLACK);
    p.circle_filled(at, 3.4, AMBER);
}
/// A keycap chip inside the Shortcuts modal.
fn paint_keycap(ui: &mut Ui, label: &str) {
    let p = ui.painter();
    let font = strong(12.5);
    let galley = p.layout_no_wrap(label.to_owned(), font, WHITE);
    let size = vec2((galley.size().x + 14.).max(26.), 26.);
    let (r, _) = ui.allocate_exact_size(size, Sense::hover());
    let p = ui.painter();
    p.rect_filled(r, 7., white(0.09));
    p.rect_stroke(r, 7., Stroke::new(1.0_f32, white(0.18)), StrokeKind::Inside);
    p.galley(r.center() - galley.size() * 0.5, galley, WHITE);
}
/// The phone dock's own height, above any gesture bar.
const DOCK_H: f32 = 64.;
/// How long the navigation's lit capsule takes to slide to a new section.
const TAB_SLIDE: f32 = 0.28;
/// The name the bar gives a page (said with `say`), which is also its focus id.
pub(super) fn link(page: Page) -> &'static str {
    match page {
        Page::Home => "Home",
        Page::Picks => "Picks",
        Page::Library => "Library",
        Page::Search => "Search",
        Page::Settings => "Settings",
    }
}
fn hit(ui: &Ui, r: Rect, name: &str, selected: bool) -> Response {
    let resp = ui.interact(r, Id::unique(("navigation", name)), Sense::click());
    resp.widget_info(|| WidgetInfo::selected(egui::Role::Button, true, selected, say(name)));
    resp
}
/// The official Veylo closed-eye mark (`branding/veylo-symbol.svg`): one lower semicircle lid
/// and five lashes fanning from its centre, all at uniform weight with square butt ends.
pub(super) fn brand_mark(p: &Painter, rect: Rect, ink: C) {
    let s = rect.width().min(rect.height()) / 1024.0 * 1.15;
    let origin = rect.center() + vec2(0.0, -165.0 * s);
    let pt = |x: f32, y: f32| origin + vec2(x * s, y * s);
    // Semicircle lid: M -220 0 A 220 220 0 0 0 220 0, stroke-width 48, butt caps.
    const STEPS: usize = 24;
    let (r_in, r_out) = (220.0 - 24.0, 220.0 + 24.0);
    let mut mesh = egui::Mesh::default();

    for i in 0..=STEPS {
        let a = std::f32::consts::PI * (i as f32 / STEPS as f32);
        let (ca, sa) = (a.cos(), a.sin());
        mesh.colored_vertex(pt(r_in * ca, r_in * sa), ink);
        mesh.colored_vertex(pt(r_out * ca, r_out * sa), ink);
    }
    for i in 0..STEPS as u32 {
        let b = i * 2;
        mesh.add_triangle(b, b + 1, b + 3);
        mesh.add_triangle(b, b + 3, b + 2);
    }
    p.add(egui::Shape::mesh(mesh));
    // Five lashes fanning from the centre, stroke-width 48, butt caps.
    const LASHES: [((f32, f32), (f32, f32)); 5] = [
        ((206.1, 119.0), (277.1, 160.0)),
        ((119.0, 206.1), (170.0, 294.4)),
        ((0.0, 238.0), (0.0, 354.0)),
        ((-119.0, 206.1), (-170.0, 294.4)),
        ((-206.1, 119.0), (-277.1, 160.0)),
    ];
    let hw = 24.0 * s;
    for ((x0, y0), (x1, y1)) in LASHES {
        let a = pt(x0, y0);
        let b = pt(x1, y1);
        let d = (b - a).normalized();
        let n = vec2(-d.y, d.x) * hw;
        p.add(egui::Shape::convex_polygon(
            vec![a - n, b - n, b + n, a + n],
            ink,
            Stroke::NONE,
        ));
    }
}
/// What was being watched in the ring of how far it has come: a small round picture of it, inside
/// the left end of the top-bar last-played pill.
fn paint_play_ring(
    p: &Painter,
    center: Pos2,
    frac: f32,
    lamp: C,
    picture: Option<&egui::TextureHandle>,
) {
    let radius = 16.5;
    p.circle_stroke(center, radius, Stroke::new(2.0_f32, white(0.12)));
    let frac = frac.clamp(0., 1.);
    if frac > 0.001 {
        // Keep the ring legible on dark glass even for a dim lamp.
        let hi = lamp.r().max(lamp.g()).max(lamp.b());
        let arc_color = if hi >= 165 {
            lamp
        } else {
            let k = 220. / f32::from(hi.max(1));
            C::from_rgb(
                (f32::from(lamp.r()) * k).min(255.) as u8,
                (f32::from(lamp.g()) * k).min(255.) as u8,
                (f32::from(lamp.b()) * k).min(255.) as u8,
            )
        };
        let steps = ((frac * 40.).ceil() as usize).clamp(4, 48);
        let start = -std::f32::consts::FRAC_PI_2;
        let sweep = std::f32::consts::TAU * frac;
        let pts: Vec<Pos2> = (0..=steps)
            .map(|i| {
                let a = start + sweep * (i as f32 / steps as f32);
                center + vec2(a.cos() * radius, a.sin() * radius)
            })
            .collect();
        if let (Some(&first), Some(&last)) = (pts.first(), pts.last()) {
            p.add(Shape::line(pts, Stroke::new(2.0_f32, arc_color)));
            // Round end-caps.
            p.circle_filled(first, 1.0, arc_color);
            p.circle_filled(last, 1.0, arc_color);
        }
    }
    round_picture(p, center, radius - 3.5, picture);
}
/// A picture cut round, its upper part kept (faces and titles' marks are there); a plain seat
/// while there is none.
pub(super) fn round_picture(
    p: &Painter,
    center: Pos2,
    radius: f32,
    picture: Option<&egui::TextureHandle>,
) {
    let r = Rect::from_center_size(center, Vec2::splat(radius * 2.));
    p.circle_filled(center, radius, SEAT);
    if let Some(tex) = picture {
        art::face(p, r, tex, radius.min(255.) as u8);
    }
}

/// The secondary line under the title in the top-bar last-played pill (matching Flutter). `next`:
/// the episode a series goes on with, when one is out.
pub(super) fn last_played_line(m: &Media, next: Option<&str>) -> String {
    if backend::in_progress(m) {
        let ep = (m.kind != "movie")
            .then(|| m.last_video_id.as_deref().and_then(backend::episode_label))
            .flatten();
        let left = backend::remaining_label(m);
        let parts: Vec<String> = [ep, left].into_iter().flatten().collect();
        if !parts.is_empty() {
            return parts.join(", ");
        }
        let ctx = backend::resume_context(m);
        if !ctx.is_empty() && ctx != tr!("In progress") {
            return ctx;
        }
        return tr!("Resume").to_owned();
    }
    match next {
        _ if m.kind == "movie" => tr!("Watch again").to_owned(),
        Some(tag) => format!("{tag} \u{b7} {}", tr!("Next episode")),
        // Its page has the episodes, and says that no other one is out.
        None if m.video_watched => tr!("All watched").to_owned(),
        None => tr!("Resume").to_owned(),
    }
}

/// Flutter's `_LastPlayedPill`: glass capsule right beside the Search orb showing the
/// circular progress ring, the title and the resume line; collapses cleanly to a
/// 48 px ring orb when horizontal room is tight.
#[allow(clippy::too_many_arguments)]
fn last_played_pill(
    ui: &Ui,
    lamp: C,
    m: &Media,
    next: Option<&str>,
    picture: Option<&egui::TextureHandle>,
    right_edge: f32,
    left_limit: f32,
    y: f32,
) -> Option<Response> {
    let avail = right_edge - left_limit;
    if avail < 48. {
        return None;
    }
    let p = ui.painter();
    let resumes = backend::in_progress(m);
    let frac = if resumes {
        backend::progress_fraction(m).clamp(0.0, 1.0) as f32
    } else {
        0.0
    };
    let line = last_played_line(m, next);
    let title_font = strong(14.5);
    let line_font = FontId::proportional(12.5);
    let tw = p
        .layout_no_wrap(m.title().into_owned(), title_font.clone(), WHITE)
        .size()
        .x
        .max(
            p.layout_no_wrap(line.clone(), line_font.clone(), GREY)
                .size()
                .x,
        );
    let full_w = (48. + 4. + tw + 18.).min(280.);
    let show_text = avail >= full_w.min(180.);
    let w = if show_text { avail.min(full_w) } else { 48. };
    let r = Rect::from_min_max(pos2(right_edge - w, y - 24.), pos2(right_edge, y + 24.));
    let spoken = format!("{line}: {}", m.title());
    let resp = ui
        .interact(r, Id::unique(("navigation", "last-played")), Sense::click())
        .on_hover_cursor(CursorIcon::PointingHand);
    resp.widget_info(|| WidgetInfo::labeled(Role::Button, true, spoken.clone()));
    let hot = ui.ctx().animate_bool_with_time(
        resp.id.with("hot"),
        resp.hovered() || resp.has_focus(),
        ui.style().animation_time,
    );
    p.rect_filled(r, 24., glass(lamp, hot));
    p.rect_stroke(
        r,
        24.,
        Stroke::new(1.0_f32, edge().lerp_to_gamma(sheen(), hot)),
        StrokeKind::Inside,
    );
    paint_play_ring(p, pos2(r.left() + 24., y), frac, lamp, picture);
    if show_text {
        let tx = r.left() + 48. + 4.;
        let max_tw = (r.right() - 16. - tx).max(16.);
        let g_title = one(p, &m.title(), title_font, WHITE, max_tw);
        let g_line = one(p, &line, line_font, GREY, max_tw);
        let gap = 1.5;
        let total_h = g_title.size().y + gap + g_line.size().y;
        let top = y - total_h * 0.5;
        let th = g_title.size().y;
        p.galley(pos2(tx, top), g_title, WHITE);
        p.galley(pos2(tx, top + th + gap), g_line, GREY);
    }
    if resp.has_focus() {
        ring(p, r, 24.);
    }
    Some(resp.tip(spoken))
}

/// A round glass button of the bar, drawn at a fixed place.
fn bar_orb(
    ui: &Ui,
    lamp: C,
    at: Pos2,
    icon: &'static icons::Icon,
    name: &str,
    on: bool,
) -> Response {
    let r = Rect::from_center_size(at, Vec2::splat(48.));
    let resp = hit(ui, r, name, on);
    let hot = ui.ctx().animate_bool_with_time(
        resp.id.with("hot"),
        resp.hovered() || resp.has_focus(),
        ui.style().animation_time,
    );
    let p = ui.painter();
    let ink = if on {
        p.rect_filled(r, 24., WHITE);
        C::BLACK
    } else {
        p.rect_filled(r, 24., glass(lamp, hot));
        p.rect_stroke(
            r,
            24.,
            Stroke::new(1.0_f32, edge().lerp_to_gamma(sheen(), hot)),
            StrokeKind::Inside,
        );
        WHITE
    };
    icons::paint(
        p,
        Rect::from_center_size(at, Vec2::splat(22.)),
        icon,
        ink,
        on,
    );
    if resp.has_focus() {
        ring(p, r, 24.);
    }
    resp
}
/// A word of the bar in a glass pill of its own, from `left` on.
fn bar_word(ui: &Ui, lamp: C, left: Pos2, name: &str) -> Response {
    let g = ui
        .painter()
        .layout_no_wrap(say(name).to_owned(), strong(15.5), WHITE);
    let r = Rect::from_min_size(left - vec2(0., 24.), vec2(g.size().x + 42., 48.));
    let resp = hit(ui, r, name, false);
    let hot = ui.ctx().animate_bool_with_time(
        resp.id.with("hot"),
        resp.hovered() || resp.has_focus(),
        ui.style().animation_time,
    );
    let p = ui.painter();
    p.rect_filled(r, 24., glass(lamp, hot));
    let line = Stroke::new(1.0_f32, edge().lerp_to_gamma(sheen(), hot));
    p.rect_stroke(r, 24., line, StrokeKind::Inside);
    p.galley(r.center() - g.size() / 2., g, WHITE);
    if resp.has_focus() {
        ring(p, r, 24.);
    }
    resp
}
/// What the room behind the pages is drawn from.
#[derive(Clone, PartialEq)]
struct Room {
    screen: Rect,
    lamp: C,
    wash: Option<([[u8; 3]; 24], f32)>,
}
/// The room's columns and rows of vertices.
const ROOM_GRID: (usize, usize) = (24, 16);
/// The artwork's 6 x 4 wash at `(x, y)` (0..1), blended between the cells' centres:
/// straight RGB, 0..255.
fn wash_at(cells: &[[u8; 3]; 24], x: f32, y: f32) -> [f32; 3] {
    // Each cell's colour sits at its centre and holds flat out to the edge.
    let axis = |t: f32, n: usize| {
        let u = (t * n as f32 - 0.5).clamp(0., (n - 1) as f32);
        let i = (u.floor() as usize).min(n - 2);
        (i, u - i as f32)
    };
    let ((cx, fx), (cy, fy)) = (axis(x, 6), axis(y, 4));
    let at = |c: usize, r: usize| cells[r * 6 + c];
    let mut out = [0.; 3];
    for (k, v) in out.iter_mut().enumerate() {
        let top = at(cx, cy)[k] as f32 * (1. - fx) + at(cx + 1, cy)[k] as f32 * fx;
        let bottom = at(cx, cy + 1)[k] as f32 * (1. - fx) + at(cx + 1, cy + 1)[k] as f32 * fx;
        *v = top * (1. - fy) + bottom * fy;
    }
    out
}
/// The three layers of the room composited over black at each vertex, the way egui
/// would blend them (premultiplied, in gamma space): the lamp's glow, the wash, the vignette.
fn room(room: &Room) -> egui::Mesh {
    let screen = room.screen;
    let side = screen.width().min(screen.height());
    let at = |x: f32, y: f32| screen.min + vec2(screen.width() * x, screen.height() * y);
    let (source, centre) = (at(0.3, 0.15), at(0.3, 0.2));
    let fall = [(0., 0.), (0.7, 0.56), (1., 1.)];
    let (cols, rows) = ROOM_GRID;
    let xs: Vec<f32> = (0..=cols).map(|i| i as f32 / cols as f32).collect();
    let ys: Vec<f32> = (0..=rows).map(|i| i as f32 / rows as f32).collect();
    let mut mesh = egui::Mesh::default();

    for &y in &ys {
        for &x in &xs {
            let p = at(x, y);
            let glow = room
                .lamp
                .gamma_multiply(0.25 * (1. - p.distance(source) / (1.15 * side)).max(0.));
            let mut c = [glow.r() as f32, glow.g() as f32, glow.b() as f32];
            if let Some((cells, shown)) = &room.wash {
                let a = (0.44 * shown).clamp(0., 1.);
                let w = wash_at(cells, x, y);
                for k in 0..3 {
                    c[k] = w[k] * a + c[k] * (1. - a);
                }
            }
            let shade = 1. - art::ramp(&fall, p.distance(centre) / (1.25 * side));
            let ch = |v: f32| (v * shade).round().clamp(0., 255.) as u8;
            mesh.colored_vertex(p, C::from_rgb(ch(c[0]), ch(c[1]), ch(c[2])));
        }
    }
    let n = xs.len() as u32;
    for j in 0..rows as u32 {
        for i in 0..cols as u32 {
            let a = j * n + i;
            mesh.add_triangle(a, a + 1, a + n + 1);
            mesh.add_triangle(a, a + n + 1, a + n);
        }
    }
    mesh
}
/// The room once the lights are down: the film's own colours, barely there, and the lamp's glow
/// where its title stands. Light alone: it is added to the dark under it.
pub(super) fn dusk(screen: Rect, lamp: C, wash: Option<[[u8; 3]; 24]>) -> egui::Mesh {
    const GRID: (usize, usize) = (16, 9);
    let mut mesh = egui::Mesh::default();
    let row = GRID.0 as u32 + 1;
    for j in 0..=GRID.1 {
        for i in 0..=GRID.0 {
            let (x, y) = (i as f32 / GRID.0 as f32, j as f32 / GRID.1 as f32);
            // How far from the title: nothing is left of it at the screen's edges.
            let away = vec2((x - 0.5) * 1.7, (y - 0.46) * 2.).length();
            let near = motion::smooth(1. - away);
            let cells = wash.map_or([0.; 3], |w| wash_at(&w, x, y));
            let glow = [lamp.r(), lamp.g(), lamp.b()].map(f32::from);
            let ch = |k: usize| (near * (0.2 * cells[k] + 0.07 * glow[k])).round() as u8;
            let p = screen.min + vec2(screen.width() * x, screen.height() * y);
            mesh.colored_vertex(p, C::from_rgba_premultiplied(ch(0), ch(1), ch(2), 0));
            if i < GRID.0 && j < GRID.1 {
                let a = j as u32 * row + i as u32;
                mesh.add_triangle(a, a + 1, a + row + 1);
                mesh.add_triangle(a, a + row + 1, a + row);
            }
        }
    }
    mesh
}
impl App {
    /// The room behind every page: a glow of the lamp from the upper left, the artwork's
    /// colours washed over it, and a vignette that returns the far corners to black.
    /// The three layers are composited once into one opaque mesh, which is kept until the
    /// window, the lamp or the wash changes: a repaint for a hover costs one shape.
    fn ambient(&self, ui: &Ui, screen: Rect) {
        if self.software_ui {
            return;
        }
        let key = Room {
            screen,
            lamp: self.accent,
            wash: self.wash,
        };
        let id = Id::unique("ambient-room");
        let ctx = ui.ctx();
        let mesh = match ctx.data(|d| d.get_temp::<(Room, Arc<egui::Mesh>)>(id)) {
            Some((was, mesh)) if was == key => mesh,
            _ => {
                let mesh = Arc::new(room(&key));
                ctx.data_mut(|d| d.insert_temp(id, (key, mesh.clone())));
                mesh
            }
        };
        ui.painter().add(Shape::Mesh(mesh));
    }
    /// `nav` is the bar's own row and `dock` the phone's bottom bar down to the screen's
    /// edge; `screen` is the whole window, system bars included.
    fn header(
        &mut self,
        ui: &mut Ui,
        screen: Rect,
        nav: Rect,
        phone: bool,
        dock: Option<Rect>,
        scrolled: bool,
    ) {
        let p = ui.painter();
        let lamp = self.accent;
        let small = phone;
        let settings_dot = self.has_settings_dot();
        let y = nav.center().y;
        let g = if nav.width() <= 760. {
            20.
        } else if nav.width() <= 899. {
            40.
        } else {
            48.
        };
        // At rest the bar only shades the top of the page. Once the page moves under it,
        // smoke gathers behind the controls and thins out below them.
        let smoke = come_up(ui.ctx(), Id::unique("header-smoke"), scrolled, 0.18);
        // Edge to edge, the status bar sits over the window's top: the bar's shade runs up
        // under it at the strength it has at its own top edge.
        let lead = Rect::from_min_max(screen.min, pos2(screen.max.x, nav.top()));
        if lead.height() > 0. {
            let a = 0.55 * (1. - smoke) + 0.99 * smoke;
            p.rect_filled(lead, 0, C::from_black_alpha((a * 255.).round() as u8));
        }
        if scrolled {
            // Prevent controls under the bar accepting clicks when scrolled.
            ui.interact(
                nav.union(lead),
                Id::unique("header-background"),
                Sense::CLICK,
            );
        }
        // Scrolled, nothing may read through behind the controls: there is no backdrop blur
        // here (Flutter blurs), so the smoke stays dense over the bar's whole height and only
        // fades out in a short band below it.
        let reach = Rect::from_min_max(nav.min, nav.max + vec2(0., 32.));
        let bottom = nav.height() / reach.height();
        let rest = [(0., 0.55), (bottom, 0.), (1., 0.)];
        let gathered = [(0., 0.99), (0.58, 0.99), (bottom, 0.98), (1., 0.)];
        art::sheet(
            p,
            reach,
            &[0., 1.],
            &[0., 0.58, bottom, 1.],
            None,
            |_, y| {
                let a = art::ramp(&rest, y) * (1. - smoke) + art::ramp(&gathered, y) * smoke;
                C::from_black_alpha((a * 255.).round() as u8)
            },
        );
        let detail = self.detail.is_some() || self.place.is_some();
        let mut x = nav.left() + g;
        let mut left_end;
        if detail {
            let back = bar_word(ui, lamp, pos2(x, y), word!("Back"));
            left_end = back.rect.right();
            if press(back) {
                self.cancel_open();
                self.sources = None;
                self.motion.then = Some(motion::Then::Back);
            }
        } else {
            let size = if small { 42. } else { 46. };
            let mark = Rect::from_min_size(pos2(x, y - size * 0.5), Vec2::splat(size));
            brand_mark(p, mark, WHITE);
            x += size + 16.;
            left_end = x - 16.;
        }
        if let Some(bar) = dock {
            // Black down to the screen's edge, under the gesture bar too; the sections
            // keep to the dock's own row inside any side bars.
            p.rect_filled(bar, 0, BLACK);
            p.hline(bar.x_range(), bar.top(), Stroke::new(1.0_f32, divider()));
            let row = Rect::from_min_max(
                pos2(nav.left(), bar.top()),
                pos2(nav.right(), bar.top() + DOCK_H),
            );
            for (i, (page, name, icon)) in DOCK.into_iter().enumerate() {
                let w = row.width() / DOCK.len() as f32;
                let r =
                    Rect::from_min_size(row.min + vec2(i as f32 * w, 0.), vec2(w, row.height()));
                // On a film page the section it was opened from stays lit.
                let selected = self.page == page;
                let resp = hit(ui, r, name, selected);
                let ink = if selected || resp.hovered() || resp.has_focus() {
                    WHITE
                } else {
                    GREY
                };
                let c = r.center_top();
                icons::paint(
                    p,
                    Rect::from_center_size(c + vec2(0., 22.), Vec2::splat(22.)),
                    icon,
                    ink,
                    selected,
                );
                if page == Page::Settings && settings_dot {
                    paint_badge_dot(p, c + vec2(11., 13.));
                }
                p.text(
                    c + vec2(0., 46.),
                    Align2::CENTER_CENTER,
                    say(name),
                    strong(11.5),
                    ink,
                );
                if resp.has_focus() {
                    focus(p, r.shrink(5.), lamp);
                }
                if press(resp) {
                    self.go(page);
                }
            }
        }
        if !small && !detail {
            // One glass pill holds the sections. The current one opens into its name.
            let label = strong(15.5);
            // The chosen section opens into its name and the lit capsule slides across to
            // it; both glide (and settle) unless motion is still.
            let ctx = ui.ctx();
            let targets: [f32; LINKS.len()] = std::array::from_fn(|i| {
                let (page, name, _) = LINKS[i];
                if self.page == page {
                    16. + 20.
                        + 9.
                        + p.layout_no_wrap(say(name).to_owned(), label.clone(), WHITE)
                            .size()
                            .x
                        + 18.
                } else {
                    52.
                }
            });
            let widths: [f32; LINKS.len()] = std::array::from_fn(|i| {
                glide(
                    ctx,
                    Id::unique(("navigation-width", LINKS[i].1)),
                    targets[i],
                    TAB_SLIDE,
                )
            });
            let chosen = LINKS.iter().position(|(page, _, _)| *page == self.page);
            let tray = Rect::from_min_size(
                pos2(x, y - 28.),
                vec2(widths.iter().sum::<f32>() + 10., 56.),
            );
            left_end = tray.right();
            shadow(p, tray, 28., C::from_black_alpha(61), 20, 8);
            p.rect_filled(tray, 28., glass(lamp, 0.));
            rim(p, tray, 28., edge(), sheen(), 1.);
            // Where the lit capsule is heading, and where it is now.
            let indicator = chosen.map(|i| {
                let from = targets[..i].iter().sum::<f32>();
                let at = glide(ctx, Id::unique("navigation-indicator"), from, TAB_SLIDE);
                Rect::from_min_size(pos2(tray.left() + 5. + at, y - 23.), vec2(widths[i], 46.))
            });
            let mut left = tray.left() + 5.;
            for ((page, name, icon), w) in LINKS.into_iter().zip(widths) {
                let selected = self.page == page;
                let r = Rect::from_min_size(pos2(left, y - 23.), vec2(w, 46.));
                left += w;
                let resp = hit(ui, r, name, selected);
                let hot = ui.ctx().animate_bool_with_time(
                    resp.id.with("hot"),
                    resp.hovered() || resp.has_focus(),
                    ui.style().animation_time,
                );
                if selected {
                    let lit = indicator.unwrap_or(r);
                    p.rect_filled(lit, 23., white(0.11 + 0.04 * hot));
                    // The name is revealed as the capsule opens.
                    let p = p.with_clip_rect(r.intersect(p.clip_rect()));
                    let at = pos2(r.left() + 16. + 10., y);
                    icons::paint(
                        &p,
                        Rect::from_center_size(at, Vec2::splat(20.)),
                        icon,
                        WHITE,
                        false,
                    );
                    p.text(
                        pos2(r.left() + 16. + 20. + 9., y),
                        Align2::LEFT_CENTER,
                        say(name),
                        label.clone(),
                        WHITE,
                    );
                } else {
                    p.rect_filled(r.shrink2(vec2(3., 0.)), 23., white(0.08 * hot));
                    icons::paint(
                        p,
                        Rect::from_center_size(r.center(), Vec2::splat(21.)),
                        icon,
                        WHITE.gamma_multiply(0.82 + 0.18 * hot),
                        false,
                    );
                }
                if page == Page::Settings && settings_dot {
                    let dot_at = if selected {
                        pos2(r.right() - 10., r.top() + 10.)
                    } else {
                        r.center() + vec2(10., -9.)
                    };
                    paint_badge_dot(p, dot_at);
                }
                if resp.has_focus() {
                    ring(p, r, 23.);
                }
                let resp = if selected { resp } else { resp.tip(say(name)) };
                if press(resp) {
                    self.go(page);
                }
            }
        }
        // The right-hand controls: Search, with Flutter's last-played quick-resume pill right
        // beside it. On phones, Settings and Search live in the 5-tab bottom bar. There is no
        // Keyboard orb (the owner's choice): `?` and the Settings row open the shortcuts.
        let mut at = pos2(nav.right() - g - 24., y);
        if !small {
            let on = !detail && self.page == Page::Search;
            if press(
                bar_orb(ui, lamp, at, &icons::SEARCH, word!("Search"), on).tip(tr!("Search   /")),
            ) {
                self.go(Page::Search);
            }
            at.x -= 60.;
        }
        if let Some(last) = self.last_played.clone() {
            let current = self.known(&last);
            let right_edge = at.x + 24.;
            let small = self.art.poster(ui.ctx(), &last, 300).map(|(t, _)| t);
            let (pic, end) = (small.as_ref(), left_end + 16.);
            let next = self.next_up(&current).map(|n| n.tag.as_str());
            let pill = last_played_pill(ui, lamp, &current, next, pic, right_edge, end, y);
            if let Some(resp) = pill {
                if press(resp) {
                    self.play(&current, None, false);
                }
            }
        }
    }
    pub(in crate::app) fn view(&mut self, ui: &mut Ui) {
        let ctx = ui.ctx().clone();
        // Every shared motion helper reads this: nothing moves under Reduce motion or on software GL.
        set_still(&ctx, self.reduce_motion || self.software_ui);
        let screen = ui.max_rect();
        // The status bar, cutout and gesture bar over an edge-to-edge window (zero on desktop).
        let bars = system_insets(&ctx);

        // An add-on link's dialog answers Escape itself (see `addon_link`).
        let link_open = self.addon_link.is_some();
        if !link_open && ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Escape)) {
            if self.shortcuts_open {
                self.shortcuts_open = false;
            } else if self.in_full.take().is_some() {
                // The words opened in full close, and their page stays.
            } else if armed(&ctx).is_some() {
                // What was asked "are you sure?" is not.
                arm(&ctx, None);
            } else if self.opening {
                self.cancel_open();
            } else if self.theatre.is_some() {
                self.close_theatre();
            } else if self.tv_confirm_back(&ctx) {
                // A confirmation's Back is its safe answer.
            } else if self.tv.menu.take().is_some() {
                // A card's actions close and the card keeps the remote.
            } else if self.tv.choice.take().is_some() {
                // A setting's choices close and the row keeps the remote.
            } else if self.on(Page::Picks) && self.sources.is_none() && self.duel.close_sheet() {
                // The Mood or Filters sheet closes and Picks stays.
            } else if crate::is_tv()
                && self.on(Page::Settings)
                && self.sources.is_none()
                && std::mem::take(&mut self.tv.settings.inside)
            {
                // Back from a category's rows: its name in the list has the remote again.
            } else if crate::is_tv() && std::mem::take(&mut self.tv.search.typing) {
                // Back from the system keyboard puts it away and goes no further (egui has
                // already taken the words' focus for this Escape).
                ctx.memory_mut(|m| m.surrender_focus(tv_search::field_id()));
            } else if self.sources.take().is_some() {
                // The sources close and their page stays.
            } else if self.detail.is_some() || self.place.is_some() {
                // A page goes back to where it was opened, once it has been drawn a last time.
                self.motion.then = Some(motion::Then::Back);
            } else if self.tv.rate.take().is_some() {
                // Rate closes on Picks, with Rate still under the remote.
            } else if crate::is_tv() && self.page == Page::Search && self.tv.search.back_to_keys() {
                // Back from the answer: the keys have the remote, the words are still there.
            } else if self.page == Page::Search && !self.query.is_empty() {
                self.clear_search();
            } else if self.page == Page::Library && !self.library_query.is_empty() {
                self.library_query.clear();
            } else if crate::is_tv() {
                self.tv_back();
            } else if std::mem::take(&mut self.typed) && self.page != Page::Search {
                // Out of the field and no further (egui has taken its focus already).
            } else if self.on(Page::Home) {
                // As Android's own Back does where an app begins.
                #[cfg(target_os = "android")]
                crate::android::move_to_back();
            } else {
                self.go(Page::Home)
            }
        }
        let typing = ctx.text_edit_focused();
        self.typed = typing;
        // `?` toggles the Shortcuts modal.
        if (self.shortcuts_open || !self.covered())
            && !typing
            && ctx.input_mut(|i| {
                let hit = i.consume_key(Modifiers::SHIFT, Key::Questionmark)
                    || i.consume_key(Modifiers::NONE, Key::Questionmark)
                    || i.events
                        .iter()
                        .any(|e| matches!(e, Event::Text(t) if t == "?"));
                if hit {
                    i.events
                        .retain(|e| !matches!(e, Event::Text(t) if t == "?"));
                }
                hit
            })
        {
            self.shortcuts_open = !self.shortcuts_open;
        }
        if !self.covered() {
            // Ctrl+1..4 switch top-level tabs directly.
            let tab_jump = ctx.input_mut(|i| {
                if i.consume_key(Modifiers::COMMAND, Key::Num1) {
                    Some(Page::Home)
                } else if i.consume_key(Modifiers::COMMAND, Key::Num2) {
                    Some(Page::Picks)
                } else if i.consume_key(Modifiers::COMMAND, Key::Num3) {
                    Some(Page::Library)
                } else if i.consume_key(Modifiers::COMMAND, Key::Num4) {
                    Some(Page::Settings)
                } else {
                    None
                }
            });
            if let Some(page) = tab_jump {
                self.go(page);
            }
        }
        if !self.covered()
            && ctx.input_mut(|i| {
                i.consume_key(Modifiers::COMMAND, Key::K)
                    || (!typing && i.consume_key(Modifiers::NONE, Key::Slash))
            })
        {
            // The field now takes focus in this very frame (see `tvnav::claim_focus`), so the
            // "/" that opened Search must not also be typed into it.
            ctx.input_mut(|i| {
                i.events
                    .retain(|e| !matches!(e, Event::Text(t) if t == "/"))
            });
            self.nav(Page::Search);
        }
        // Title Details single-letter shortcuts: P (Play/Resume), L (Like), D (Dislike),
        // S (Save), W (Watched), O (Choose source).
        if let Some(m) = self.detail.clone() {
            if !self.covered() && !typing && !self.opening {
                // (A key held down is one press: it would take its own mark back again.)
                let key = ctx.input_mut(|i| {
                    let pressed = |i: &InputState, k: Key| {
                        i.events.iter().any(|e| {
                            matches!(e, Event::Key { key, pressed: true, repeat: false, modifiers, .. }
                                if *key == k && modifiers.is_none())
                        })
                    };
                    let keys = [Key::P, Key::L, Key::D, Key::S, Key::W, Key::O];
                    let first = keys.into_iter().find(|k| pressed(i, *k));
                    for k in keys {
                        i.consume_key(Modifiers::NONE, k);
                    }
                    first
                });
                if let Some(k) = key {
                    let f = self.known(&m);
                    match k {
                        Key::P => {
                            let (_, target_ep) = self.play_of(&m, &f);
                            self.play_here(&f, target_ep);
                        }
                        Key::L => self.change(&f, Change::Like),
                        Key::D => self.change(&f, Change::Dislike),
                        Key::S => self.change(&f, Change::Saved),
                        Key::W if is_episodic(&f.kind) => self.mark_series(&m),
                        Key::W => self.change(&f, Change::Watched),
                        Key::O => {
                            let (_, target_ep) = self.play_of(&m, &f);
                            let video = target_ep.unwrap_or_else(|| f.id.clone());
                            self.choose_source(f, video);
                        }
                        _ => {}
                    }
                }
            }
        }
        let phone = screen.width() < 600. && !crate::is_tv();
        let keyboard_up = bars.keyboard > 0.;
        // With the keyboard put away nobody types any more: Android takes that Back for itself, and
        // the field would keep the arrows, and the phone's bar away.
        let was_up = std::mem::replace(&mut self.keyboard, bars.keyboard);
        if was_up > 0. && !keyboard_up && ctx.text_edit_focused() {
            ctx.memory_mut(|m| m.stop_text_input());
        }
        let narrow = phone;
        let nav = Rect::from_min_size(
            screen.min + vec2(bars.left, bars.top),
            vec2(
                screen.width() - bars.left - bars.right,
                // (A phone on its side has no height to give away.)
                if phone || stage::is_low(&ctx) {
                    60.
                } else {
                    84.
                },
            ),
        );
        let dock = (phone && self.detail.is_none() && !keyboard_up).then(|| {
            Rect::from_min_max(
                screen.left_bottom() - vec2(0., DOCK_H + bars.bottom),
                screen.max,
            )
        });
        // The pages run under the status bar (a picture reaches the top edge) but keep
        // clear of side bars, and end above the dock or the gesture bar.
        let mut body = screen;
        body.min.x += bars.left;
        body.max.x -= bars.right;
        if let Some(bar) = dock {
            body.set_bottom(bar.top());
        } else if keyboard_up {
            // The page ends above the keyboard, and its last fields can be brought there.
            body.set_bottom(body.bottom().min(screen.bottom() - bars.keyboard));
        }
        // What the last page row keeps clear of under the gesture bar when there is no dock.
        let foot = if dock.is_some() || keyboard_up {
            0.
        } else {
            bars.bottom
        };
        // Pages with a picture start under the bar; the others start below it. Either way
        // the page scrolls beneath the bar, which floats over the room.
        let picture = self.detail.is_some() || self.on(Page::Home) || self.on(Page::Picks);
        if !picture {
            self.accent = MIST;
            // The Library takes its colours from the newest thing kept in it.
            self.wash = None;
            if self.page == Page::Library {
                if let Some(poster) = self
                    .library
                    .first()
                    .map(|m| m.poster.as_str())
                    .filter(|p| !p.is_empty())
                {
                    if let Some((tex, _)) = self.art.get(&ctx, poster, poster_side(&ctx)) {
                        self.wash = Some((self.art.scene(&tex).wash, 1.));
                    }
                }
            }
        }
        // (Where a title's picture, or Search's own dark, covers all of it, it is not drawn.)
        if !crate::is_tv() || !self.tv.channels.covers(&ctx) && !self.on(Page::Search) {
            self.ambient(ui, screen);
        }
        ui.spacing_mut().button_padding.x = if narrow { 5. } else { 14. };
        if self.reduce_motion {
            ui.style_mut().animation_time = 0.;
        }
        // Whatever the viewer last touched decides what the page offers (see `Hand`).
        let synthetic = self.touch.synthetic();
        // The bars hold still over a gliding list: a tap on them is a tap.
        self.touch.fixed = [Some(nav), dock].into_iter().flatten().collect();
        let (seen, travel, turn) =
            ctx.input(|i| {
                let mut seen = None;
                let mut travel = false;
                for e in &i.events {
                    match e {
                        Event::Touch { .. } => seen = Some(Hand::Touch),
                        Event::Key {
                            key:
                                Key::Tab
                                | Key::ArrowDown
                                | Key::ArrowUp
                                | Key::ArrowLeft
                                | Key::ArrowRight,
                            pressed: true,
                            ..
                        } => {
                            travel = true;
                            if seen != Some(Hand::Touch) {
                                seen = Some(Hand::Keys);
                            }
                        }
                        // The touch scroller's own wheel and pointer are not a mouse.
                        Event::PointerMoved(_)
                        | Event::PointerButton { .. }
                        | Event::MouseWheel { .. }
                            if seen.is_none() && !i.any_touches() && !synthetic =>
                        {
                            seen = Some(Hand::Mouse)
                        }
                        _ => (),
                    }
                }
                // (A television's page keys move the remote: see `tvnav`.)
                let turn = if crate::is_tv() {
                    0.
                } else if i.key_pressed(Key::PageDown) {
                    -1.
                } else if i.key_pressed(Key::PageUp) {
                    1.
                } else {
                    0.
                };
                (seen, travel, turn)
            });
        if let Some(h) = seen {
            ctx.data_mut(|d| d.insert_temp(Id::unique(HAND), h));
        }
        // Tooltips fit the window and keep away from fingers.
        tip_fit(&ctx);
        let keys = hand(&ctx) == Hand::Keys;
        // Follow the focus ourselves: arrow travel is settled after the frame, so egui's
        // `gained_focus` never fires for it. The frame after a key shows where it went.
        if travel {
            ctx.request_repaint();
        }
        // A television's arrows were taken from egui in `raw_input_hook` (see `tvnav`): move
        // among the page's controls, from the top-most row on to the bar, and from the start of
        // one back to Settings' categories.
        let bar = Id::unique((
            "navigation",
            if narrow && self.page == Page::Settings {
                "Settings"
            } else {
                link(self.page)
            },
        ));
        let covered = self.covered() || crate::is_tv() && self.tv_overlay();
        if !covered && tvnav::step(&ctx, bar) == Some(tvnav::Step::Out) {
            self.tv.settings.leave(&ctx);
        }
        let focused = ctx.memory(|m| m.focused());
        let last = ctx
            .data(|d| d.get_temp::<Option<Id>>(Id::unique("focus-last")))
            .flatten();
        ctx.data_mut(|d| {
            d.insert_temp(Id::unique("focus-last"), focused);
            match focused.filter(|_| keys && focused != last) {
                Some(id) => {
                    d.insert_temp(Id::unique(MOVED), id);
                }
                None => {
                    d.remove::<Id>(Id::unique(MOVED));
                }
            }
        });
        // The keyboard comes up over the field: that is brought into what is left of the page.
        if let Some(field) = focused.filter(|_| bars.keyboard > was_up && ctx.text_edit_focused()) {
            ctx.data_mut(|d| d.insert_temp(Id::unique(MOVED), field));
        }
        // Opening a film by key lands on Play; coming back returns to where it was opened.
        let view = (
            Id::unique((
                self.page,
                self.place.as_ref().map(|p| p.id),
                self.detail.as_ref().map(|m| (&m.kind, &m.id)),
            )),
            self.detail.is_some() || self.place.is_some(),
        );
        let was = ctx.data_mut(|d| {
            let was = d.get_temp::<(Id, bool)>(Id::unique("view-last"));
            d.insert_temp(Id::unique("view-last"), view);
            was
        });
        if let Some(was) = was.filter(|w| *w != view && keys) {
            let back = Id::unique("view-return");
            match (was.1, view.1) {
                (false, true) => {
                    ctx.data_mut(|d| {
                        match focused {
                            Some(id) => {
                                d.insert_temp(back, id);
                            }
                            None => {
                                d.remove::<Id>(back);
                            }
                        }
                        d.insert_temp(Id::unique(SEED), true);
                    });
                }
                (true, true) => ctx.data_mut(|d| {
                    d.insert_temp(Id::unique(SEED), true);
                }),
                (true, false) => {
                    let id = ctx.data_mut(|d| {
                        let id = d.get_temp::<Id>(back);
                        d.remove::<Id>(back);
                        id
                    });
                    if let Some(id) = id {
                        ctx.memory_mut(|m| m.request_focus(id));
                    }
                }
                _ => (),
            }
            ctx.request_repaint();
        }
        // First arrow press with nothing focused: give the remote (or keyboard) a
        // starting point. On a film stage that is Play; elsewhere the first control.
        let arrows = ctx.input(|i| {
            let down = i.key_pressed(Key::ArrowDown);
            let any = down
                || i.key_pressed(Key::ArrowUp)
                || i.key_pressed(Key::ArrowLeft)
                || i.key_pressed(Key::ArrowRight);
            if crate::is_tv() {
                any
            } else {
                down
            }
        });
        // The press that wakes focus must not also travel: egui has already read this
        // arrow as a direction for the current pass, so the focus is given on the next.
        let wake = Id::unique("wake-focus");
        if arrows && !covered && ctx.memory(|m| m.focused().is_none()) {
            ctx.data_mut(|d| d.insert_temp(wake, true));
            ctx.request_repaint();
        } else if ctx
            .data_mut(|d| d.remove_temp::<bool>(wake))
            .unwrap_or(false)
            && ctx.memory(|m| m.focused().is_none())
        {
            if picture {
                ctx.data_mut(|d| d.insert_temp(Id::unique(SEED), true));
            } else if crate::is_tv() {
                // The television has no bar to start from: the page's first control.
                if let Some(id) = tvnav::first(&tvnav::stops(&ctx)) {
                    ctx.memory_mut(|m| m.request_focus(id));
                }
            } else {
                let here = if self.place.is_some() {
                    // A person's or a genre's page has no sections in its bar.
                    "Back"
                } else if narrow && self.page == Page::Settings {
                    "Settings"
                } else {
                    link(self.page)
                };
                ctx.memory_mut(|m| m.request_focus(Id::unique(("navigation", here))));
            }
        }
        // A television has the spine down its left edge instead of the bar, and Home and
        // Library are the Channels screen (see `tv_home`, `tv_spine`).
        let tv = crate::is_tv();
        let unit = tv_home::unit(&ctx);
        let overlay = self.tv_overlay();
        if tv {
            if !self.tv.hinted {
                self.tv.hinted = true;
                if tv_pointer::hint_due() {
                    self.notify(say(tv_pointer::HINT));
                    tv_pointer::hint_shown();
                }
            }
            self.tv_spine(&ctx, screen, self.detail.is_some());
        }
        let rating = tv && self.on(Page::Picks) && self.tv.rate.is_some();
        let shelves = if tv && !rating {
            self.tv_shelves()
        } else {
            None
        };
        // Somebody whose titles are not known yet: the page says so.
        let bare = self
            .place
            .clone()
            .filter(|p| tv && self.detail.is_none() && p.shelves.is_empty());
        self.tv.channels.active = shelves.is_some();
        let title = self.detail.clone().filter(|_| tv);
        let on_show = if title.is_some() {
            "title"
        } else if rating {
            "rate"
        } else if shelves.is_some() {
            "shelves"
        } else if bare.is_some() {
            "bare"
        } else if tv && matches!(self.page, Page::Home | Page::Picks | Page::Library) {
            "empty"
        } else {
            "page"
        };
        let seat = self.seat(on_show);
        self.motion.begin(ui, seat.clone());
        if let Some(m) = title {
            // The title page moves its own focus (see `tv_title`).
            let keys = !overlay && !self.tv.spine.open;
            let mut child = ui.new_child(UiBuilder::new().max_rect(screen));
            self.tv_title(&mut child, screen, &m, keys);
        } else if rating {
            let keys = !overlay && !self.tv.spine.open;
            let mut child = ui.new_child(UiBuilder::new().max_rect(screen));
            self.tv_rate(&mut child, screen, keys);
        } else if let Some(shelves) = shelves {
            let keys = !overlay && !self.tv.spine.open;
            let mut child = ui.new_child(UiBuilder::new().max_rect(screen));
            self.tv_channels(&mut child, screen, &shelves, keys);
        } else if let Some(place) = bare {
            let keys = !overlay && !self.tv.spine.open;
            let mut child = ui.new_child(UiBuilder::new().max_rect(screen));
            self.tv_place_bare(&mut child, screen, &place, keys);
        } else if tv && matches!(self.page, Page::Home | Page::Picks | Page::Library) {
            // Nothing to show yet: what is missing and the button that fixes it.
            let keys = !overlay && !self.tv.spine.open;
            let mut child = ui.new_child(UiBuilder::new().max_rect(screen));
            self.tv_empty(&mut child, screen, keys);
        } else if tv && self.page == Page::Search {
            let keys = !overlay && !self.tv.spine.open;
            let mut child = ui.new_child(UiBuilder::new().max_rect(screen));
            self.tv_search(&mut child, screen, keys);
        } else if tv && self.page == Page::Settings {
            // Two panes: the categories, then the chosen one's rows as the page.
            let keys = !overlay && !self.tv.spine.open;
            let mut child = ui.new_child(UiBuilder::new().max_rect(screen));
            self.tv_settings_list(&mut child, screen, keys);
            let mut rows = body;
            rows.min.x = screen.left() + tv_settings::PANE * unit;
            rows.max.x = rows.max.x.min(screen.right() - tv_home::SAFE_X * unit);
            self.page_body(
                ui, screen, rows, nav, phone, dock, picture, foot, turn, tv, unit,
            );
        } else {
            self.page_body(
                ui, screen, body, nav, phone, dock, picture, foot, turn, tv, unit,
            );
        }
        tvnav::close_frame(&ctx);
        self.motion.finish(ui, unit);
        if tv {
            tv_light::show(&ui.painter_at(screen), unit, self.motion.settled());
            // (Every page has gone on from what the pointer was over: see `tv_dropped`.)
            self.tv.pointer.dropped_at = None;
            self.tv.pointer.paint(&ctx, unit);
        }
        if self.detail.is_none() {
            // A title opened again starts on Play.
            if !self.tv.title.is_fresh() {
                self.tv.title = Default::default();
            }
            // The last film page's sections hold its title page; they go with the page.
            details::forget_sections(&ctx);
        }
        ctx.data_mut(|d| {
            d.remove_temp::<bool>(Id::unique(SEED));
        });
        self.overlays(ui, &ctx, screen, body, foot);
        // Where the viewer goes from here: the page is kept as it was just painted.
        let then = self.motion.then.take();
        match then {
            Some(motion::Then::Back) => self.go_back(),
            Some(motion::Then::Go(page)) => {
                self.nav(page);
                // Search's field waits for the spine to close.
                self.focus &= !self.tv.spine.open;
            }
            None => {}
        }
        if self.seat(on_show) != seat {
            self.motion.leave(ui, then == Some(motion::Then::Back));
            tv_light::forget(ui.painter());
            ctx.request_repaint();
        }
        if let Some(lights) = self.lights.as_mut().filter(|l| l.fresh()) {
            // Play was pressed: this page goes dark, and its title goes on to the middle.
            let film = lights.film().map(|m| m.key());
            let (page, from) = self.motion.page(ui, film.as_deref());
            lights.leave(page, from);
        }
    }
    /// Where the viewer is, `screen` being what the page shows of it.
    fn seat(&self, screen: &'static str) -> motion::Seat {
        motion::Seat {
            screen,
            page: self.page,
            place: self.place.as_ref().map(|p| (p.id, p.name().to_owned())),
            title: self.detail.as_ref().map(|m| m.key()),
        }
    }
    /// To a section, once the page on show has been drawn a last time.
    pub(super) fn go(&mut self, page: Page) {
        self.motion.then = Some(motion::Then::Go(page));
    }
    /// From a title's page, or a genre's or a person's, to where it was opened.
    fn go_back(&mut self) {
        // What still glides does so on the page that is left.
        self.wheel.reset();
        self.touch.stop();
        arm(&self.jobs.1, None);
        if self.step_back() {
        } else if self.detail.is_some() {
            self.close_title();
        } else {
            self.place = None;
        }
    }
    /// Something stands over the page and has the keys.
    pub(super) fn covered(&self) -> bool {
        self.shortcuts_open
            || self.in_full.is_some()
            || self.addon_link.is_some()
            || self.sources.is_some()
            || self.theatre.is_some()
    }
    /// The bar (not on a television) and the page in its scroll area.
    #[allow(clippy::too_many_arguments)]
    fn page_body(
        &mut self,
        ui: &mut Ui,
        screen: Rect,
        mut body: Rect,
        nav: Rect,
        phone: bool,
        dock: Option<Rect>,
        picture: bool,
        foot: f32,
        turn: f32,
        tv: bool,
        unit: f32,
    ) {
        let ctx = ui.ctx().clone();
        // The navigation lives on its own layer above the page: it is laid out first,
        // so Tab reaches it first, and painted last, so the picture scrolls under it.
        let place = self.place.as_ref().map(|p| p.id);
        let offset_id = Id::unique(("page-offset", self.page, place, self.detail.is_some()));
        let scrolled = ctx.data(|d| d.get_temp::<f32>(offset_id)).unwrap_or(0.);
        if !tv {
            egui::Area::new(Id::unique("chrome"))
                .order(Order::Middle)
                .fixed_pos(screen.min)
                .constrain(false)
                .show(&ctx, |top| {
                    top.set_clip_rect(screen);
                    self.header(top, screen, nav, phone, dock, scrolled >= 6.);
                });
        } else if self.detail.is_none() {
            // The page keeps clear of the spine's icons; a title's picture runs to the edge.
            body.min.x = body.min.x.max(screen.left() + tv_home::LEFT * unit - 20.);
        }
        let top_room = if tv {
            tv_home::SAFE_Y * unit + 6.
        } else {
            nav.bottom() - screen.top()
        };
        let mut child = ui.new_child(UiBuilder::new().max_rect(body));
        child.set_clip_rect(body);
        let scroll = scroller(&child, ScrollArea::vertical())
            .id_salt((
                (self.page, place),
                // (A title opened anew starts at its top; one that Back returns to does not.)
                self.detail.as_ref().map(|m| (&m.kind, &m.id, self.visit)),
                // Each of the television's Settings categories starts at its top.
                self.tv.settings.cat,
            ))
            .auto_shrink([false, false])
            .show(&mut child, |ui| {
                ui.set_width(ui.available_width());
                tvnav::page_layer(&ctx, ui.layer_id());
                if turn != 0. && !self.covered() {
                    ui.scroll_with_delta(vec2(0., turn * body.height() * 0.85));
                }
                if !picture {
                    ui.add_space(top_room);
                }
                if let Some(m) = self.detail.clone() {
                    self.details(ui, &m)
                } else if let Some(place) = self.place.clone() {
                    self.place_view(ui, &place)
                } else {
                    match self.page {
                        Page::Home | Page::Picks => self.discovery(ui),
                        Page::Search => self.search_view(ui),
                        Page::Library => self.library_view(ui),
                        Page::Settings => self.settings(ui),
                    }
                }
                ui.add_space(52. + foot);
                // Whatever took focus without bringing itself into view is brought here.
                let moved = Id::unique(MOVED);
                if let Some(r) = ui
                    .data(|d| d.get_temp::<Id>(moved))
                    .and_then(|id| ctx.read_response(id))
                {
                    if r.layer_id == ui.layer_id() && !safe(&ctx).contains_rect(r.rect) {
                        ui.scroll_to_rect(r.rect, Some(Align::Center));
                    }
                }
            });
        ctx.data_mut(|d| d.insert_temp(offset_id, scroll.state.clamped_offset().y));
    }
    /// What is drawn over the page: the sources sheet, the trailer theatre, the shortcuts,
    /// an add-on link's dialog, the toast and the update notice.
    fn overlays(&mut self, ui: &mut Ui, ctx: &Context, screen: Rect, body: Rect, foot: f32) {
        let ctx = ctx.clone();
        if crate::is_tv() {
            self.tv_sources(&ctx);
            self.tv_choice(&ctx);
            self.tv_menu(&ctx);
            self.tv_confirm(&ctx);
            #[cfg(feature = "webos")]
            self.tv_leave(&ctx);
        } else {
            self.show_sources(&ctx);
        }
        // The trailer theatre says what it is doing on its own card.
        let theatre = self.theatre.as_ref().is_some_and(Theatre::overlay);
        self.theatre_cards(&ctx, screen);
        self.shortcuts_modal(&ctx, screen);
        self.in_full_card(&ctx, screen);
        self.addon_link_modal(&ctx, screen);
        let tv = crate::is_tv();
        let toast = if theatre || self.lights.is_some() {
            // The dark room says what a film on its way is doing. (What is to be said once it is
            // gone has its whole time then.)
            if let Some((at, text)) = &mut self.toast {
                if at.elapsed() < toast_lasts(text) {
                    *at = Instant::now();
                }
            }
            None
        } else if self.opening {
            Some(match (self.opening_next, tv) {
                (false, true) => tr!("Opening source…      Back to cancel"),
                (false, false) => tr!("Opening source…      Cancel"),
                (true, true) => tr!("Trying another source…      Back to cancel"),
                (true, false) => tr!("Trying another source…      Cancel"),
            })
        } else {
            self.toast
                .as_ref()
                .filter(|(at, text)| at.elapsed() < toast_lasts(text))
                .map(|(_, m)| m.as_str())
        };
        if let Some(msg) = toast {
            let mut p = ctx.layer_painter(LayerId::new(Order::Foreground, Id::unique("notice")));
            // It comes up into its place and goes as it came.
            let said = self.toast.as_ref().filter(|_| !self.opening);
            let seen = said.filter(|_| !still(&ctx)).map_or(1., |(at, text)| {
                let (gone, lasts) = (at.elapsed().as_secs_f32(), toast_lasts(text).as_secs_f32());
                let seen = (gone / 0.2).min((lasts - gone) / 0.25).clamp(0., 1.);
                if seen < 1. {
                    ctx.request_repaint();
                }
                ease_out(seen)
            });
            p.multiply_opacity(seen);
            // A television's stands at the lower right, at ten-foot size: on the left are the card
            // in the light and the next shelf's name.
            let u = tv_home::unit(&ctx);
            let (font, wrap) = if tv {
                (strong(26. * u), 1100. * u)
            } else {
                (strong(14.), screen.width() - 76.)
            };
            let galley = p.layout(msg.into(), font, WHITE, wrap);
            let (r, pad) = if tv {
                let pad = vec2(32. * u, 20. * u);
                let max = pos2(
                    screen.right() - tv_home::SAFE_X * u - pad.x,
                    screen.bottom() - 36. * u - pad.y,
                );
                (Rect::from_min_max(max - galley.size(), max), pad)
            } else {
                let r = Rect::from_center_size(
                    body.center_bottom() - vec2(0., 49. + foot),
                    galley.size(),
                );
                (r, vec2(22., 14.))
            };
            let r = r.translate(vec2(0., 10. * (1. - seen)));
            let bg = r.expand2(pad);
            let radius = (bg.height() / 2.).min(24.);
            shadow(&p, bg, radius, C::from_black_alpha(120), 28, 10);
            p.rect_filled(bg, radius, C::from_rgba_unmultiplied(18, 19, 23, 244));
            rim(&p, bg, radius, edge(), sheen(), 1.);
            p.galley(r.min, galley, WHITE);
            if self.opening {
                let cancel = hit(ui, bg, tr!("Cancel opening"), false);
                if activate(cancel) {
                    self.cancel_open();
                }
            } else if let Some((at, text)) = &self.toast {
                // (A quarter of a second before its end it begins to go.)
                let left = toast_lasts(text).saturating_sub(at.elapsed());
                let then = left.saturating_sub(Duration::from_millis(250));
                ctx.request_repaint_after(if then.is_zero() { left } else { then });
            }
        } else if !theatre
            && !self.shortcuts_open
            && self.sources.is_none()
            && self.addon_link.is_none()
        {
            self.update_notice(&ctx, body, foot);
        }
    }
}

/// How long a message stays: long enough to be read at ease.
fn toast_lasts(text: &str) -> Duration {
    let more = text.chars().count().saturating_sub(50) as u64;
    Duration::from_millis((4000 + 60 * more).min(9000))
}
impl App {
    /// A pointer is in hand: the remote's own arrow, or a mouse or a Magic Remote that has moved
    /// since the last key. What is under it is lit then, not where the keys left the remote.
    pub(super) fn tv_pointing(&self, ctx: &Context) -> bool {
        self.tv.pointer.on
            || hand(ctx) == Hand::Mouse && ctx.input(|i| i.pointer.latest_pos().is_some())
    }
    /// Whether the pointer that just went was over this control, as the last frame drew it: the
    /// remote goes on from there.
    pub(super) fn tv_dropped(&self, ctx: &Context, id: Id) -> bool {
        (self.tv.pointer.dropped_at)
            .is_some_and(|at| ctx.read_response(id).is_some_and(|r| r.rect.contains(at)))
    }
}
/// The dark over the page under something that stands above it, which is then out of reach: of a
/// press, and of the wheel too (the layer is as large as the screen).
pub(super) fn scrim(ui: &mut Ui, screen: Rect, name: &'static str) -> Response {
    ui.advance_cursor_after_rect(screen);
    ui.interact(screen, Id::unique(name), Sense::click())
}
/// Words that were cut short where they stand, opened in full; or a page's address, where there is
/// no browser to open it, for a phone's camera.
pub(in crate::app) struct InFull {
    pub title: String,
    pub words: String,
    pub code: Option<veylo_base::qr::Code>,
}
impl App {
    /// Opens a page in the browser, or shows its address where there is none.
    pub(super) fn open_page(&mut self, title: &str, url: &str) {
        if crate::browser_here() && crate::open_external(url) {
            return;
        }
        self.in_full = Some(InFull {
            title: title.to_owned(),
            words: tr!("Point your phone\u{2019}s camera at the code to open this page there.")
                .into(),
            code: veylo_base::qr::code(url),
        });
    }
    /// The card with those words; a press anywhere, or Back, closes it.
    fn in_full_card(&mut self, ctx: &Context, screen: Rect) {
        let Some(reading) = &self.in_full else {
            return;
        };
        let mut close = false;
        egui::Area::new(Id::unique("reading"))
            .order(Order::Foreground)
            .fixed_pos(screen.min)
            .constrain(false)
            .show(ctx, |ui| {
                ui.set_clip_rect(screen);
                let dark = scrim(ui, screen, "reading-scrim");
                let p = ui.painter().clone();
                p.rect_filled(screen, 0., C::from_black_alpha(170));
                let bars = system_insets(ctx);
                let w = (screen.width() - bars.left - bars.right - 32.).min(620.);
                let title = limited(&p, &reading.title, head(20.), WHITE, w - 48., 2);
                let mut job = egui::text::LayoutJob::simple(
                    reading.words.clone(),
                    FontId::proportional(16.),
                    SYNOPSIS,
                    w - 48.,
                );
                job.sections[0].format.line_height = Some(25.);
                let words = p.layout_job(job);
                let code = reading.code.as_ref().map(|qr| (qr, 220_f32.min(w - 48.)));
                let above = 24. + title.size().y + 14. + code.map_or(0., |(_, side)| side + 16.);
                let room = screen.height() - bars.top - bars.bottom - 48.;
                let h = (above + words.size().y + 26.).min(room);
                let card = Rect::from_center_size(screen.center(), vec2(w, h));
                shadow(&p, card, 26., C::from_black_alpha(140), 32, 12);
                p.rect_filled(card, 26., C::from_rgba_unmultiplied(18, 19, 24, 248));
                rim(&p, card, 26., edge(), sheen(), 1.);
                let under = card.top() + 24. + title.size().y + 14.;
                p.galley(card.min + vec2(24., 24.), title, WHITE);
                if let Some((qr, side)) = code {
                    let r = Rect::from_min_size(pos2(card.left() + 24., under), Vec2::splat(side));
                    account_view::qr_code(&p, r, qr);
                }
                let body = Rect::from_min_max(
                    pos2(card.left() + 24., card.top() + above),
                    pos2(card.right() - 12., card.bottom() - 12.),
                );
                // Keys turn the page where there is more than the card holds.
                let turn = ctx.input(|i| {
                    let line = |k| i.num_presses(k) as f32 * 75.;
                    let page = |k| i.num_presses(k) as f32 * body.height() * 0.85;
                    line(Key::ArrowUp) - line(Key::ArrowDown) + page(Key::PageUp)
                        - page(Key::PageDown)
                });
                let mut inside = ui.new_child(UiBuilder::new().max_rect(body));
                ScrollArea::vertical()
                    .id_salt("reading-words")
                    .auto_shrink([false, false])
                    .show(&mut inside, |ui| {
                        if turn != 0. {
                            ui.scroll_with_delta(vec2(0., turn));
                        }
                        let size = words.size();
                        let (r, resp) = ui.allocate_exact_size(size, Sense::click());
                        resp.widget_info(|| {
                            WidgetInfo::labeled(Role::Label, true, reading.words.as_str())
                        });
                        ui.painter().galley(r.min, words, SYNOPSIS);
                        close |= resp.clicked();
                    });
                close |= dark.clicked();
            });
        // A remote's OK puts it away as Back does.
        close |= ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Enter));
        if close {
            self.in_full = None;
        }
    }
}

/// What was pressed on the trailer theatre's cards.
#[derive(Clone, Copy, PartialEq)]
enum TheatreAct {
    Retry,
    Browser,
    Close,
}
impl App {
    /// The in-app trailer theatre over the page (Flutter's `TheatreScreen` before the picture):
    /// the clip's own frame, "Loading trailer…" while its stream is resolved, and an error card
    /// with Retry and Open in browser when it could not be. It draws only while a trailer is
    /// loading or has failed, so an idle page asks for no frames.
    fn theatre_cards(&mut self, ctx: &Context, screen: Rect) {
        let Some(t) = self.theatre.as_ref().filter(|t| t.overlay()) else {
            return;
        };
        let clip = t.clip().clone();
        let film = t.title.clone();
        let (index, count) = (t.index + 1, t.clips.len());
        let failed = match &t.phase {
            TheatrePhase::Failed(e) => Some(e.clone()),
            _ => None,
        };
        let lamp = self.accent;
        let keys = hand(ctx) == Hand::Keys;
        let still = still(ctx);
        let mut act = None;
        egui::Area::new(Id::unique("theatre"))
            .order(Order::Foreground)
            .fixed_pos(screen.min)
            .constrain(false)
            .show(ctx, |ui| {
                ui.set_clip_rect(screen);
                // The page beneath takes no pointer while the theatre is up.
                let _ = scrim(ui, screen, "theatre-scrim");
                let bars = system_insets(ctx);
                let room = Rect::from_min_max(
                    screen.min + vec2(bars.left + 16., bars.top + 16.),
                    screen.max - vec2(bars.right + 16., bars.bottom + 16.),
                );
                ui.painter()
                    .rect_filled(screen, 0., C::from_black_alpha(232));
                let w = room.width().min(640.);
                // The frame keeps 16:9 unless the window is too short for it and the text.
                let text_h = 176.;
                let pic_h = (w * 9. / 16.).min((room.height() - text_h).max(90.));
                let card = Rect::from_center_size(room.center(), vec2(w, pic_h + text_h));
                let pic = Rect::from_min_size(card.min, vec2(w, pic_h));
                let p = ui.painter().clone();
                shadow(&p, pic, 18., C::from_black_alpha(150), 28, 10);
                p.rect_filled(pic, 18., SEAT);
                if let Some((tex, _)) = self.art.get(ctx, &clip.thumbnail(), 480) {
                    picture(&p, pic, &tex, 18, 0.5);
                }
                let shade = veil(
                    ctx,
                    "theatre",
                    &[
                        (0., C::from_black_alpha(90)),
                        (1., C::from_black_alpha(190)),
                    ],
                );
                veiled(&p, pic, 18, &shade);
                p.rect_stroke(pic, 18., Stroke::new(1.0_f32, edge()), StrokeKind::Inside);
                let kind = if clip.kind.is_empty() {
                    tr!("Trailer")
                } else {
                    say(&clip.kind)
                };
                plate(&p, pic.min + vec2(12., 12.), false, kind, 11., 8., 20.);
                if count > 1 {
                    let n = tr!("{index} of {count}");
                    plate(
                        &p,
                        pic.right_top() + vec2(-12., 12.),
                        true,
                        &n,
                        11.,
                        8.,
                        20.,
                    );
                }
                let mid = Rect::from_center_size(pic.center(), Vec2::splat(52.));
                match &failed {
                    Some(_) => icons::paint(&p, mid.shrink(8.), &icons::ALERT, WHITE, false),
                    None if still => {
                        icons::paint(&p, mid.shrink(8.), &icons::CLAPPER, WHITE, false)
                    }
                    None => {
                        ui.put(mid, egui::Spinner::new().size(40.).color(WHITE));
                    }
                }
                let name = if clip.name.is_empty() {
                    kind
                } else {
                    clip.name.as_str()
                };
                let mut y = pic.bottom() + 16.;
                let g = one(&p, name, head(22.), WHITE, w);
                let h = g.size().y;
                p.galley(pos2(card.left(), y), g, WHITE);
                y += h + 2.;
                if !film.is_empty() {
                    let g = one(&p, &film, strong(14.), GREY, w);
                    let h = g.size().y;
                    p.galley(pos2(card.left(), y), g, GREY);
                    y += h;
                }
                y += 10.;
                let status = failed.as_deref().unwrap_or(tr!("Loading trailer…"));
                let colour = if failed.is_some() { SYNOPSIS } else { GREY };
                let g = limited(&p, status, strong(14.), colour, w, 2);
                let h = g.size().y;
                p.galley(pos2(card.left(), y), g, colour);
                y += h + 14.;
                let row = Rect::from_min_max(pos2(card.left(), y), pos2(card.right(), y + 48.));
                // Three buttons do not fit beside each other on a phone: the last two are icons.
                let tight = w < 480.;
                let mut ui = ui.new_child(
                    UiBuilder::new()
                        .max_rect(row)
                        .layout(Layout::left_to_right(Align::Center)),
                );
                ui.spacing_mut().item_spacing.x = 10.;
                let mut ours = vec![];
                let mut button = |ui: &mut Ui, icon, label: &'static str| {
                    let resp = if tight {
                        orb(ui, lamp, icon, label, Orb::default())
                    } else {
                        pill(ui, lamp, Pill::new(label).icon(icon))
                    };
                    ours.push(resp.id);
                    resp
                };
                if failed.is_some() {
                    if press(button(&mut ui, &icons::REFRESH, tr!("Retry"))) {
                        act = Some(TheatreAct::Retry);
                    }
                    if crate::browser_here() {
                        let open = button(&mut ui, &icons::GLOBE, tr!("Open in browser"));
                        if press(open.tip(tr!("Opens YouTube in your browser"))) {
                            act = Some(TheatreAct::Browser);
                        }
                    }
                    if press(button(&mut ui, &icons::CLOSE, tr!("Close"))) {
                        act = Some(TheatreAct::Close);
                    }
                } else if press(button(&mut ui, &icons::CLOSE, tr!("Cancel"))) {
                    act = Some(TheatreAct::Close);
                }
                // A remote or keyboard always has a button of the card in hand.
                if keys && !ctx.memory(|m| m.focused().is_some_and(|f| ours.contains(&f))) {
                    ctx.memory_mut(|m| m.request_focus(ours[0]));
                }
            });
        match act {
            Some(TheatreAct::Retry) => self.retry_trailer(),
            Some(TheatreAct::Browser) => self.trailer_in_browser(),
            Some(TheatreAct::Close) => self.close_theatre(),
            None => (),
        }
    }

    /// Context-aware keyboard shortcuts modal (`?` or top-bar Keyboard orb), matching Flutter.
    fn shortcuts_modal(&mut self, ctx: &Context, screen: Rect) {
        if !self.shortcuts_open {
            return;
        }
        let mut rows: Vec<(&[&str], &str)> = Vec::new();
        let heading_ctx = if self.opening {
            rows.push((&["Esc"], tr!("Cancel opening")));
            word!("Opening")
        } else if self.on(Page::Search) {
            rows.push((&["Enter"], tr!("Open best match or search")));
            rows.push((&["Esc"], tr!("Clear or close search")));
            word!("Search")
        } else if self.detail.is_some() {
            rows.push((&["P"], tr!("Play or resume")));
            rows.push((&["L"], tr!("Like")));
            rows.push((&["D"], tr!("Not for me")));
            rows.push((&["S"], tr!("Save")));
            rows.push((&["W"], tr!("Mark watched")));
            rows.push((&["O"], tr!("Choose source")));
            rows.push((&["Esc"], tr!("Back")));
            word!("Title")
        } else if self.place.is_some() {
            rows.push((&["Esc"], tr!("Back")));
            word!("Title")
        } else {
            if self.page == Page::Picks {
                rows.push((&["Left", "Right"], tr!("Keep the left or right card")));
                rows.push((&["S"], tr!("Skip: two other titles, nothing learned")));
                rows.push((&["N"], tr!("Neither: steer away from both")));
            }
            link(self.page)
        };
        if !self.opening {
            let (find, tabs): (&[&str], &[&str]) = if cfg!(target_os = "macos") {
                (&["\u{2318}", "K"], &["\u{2318}", "1–4"])
            } else {
                (&["Ctrl", "K"], &["Ctrl", "1–4"])
            };
            rows.push((find, tr!("Search")));
            rows.push((tabs, tr!("Home / Picks / Library / Settings")));
            if !self.on(Page::Search) {
                rows.push((&["/"], tr!("Search")));
            }
        }
        rows.push((&["?"], tr!("Show or hide shortcuts")));
        let heading_ctx = say(heading_ctx);

        let lamp = self.accent;
        let mut close = false;
        egui::Area::new(Id::unique("shortcuts-modal"))
            .order(Order::Foreground)
            .fixed_pos(screen.min)
            .constrain(false)
            .show(ctx, |ui| {
                ui.set_clip_rect(screen);
                let scrim = scrim(ui, screen, "shortcuts-scrim");
                ui.painter()
                    .rect_filled(screen, 0., C::from_black_alpha(158));
                let w = (screen.width() - 48.).min(580.);
                // All of them, where the window has the room.
                let h = (screen.height() - 48.).min(64. + 8. + rows.len() as f32 * 42. + 14.);
                let card = Rect::from_center_size(screen.center(), vec2(w, h));
                if scrim.clicked()
                    && ui.input(|i| i.pointer.interact_pos().is_some_and(|p| !card.contains(p)))
                {
                    close = true;
                }
                let _ = ui.interact(card, Id::unique("shortcuts-card-hit"), Sense::click());
                let p = ui.painter();
                shadow(p, card, 28., C::from_black_alpha(140), 32, 12);
                p.rect_filled(card, 28., C::from_rgba_unmultiplied(18, 19, 24, 246));
                rim(p, card, 28., edge(), sheen(), 1.);

                let header = Rect::from_min_size(card.min, vec2(w, 64.));
                let badge_c = pos2(header.left() + 37., header.center().y);
                p.circle_filled(badge_c, 17., white(0.08));
                icons::paint(
                    p,
                    Rect::from_center_size(badge_c, Vec2::splat(18.)),
                    &icons::KEYBOARD,
                    WHITE,
                    false,
                );
                p.text(
                    pos2(badge_c.x + 29., header.center().y),
                    Align2::LEFT_CENTER,
                    tr!("{heading_ctx} shortcuts"),
                    head(18.),
                    WHITE,
                );
                let close_r = Rect::from_center_size(
                    pos2(header.right() - 36., header.center().y),
                    Vec2::splat(40.),
                );
                if activate(orb_at(
                    ui,
                    close_r,
                    Id::unique("shortcuts-close"),
                    &icons::CLOSE,
                    tr!("Close shortcuts"),
                    false,
                )) {
                    close = true;
                }
                p.hline(
                    card.x_range(),
                    header.bottom(),
                    Stroke::new(1.0_f32, divider()),
                );

                let body = Rect::from_min_max(
                    pos2(card.left() + 22., header.bottom() + 8.),
                    pos2(card.right() - 22., card.bottom() - 14.),
                );
                let mut child = ui.new_child(UiBuilder::new().max_rect(body));
                ScrollArea::vertical()
                    .id_salt("shortcuts-rows")
                    .auto_shrink([false, false])
                    .show(&mut child, |ui| {
                        ui.spacing_mut().item_spacing.y = 2.;
                        for (keys, what) in &rows {
                            ui.allocate_ui_with_layout(
                                vec2(ui.available_width(), 40.),
                                Layout::left_to_right(Align::Center),
                                |ui| {
                                    ui.allocate_ui_with_layout(
                                        vec2(128., 40.),
                                        Layout::left_to_right(Align::Center),
                                        |ui| {
                                            ui.spacing_mut().item_spacing.x = 5.;
                                            for k in *keys {
                                                paint_keycap(ui, k);
                                            }
                                        },
                                    );
                                    ui.add(
                                        Label::new(RichText::new(*what).size(14.5).color(SYNOPSIS))
                                            .wrap(),
                                    );
                                },
                            );
                        }
                    });
                let _ = lamp;
            });
        if close {
            self.shortcuts_open = false;
        }
    }

    /// Bottom-centred glass app update pill (Flutter's `UpdateNotice`): the offer, the download's
    /// progress, Android's permission step and a failure with Try again; Later puts it away for
    /// this session (Settings keeps an Update row).
    fn update_notice(&mut self, ctx: &Context, body: Rect, foot: f32) {
        use crate::updater::Step;
        let Some(release) = self
            .update
            .clone()
            .filter(|_| self.update_step != Step::Later)
        else {
            return;
        };
        let working = self.update_step == Step::Working;
        if self.update_ready.is_some() && (self.player.is_some() || self.opening) {
            // Not over the film it waits for.
            return;
        }
        let progress = crate::updater::progress();
        let (line, action) =
            crate::updater::pill_copy(&self.update_step, &release.version, progress);
        let warn = matches!(self.update_step, Step::Failed(_));
        if working {
            // The download moves the line and the bar on its own.
            ctx.request_repaint_after(Duration::from_millis(250));
        }
        if crate::is_tv() {
            // The pages move the remote themselves and never onto this pill: Settings offers
            // the update there (see `tell_update`).
            return;
        }
        let lamp = self.accent;
        let mut update = false;
        let mut later = false;
        egui::Area::new(Id::unique("update-notice"))
            .order(Order::Foreground)
            .fixed_pos(body.min)
            .constrain(false)
            .show(ctx, |ui| {
                ui.set_clip_rect(body);
                let p = ui.painter();
                let font = strong(14.5);
                let btn_w = pill_width(ui, action, false, Size::Small);
                // Icon, text, button and Later; a phone's width wraps the text onto two lines.
                let chrome_w =
                    18. + 19. + 10. + 12. + btn_w + if working { 10. } else { 6. + 36. + 10. };
                let max_w = (body.width() - 24.).max(200.);
                let text_room = (max_w - chrome_w).max(90.);
                let galley = p.layout(line.clone(), font.clone(), WHITE, text_room);
                let text_w = galley.size().x.min(text_room);
                let rows = galley.rows.len().max(1) as f32;
                let card_w = (chrome_w + text_w).min(max_w);
                let card_h = if rows > 1. { 28. + rows * 19. } else { 50. };
                let center = pos2(body.center().x, body.bottom() - foot - 16. - card_h * 0.5);
                let card = Rect::from_center_size(center, vec2(card_w, card_h));
                let radius = 25.;
                let _ = ui.interact(card, Id::unique("update-notice-hit"), Sense::click());
                shadow(p, card, radius, C::from_black_alpha(120), 28, 10);
                p.rect_filled(card, radius, C::from_rgba_unmultiplied(18, 19, 24, 244));
                rim(p, card, radius, edge(), sheen(), 1.);
                if working {
                    // A thin bar along the bottom edge: how much of the file is here.
                    if let (got, Some(total)) = progress {
                        let f = (got as f32 / total.max(1) as f32).clamp(0., 1.);
                        let track = Rect::from_min_max(
                            pos2(card.left() + radius, card.bottom() - 5.),
                            pos2(card.right() - radius, card.bottom() - 3.),
                        );
                        p.rect_filled(track, 1., white(0.10));
                        let mut done = track;
                        done.set_width(track.width() * f);
                        p.rect_filled(done, 1., lamp);
                    }
                }

                let mut row = ui.new_child(
                    UiBuilder::new()
                        .max_rect(card.shrink2(vec2(14., 4.)))
                        .layout(Layout::left_to_right(Align::Center)),
                );
                row.spacing_mut().item_spacing.x = 10.;
                let (ir, _) = row.allocate_exact_size(Vec2::splat(18.), Sense::hover());
                let (icon, ink) = if warn {
                    (&icons::ALERT, AMBER)
                } else {
                    (&icons::REFRESH, lamp)
                };
                icons::paint(row.painter(), ir, icon, ink, false);
                // Left-aligned in its own column (add_sized would justify a wrapped line).
                row.allocate_ui_with_layout(
                    vec2(text_w, card_h - 8.),
                    Layout::left_to_right(Align::Center),
                    |ui| {
                        ui.set_width(text_w);
                        ui.add(Label::new(RichText::new(&line).font(font).color(WHITE)).wrap());
                    },
                );
                let upd = Pill::new(action).size(Size::Small).look(Look::Accent);
                let resp = row.add_enabled_ui(!working, |ui| pill(ui, lamp, upd)).inner;
                if activate(resp) {
                    update = true;
                }
                if !working {
                    let close_orb = Orb {
                        size: 34.,
                        bare: true,
                        ..Default::default()
                    };
                    if activate(orb(&mut row, lamp, &icons::CLOSE, tr!("Later"), close_orb)) {
                        later = true;
                    }
                }
            });
        if update {
            self.start_update();
        } else if later {
            self.update_step = Step::Later;
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;

    fn key(wash: Option<([[u8; 3]; 24], f32)>) -> Room {
        Room {
            screen: Rect::from_min_size(Pos2::ZERO, vec2(1600., 900.)),
            lamp: C::from_rgb(200, 150, 90),
            wash,
        }
    }

    #[test]
    fn the_room_is_one_opaque_mesh() {
        let mesh = room(&key(None));
        let (cols, rows) = ROOM_GRID;
        assert_eq!(mesh.vertices.len(), (cols + 1) * (rows + 1));
        assert_eq!(mesh.indices.len(), cols * rows * 6);
        assert!(mesh.vertices.iter().all(|v| v.color.a() == 255));
        // The glow sits up and to the left; the far corner returns to black.
        let lit = mesh
            .vertices
            .iter()
            .map(|v| v.color.r() as u32)
            .max()
            .unwrap();
        let corner = mesh.vertices.last().unwrap().color;
        assert!(lit > 20, "{lit}");
        assert_eq!((corner.r(), corner.g(), corner.b()), (0, 0, 0));
    }

    #[test]
    fn the_wash_shows_its_cells_and_fades_with_shown() {
        let mut cells = [[240u8, 0, 0]; 24];
        cells[1] = [0, 0, 0];
        // At a cell's centre the wash is that cell's colour, and between two it blends.
        let w = wash_at(&cells, 1. / 12., 1. / 8.);
        assert!((w[0] - 240.).abs() < 0.01 && w[1] == 0., "{w:?}");
        assert_eq!(wash_at(&cells, 3. / 12., 1. / 8.)[0], 0.);
        assert!((wash_at(&cells, 2. / 12., 1. / 8.)[0] - 120.).abs() < 0.01);
        // And it holds out to the edge.
        assert_eq!(wash_at(&cells, 0., 0.), [240., 0., 0.]);
        let red = |m: &egui::Mesh| m.vertices.iter().map(|v| v.color.r() as u32).sum::<u32>();
        let none = red(&room(&key(None)));
        let half = red(&room(&key(Some((cells, 0.5)))));
        let full = red(&room(&key(Some((cells, 1.)))));
        assert!(none < half && half < full, "{none} {half} {full}");
    }

    #[test]
    fn last_played_line_matches_flutter_copy() {
        let mut movie = Media::from_json(
            &veylo_base::json!({"id": "tt0113277", "type": "movie", "name": "Heat"}),
            "test",
        )
        .unwrap();
        movie.position_ms = 60 * 60_000;
        movie.duration_ms = 120 * 60_000;
        let last_played_line = |m: &Media| super::last_played_line(m, None);
        assert_eq!(last_played_line(&movie), "1 h 0 min left");
        // In the last seconds without counting as watched: never "0 min left".
        movie.position_ms = movie.duration_ms - 10_000;
        assert!(!last_played_line(&movie).contains("0 min"));
        assert_eq!(
            super::super::discovery::continue_subtitle(&movie),
            "Continue"
        );
        movie.watched = true;
        assert_eq!(last_played_line(&movie), "Watch again");

        let mut series = Media::from_json(
            &veylo_base::json!({"id": "tt0903747", "type": "series", "name": "Breaking Bad"}),
            "test",
        )
        .unwrap();
        series.last_video_id = Some("tt0903747:2:5".into());
        series.position_ms = 20 * 60_000;
        series.duration_ms = 43 * 60_000;
        assert_eq!(last_played_line(&series), "S2 E5, 23 min left");
        series.video_watched = true;
        assert_eq!(last_played_line(&series), "All watched");
        let next = super::last_played_line(&series, Some("S2 E6"));
        assert_eq!(next, "S2 E6 · Next episode");
    }
}
