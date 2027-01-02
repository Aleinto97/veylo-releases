//! The controls of the Veylo look, shared by every screen (and ready for the player):
//! true black, pearl type, glass pills and round orbs with a thin rim, and one "lamp"
//! colour lent by the film's artwork for the primary action. Sizes are the Flutter
//! client's logical pixels. Also here: how a control takes keyboard and remote focus,
//! and the few motion helpers, each of which settles and stops asking for frames.
use crate::{
    icons::{self, Icon},
    lang::say,
};
use egui::{Color32 as C, *};
use std::{sync::Arc, time::Duration};

/// True screen black: the canvas and the room around the picture.
pub(crate) const BLACK: C = C::from_rgb(0, 0, 0);
/// Pearl: primary type.
pub(crate) const WHITE: C = C::from_rgb(0xF2, 0xEF, 0xEA);
/// Cool silver: secondary type.
pub(crate) const GREY: C = C::from_rgb(0xA4, 0xA4, 0xAC);
/// The lamp when no film lends one.
pub(crate) const MIST: C = crate::light::LAMP;
/// Inter SemiBold: labels, buttons, emphasised copy.
pub(crate) fn strong(size: f32) -> FontId {
    FontId::new(size, FontFamily::Name("Strong".into()))
}
/// Graphite: raised surfaces at rest.
pub(crate) const SEAT: C = C::from_rgb(0x14, 0x15, 0x18);
/// Ratings only.
pub(crate) const AMBER: C = C::from_rgb(0xE8, 0xB2, 0x3A);
pub(crate) const SYNOPSIS: C = C::from_rgb(0xD2, 0xD0, 0xCC);
/// Glass without a blur behind it (the fill the Flutter client uses where it cannot blur).
const GLASS: (u8, u8, u8, f32) = (24, 25, 30, 0.76);
const GLASS_HOT: (u8, u8, u8, f32) = (40, 41, 46, 0.84);
/// Cards and rows: a quieter, more solid surface.
const SURFACE: (u8, u8, u8, f32) = (24, 25, 30, 0.72);

pub(crate) fn white(alpha: f32) -> C {
    let v = (255. * alpha).round() as u8;
    C::from_rgba_premultiplied(v, v, v, v)
}
pub(crate) fn edge() -> C {
    white(0.13)
}
pub(crate) fn sheen() -> C {
    white(0.22)
}
pub(crate) fn divider() -> C {
    white(0.08)
}
fn rgba((r, g, b, a): (u8, u8, u8, f32)) -> C {
    C::from_rgba_unmultiplied(r, g, b, (a * 255.).round() as u8)
}
/// CSS `color-mix(in srgb, lamp f, base)` on straight alpha, as the Flutter theme does it.
pub(crate) fn mix(lamp: C, base: (u8, u8, u8, f32), f: f32) -> C {
    let a = f + base.3 * (1. - f);
    if a <= 0.0001 {
        return C::TRANSPARENT;
    }
    let ch = |l: u8, b: u8| {
        ((l as f32 * f + b as f32 * base.3 * (1. - f)) / a)
            .round()
            .clamp(0., 255.) as u8
    };
    C::from_rgba_unmultiplied(
        ch(lamp.r(), base.0),
        ch(lamp.g(), base.1),
        ch(lamp.b(), base.2),
        (a * 255.).round() as u8,
    )
}
/// The glass fill of a control at rest (`hot` 0) or under the hand (`hot` 1).
pub(crate) fn glass(lamp: C, hot: f32) -> C {
    mix(lamp, GLASS, 0.08).lerp_to_gamma(mix(lamp, GLASS_HOT, 0.14), hot)
}
pub(crate) fn surface() -> C {
    rgba(SURFACE)
}
/// Black on a light lamp, pearl on a dark one.
pub(crate) fn on_lamp(lamp: C) -> C {
    let lin = |v: u8| {
        let x = v as f32 / 255.;
        if x <= 0.03928 {
            x / 12.92
        } else {
            ((x + 0.055) / 1.055).powf(2.4)
        }
    };
    if 0.2126 * lin(lamp.r()) + 0.7152 * lin(lamp.g()) + 0.0722 * lin(lamp.b()) > 0.16 {
        C::BLACK
    } else {
        WHITE
    }
}

/// Outfit ExtraBold: the wordmark and page titles.
pub(crate) fn display(size: f32) -> FontId {
    FontId::new(size, FontFamily::Name("Display".into()))
}
/// Outfit Bold: section and group names.
pub(crate) fn head(size: f32) -> FontId {
    FontId::new(size, FontFamily::Name("Head".into()))
}
/// A heading with the display face's tight tracking (-0.02 em).
pub(crate) fn heading(text: &str, font: FontId, colour: C) -> egui::text::LayoutJob {
    let mut job = egui::text::LayoutJob::default();
    let mut f = egui::TextFormat::simple(font.clone(), colour);
    f.extra_letter_spacing = -0.02 * font.size;
    job.append(text, 0., f);
    job
}

/// The thin inner edge every glass control has, with a brighter catch of light along the top.
pub(crate) fn rim(p: &Painter, r: Rect, radius: f32, edge: C, sheen: C, width: f32) {
    p.rect_stroke(r, radius, Stroke::new(width, edge), StrokeKind::Inside);
    if sheen != C::TRANSPARENT {
        let top = Rect::from_min_max(
            r.min,
            pos2(
                r.right(),
                r.top() + (radius + 2.).clamp(2., r.height() * 0.45),
            ),
        );
        p.with_clip_rect(top.intersect(p.clip_rect())).rect_stroke(
            r.shrink(0.75),
            radius,
            Stroke::new(1.0_f32, sheen.gamma_multiply(0.6)),
            StrokeKind::Inside,
        );
    }
}
/// A soft shadow dropped under a control.
pub(crate) fn shadow(p: &Painter, r: Rect, radius: f32, colour: C, blur: u8, drop: i8) {
    let s = egui::epaint::Shadow {
        offset: [0, drop],
        blur,
        spread: 0,
        color: colour,
    };
    p.add(s.as_shape(r, radius));
}
/// A round light: `colour` in its middle, nothing left of it `reach` from there.
pub(crate) fn halo(p: &Painter, middle: Pos2, reach: Vec2, colour: C) {
    const RINGS: u32 = 7;
    const SPOKES: u32 = 36;
    let mut mesh = egui::Mesh::default();
    mesh.colored_vertex(middle, colour);
    for ring in 1..=RINGS {
        let far = ring as f32 / RINGS as f32;
        let ink = colour.gamma_multiply((1. - far * far).powi(2));
        for spoke in 0..SPOKES {
            let (y, x) = (spoke as f32 / SPOKES as f32 * std::f32::consts::TAU).sin_cos();
            mesh.colored_vertex(middle + vec2(x, y) * reach * far, ink);
            let (a, b) = (spoke, (spoke + 1) % SPOKES);
            let outer = 1 + (ring - 1) * SPOKES;
            if ring == 1 {
                mesh.add_triangle(0, outer + a, outer + b);
            } else {
                let inner = outer - SPOKES;
                mesh.add_triangle(inner + a, outer + a, outer + b);
                mesh.add_triangle(inner + a, outer + b, inner + b);
            }
        }
    }
    p.add(mesh);
}
/// Keyboard and remote focus: a pearl ring standing just off the control.
pub(crate) fn ring(p: &Painter, r: Rect, radius: f32) {
    let w: f32 = if crate::is_tv() { 3. } else { 2. };
    let out = r.expand(3.);
    p.rect_stroke(
        out,
        radius + 3.,
        Stroke::new(w + 2., C::from_black_alpha(150)),
        StrokeKind::Outside,
    );
    p.rect_stroke(out, radius + 3., Stroke::new(w, WHITE), StrokeKind::Outside);
}

#[derive(Clone, Copy, PartialEq)]
pub(crate) enum Look {
    /// Translucent graphite with a rim: every secondary action.
    Glass,
    /// Filled with the lamp: the one primary action on a screen.
    Accent,
    /// Filled pearl with black type: the chosen filter or tab.
    Solid,
    Danger,
}
#[derive(Clone, Copy, PartialEq)]
pub(crate) enum Size {
    Small,
    Normal,
    Big,
}
#[derive(Clone, Copy)]
pub(crate) struct Pill<'a> {
    pub label: &'a str,
    pub icon: Option<&'static Icon>,
    pub look: Look,
    pub size: Size,
    /// A glass pill that is "on" keeps a pearl edge.
    pub on: bool,
    /// The pill is at least this wide; the content stays centred.
    pub min_width: f32,
}
impl<'a> Pill<'a> {
    pub fn new(label: &'a str) -> Self {
        Self {
            label,
            icon: None,
            look: Look::Glass,
            size: Size::Normal,
            on: false,
            min_width: 0.,
        }
    }
    pub fn min_width(mut self, w: f32) -> Self {
        self.min_width = w;
        self
    }
    pub fn icon(mut self, icon: &'static Icon) -> Self {
        self.icon = Some(icon);
        self
    }
    pub fn look(mut self, look: Look) -> Self {
        self.look = look;
        self
    }
    pub fn size(mut self, size: Size) -> Self {
        self.size = size;
        self
    }
    pub fn on(mut self, on: bool) -> Self {
        self.on = on;
        self
    }
    /// The width `pill` gives this pill.
    pub(crate) fn width(&self, ui: &Ui) -> f32 {
        let (_, left, right, type_size, icon_size) = self.metrics();
        let text = (!self.label.is_empty()).then(|| {
            ui.fonts_mut(|f| {
                f.layout_no_wrap(self.label.to_owned(), strong(type_size), WHITE)
                    .size()
                    .x
            })
        });
        let gap = if self.icon.is_some() && text.is_some() {
            8.
        } else {
            0.
        };
        let inner = self.icon.map_or(0., |_| icon_size) + gap + text.unwrap_or(0.);
        (left + inner + right).max(self.min_width)
    }
    /// height, left pad, right pad, type size, icon size
    fn metrics(&self) -> (f32, f32, f32, f32, f32) {
        match self.size {
            Size::Small => (38., 14., 14., 13.5, 16.),
            Size::Normal => (48., 20., 20., 16., 18.),
            Size::Big => (56., 24., 30., 18., 22.),
        }
    }
}
/// How far a control has warmed under hover or focus, and the scale it is drawn at:
/// the touch every shared pill and orb answers with. Under still motion it does not scale.
pub(crate) fn touch(ui: &Ui, resp: &Response) -> (f32, f32) {
    let hot = ui.ctx().animate_bool_with_time(
        resp.id.with("hot"),
        resp.hovered() || resp.has_focus(),
        ui.style().animation_time,
    );
    let scale = if !ui.is_enabled() || still(ui.ctx()) {
        1.
    } else if resp.is_pointer_button_down_on() {
        0.96
    } else {
        1. + 0.02 * hot
    };
    (hot, scale)
}
/// A pill. Returns its response un-clicked: pass it to `activate` (page) or `press` (chrome).
/// In a wrapping row, starts the next line when `w` points no longer fit on this one.
/// A control drawn in a scope of its own (`add_enabled_ui`) cannot wrap by itself: it
/// would run past the edge and widen everything under it.
pub(crate) fn make_room(ui: &mut Ui, w: f32) {
    if ui.layout().main_wrap()
        && ui.available_size_before_wrap().x < w
        && ui.cursor().min.x > ui.max_rect().left() + 1.
    {
        ui.end_row();
    }
}
/// A pill that can be greyed out, in a row that may wrap: true when it is activated.
pub(crate) fn pill_if(ui: &mut Ui, enabled: bool, lamp: C, it: Pill) -> bool {
    make_room(ui, it.width(ui));
    ui.add_enabled_ui(enabled, |ui| activate(pill(ui, lamp, it)))
        .inner
}
pub(crate) fn pill(ui: &mut Ui, lamp: C, it: Pill) -> Response {
    let (h, left, right, type_size, icon_size) = it.metrics();
    let ink = match it.look {
        Look::Accent => on_lamp(lamp),
        Look::Solid => C::BLACK,
        Look::Danger => C::from_rgb(0xFF, 0xB4, 0xAB),
        Look::Glass => WHITE,
    };
    let text = (!it.label.is_empty()).then(|| {
        ui.painter()
            .layout_no_wrap(it.label.to_owned(), strong(type_size), ink)
    });
    let gap = if it.icon.is_some() && text.is_some() {
        8.
    } else {
        0.
    };
    let inner = it.icon.map_or(0., |_| icon_size) + gap + text.as_ref().map_or(0., |t| t.size().x);
    let (r, resp) = ui.allocate_exact_size(
        vec2((left + inner + right).max(it.min_width), h),
        Sense::click(),
    );
    resp.widget_info(|| WidgetInfo::selected(Role::Button, ui.is_enabled(), it.on, it.label));
    if !ui.is_rect_visible(r.expand(40.)) {
        return resp;
    }
    let enabled = ui.is_enabled();
    let (hot, scale) = if enabled { touch(ui, &resp) } else { (0., 1.) };
    let r = Rect::from_center_size(r.center(), r.size() * scale);
    let radius = r.height() / 2.;
    let p = ui.painter();
    let ink = if !enabled {
        // Quiet glass shell with a visible edge and ~45% white type: clearly readable yet
        // unmistakably inactive, with no shadow, sheen, hover or press reaction.
        p.rect_filled(r, radius, white(0.055));
        p.rect_stroke(
            r,
            radius,
            Stroke::new(1.0_f32, white(0.16)),
            StrokeKind::Inside,
        );
        match it.look {
            Look::Danger => C::from_rgb(0xFF, 0xB4, 0xAB).gamma_multiply(0.45),
            _ => WHITE.gamma_multiply(0.45),
        }
    } else {
        match it.look {
            Look::Accent => {
                shadow(p, r, radius, lamp.gamma_multiply(0.30 + 0.14 * hot), 26, 10);
                p.rect_filled(r, radius, lamp);
                rim(p, r, radius, C::TRANSPARENT, white(0.45), 1.);
            }
            Look::Solid => {
                p.rect_filled(r, radius, WHITE);
            }
            Look::Glass | Look::Danger => {
                shadow(p, r, radius, C::from_black_alpha(61), 20, 8);
                let fill = if it.look == Look::Danger {
                    glass(lamp, 0.).lerp_to_gamma(C::from_rgba_unmultiplied(210, 58, 58, 56), hot)
                } else {
                    glass(lamp, hot)
                };
                p.rect_filled(r, radius, fill);
                let (line, width) = if it.on {
                    (WHITE, 1.5)
                } else {
                    (edge().lerp_to_gamma(sheen(), hot), 1.)
                };
                rim(p, r, radius, line, sheen(), width);
            }
        }
        ink
    };
    let mut x = r.center().x - inner / 2. + (left - right) / 2.;
    if let Some(icon) = it.icon {
        let square = Rect::from_center_size(
            pos2(x + icon_size / 2., r.center().y),
            Vec2::splat(icon_size),
        );
        icons::paint(
            p,
            square,
            icon,
            ink,
            enabled && (matches!(it.look, Look::Accent | Look::Solid) || it.on),
        );
        x += icon_size + gap;
    }
    if let Some(text) = text {
        p.galley_with_override_text_color(pos2(x, r.center().y - text.size().y / 2.), text, ink);
    }
    if resp.has_focus() {
        ring(p, r, radius);
    }
    resp
}

#[derive(Clone, Copy)]
pub(crate) struct Orb {
    pub size: f32,
    pub look: Look,
    /// Bare orbs have no glass until touched (used on top of other glass).
    pub bare: bool,
    /// How it says that it was just turned on.
    pub answer: Option<(crate::reward::Reward, f32)>,
}
impl Default for Orb {
    fn default() -> Self {
        Self {
            size: 48.,
            look: Look::Glass,
            bare: false,
            answer: None,
        }
    }
}
/// A round icon button. `name` is spoken and shown as its hint.
pub(crate) fn orb(ui: &mut Ui, lamp: C, icon: &'static Icon, name: &str, it: Orb) -> Response {
    let (r, resp) = ui.allocate_exact_size(Vec2::splat(it.size.max(44.)), Sense::click());
    resp.widget_info(|| {
        WidgetInfo::selected(Role::Button, ui.is_enabled(), it.look == Look::Solid, name)
    });
    if !ui.is_rect_visible(r.expand(30.)) {
        return resp;
    }
    let (hot, scale) = touch(ui, &resp);
    let r = Rect::from_center_size(r.center(), Vec2::splat(it.size * scale));
    let radius = r.height() / 2.;
    let dim = if ui.is_enabled() { 1. } else { 0.4 };
    let p = ui.painter();
    let ink = match it.look {
        Look::Accent => {
            shadow(p, r, radius, lamp.gamma_multiply(0.30 + 0.14 * hot), 26, 10);
            p.rect_filled(r, radius, lamp.gamma_multiply(dim));
            on_lamp(lamp)
        }
        Look::Solid => {
            p.rect_filled(r, radius, WHITE.gamma_multiply(dim));
            C::BLACK
        }
        _ if it.bare => {
            p.rect_filled(r, radius, white(0.12 * hot));
            WHITE
        }
        _ => {
            p.rect_filled(r, radius, glass(lamp, hot).gamma_multiply(dim));
            p.rect_stroke(
                r,
                radius,
                Stroke::new(1.0_f32, edge().lerp_to_gamma(sheen(), hot)),
                StrokeKind::Inside,
            );
            WHITE
        }
    };
    let icon_size = if it.size >= 56. {
        24.
    } else if it.size <= 40. {
        18.
    } else {
        22.
    };
    let at = Rect::from_center_size(r.center(), Vec2::splat(icon_size));
    let solid = matches!(it.look, Look::Accent | Look::Solid);
    let ink = ink.gamma_multiply(dim);
    match it.answer {
        Some(answer) => {
            // Its sparks fly past the button, over what is around it.
            let p = p.with_clip_rect(ui.ctx().content_rect());
            crate::reward::paint(&p, at, radius, icon, ink, solid, answer, lamp);
        }
        None => icons::paint(p, at, icon, ink, solid),
    }
    if resp.has_focus() {
        ring(p, r, radius);
    }
    orb_tip(ui, &resp, r, name);
    resp
}

/// A fact about the film in a small capsule: an icon and a few words.
pub(crate) fn chip(ui: &mut Ui, icon: Option<&'static Icon>, text: &str) -> Response {
    let galley = ui
        .painter()
        .layout_no_wrap(text.to_owned(), strong(14.), WHITE);
    let mark = if icon.is_some() { 16. + 6. } else { 0. };
    let (r, resp) = ui.allocate_exact_size(
        vec2(12. + mark + galley.size().x + 12., 34.),
        Sense::hover(),
    );
    resp.widget_info(|| WidgetInfo::labeled(Role::Label, true, text));
    if ui.is_rect_visible(r) {
        let p = ui.painter();
        p.rect_filled(r, 17., white(0.08));
        rim(p, r, 17., edge(), white(0.14), 1.);
        let mut x = r.left() + 12.;
        if let Some(icon) = icon {
            icons::paint(
                p,
                Rect::from_center_size(pos2(x + 8., r.center().y), Vec2::splat(16.)),
                icon,
                GREY,
                false,
            );
            x += mark;
        }
        p.galley_with_override_text_color(
            pos2(x, r.center().y - galley.size().y / 2.),
            galley,
            WHITE,
        );
    }
    resp
}
/// One of the bundled critics' marks, decoded once.
fn critic(ctx: &Context, name: &'static str) -> Option<egui::TextureHandle> {
    let id = Id::unique(("critic", name));
    if let Some(tex) = ctx.data(|d| d.get_temp::<egui::TextureHandle>(id)) {
        return Some(tex);
    }
    let bytes: &[u8] = match name {
        "imdb" => include_bytes!("../assets/ratings/imdb.png"),
        "fresh" => include_bytes!("../assets/ratings/rotten-tomatoes-fresh.png"),
        "rotten" => include_bytes!("../assets/ratings/rotten-tomatoes-rotten.png"),
        _ => include_bytes!("../assets/ratings/metacritic.png"),
    };
    let picture = crate::art::shown(veylo_player::pictures::read(bytes, |size, _| size)?);
    let tex = ctx.load_texture(name, picture, egui::TextureOptions::LINEAR);
    ctx.data_mut(|d| d.insert_temp(id, tex.clone()));
    Some(tex)
}
/// The critics, side by side in one capsule: each mark with its score.
pub(crate) fn scores_pill(ui: &mut Ui, imdb: Option<&str>, tomato: Option<u8>, meta: Option<u8>) {
    let mut parts: Vec<(&'static str, String, String)> = vec![];
    if let Some(v) = imdb.map(str::trim).filter(|v| v.parse::<f32>().is_ok()) {
        parts.push(("imdb", v.to_owned(), tr!("IMDb {v} out of 10")));
    }
    if let Some(v) = tomato {
        parts.push((
            if v >= 60 { "fresh" } else { "rotten" },
            format!("{v}%"),
            tr!("Tomatometer {v} percent"),
        ));
    }
    if let Some(v) = meta {
        parts.push(("metacritic", v.to_string(), tr!("Metascore {v} out of 100")));
    }
    if parts.is_empty() {
        return;
    }
    let drawn: Vec<_> = parts
        .iter()
        .map(|(name, value, _)| {
            (
                critic(ui.ctx(), name),
                ui.painter()
                    .layout_no_wrap(value.clone(), strong(14.), WHITE),
            )
        })
        .collect();
    let width = |(tex, text): &(Option<egui::TextureHandle>, Arc<Galley>)| {
        tex.as_ref().map_or(0., |t| 15. * t.aspect_ratio() + 6.) + text.size().x
    };
    let total = 26. + drawn.iter().map(width).sum::<f32>() + 23. * (drawn.len() - 1) as f32;
    let (r, resp) = ui.allocate_exact_size(vec2(total, 34.), Sense::hover());
    resp.widget_info(|| {
        let said = parts
            .iter()
            .map(|p| p.2.as_str())
            .collect::<Vec<_>>()
            .join(", ");
        WidgetInfo::labeled(Role::Label, true, said)
    });
    if !ui.is_rect_visible(r) {
        return;
    }
    let p = ui.painter();
    p.rect_filled(r, 17., white(0.08));
    rim(p, r, 17., edge(), white(0.14), 1.);
    let mut x = r.left() + 13.;
    for (i, (tex, text)) in drawn.into_iter().enumerate() {
        if i > 0 {
            p.rect_filled(
                Rect::from_center_size(pos2(x + 11.5, r.center().y), vec2(1., 14.)),
                0,
                white(0.16),
            );
            x += 23.;
        }
        if let Some(tex) = tex {
            let size = vec2(15. * tex.aspect_ratio(), 15.);
            p.image(
                tex.id(),
                Rect::from_min_size(pos2(x, r.center().y - 7.5), size),
                Rect::from_min_max(Pos2::ZERO, pos2(1., 1.)),
                C::WHITE,
            );
            x += size.x + 6.;
        }
        let w = text.size().x;
        p.galley_with_override_text_color(pos2(x, r.center().y - text.size().y / 2.), text, WHITE);
        x += w;
    }
}

/// The name of a group of things: an icon, a bold heading, and optionally how many.
pub(crate) fn group(
    ui: &mut Ui,
    icon: Option<&'static Icon>,
    name: &str,
    count: Option<usize>,
) -> Response {
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 9.;
        if let Some(icon) = icon {
            let (r, _) = ui.allocate_exact_size(vec2(19., 26.), Sense::hover());
            icons::paint(
                ui.painter(),
                Rect::from_center_size(r.center(), Vec2::splat(19.)),
                icon,
                GREY,
                false,
            );
        }
        let title = ui.label(heading(name, head(19.5), WHITE));
        if let Some(n) = count {
            ui.label(
                RichText::new(n.to_string())
                    .font(strong(14.))
                    .color(WHITE.gamma_multiply(0.45)),
            );
        }
        title
    })
    .inner
}

/// How long a `segmented` thumb takes to slide to a new word.
const THUMB_SLIDE: f32 = 0.24;
/// A two-to-four way switch: a quiet track with a pearl thumb under the chosen word.
/// Returns the word the viewer picked, if they picked another.
pub(crate) fn segmented(
    ui: &mut Ui,
    salt: impl std::hash::Hash + std::fmt::Debug,
    words: &[&str],
    chosen: usize,
    compact: bool,
) -> Option<usize> {
    let (h, pad, size) = if compact {
        (32., 13., 13.)
    } else {
        (40., 16., 14.)
    };
    let mut size = size;
    let mut widths: Vec<f32> = words
        .iter()
        .map(|w| text_width(ui, say(w), strong(size)) + pad * 2.)
        .collect();
    // A row that wraps is as wide as it gets: on a narrow phone many words sit closer
    // together there, then smaller, rather than leave the screen.
    let room = ui.max_rect().width().floor() - 8.;
    let over = widths.iter().sum::<f32>() - room;
    if ui.layout().main_wrap() && over > 0. && !words.is_empty() {
        let less = (over / words.len() as f32).min(2. * (pad - 5.));
        widths.iter_mut().for_each(|w| *w -= less);
        let f = (room / widths.iter().sum::<f32>()).min(1.);
        widths.iter_mut().for_each(|w| *w *= f);
        size *= f;
    }
    let (track, _) = ui.allocate_exact_size(
        vec2(widths.iter().sum::<f32>() + 8., h + 8.),
        Sense::hover(),
    );
    let id = ui.scope_id().with(("segmented", salt));
    let mut picked = None;
    let p = ui.painter().clone();
    p.rect_filled(track, track.height() / 2., white(0.06));
    p.rect_stroke(
        track,
        track.height() / 2.,
        Stroke::new(1.0_f32, edge()),
        StrokeKind::Inside,
    );
    // The pearl thumb slides to the chosen word (and lands; it jumps when still).
    let start = |i: usize| widths[..i].iter().sum::<f32>();
    let thumb = (chosen < words.len()).then(|| {
        let at = glide(ui.ctx(), id.with("thumb-at"), start(chosen), THUMB_SLIDE);
        let wide = glide(
            ui.ctx(),
            id.with("thumb-width"),
            widths[chosen],
            THUMB_SLIDE,
        );
        let r = Rect::from_min_size(
            pos2(track.left() + 4. + at, track.top() + 4.),
            vec2(wide, h),
        );
        p.rect_filled(r, h / 2., WHITE);
        r
    });
    let mut x = track.left() + 4.;
    for (i, word) in words.iter().enumerate() {
        let r = Rect::from_min_size(pos2(x, track.top() + 4.), vec2(widths[i], h));
        x += widths[i];
        let resp = ui.interact(r, id.with(i), Sense::click());
        let on = i == chosen;
        if chosen < words.len() {
            crate::app::view::tvnav::land_on(ui.ctx(), resp.id, id.with(chosen));
        }
        resp.widget_info(|| {
            WidgetInfo::selected(Role::RadioButton, ui.is_enabled(), on, say(word))
        });
        // A word reads black while the thumb is under it, so it never vanishes mid-slide.
        let ink = if thumb.is_some_and(|t| t.contains(r.center())) {
            C::BLACK
        } else if on {
            WHITE
        } else if resp.hovered() || resp.has_focus() {
            WHITE.gamma_multiply(0.78)
        } else {
            GREY
        };
        p.text(
            r.center(),
            Align2::CENTER_CENTER,
            say(word),
            strong(size),
            ink,
        );
        if resp.has_focus() {
            ring(&p, r, h / 2.);
        }
        if activate(resp) && !on {
            picked = Some(i);
        }
    }
    picked
}

/// Visual size of a two-way On/Off switch track.
pub(crate) const SWITCH_SIZE: Vec2 = vec2(52., 32.);
/// Allocated height of a switch so touch targets stay at least 44 points tall.
pub(crate) const SWITCH_TOUCH_H: f32 = 44.;
/// How long a `switch` knob takes to slide across its track.
const SWITCH_SLIDE: f32 = 0.18;
/// A two-way On/Off switch: a 52 x 32 track with a round knob (pearl track with a dark
/// knob on the right when on; glass track with a dust knob on the left when off).
/// Returns its response un-clicked: pass it to `activate` (page) or `press` (chrome).
pub(crate) fn switch(
    ui: &mut Ui,
    salt: impl std::hash::Hash + std::fmt::Debug,
    name: &str,
    on: bool,
) -> Response {
    let (outer, _) = ui.allocate_exact_size(vec2(SWITCH_SIZE.x, SWITCH_TOUCH_H), Sense::hover());
    let id = ui.scope_id().with(("switch", salt));
    let resp = ui.interact(outer, id, Sense::click());
    let enabled = ui.is_enabled();
    resp.widget_info(|| WidgetInfo::selected(egui::Role::CheckBox, enabled, on, name));
    if !ui.is_rect_visible(outer.expand(40.)) {
        return resp;
    }
    let track = Rect::from_center_size(outer.center(), SWITCH_SIZE);
    let radius = track.height() / 2.;
    let t = glide(
        ui.ctx(),
        id.with("knob"),
        if on { 1. } else { 0. },
        SWITCH_SLIDE,
    );
    let hot = if !enabled {
        0.
    } else if still(ui.ctx()) {
        if resp.hovered() || resp.has_focus() {
            1.
        } else {
            0.
        }
    } else {
        warm(ui, id.with("hot"), resp.hovered() || resp.has_focus())
    };
    let p = ui.painter();
    if !enabled {
        p.rect_filled(track, radius, white(0.055));
        p.rect_stroke(
            track,
            radius,
            Stroke::new(1.0_f32, white(0.16)),
            StrokeKind::Inside,
        );
    } else {
        p.rect_filled(track, radius, glass(MIST, hot).lerp_to_gamma(WHITE, t));
        if t < 0.99 {
            let line = edge().lerp_to_gamma(sheen(), hot).gamma_multiply(1. - t);
            rim(p, track, radius, line, sheen().gamma_multiply(1. - t), 1.);
        }
    }
    let knob_r = radius - 4.;
    let kx = egui::lerp((track.left() + radius)..=(track.right() - radius), t);
    let knob_col = if !enabled {
        WHITE.gamma_multiply(0.45)
    } else {
        GREY.lerp_to_gamma(WHITE, 0.2 * hot)
            .lerp_to_gamma(C::BLACK, t)
    };
    p.circle_filled(pos2(kx, track.center().y), knob_r, knob_col);
    if resp.has_focus() {
        ring(p, track, radius);
    }
    resp
}

/// A small dark label that sits on a picture ("Trailer", "S1 E4", "Up next").
pub(crate) fn badge(p: &Painter, at: Pos2, text: &str, lit: Option<C>) -> Rect {
    let ink = if lit.is_some() { C::BLACK } else { WHITE };
    let galley = p.layout_no_wrap(text.to_owned(), strong(11.5), ink);
    let r = Rect::from_min_size(at, vec2(galley.size().x + 18., 24.));
    match lit {
        Some(lamp) => {
            p.rect_filled(r, 12., lamp);
        }
        None => {
            p.rect_filled(r, 12., C::from_rgba_unmultiplied(10, 11, 16, 200));
            p.rect_stroke(
                r,
                12.,
                Stroke::new(1.0_f32, white(0.14)),
                StrokeKind::Inside,
            );
        }
    }
    p.galley_with_override_text_color(
        pos2(r.left() + 9., r.center().y - galley.size().y / 2.),
        galley,
        ink,
    );
    r
}

/// The frame of a sheet or dialog laid over the page: dense glass with a rim.
pub(crate) fn sheet(radius: u8) -> Frame {
    Frame::NONE
        .fill(C::from_rgba_unmultiplied(18, 19, 23, 244))
        .stroke(Stroke::new(1.0_f32, edge()))
        .corner_radius(radius)
        .inner_margin(Margin::same(20))
        .shadow(egui::epaint::Shadow {
            offset: [0, 18],
            blur: 48,
            spread: 0,
            color: C::from_black_alpha(150),
        })
}

/// A raised surface for a group of rows (settings sections, the account card).
pub(crate) fn card<R>(ui: &mut Ui, add: impl FnOnce(&mut Ui) -> R) -> R {
    Frame::NONE
        .fill(surface())
        .stroke(Stroke::new(1.0_f32, edge()))
        .corner_radius(16)
        .inner_margin(Margin::symmetric(16, 4))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            add(ui)
        })
        .inner
}

// ---------------------------------------------------------------------------------------
// Motion. Every helper settles: once it reaches its target it returns it exactly and asks
// for no more frames, so an idle screen repaints nothing. Under Reduce motion and on
// software GL (`still`) nothing moves at all.

const STILL: &str = "motion-still";
/// The page says once a frame whether motion is off (Reduce motion, or software GL).
pub(crate) fn set_still(ctx: &Context, still: bool) {
    let id = Id::unique(STILL);
    if ctx.data(|d| d.get_temp::<bool>(id)) != Some(still) {
        ctx.data_mut(|d| d.insert_temp(id, still));
    }
}
/// True when motion and depth effects are off.
pub(crate) fn still(ctx: &Context) -> bool {
    ctx.data(|d| d.get_temp::<bool>(Id::unique(STILL)))
        .unwrap_or(false)
}
/// Cubic ease-out over 0..1: quick to leave, gentle to land.
pub(crate) fn ease_out(t: f32) -> f32 {
    let t = if t.is_finite() { t.clamp(0., 1.) } else { 1. };
    1. - (1. - t).powi(3)
}
/// How much larger a poster stands under the hand or the remote.
pub(crate) const LIFT: f32 = 1.048;
/// How long it takes to rise (and to settle back).
pub(crate) const LIFT_TIME: f32 = 0.28;
/// How far a press sinks it, and how quickly.
pub(crate) const PRESS: f32 = 0.97;
pub(crate) const PRESS_TIME: f32 = 0.09;
/// Whether cards rise under the hand: a finger (and so every Android phone) presses a
/// poster rather than hovering over it, so nothing grows there.
pub(crate) fn lifts(hand: Hand) -> bool {
    !cfg!(target_os = "android") && hand != Hand::Touch
}
/// The scale of a lifted card from how far it has risen (`hover`) and been pressed
/// (`press`), both 0..1 and linear in time.
pub(crate) fn lift_scale(hover: f32, press: f32) -> f32 {
    let up = 1. + (LIFT - 1.) * ease_out(hover);
    up + (PRESS - up) * ease_out(press)
}
/// The scale a card is drawn at: risen while `raised`, sunk while `pressed`. Always 1
/// when still. egui's own animation clock drives it, so it stops once it lands.
pub(crate) fn lift(ctx: &Context, id: Id, raised: bool, pressed: bool) -> f32 {
    if still(ctx) || !lifts(hand(ctx)) {
        return 1.;
    }
    let hover = ctx.animate_bool_with_time(id.with("lift"), raised, LIFT_TIME);
    let press = ctx.animate_bool_with_time(id.with("press"), pressed, PRESS_TIME);
    lift_scale(hover, press)
}
#[derive(Clone, Copy, Debug, PartialEq)]
struct Glide {
    from: f32,
    to: f32,
    start: f64,
}
/// Where a glide from `from` to `to` stands `elapsed` seconds in, and whether it has landed.
pub(crate) fn glide_at(from: f32, to: f32, elapsed: f32, time: f32) -> (f32, bool) {
    if time <= 0. || !elapsed.is_finite() || elapsed >= time || from == to {
        return (to, true);
    }
    (from + (to - from) * ease_out(elapsed.max(0.) / time), false)
}
/// A value that slides to `target` over `time` seconds with an ease-out (a tab indicator,
/// a pill's width). It jumps when still, and asks for frames only while it moves.
pub(crate) fn glide(ctx: &Context, id: Id, target: f32, time: f32) -> f32 {
    let now = ctx.input(|i| i.time);
    let settled = Glide {
        from: target,
        to: target,
        start: now,
    };
    let Some(mut g) = ctx.data(|d| d.get_temp::<Glide>(id)) else {
        ctx.data_mut(|d| d.insert_temp(id, settled));
        return target;
    };
    if still(ctx) || time <= 0. {
        if g != settled && (g.from != target || g.to != target) {
            ctx.data_mut(|d| d.insert_temp(id, settled));
        }
        return target;
    }
    if g.to != target {
        // Re-aimed mid-way: carry on from where it is now.
        let (here, _) = glide_at(g.from, g.to, (now - g.start) as f32, time);
        g = Glide {
            from: here,
            to: target,
            start: now,
        };
        ctx.data_mut(|d| d.insert_temp(id, g));
    }
    let (value, landed) = glide_at(g.from, g.to, (now - g.start) as f32, time);
    if landed {
        if g.from != g.to {
            ctx.data_mut(|d| d.insert_temp(id, Glide { from: target, ..g }));
        }
        return target;
    }
    ctx.request_repaint();
    value
}

// ---------------------------------------------------------------------------------------
// Focus: how a control takes the keyboard and the remote.

/// What the viewer last had in hand. egui makes the draggable page and every scrollbar
/// a keyboard stop, so focus could land on something that draws nothing. With keys or a
/// remote in hand a scroll area offers neither, and focus only lands on what can be seen.
#[derive(Clone, Copy, PartialEq)]
pub(crate) enum Hand {
    Mouse,
    Touch,
    Keys,
}
pub(crate) const HAND: &str = "hand";
/// The widget that took focus from the keyboard or remote since the last frame.
pub(crate) const MOVED: &str = "focus-moved";
pub(crate) fn hand(ctx: &Context) -> Hand {
    ctx.data(|d| d.get_temp(Id::unique(HAND)))
        .unwrap_or(if crate::is_tv() {
            Hand::Keys
        } else if cfg!(target_os = "android") {
            Hand::Touch
        } else {
            Hand::Mouse
        })
}
/// A remote's arrows mean the keys are in hand. The television's own hooks take most arrows
/// before the page sees them (see `tvnav::swallow`), so they say so here, before taking them:
/// otherwise a mouse or an air mouse touched once would leave the page believing a mouse is
/// in hand, and the page would stop following the focus off the screen.
pub(crate) fn keys_taken(ctx: &Context, events: &[egui::Event]) {
    if arrow_pressed(events) {
        ctx.data_mut(|d| d.insert_temp(Id::unique(HAND), Hand::Keys));
    }
}
/// Whether `key` was pressed, taking it: for what a key held down must not do again and again.
pub(crate) fn pressed_once(i: &mut egui::InputState, key: Key) -> bool {
    let mut fresh = false;
    i.events.retain(|e| match e {
        egui::Event::Key {
            key: k,
            pressed: true,
            repeat,
            modifiers,
            ..
        } if *k == key && modifiers.is_none() => {
            fresh |= !repeat;
            false
        }
        _ => true,
    });
    fresh
}
/// An arrow or Tab press, without a touch in the same frame (a touch scroller's keys are not
/// a remote).
fn arrow_pressed(events: &[egui::Event]) -> bool {
    use egui::{Event, Key};
    !events.iter().any(|e| matches!(e, Event::Touch { .. }))
        && events.iter().any(|e| {
            matches!(
                e,
                Event::Key {
                    key: Key::Tab
                        | Key::ArrowDown
                        | Key::ArrowUp
                        | Key::ArrowLeft
                        | Key::ArrowRight,
                    pressed: true,
                    ..
                }
            )
        })
}
/// Every scroll area on a page goes through here (see [`Hand`]). None of them drags:
/// a finger scrolls the pages through `touch`, which hands each swipe to the list along
/// its axis (egui would give a vertical swipe over a shelf to the shelf).
pub(crate) fn scroller(ui: &Ui, area: ScrollArea) -> ScrollArea {
    // No bar is ever drawn over the posters: the wheel, a swipe, the remote and the ends of a
    // shelf (see [`shelf_scroll`]) move the lists.
    let _ = ui;
    area.bare()
}
/// How far a press at a shelf's end moves the row, as a share of what is visible.
const SHELF_PAGE: f32 = 0.75;
/// How long that move takes.
const SHELF_TIME: f32 = 0.32;
/// Where a shelf lands after a press at its end: a page along `dir` (-1 or 1), kept in range.
pub(crate) fn shelf_target(offset: f32, visible: f32, content: f32, dir: f32) -> f32 {
    let max = (content - visible).max(0.);
    (offset + dir * visible * SHELF_PAGE).clamp(0., max)
}
/// Whether a shelf has more to show to the left and to the right.
pub(crate) fn shelf_more(offset: f32, visible: f32, content: f32) -> (bool, bool) {
    (offset > 2., offset + visible < content - 2.)
}
/// How far a sideways row reaches past its column on each side: to the window's edge where there
/// is only the page's margin on the way, so that its cards come in and go out there; else so far
/// that a lifted card or its focus ring at the edge is not cut.
fn reach(ui: &Ui, column: Rect) -> [f32; 2] {
    const LEAST: f32 = 8.;
    /// The widest margin a page has.
    const MARGIN: f32 = 48.;
    let window = ui.ctx().content_rect();
    let bars = system_insets(ui.ctx());
    let side = |free: f32, bar: f32| match free {
        free if free > LEAST && free <= MARGIN + bar + 1. => free,
        _ => LEAST,
    };
    [
        side(column.left() - window.left(), bars.left),
        side(window.right() - column.right(), bars.right),
    ]
}
/// That much, as the margin that keeps the cards in their column.
fn margin([left, right]: [f32; 2]) -> Margin {
    let [left, right] = [left, right].map(|side| side.round() as i8);
    Margin {
        left,
        right,
        top: 0,
        bottom: 0,
    }
}
/// A sideways row of cards in a scroll area with no bar. With a mouse in hand, an end with
/// more past it steps back under the pointer and says so, and a press there pages the row (a jump
/// under Reduce motion). A finger swipes, a remote steps.
pub(crate) fn shelf_scroll<R>(
    ui: &mut Ui,
    salt: impl std::hash::Hash + std::fmt::Debug,
    add: impl FnOnce(&mut Ui) -> R,
) -> R {
    #[derive(Clone, Copy, Default)]
    struct Go {
        from: f32,
        to: f32,
        start: f64,
    }
    let ctx = ui.ctx().clone();
    let base = Id::unique(&salt);
    let go_id = base.with("shelf-go");
    let column = ui.available_rect_before_wrap();
    let reach = reach(ui, column).map(f32::round);
    let mut area = scroller(ui, ScrollArea::horizontal())
        .id_salt(salt)
        .content_margin(margin(reach));
    if let Some(go) = ctx.data(|d| d.get_temp::<Go>(go_id)) {
        let now = ctx.input(|i| i.time);
        let (x, landed) = if still(&ctx) {
            (go.to, true)
        } else {
            glide_at(go.from, go.to, (now - go.start) as f32, SHELF_TIME)
        };
        area = area.horizontal_scroll_offset(x);
        if landed {
            ctx.data_mut(|d| d.remove_temp::<Go>(go_id));
        } else {
            ctx.request_repaint();
        }
    }
    // The row is laid out so much wider with that much margin inside: its cards stay in the
    // column while they are seen past it.
    let within = |r: Rect| {
        let x = r.left() + reach[0]..=(r.right() - reach[1]).max(r.left() + reach[0]);
        Rect::from_x_y_ranges(x, r.y_range())
    };
    let wide = Rect::from_x_y_ranges(
        column.left() - reach[0]..=column.right() + reach[1],
        column.y_range(),
    );
    let mut row = ui.new_child(UiBuilder::new().max_rect(wide).layout(*ui.layout()));
    let first = ui.painter().many();
    let out = area.show(&mut row, add);
    let cards = first..ui.painter().many();
    ui.advance_cursor_after_rect(within(row.min_rect()));
    if hand(&ctx) != Hand::Mouse {
        return out.inner;
    }
    // The row is as tall as its cards: the viewport's own height is what was left of the
    // page when it was laid out, which is nothing far down a long page.
    let view = Rect::from_min_size(
        out.inner_rect.min,
        vec2(out.inner_rect.width(), out.content_size.y),
    );
    let view = within(view);
    let (offset, visible, content) = (
        out.state.clamped_offset().x,
        view.width(),
        out.content_size.x,
    );
    let (left, right) = shelf_more(offset, visible, content);
    let all = Rect::from_x_y_ranges(out.inner_rect.x_range(), view.y_range());
    let over = ctx
        .input(|i| i.pointer.hover_pos())
        .is_some_and(|p| all.contains(p));
    let (over, time) = (over && view.height() > 80., ui.style().animation_time);
    let near = ctx.animate_bool_with_time(base.with("shelf-near"), over, time);
    if near > 0. && (left || right) {
        // How far the end reaches into the row: less than half a card.
        const END: f32 = 76.;
        let span = out.inner_rect.x_range();
        let mut ends = egui::epaint::Ends {
            at: [span.min, span.max],
            wide: END + reach[0].max(reach[1]),
            gone: [0.; 2],
        };
        let (from, to) = (span.min + ends.wide, span.max - ends.wide);
        let mut words = vec![];
        for (end, shown, dir, name, x) in [
            (0, left, -1., tr!("Scroll left"), span.min..=from),
            (1, right, 1., tr!("Scroll right"), to..=span.max),
        ] {
            if !shown {
                continue;
            }
            let r = Rect::from_x_y_ranges(x, view.y_range());
            let id = base.with(("shelf-end", dir as i32));
            let resp = ui
                .interact(r, id, Sense::click())
                .on_hover_cursor(egui::CursorIcon::PointingHand);
            resp.widget_info(|| WidgetInfo::labeled(Role::Button, true, name));
            let hot = ctx.animate_bool_with_time(id, resp.hovered(), time);
            let p = ui.painter();
            // The cards step back from the end, so far that a word has its place there.
            let beyond = [offset, content - visible - offset][end];
            let much = near * (beyond / 28.).clamp(0., 1.);
            ends.gone[end] = much * egui::lerp(0.55..=1., hot);
            ends.at[end] -= dir * 44. * much * hot;
            if hot > 0. {
                let g = p.layout_no_wrap(tr!("More").to_owned(), strong(13.), WHITE);
                let at = if dir < 0. {
                    Align2::LEFT_CENTER.align_size_within_rect(g.size(), r.shrink2(vec2(12., 0.)))
                } else {
                    Align2::RIGHT_CENTER.align_size_within_rect(g.size(), r.shrink2(vec2(12., 0.)))
                };
                words.push((at.min, g, white(hot * much)));
            }
            if activate(resp) {
                let from = offset;
                let to = shelf_target(offset, visible, content, dir);
                // Read the clock before taking the context's data: the two share one lock.
                let start = ctx.input(|i| i.time);
                ctx.data_mut(|d| d.insert_temp(go_id, Go { from, to, start }));
                ctx.request_repaint();
            }
        }
        let p = ui.painter();
        p.end_softly(cards, ends);
        for (at, word, ink) in words {
            p.galley(at, word, ink);
        }
    }
    out.inner
}
/// The window's system bar and cutout insets in points (zero on desktop).
pub(crate) use crate::insets::system_insets;
/// The part of the screen a focused control should sit in: clear of the header and dock,
/// and of the system bars over an edge-to-edge window.
pub(crate) fn safe(ctx: &Context) -> Rect {
    let screen = ctx.content_rect();
    let bars = system_insets(ctx);
    Rect::from_min_max(
        screen.min + vec2(0., 92. + bars.top),
        screen.max - vec2(0., 76. + bars.bottom.max(bars.keyboard)),
    )
}
/// Keyboard and remote focus never leaves the screen: a widget focused outside the
/// readable area (under the header, below the fold, off the end of a shelf) is brought
/// to the middle. egui's own `gained_focus` misses arrow-key travel, so this follows
/// the focus the page tracks itself.
pub(crate) fn reveal(resp: &Response) {
    // Register every page control as a vertical navigation stop on TV (see `tvnav`).
    crate::app::view::tvnav::note(resp);
    let id = Id::unique(MOVED);
    if resp.ctx.data(|d| d.get_temp::<Id>(id)) != Some(resp.id) {
        return;
    }
    // Inside a shelf this only moves the shelf: a scroll area keeps both axes of a target
    // to itself, so the page is moved by the fallback at the end of the page's own area.
    if !safe(&resp.ctx).contains_rect(resp.rect) {
        resp.scroll_to_me(Some(Align::Center));
    }
}
/// A click on something inside the scrolling page.
pub(crate) fn activate(response: Response) -> bool {
    reveal(&response);
    press(response)
}
/// A click on fixed chrome (header, dock), which must not move the page.
pub(crate) fn press(response: Response) -> bool {
    let resp = if response.enabled() {
        response.on_hover_cursor(CursorIcon::PointingHand)
    } else {
        response
    };
    if resp.clicked() && resp.interact_pointer_pos().is_some() {
        resp.surrender_focus();
    }
    resp.clicked()
}

// ---------------------------------------------------------------------------------------
// Type.

pub(crate) fn limited(
    p: &Painter,
    s: &str,
    font: FontId,
    color: C,
    width: f32,
    rows: usize,
) -> Arc<Galley> {
    let mut job = egui::text::LayoutJob::simple(s.to_owned(), font, color, width);
    job.wrap.max_rows = rows;
    job.wrap.break_anywhere = false;
    p.layout_job(job)
}
/// Copy set at a fixed leading and cut to `rows`.
pub(crate) fn copy(
    p: &Painter,
    s: &str,
    font: FontId,
    colour: C,
    width: f32,
    rows: usize,
    leading: f32,
) -> Arc<Galley> {
    let mut job = egui::text::LayoutJob::simple(s.to_owned(), font.clone(), colour, width);
    job.wrap.max_rows = rows.max(1);
    if let Some(section) = job.sections.first_mut() {
        section.format.line_height = Some((font.size * leading).round());
    }
    p.layout_job(job)
}
/// One line of a name, cut at the letter where it runs out of room.
pub(crate) fn one(p: &Painter, s: &str, font: FontId, colour: C, width: f32) -> Arc<Galley> {
    let mut job = egui::text::LayoutJob::simple(s.to_owned(), font, colour, width);
    job.wrap.max_rows = 1;
    job.wrap.break_anywhere = true;
    p.layout_job(job)
}
pub(crate) fn text_width(ui: &Ui, s: &str, font: FontId) -> f32 {
    ui.painter()
        .layout_no_wrap(s.to_owned(), font, WHITE)
        .size()
        .x
}
/// The width the shared `pill` takes for this label.
pub(crate) fn pill_width(ui: &Ui, label: &str, icon: bool, size: Size) -> f32 {
    let (_, left, right, type_size, icon_size) = Pill::new(label).size(size).metrics();
    left + right + text_width(ui, label, strong(type_size)) + if icon { icon_size + 8. } else { 0. }
}
/// The width a compact `segmented` takes for these words.
pub(crate) fn segmented_width(ui: &Ui, words: &[&str]) -> f32 {
    words
        .iter()
        .map(|w| text_width(ui, say(w), strong(13.)) + 26.)
        .sum::<f32>()
        + 8.
}
/// One line of facts in dust, the score (when known) behind an amber star. `at` is the
/// left end of the line's middle.
pub(crate) fn facts(p: &Painter, at: Pos2, text: &str, score: Option<&str>, size: f32, room: f32) {
    let score = score.map(|s| p.layout_no_wrap(s.to_owned(), FontId::proportional(size), GREY));
    let tail = score.as_ref().map_or(0., |g| size + 3. + g.size().x);
    let mut x = at.x;
    if !text.is_empty() {
        let line = limited(
            p,
            text,
            FontId::proportional(size),
            GREY,
            (room - tail - 8.).max(24.),
            1,
        );
        let w = line.size().x;
        p.galley(pos2(x, at.y - line.size().y / 2.), line, GREY);
        x += w + 8.;
    }
    if let Some(score) = score {
        let star =
            Rect::from_center_size(pos2(x + size / 2. - 1., at.y - 0.5), Vec2::splat(size - 1.));
        icons::paint(p, star, &icons::STAR, AMBER, true);
        p.galley(pos2(x + size + 2., at.y - score.size().y / 2.), score, GREY);
    }
}
/// One centred paragraph, no wider than `width`.
pub(crate) fn centred(ui: &mut Ui, text: &str, font: FontId, ink: C, width: f32) {
    let mut job = egui::text::LayoutJob::simple(text.to_owned(), font, ink, width);
    job.halign = Align::Center;
    let galley = ui.painter().layout_job(job);
    let (r, resp) =
        ui.allocate_exact_size(vec2(ui.available_width(), galley.size().y), Sense::hover());
    resp.widget_info(|| WidgetInfo::labeled(Role::Label, true, text));
    ui.painter()
        .galley(pos2(r.center().x, r.top()), galley, ink);
}

// ---------------------------------------------------------------------------------------
// Colour and pictures.

/// The dark seat of a label laid on a picture.
pub(crate) fn plate_fill() -> C {
    C::from_rgba_unmultiplied(10, 11, 16, 199)
}
/// White at `alpha` with a share `f` of the lamp mixed in, premultiplied. (The shared
/// `mix` goes through straight alpha, which egui lifts far too bright on faint fills.)
pub(crate) fn tint(lamp: C, alpha: f32, f: f32) -> C {
    let rest = 255. * alpha * (1. - f);
    let ch = |v: u8| (v as f32 * f + rest).round().min(255.) as u8;
    C::from_rgba_premultiplied(
        ch(lamp.r()),
        ch(lamp.g()),
        ch(lamp.b()),
        (255. * f + rest).round().min(255.) as u8,
    )
}
/// How far something has warmed under the hand or the remote (0 at rest, 1 lit).
pub(crate) fn warm(ui: &Ui, id: Id, on: bool) -> f32 {
    ui.ctx()
        .animate_bool_with_time(id, on, ui.style().animation_time)
}
/// A picture covering `r` with its own corners; `rise` 0 keeps the top, 0.5 the middle.
pub(crate) fn picture(
    p: &Painter,
    r: Rect,
    tex: &egui::TextureHandle,
    corners: impl Into<CornerRadius>,
    rise: f32,
) {
    let uv = crate::art::cover_uv(tex.aspect_ratio(), r.aspect_ratio(), 0.5, rise);
    let light = C::WHITE.gamma_multiply(crate::art::risen(p, tex));
    p.add(egui::epaint::RectShape::filled(r, corners, light).with_texture(tex.id(), uv));
}
/// A run of shade from top to bottom, baked once into a small texture so that it can be
/// laid over a picture with the picture's rounded corners (a mesh would spill past them).
pub(crate) fn veil(ctx: &Context, name: &'static str, stops: &[(f32, C)]) -> egui::TextureHandle {
    let id = Id::unique(("veil", name));
    if let Some(tex) = ctx.data(|d| d.get_temp::<egui::TextureHandle>(id)) {
        return tex;
    }
    const ROWS: usize = 64;
    let mut image = egui::ColorImage::filled([2, ROWS], C::TRANSPARENT);
    for y in 0..ROWS {
        let t = y as f32 / (ROWS - 1) as f32;
        let mut colour = stops.first().map_or(C::TRANSPARENT, |s| s.1);
        for pair in stops.windows(2) {
            let ((a, from), (b, to)) = (pair[0], pair[1]);
            if t >= a {
                colour = from.lerp_to_gamma(to, ((t - a) / (b - a).max(0.0001)).clamp(0., 1.));
            }
        }
        image.pixels_mut()[y * 2] = colour;
        image.pixels_mut()[y * 2 + 1] = colour;
    }
    let tex = ctx.load_texture(name, image, egui::TextureOptions::LINEAR);
    ctx.data_mut(|d| d.insert_temp(id, tex.clone()));
    tex
}
/// Lays a `veil` over a picture with the picture's own corners.
pub(crate) fn veiled(
    p: &Painter,
    r: Rect,
    corners: impl Into<CornerRadius>,
    veil: &egui::TextureHandle,
) {
    // Sampled between texel centres, so the first and last rows are not blended away.
    let uv = Rect::from_min_max(pos2(0.25, 0.5 / 64.), pos2(0.75, 1. - 0.5 / 64.));
    p.add(egui::epaint::RectShape::filled(r, corners, C::WHITE).with_texture(veil.id(), uv));
}
/// A small dark label on a picture, hung from its top-left corner or (`right`) its top-right.
pub(crate) fn plate(
    p: &Painter,
    corner: Pos2,
    right: bool,
    text: &str,
    size: f32,
    pad: f32,
    h: f32,
) {
    let galley = p.layout_no_wrap(text.to_owned(), strong(size), WHITE);
    let w = galley.size().x + 2. * pad;
    let r = Rect::from_min_size(
        pos2(if right { corner.x - w } else { corner.x }, corner.y),
        vec2(w, h),
    );
    p.rect_filled(r, h / 2., plate_fill());
    p.rect_stroke(r, h / 2., Stroke::new(1.0_f32, edge()), StrokeKind::Inside);
    p.galley_with_override_text_color(
        pos2(r.left() + pad, r.center().y - galley.size().y / 2.),
        galley,
        WHITE,
    );
}
/// A place held for something still loading: a quiet block that breathes.
pub(crate) fn skeleton(ui: &mut Ui, size: Vec2, radius: f32, still: bool) {
    let (r, _) = ui.allocate_exact_size(size, Sense::hover());
    let lift = if still {
        0.
    } else {
        ui.ctx().request_repaint_after(Duration::from_millis(50));
        let t = ui.input(|i| i.time) as f32 / 1.4 * std::f32::consts::TAU;
        0.5 - 0.5 * t.cos()
    };
    ui.painter()
        .rect_filled(r, radius, white(0.05 + 0.03 * lift));
}

// ---------------------------------------------------------------------------------------
// Controls.

/// A round icon button at a fixed place with a fixed id: the controls inside the field
/// come and go as the viewer types, and must not renumber what follows them.
pub(crate) fn orb_at(
    ui: &Ui,
    r: Rect,
    id: Id,
    icon: &'static icons::Icon,
    name: &str,
    lit: bool,
) -> Response {
    let resp = ui.interact(r, id, Sense::click());
    resp.widget_info(|| WidgetInfo::labeled(Role::Button, true, name));
    let hot = ui.ctx().animate_bool_with_time(
        id.with("hot"),
        resp.hovered() || resp.has_focus(),
        ui.style().animation_time,
    );
    let radius = r.height() / 2.;
    let p = ui.painter();
    let ink = if lit {
        p.rect_filled(r, radius, MIST);
        on_lamp(MIST)
    } else {
        p.rect_filled(r, radius, white(0.12 * hot));
        WHITE
    };
    icons::paint(
        p,
        Rect::from_center_size(r.center(), Vec2::splat(18.)),
        icon,
        ink,
        lit,
    );
    if resp.has_focus() {
        ring(p, r, radius);
    }
    resp
}
/// Words to search for again: a glass capsule with an icon. It never grows past `room`.
pub(crate) fn query_chip(ui: &mut Ui, icon: &'static icons::Icon, text: &str, room: f32) -> bool {
    let galley = limited(
        ui.painter(),
        text,
        strong(14.),
        WHITE,
        (room - 52.).max(60.),
        1,
    );
    let (r, resp) = ui.allocate_exact_size(vec2(37. + galley.size().x + 15., 40.), Sense::click());
    resp.widget_info(|| WidgetInfo::labeled(Role::Button, true, text));
    if ui.is_rect_visible(r) {
        let hot = ui.ctx().animate_bool_with_time(
            resp.id.with("hot"),
            resp.hovered() || resp.has_focus(),
            ui.style().animation_time,
        );
        let p = ui.painter();
        p.rect_filled(r, 20., white(0.075 + 0.05 * hot));
        p.rect_stroke(
            r,
            20.,
            Stroke::new(1.0_f32, edge().lerp_to_gamma(sheen(), hot)),
            StrokeKind::Inside,
        );
        icons::paint(
            p,
            Rect::from_center_size(pos2(r.left() + 20.5, r.center().y), Vec2::splat(17.)),
            icon,
            GREY,
            false,
        );
        p.galley(
            pos2(r.left() + 37., r.center().y - galley.size().y / 2.),
            galley,
            WHITE,
        );
        if resp.has_focus() {
            ring(p, r, 20.);
        }
    }
    activate(resp)
}
/// A small round button inside a card, where the shared orb's 44 px seat does not fit.
/// Its id is given, so it stays the same button as rows scroll in and out of view.
#[allow(clippy::too_many_arguments)]
pub(crate) fn dot(
    ui: &mut Ui,
    centre: Pos2,
    id: Id,
    icon: &'static icons::Icon,
    name: &str,
    size: f32,
    glyph: f32,
    on: bool,
) -> Response {
    let resp = ui.interact(
        Rect::from_center_size(centre, Vec2::splat(size.max(44.))),
        id,
        Sense::click(),
    );
    resp.widget_info(|| WidgetInfo::labeled(Role::Button, ui.is_enabled(), name));
    let r = Rect::from_center_size(centre, Vec2::splat(size));
    if ui.is_rect_visible(r.expand(8.)) {
        let hot = warm(ui, id.with("hot"), resp.hovered() || resp.has_focus());
        let p = ui.painter();
        // `on`: a pearl disc with a dark mark, the way an active orb reads on the page.
        if on {
            p.rect_filled(r, size / 2., WHITE.gamma_multiply(0.86 + 0.14 * hot));
        } else {
            p.rect_filled(r, size / 2., white(0.05 + 0.09 * hot));
            p.rect_stroke(
                r,
                size / 2.,
                Stroke::new(1.0_f32, edge().lerp_to_gamma(sheen(), hot)),
                StrokeKind::Inside,
            );
        }
        let ink = if on { C::BLACK } else { WHITE };
        icons::paint(
            p,
            Rect::from_center_size(centre, Vec2::splat(glyph)),
            icon,
            ink,
            false,
        );
        if resp.has_focus() {
            ring(p, r, size / 2.);
        }
    }
    orb_tip(ui, &resp, r, name);
    resp
}
/// A destructive action being confirmed: the one solid red on these pages.
pub(crate) const DANGER: C = C::from_rgb(200, 48, 48);
/// A library filter: a small pill, filled pearl when it is the chosen one, with the
/// number of titles it holds in quieter ink after its name.
pub(crate) fn counted(ui: &mut Ui, label: &str, count: usize, on: bool) -> bool {
    let label = say(label);
    let ink = if on { C::BLACK } else { WHITE };
    let name = ui
        .painter()
        .layout_no_wrap(label.to_owned(), strong(13.5), ink);
    let num = (count > 0).then(|| {
        ui.painter()
            .layout_no_wrap(count.to_string(), strong(12.5), ink)
    });
    let inner = name.size().x + num.as_ref().map_or(0., |n| 7. + n.size().x);
    let (r, resp) = ui.allocate_exact_size(vec2(14. + inner + 14., 38.), Sense::click());
    resp.widget_info(|| {
        WidgetInfo::selected(egui::Role::Button, true, on, format!("{label}, {count}"))
    });
    if ui.is_rect_visible(r.expand(12.)) {
        let (hot, scale) = touch(ui, &resp);
        let r = Rect::from_center_size(r.center(), r.size() * scale);
        let p = ui.painter();
        if on {
            p.rect_filled(r, 19., WHITE);
        } else {
            p.rect_filled(r, 19., glass(MIST, hot));
            rim(p, r, 19., edge().lerp_to_gamma(sheen(), hot), sheen(), 1.);
        }
        let x = r.center().x - inner / 2.;
        let width = name.size().x;
        p.galley_with_override_text_color(pos2(x, r.center().y - name.size().y / 2.), name, ink);
        if let Some(num) = num {
            p.galley_with_override_text_color(
                pos2(x + width + 7., r.center().y - num.size().y / 2.),
                num,
                ink.gamma_multiply(0.55),
            );
        }
        if resp.has_focus() {
            ring(p, r, 19.);
        }
    }
    activate(resp)
}
/// How far something has come up that is `on` (0 to 1), in so many seconds; at once where nothing
/// moves.
pub(crate) fn come_up(ctx: &Context, id: Id, on: bool, secs: f32) -> f32 {
    if still(ctx) {
        f32::from(u8::from(on))
    } else {
        ctx.animate_bool_with_time(id, on, secs)
    }
}
// "Are you sure?" on a computer or a phone (a television asks in the middle of its screen): the
// first press arms a control, which turns red, and the second one does it. One thing at a time is
// armed, by its name; Escape takes it back, and so does going anywhere else.
const ARMED: &str = "veylo-armed";
/// The second press does nothing before this (seconds): it is still the first one, twice.
const STEADY: f64 = 0.4;
/// What is armed.
pub(crate) fn armed(ctx: &Context) -> Option<String> {
    let kept = ctx.data(|d| d.get_temp::<(String, f64)>(Id::unique(ARMED)));
    kept.map(|(what, _)| what)
}
/// Arms `what`, or nothing.
pub(crate) fn arm(ctx: &Context, what: Option<String>) {
    let id = Id::unique(ARMED);
    match what {
        Some(what) if armed(ctx).as_ref() == Some(&what) => {}
        Some(what) => {
            let now = ctx.input(|i| i.time);
            ctx.data_mut(|d| d.insert_temp(id, (what, now)));
        }
        None => ctx.data_mut(|d| {
            d.remove_temp::<(String, f64)>(id);
        }),
    }
}
/// For a part of a page with many controls, which read `was` at its start: arms `now` if one of
/// them changed it. What a part drawn inside this one armed in the meantime stays.
pub(crate) fn rearm(ctx: &Context, was: Option<String>, now: Option<String>) {
    if was != now {
        arm(ctx, now);
    }
}
/// The second press of what is armed, once it can be one.
pub(crate) fn sure(response: Response) -> bool {
    let ctx = response.ctx.clone();
    let since = ctx.data(|d| d.get_temp::<(String, f64)>(Id::unique(ARMED)));
    let now = ctx.input(|i| i.time);
    activate(response) && since.is_none_or(|(_, at)| now - at >= STEADY)
}
/// The second step of a destructive action: a small pill in solid red with white type.
pub(crate) fn confirm(ui: &mut Ui, label: &str) -> Response {
    let text = ui
        .painter()
        .layout_no_wrap(label.to_owned(), strong(13.5), C::WHITE);
    let inner = 16. + 8. + text.size().x;
    let (r, resp) = ui.allocate_exact_size(vec2(14. + inner + 14., 38.), Sense::click());
    resp.widget_info(|| WidgetInfo::labeled(Role::Button, true, tr!("Confirm: {label}")));
    if ui.is_rect_visible(r.expand(12.)) {
        let (hot, scale) = touch(ui, &resp);
        let r = Rect::from_center_size(r.center(), r.size() * scale);
        let p = ui.painter();
        p.rect_filled(r, 19., DANGER.lerp_to_gamma(C::from_rgb(222, 66, 66), hot));
        let x = r.center().x - inner / 2.;
        icons::paint(
            p,
            Rect::from_center_size(pos2(x + 8., r.center().y), Vec2::splat(16.)),
            &icons::TRASH,
            C::WHITE,
            false,
        );
        p.galley_with_override_text_color(
            pos2(x + 24., r.center().y - text.size().y / 2.),
            text,
            C::WHITE,
        );
        if resp.has_focus() {
            ring(p, r, 19.);
        }
    }
    resp
}
/// A few quiet words in a small capsule: a version, "Built in".
pub(crate) fn tag(ui: &mut Ui, text: &str) {
    let galley = ui
        .painter()
        .layout_no_wrap(text.to_owned(), strong(11.5), GREY);
    let (r, _) = ui.allocate_exact_size(galley.size() + vec2(16., 4.), Sense::hover());
    let p = ui.painter();
    p.rect_filled(r, 10., white(0.08));
    p.galley(r.min + vec2(8., 2.), galley, GREY);
}
/// Text fields are pills, as tall as the Flutter client's.
pub(crate) const FIELD_HEIGHT: f32 = 40.;
/// Whether Enter has just ended the typing in this [`field`]. (Not the OK that opens a
/// television's: what stands in it would be sent as it is.)
pub(crate) fn entered(ui: &Ui, field: &Response) -> bool {
    let last = ui.data(|d| d.get_temp::<(u64, Id)>(Id::unique(ENTERED)));
    last == Some((ui.ctx().cumulative_frame_nr(), field.id))
}
const ENTERED: &str = "field-entered";
/// A text field as a glass pill: an optional icon before the words and, with `clear`
/// named and something typed, an orb that empties it. The pearl edge is its focus ring.
/// Returns the field and whether it was just cleared.
#[allow(clippy::too_many_arguments)]
pub(crate) fn field(
    ui: &mut Ui,
    id: Id,
    text: &mut String,
    hint: &str,
    password: bool,
    width: f32,
    icon: Option<&'static icons::Icon>,
    clear: Option<&str>,
) -> (Response, bool) {
    let (rect, _) = ui.allocate_exact_size(vec2(width, FIELD_HEIGHT), Sense::hover());
    let back = ui.painter().add(Shape::Noop);
    let clearing = clear.filter(|_| !text.is_empty());
    let edit = Rect::from_min_max(
        pos2(
            rect.left() + if icon.is_some() { 40. } else { 16. },
            rect.top(),
        ),
        pos2(
            rect.right() - if clearing.is_some() { 40. } else { 16. },
            rect.bottom(),
        ),
    );
    // A remote's arrows are its only way around, and a text field keeps them for its
    // cursor. So on a television the field is a stop like any other until OK opens it
    // for typing, as the Flutter client does; OK again, or up and down, leaves it.
    let gated = crate::is_tv();
    let open_id = id.with("open");
    let gate_id = id.with("gate");
    let open = !gated || ui.data(|d| d.get_temp::<bool>(open_id)).unwrap_or(false);
    let resp = if open {
        let mut inner = ui.new_child(
            UiBuilder::new()
                .max_rect(edit)
                .id_salt(id.with("edit"))
                .layout(Layout::left_to_right(Align::Center)),
        );
        let v = inner.visuals_mut();
        v.extreme_bg_color = C::TRANSPARENT;
        v.selection.bg_fill = MIST.gamma_multiply(0.3);
        v.selection.stroke = Stroke::new(1.5_f32, MIST);
        v.text_cursor.stroke = Stroke::new(1.7_f32, WHITE);
        let resp = inner.add_sized(
            edit.size(),
            TextEdit::singleline(text)
                .id(id)
                .frame(egui::Frame::NONE)
                .align(egui::Align2::LEFT_CENTER)
                .password(password)
                .margin(Margin::ZERO)
                .font(FontId::proportional(14.))
                .text_color(WHITE)
                .desired_width(edit.width())
                .hint_text(RichText::new(hint).size(14.).color(GREY)),
        );
        if resp.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter)) {
            let frame = ui.ctx().cumulative_frame_nr();
            ui.data_mut(|d| d.insert_temp(Id::unique(ENTERED), (frame, resp.id)));
        }
        if resp.has_focus() {
            // One line has no use for up and down: they travel on to the next control.
            let filter = EventFilter {
                horizontal_arrows: true,
                vertical_arrows: false,
                tab: false,
                escape: false,
            };
            ui.memory_mut(|m| m.set_focus_lock_filter(resp.id, filter));
        } else if gated {
            ui.data_mut(|d| d.insert_temp(open_id, false));
            if resp.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter)) {
                ui.memory_mut(|m| m.request_focus(gate_id));
            }
            ui.ctx().request_repaint();
        }
        resp
    } else {
        // The whole pill is the stop, so the arrows find it from whatever lies above or
        // below; only the orb that clears it stays a stop of its own.
        let whole = Rect::from_min_max(rect.min, pos2(edit.right(), rect.bottom()));
        let gate = ui.interact(whole, gate_id, Sense::click());
        gate.widget_info(|| WidgetInfo::labeled(egui::Role::TextInput, true, hint));
        let (shown, ink) = if text.is_empty() {
            (hint.to_owned(), GREY)
        } else if password {
            ("\u{2022}".repeat(text.chars().count()), WHITE)
        } else {
            (text.clone(), WHITE)
        };
        ui.painter().with_clip_rect(edit).text(
            edit.left_center(),
            Align2::LEFT_CENTER,
            shown,
            FontId::proportional(14.),
            ink,
        );
        if gate.clicked() {
            ui.data_mut(|d| d.insert_temp(open_id, true));
            ui.memory_mut(|m| m.request_focus(id));
            ui.ctx().request_repaint();
        }
        gate
    };
    reveal(&resp);
    let typing = open && resp.has_focus();
    let lit = ui.ctx().animate_bool_with_time(
        id.with("lit"),
        resp.has_focus() || resp.hovered(),
        ui.style().animation_time,
    );
    let line = if typing {
        Stroke::new(2.0_f32, WHITE)
    } else {
        Stroke::new(1.0_f32, white(0.11))
    };
    ui.painter().set(
        back,
        egui::epaint::RectShape::new(
            rect,
            FIELD_HEIGHT / 2.,
            white(0.075 + 0.035 * lit),
            line,
            StrokeKind::Inside,
        ),
    );
    if !open && resp.has_focus() {
        ring(ui.painter(), rect, FIELD_HEIGHT / 2.);
    }
    if let Some(icon) = icon {
        icons::paint(
            ui.painter(),
            Rect::from_center_size(pos2(rect.left() + 23., rect.center().y), Vec2::splat(18.)),
            icon,
            GREY,
            false,
        );
    }
    let mut cleared = false;
    if let Some(name) = clearing {
        let slot =
            Rect::from_center_size(pos2(rect.right() - 20., rect.center().y), Vec2::splat(44.));
        let mut end = ui.new_child(UiBuilder::new().max_rect(slot).id_salt(id.with("clear")));
        let orb = orb(
            &mut end,
            MIST,
            &icons::CLOSE,
            name,
            Orb {
                size: 32.,
                bare: true,
                ..Default::default()
            },
        );
        if activate(orb) {
            text.clear();
            cleared = true;
            resp.request_focus();
            ui.ctx().request_repaint();
        }
    }
    (resp, cleared)
}

// ---------------------------------------------------------------------------------------
// Layout.

/// A row of pills that scrolls sideways when it runs out of room. The scrolling area
/// reaches a little past its box, so a focus ring at either end is not cut off.
pub(crate) fn pill_strip(ui: &mut Ui, salt: &str, width: f32, add: impl FnOnce(&mut Ui)) {
    const ABOVE: f32 = 8.;
    let (r, _) = ui.allocate_exact_size(vec2(width, 38.), Sense::hover());
    let reach = reach(ui, r);
    let wide = Rect::from_min_max(r.min - vec2(reach[0], ABOVE), r.max + vec2(reach[1], ABOVE));
    let mut child = ui.new_child(UiBuilder::new().max_rect(wide).id_salt(salt));
    scroller(&child, ScrollArea::horizontal())
        .id_salt(salt)
        .auto_shrink([false, false])
        .show(&mut child, |ui| {
            let margin = Margin {
                top: ABOVE as i8,
                bottom: ABOVE as i8,
                ..margin(reach)
            };
            Frame::NONE.inner_margin(margin).show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 8.;
                    add(ui);
                });
            });
        });
}
/// A row of cards that scrolls sideways (it reaches past its column: see [`reach`]).
pub(crate) fn strip(ui: &mut Ui, salt: &str, gap: f32, add: impl FnOnce(&mut Ui)) {
    shelf_scroll(ui, salt, |ui| {
        ui.horizontal_top(|ui| {
            ui.spacing_mut().item_spacing.x = gap;
            add(ui);
        });
    });
}
/// The margins `glass::card` keeps around its rows; rules and drawers bleed through them.
pub(crate) const CARD_SIDE: f32 = 16.;
pub(crate) const CARD_FOOT: f32 = 4.;
/// Words on the left and their controls on the right, each centred on the other;
/// stacked when there is no room for both. Their sizes are the ones measured on the
/// frame before, so the controls sit flush right yet are laid out, and visited by
/// Tab, in reading order.
pub(crate) fn split(
    ui: &mut Ui,
    key: impl std::hash::Hash + std::fmt::Debug,
    pad: f32,
    copy: impl FnOnce(&mut Ui),
    control: impl FnOnce(&mut Ui),
) {
    let id = Id::unique(("split", key));
    let w = ui.available_width();
    if w < 520. {
        ui.add_space(pad);
        copy(ui);
        ui.add_space(10.);
        let used = ui
            .scope(|ui| {
                // So a row with no controls takes no room for them.
                ui.spacing_mut().interact_size.y = 0.;
                ui.horizontal_wrapped(|ui| control(ui));
            })
            .response
            .rect;
        ui.add_space(if used.height() < 1. { pad - 10. } else { pad });
        return;
    }
    let (ctl, copy_h): (Vec2, f32) = ui
        .data(|d| d.get_temp(id))
        .unwrap_or((vec2(150., 40.), 40.));
    let ctl_w = ctl.x.min(w * 0.64);
    let (rect, _) = ui.allocate_exact_size(vec2(w, copy_h.max(ctl.y) + pad * 2.), Sense::hover());
    let left = Rect::from_min_size(
        pos2(rect.left(), rect.center().y - copy_h / 2.),
        vec2(w - ctl_w - 16., copy_h),
    );
    let mut words = ui.new_child(
        UiBuilder::new()
            .max_rect(left)
            .id_salt(id.with("copy"))
            .layout(Layout::top_down(Align::Min)),
    );
    words.set_width(left.width());
    copy(&mut words);
    let right = Rect::from_min_size(
        pos2(rect.right() - ctl_w, rect.center().y - ctl.y / 2.),
        vec2(ctl_w, ctl.y),
    );
    let mut controls = ui.new_child(
        UiBuilder::new()
            .max_rect(right)
            .id_salt(id.with("control"))
            .layout(Layout::left_to_right(Align::Center)),
    );
    control(&mut controls);
    let now = (controls.min_rect().size(), words.min_rect().height());
    if (now.0 - ctl).abs().max_elem() > 0.5 || (now.1 - copy_h).abs() > 0.5 {
        ui.data_mut(|d| d.insert_temp(id, now));
        ui.ctx().request_discard("a settings row was measured");
        ui.ctx().request_repaint();
    }
}
/// One setting: its name and what it does on the left, its control on the right.
pub(crate) fn row(ui: &mut Ui, key: &str, label: &str, about: &str, control: impl FnOnce(&mut Ui)) {
    let back = ui.painter().add(Shape::Noop);
    let top = ui.cursor().top();
    row_words(ui, key, label, about, control);
    if !crate::is_tv() {
        return;
    }
    // From the sofa a ring on a small control is easy to lose: its whole row lights too.
    let r = Rect::from_x_y_ranges(
        ui.max_rect().x_range().expand(CARD_SIDE - 6.),
        top + 5.0..=ui.min_rect().bottom() - 5.,
    );
    let here = ui
        .memory(|m| m.focused())
        .and_then(|id| ui.ctx().read_response(id))
        .is_some_and(|f| r.contains(f.rect.center()));
    if here {
        let lit = egui::epaint::RectShape::filled(r, 12., white(0.09));
        ui.painter().set(back, lit);
    }
}
fn row_words(ui: &mut Ui, key: &str, label: &str, about: &str, control: impl FnOnce(&mut Ui)) {
    split(
        ui,
        key,
        15.,
        |ui| {
            ui.label(RichText::new(label).font(strong(15.)).color(WHITE));
            if !about.is_empty() {
                ui.add_space(4.);
                ui.label(
                    RichText::new(about)
                        .font(FontId::proportional(13.))
                        .line_height(Some(19.))
                        .color(GREY),
                );
            }
        },
        control,
    );
}
/// The line between two rows of a card, from edge to edge.
pub(crate) fn rule(ui: &mut Ui) {
    let (r, _) = ui.allocate_exact_size(vec2(ui.available_width(), 1.), Sense::hover());
    ui.painter()
        .rect_filled(r.expand2(vec2(CARD_SIDE, 0.)), 0, divider());
}
/// A darker panel let into the foot of a card, edge to edge: where something is added
/// rather than set.
pub(crate) fn drawer(ui: &mut Ui, add: impl FnOnce(&mut Ui)) {
    let back = ui.painter().add(Shape::Noop);
    let r = Frame::NONE
        .inner_margin(Margin {
            left: 0,
            right: 0,
            top: 18,
            bottom: 14,
        })
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            add(ui);
        })
        .response
        .rect;
    let r = Rect::from_min_max(
        pos2(r.left() - CARD_SIDE, r.top()),
        pos2(r.right() + CARD_SIDE, r.bottom() + CARD_FOOT),
    );
    ui.painter().set(
        back,
        egui::epaint::RectShape::filled(
            r,
            CornerRadius {
                nw: 0,
                ne: 0,
                sw: 16,
                se: 16,
            },
            C::from_black_alpha(56),
        ),
    );
}
/// A quiet centred message where a list would be: an icon, what is missing, how to
/// fill it, and one glass pill that leads there. Returns true when the pill is pressed.
pub(crate) fn empty_card(
    ui: &mut Ui,
    icon: &'static icons::Icon,
    head: &str,
    hint: &str,
    action: Option<(&str, &'static icons::Icon)>,
) -> bool {
    let back = ui.painter().add(Shape::Noop);
    let mut hit = false;
    let r = Frame::NONE
        .inner_margin(Margin::symmetric(24, 34))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.vertical_centered(|ui| {
                let (r, _) = ui.allocate_exact_size(Vec2::splat(30.), Sense::hover());
                icons::paint(ui.painter(), r, icon, GREY, false);
                ui.add_space(10.);
                ui.label(RichText::new(head).font(strong(16.)).color(WHITE));
                ui.add_space(4.);
                ui.label(RichText::new(hint).size(13.5).color(GREY));
                if let Some((label, icon)) = action {
                    ui.add_space(14.);
                    let it = Pill::new(label).icon(icon).size(Size::Small);
                    hit = activate(pill(ui, MIST, it));
                }
            });
        })
        .response
        .rect;
    ui.painter()
        .set(back, egui::epaint::RectShape::filled(r, 22, white(0.04)));
    rim(ui.painter(), r, 22., edge(), white(0.12), 1.);
    hit
}
/// A page's name in the display face with a quiet note at the far end of its line, or
/// under it when the two do not fit. `boxed` sets the note in a small capsule.
pub(crate) fn page_head(ui: &mut Ui, name: &str, note: &str, boxed: bool) {
    let w = ui.available_width();
    let title = ui.painter().layout_job(heading(name, display(32.), WHITE));
    let font = if boxed {
        strong(13.)
    } else {
        FontId::proportional(13.5)
    };
    let pad = if boxed { vec2(11., 4.) } else { Vec2::ZERO };
    let mut words = ui
        .painter()
        .layout_no_wrap(note.to_owned(), font.clone(), GREY);
    let fits = title.size().x + 16. + words.size().x + pad.x * 2. <= w;
    if !fits && !boxed {
        words = ui.painter().layout(note.to_owned(), font, GREY, w);
    }
    let size = words.size() + pad * 2.;
    let h = title.size().y;
    let tall = if fits || note.is_empty() {
        h
    } else {
        h + 8. + size.y
    };
    let (r, resp) = ui.allocate_exact_size(vec2(w, tall), Sense::hover());
    resp.widget_info(|| WidgetInfo::labeled(Role::Label, true, format!("{name}. {note}")));
    let p = ui.painter();
    p.galley(r.min, title, WHITE);
    if note.is_empty() {
        return;
    }
    let at = if fits {
        pos2(
            r.right() - size.x,
            r.top() + h - size.y - if boxed { 5. } else { 8. },
        )
    } else {
        pos2(r.left(), r.top() + h + 8.)
    };
    if boxed {
        p.rect_filled(Rect::from_min_size(at, size), 12., white(0.06));
    }
    p.galley(at + pad, words, GREY);
}
/// How far a download has come: a thin track with the lamp along the part that is here.
pub(crate) fn progress(ui: &mut Ui, part: Option<f32>) {
    let (r, _) = ui.allocate_exact_size(vec2(ui.available_width(), 3.), Sense::hover());
    let p = ui.painter();
    p.rect_filled(r, 1.5, white(0.08));
    if let Some(k) = part.filter(|k| *k > 0.) {
        let mut lit = r;
        lit.set_width(r.width() * k.clamp(0., 1.));
        p.rect_filled(lit, 1.5, MIST);
    }
}
/// A quiet message in the middle of the page: a mark, what happened, and what it means.
pub(crate) fn notice(ui: &mut Ui, icon: &'static icons::Icon, ink: C, head: &str, body: &str) {
    let width = ui.available_width().min(460.);
    ui.add_space(56.);
    let (r, _) = ui.allocate_exact_size(vec2(ui.available_width(), 30.), Sense::hover());
    icons::paint(
        ui.painter(),
        Rect::from_center_size(r.center(), Vec2::splat(24.)),
        icon,
        ink,
        false,
    );
    centred(ui, head, FontId::proportional(15.), ink, width);
    if !body.is_empty() {
        centred(
            ui,
            body,
            FontId::proportional(14.),
            GREY.gamma_multiply(0.78),
            width,
        );
    }
    ui.add_space(6.);
}
/// The name of a section, set close above what it names.
pub(crate) fn named(ui: &mut Ui, icon: &'static icons::Icon, name: &str, count: Option<usize>) {
    let keep = std::mem::replace(&mut ui.spacing_mut().item_spacing.y, 4.);
    group(ui, Some(icon), name, count);
    ui.spacing_mut().item_spacing.y = keep;
}
/// The name of a group with the room the page keeps above and below it.
pub(crate) fn section(
    ui: &mut Ui,
    above: f32,
    icon: &'static icons::Icon,
    name: &str,
    count: Option<usize>,
    below: f32,
) -> Response {
    ui.add_space(above);
    let head = group(ui, Some(icon), name, count);
    ui.add_space(below);
    head
}
/// Where names of the given widths go when they flow in rows no wider than `limit`, `gap`
/// apart: each one's offset, and the height they take (`row` a line, `below` between lines).
pub(crate) fn flow(widths: &[f32], limit: f32, gap: f32, row: f32, below: f32) -> (Vec<Vec2>, f32) {
    let (mut x, mut y) = (0_f32, 0_f32);
    let mut at = Vec::with_capacity(widths.len());
    for w in widths {
        if x > 0. && x + w > limit {
            x = 0.;
            y += row + below;
        }
        at.push(vec2(x, y));
        x += w + gap;
    }
    (at, if widths.is_empty() { 0. } else { y + row })
}
/// The crew as a definition list that flows: each job as wide as its names, taking a
/// new row when the next would not fit. Laid out by hand so a narrow screen wraps whole
/// entries instead of squeezing the last one into a sliver. Every name is a link (underlined
/// under the hand, ringed under the remote) that asks for a search for that person; the one
/// pressed is returned.
pub(crate) fn makers(
    ui: &mut Ui,
    width: f32,
    rows: &[(String, Vec<String>)],
) -> (Response, Option<String>) {
    struct Block {
        at: Vec2,
        role: Arc<Galley>,
        names: Vec<(Vec2, Arc<Galley>, String)>,
    }
    let p = ui.painter().clone();
    let limit = width.min(380.);
    let (mut x, mut y, mut tall) = (0_f32, 0_f32, 0_f32);
    let mut set: Vec<Block> = vec![];
    for (job, names) in rows {
        let role = one(&p, say(job), strong(12.5), GREY, limit);
        let galleys: Vec<Arc<Galley>> = names
            .iter()
            .map(|n| one(&p, n, strong(14.5), WHITE, limit))
            .collect();
        let widths: Vec<f32> = galleys.iter().map(|g| g.size().x).collect();
        let line = galleys.first().map_or(0., |g| g.size().y);
        let (offsets, high) = flow(&widths, limit, 10., line, 4.);
        let wide = offsets
            .iter()
            .zip(&widths)
            .map(|(o, w)| o.x + w)
            .fold(role.size().x, f32::max);
        let size = vec2(wide, role.size().y + 4. + high);
        if x > 0. && x + size.x > width {
            x = 0.;
            y += tall + 14.;
            tall = 0.;
        }
        let names = offsets
            .into_iter()
            .zip(galleys)
            .zip(names)
            .map(|((o, g), n)| (o, g, n.clone()))
            .collect();
        set.push(Block {
            at: vec2(x, y),
            role,
            names,
        });
        x += size.x + 36.;
        tall = tall.max(size.y);
    }
    let (r, resp) = ui.allocate_exact_size(vec2(width, y + tall), Sense::hover());
    resp.widget_info(|| {
        let said = rows
            .iter()
            .map(|(job, names)| format!("{} {}", say(job), names.join(", ")))
            .collect::<Vec<_>>()
            .join(". ");
        WidgetInfo::labeled(Role::Label, true, said)
    });
    let mut asked = None;
    if ui.is_rect_visible(r) {
        for (i, block) in set.into_iter().enumerate() {
            let under = block.role.size().y + 4.;
            let origin = r.min + block.at;
            p.galley(origin, block.role, GREY);
            for (off, galley, name) in block.names {
                let rect = Rect::from_min_size(origin + vec2(0., under) + off, galley.size());
                let link = ui.interact(
                    rect.expand2(vec2(5., 2.)),
                    Id::unique(("maker", i, name.as_str())),
                    Sense::click(),
                );
                link.widget_info(|| {
                    WidgetInfo::labeled(Role::Button, true, tr!("Search for {name}"))
                });
                p.galley(rect.min, galley, WHITE);
                if link.hovered() {
                    p.hline(
                        rect.x_range(),
                        rect.bottom() - 1.,
                        Stroke::new(1.0_f32, C::from_rgb(242, 239, 234).gamma_multiply(0.5)),
                    );
                }
                if link.has_focus() {
                    ring(&p, rect.expand2(vec2(4., 2.)), 6.);
                }
                if activate(link) {
                    asked = Some(name);
                }
            }
        }
    }
    (resp, asked)
}
/// One line of the Details card: what it is on the left, the fact on the right. A
/// `link` makes the fact a press that opens it in the browser.
pub(crate) fn fact(ui: &mut Ui, first: bool, label: &str, value: &str, link: Option<&str>) {
    let w = ui.available_width();
    let p = ui.painter().clone();
    let name = p.layout_no_wrap(label.to_owned(), FontId::proportional(13.), GREY);
    let mut job = egui::text::LayoutJob::simple(
        value.to_owned(),
        strong(14.5),
        WHITE,
        (w - name.size().x - 24.).max(96.),
    );
    job.halign = Align::RIGHT;
    let told = p.layout_job(job);
    let h = (told.size().y + 26.).max(46.);
    let (r, resp) = ui.allocate_exact_size(vec2(w, h), Sense::hover());
    resp.widget_info(|| WidgetInfo::labeled(Role::Label, true, format!("{label}: {value}")));
    if !first {
        p.hline(r.x_range(), r.top(), Stroke::new(1.0_f32, divider()));
    }
    let size = told.size();
    let at = pos2(r.right(), r.center().y - size.y / 2.);
    p.galley(
        pos2(r.left(), r.center().y - name.size().y / 2.),
        name,
        GREY,
    );
    p.galley(at, told, WHITE);
    let Some(url) = link else {
        return;
    };
    let words = Rect::from_min_size(pos2(at.x - size.x, at.y), size);
    let press = ui.interact(
        words.expand2(vec2(6., 8.)),
        Id::unique(("details-link", label)),
        Sense::click(),
    );
    press.widget_info(|| WidgetInfo::labeled(Role::Link, true, value));
    let lit = press.hovered() || press.has_focus();
    p.hline(
        words.x_range(),
        words.bottom() + 1.,
        Stroke::new(1.0_f32, WHITE.gamma_multiply(if lit { 0.9 } else { 0.3 })),
    );
    if press.has_focus() {
        ring(&p, words.expand2(vec2(6., 3.)), 8.);
    }
    if activate(press.tip(tr!("Opens in your browser"))) {
        crate::open_external(url);
    }
}

// ---------------------------------------------------------------------------------------
// Tooltips (Flutter's `VeyloTooltip`): dark glass, radius 10, a 1 px edge, a soft shadow and
// 12.5 px semibold pearl words, wrapped to fit the window. None after a touch.

/// Fill of a tooltip: `rgba(16,17,22,0.94)`.
const TIP_FILL: C = C::from_rgba_premultiplied(15, 16, 21, 240);
/// How long the pointer rests before a tooltip shows (Flutter waits 380 ms).
const TIP_WAIT: f32 = 0.38;
/// The widest a tooltip may be in a window `screen` points wide: 360, and never closer than
/// 12 points to either edge.
pub(crate) fn tip_width(screen: f32) -> f32 {
    (screen - 24.).clamp(48., 360.)
}
/// The look every tooltip shares, set once with the rest of the style. egui draws its own
/// tooltips (`on_hover_text`) in `Frame::popup`, which reads these.
pub(crate) fn tip_style(s: &mut Style) {
    s.visuals.window_fill = TIP_FILL;
    s.visuals.window_stroke = Stroke::new(1.0_f32, edge());
    s.visuals.menu_corner_radius = 10.into();
    s.visuals.popup_shadow = epaint::Shadow {
        offset: [0, 4],
        blur: 14,
        spread: 0,
        color: C::from_black_alpha(128),
    };
    s.spacing.menu_margin = Margin::symmetric(10, 6);
    s.spacing.tooltip_width = 360.;
    s.interaction.tooltip_delay = TIP_WAIT;
    s.interaction.show_tooltips_only_when_still = false;
}
/// Keep tooltips inside the window and away from fingers: called once a frame, it changes
/// the style only when the window's width or the hand in use changed.
pub(crate) fn tip_fit(ctx: &Context) {
    let width = tip_width(ctx.content_rect().width());
    // egui has no switch for tooltips; after a touch the wait is made endless instead.
    let wait = if hand(ctx) == Hand::Touch {
        1.0e6
    } else {
        TIP_WAIT
    };
    let style = ctx.global_style();
    if style.spacing.tooltip_width != width || style.interaction.tooltip_delay != wait {
        ctx.all_styles_mut(|s| {
            s.spacing.tooltip_width = width;
            s.interaction.tooltip_delay = wait;
        });
    }
}
/// The words of a tooltip, wrapped at the width that fits the window.
fn tip_words(ui: &mut Ui, text: &str) {
    ui.set_max_width(ui.spacing().tooltip_width);
    ui.add(Label::new(RichText::new(text).font(strong(12.5)).color(WHITE)).wrap());
}
/// The dark room a film opens in covers the window, or no longer (told once a frame).
pub(crate) fn curtain(ctx: &Context, down: bool) {
    ctx.data_mut(|d| d.insert_temp(Id::unique("curtain"), down));
}
/// Whether controls say what they are: not to a finger, and not from under the curtain, where
/// nobody sees them.
fn hints(ctx: &Context) -> bool {
    let covered = ctx.data(|d| d.get_temp(Id::unique("curtain")));
    !covered.unwrap_or(false) && hand(ctx) != Hand::Touch
}
/// `on_hover_text` in the app's own words: the shared glass look, never after a touch.
pub(crate) trait Tip {
    fn tip(self, text: impl AsRef<str>) -> Self;
}
impl Tip for Response {
    fn tip(self, text: impl AsRef<str>) -> Self {
        if !hints(&self.ctx) {
            return self;
        }
        self.on_hover_ui(|ui| tip_words(ui, text.as_ref()))
    }
}

/// A tooltip centred under (or, near the bottom edge, over) its control.
/// It appears after the pointer rests on the control or when it has focus.
pub(crate) fn orb_tip(ui: &egui::Ui, resp: &egui::Response, r: egui::Rect, tip: &str) {
    if tip.is_empty() || !hints(ui.ctx()) {
        return;
    }
    let ctx = ui.ctx();
    let key = resp.id.with("tip-since");
    let now = ctx.input(|i| i.time);
    let show = if resp.has_focus() {
        true
    } else if resp.hovered() {
        // (Asked before: the context has one lock for all.)
        let pressed = resp.clicked();
        let since = ctx.data_mut(|d| {
            let since = d.get_temp_mut_or_insert_with(key, || now);
            if pressed {
                // Who pressed it knows what it does; what it opened is not to be hidden.
                *since = f64::INFINITY;
            }
            *since
        });
        let wait = 0.35 - (now - since);
        if wait > 0. && wait.is_finite() {
            ctx.request_repaint_after_secs(wait as f32);
        }
        wait <= 0.
    } else {
        ctx.data_mut(|d| d.remove::<f64>(key));
        false
    };
    if !show {
        return;
    }
    let screen = ctx.content_rect();
    let below = r.bottom() + 40. <= screen.bottom();
    let (pivot, at) = if below {
        (
            egui::Align2::CENTER_TOP,
            egui::pos2(r.center().x, r.bottom() + 6.),
        )
    } else {
        (
            egui::Align2::CENTER_BOTTOM,
            egui::pos2(r.center().x, r.top() - 6.),
        )
    };
    egui::Area::new(resp.id.with("tip"))
        .order(egui::Order::Tooltip)
        .pivot(pivot)
        .fixed_pos(at)
        .constrain_to(screen.shrink(12.))
        .interactable(false)
        .show(ctx, |ui| {
            egui::Frame::popup(ui.style()).show(ui, |ui| tip_words(ui, tip));
        });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(key: egui::Key, pressed: bool) -> egui::Event {
        egui::Event::Key {
            key,
            physical_key: None,
            pressed,
            repeat: false,
            modifiers: Default::default(),
        }
    }

    /// Regression: on a television the hooks take Up/Down before the page sees them, so once
    /// a pointer event made the page think a mouse was in hand, the remote never set it back
    /// and the page stopped following the focus (TV Settings walked off the screen).
    #[test]
    fn a_remote_press_taken_by_the_television_still_puts_keys_in_hand() {
        let ctx = Context::default();
        ctx.data_mut(|d| d.insert_temp(Id::unique(HAND), Hand::Mouse));
        keys_taken(&ctx, &[key(egui::Key::ArrowLeft, false)]);
        assert!(hand(&ctx) == Hand::Mouse, "a release alone says nothing");
        keys_taken(&ctx, &[egui::Event::PointerMoved(Pos2::ZERO)]);
        assert!(hand(&ctx) == Hand::Mouse);
        keys_taken(&ctx, &[key(egui::Key::ArrowDown, true)]);
        assert!(hand(&ctx) == Hand::Keys);
    }

    #[test]
    fn a_touch_in_the_same_frame_is_not_a_remote() {
        let touch = egui::Event::Touch {
            device_id: egui::TouchDeviceId(0),
            id: egui::TouchId(0),
            phase: egui::TouchPhase::Move,
            pos: Pos2::ZERO,
            force: None,
        };
        assert!(!arrow_pressed(&[touch, key(egui::Key::ArrowUp, true)]));
        assert!(arrow_pressed(&[key(egui::Key::Tab, true)]));
        assert!(!arrow_pressed(&[key(egui::Key::Enter, true)]));
    }

    /// Regression: on a phone, three buttons or a five-word switch on a settings row ran past
    /// the right edge and took the whole card with them.
    #[test]
    fn settings_rows_stay_inside_a_phone() {
        let ctx = Context::default();
        crate::app::setup_fonts_for_tests(&ctx);
        frame(&ctx, 0., |_| {});
        // The room inside a card at 390, 360 and 320 points, and in a narrow window.
        for w in [326., 296., 256., 530.] {
            let mut at = (0., 0.);
            // Twice: a wide row is laid out by the sizes of the frame before.
            for t in [0.1, 0.2, 0.3] {
                frame(&ctx, t, |ui| {
                    let room = Rect::from_min_size(ui.max_rect().min, vec2(w, 600.));
                    let mut ui = ui.new_child(UiBuilder::new().max_rect(room));
                    let ui = &mut ui;
                    split(
                        ui,
                        "provider",
                        14.,
                        |ui| drop(ui.label("Add-on")),
                        |ui| {
                            ui.spacing_mut().item_spacing.x = 8.;
                            for word in ["Configure", "Update 12.10.3", "Remove"] {
                                let it = Pill::new(word).icon(&icons::TRASH).size(Size::Small);
                                pill(ui, MIST, it);
                            }
                        },
                    );
                    row(ui, "boost", "Dialogue boost", "", |ui| {
                        let words = ["Off", "+3 dB", "+6 dB", "+9 dB", "+12 dB"];
                        segmented(ui, "boost", &words, 2, true);
                    });
                    at = (ui.min_rect().right(), room.right());
                });
            }
            assert!(at.0 <= at.1 + 0.5, "{w}: {} past {}", at.0, at.1);
        }
    }

    #[test]
    fn a_scoped_pill_wraps_instead_of_running_past_the_edge() {
        let ctx = Context::default();
        // The app's own faces are registered by `view::setup`; the default ones stand in.
        let mut fonts = FontDefinitions::default();
        let faces = fonts.families[&FontFamily::Proportional].clone();
        fonts
            .families
            .insert(FontFamily::Name("Strong".into()), faces);
        ctx.set_fonts(fonts);
        frame(&ctx, 0., |_| {});
        let mut seen = (0., 0., 0., 0.);
        frame(&ctx, 0.1, |ui| {
            egui::CentralPanel::default().show(ui, |ui| {
                let wide = Pill::new("A label long enough").size(Size::Small);
                let w = wide.width(ui);
                // Room for two pills and half of a third.
                let room = Rect::from_min_size(ui.max_rect().min, vec2(w * 2.5, 200.));
                let edge = room.right();
                let mut ui = ui.new_child(UiBuilder::new().max_rect(room));
                ui.horizontal_wrapped(|ui| {
                    pill(ui, MIST, wide);
                    let second = pill(ui, MIST, wide).rect;
                    pill_if(ui, false, MIST, wide);
                    let all = ui.min_rect();
                    seen = (second.height(), all.height(), all.right(), edge);
                });
            });
        });
        let (one_line, rows, right, edge) = seen;
        assert!(
            rows > one_line * 1.5,
            "the third pill stayed on the first line: {seen:?}"
        );
        assert!(
            right <= edge + 0.5,
            "the row ran past its edge: {right} > {edge}"
        );
    }
    /// Runs one frame of a headless egui at `time` seconds; true when it asked for another.
    fn frame(ctx: &Context, time: f64, f: impl FnMut(&mut Ui)) -> bool {
        let input = RawInput {
            time: Some(time),
            ..Default::default()
        };
        let out = crate::run_headless(ctx, input, f);
        out.repaint_delay < Duration::from_secs(1)
    }

    /// A headless egui past its start-up frames (egui asks for a few while it settles).
    fn quiet() -> Context {
        let ctx = Context::default();
        let mut t = -1.;
        while frame(&ctx, t, |_| {}) {
            t += 0.01;
            assert!(t < 0., "egui never went quiet");
        }
        ctx
    }

    /// A pointer resting on a control shows its tip in the shared look, within the window;
    /// after a touch it shows none.
    #[test]
    fn a_resting_pointer_shows_the_tip_but_a_finger_does_not() {
        let run = |touch: bool, covered: bool| {
            let ctx = Context::default();
            curtain(&ctx, covered);
            // The app's own faces are registered by `view::setup`; the default ones stand in.
            let mut fonts = FontDefinitions::default();
            let faces = fonts.families[&FontFamily::Proportional].clone();
            fonts
                .families
                .insert(FontFamily::Name("Strong".into()), faces);
            ctx.set_fonts(fonts);
            ctx.all_styles_mut(tip_style);
            if touch {
                ctx.data_mut(|d| d.insert_temp(Id::unique(HAND), Hand::Touch));
            }
            let at = pos2(30., 20.);
            let mut open = false;
            let mut t = 0.;
            for events in [vec![Event::PointerMoved(at)], vec![], vec![], vec![]] {
                let _ = crate::run_headless(
                    &ctx,
                    RawInput {
                        time: Some(t),
                        events,
                        ..Default::default()
                    },
                    |ui| {
                        let ctx = &ui.ctx().clone();
                        tip_fit(ctx);
                        CentralPanel::default().show(ui, |ui| {
                            let r = ui.button("A control").tip(
                                "Words long enough to need wrapping in a narrow window, many words",
                            );
                            orb_tip(ui, &r, r.rect, "The hint of a round button");
                            let round = LayerId::new(Order::Tooltip, r.id.with("tip"));
                            let round = ui.memory(|m| m.areas().is_visible(&round));
                            assert_eq!(round, r.is_tooltip_open(), "both kinds alike");
                            open = r.is_tooltip_open();
                        });
                    },
                );
                t += 0.5;
            }
            open
        };
        assert!(run(false, false), "a mouse sees the tip");
        assert!(!run(true, false), "a finger does not");
        // The player's button for the next episode is still under the pointer when the dark room
        // comes over it.
        assert!(!run(false, true), "nor does who looks at the curtain");
    }
    /// Regression: the Library wrote down at its end what it had read at its start. What a row of
    /// downloads inside it had asked was gone at once: none could be cancelled or deleted.
    #[test]
    fn a_part_of_a_page_leaves_what_one_inside_it_asks() {
        let ctx = Context::default();
        let is = |what: Option<&str>| assert_eq!(armed(&ctx).as_deref(), what);
        let was = armed(&ctx);
        arm(&ctx, Some("cancel-download:x".into()));
        rearm(&ctx, was.clone(), was);
        is(Some("cancel-download:x"));
        // Its own controls arm, and take back.
        rearm(&ctx, armed(&ctx), Some("forget:y".into()));
        is(Some("forget:y"));
        rearm(&ctx, armed(&ctx), None);
        is(None);
    }
    #[test]
    fn a_tooltip_fits_the_window() {
        assert_eq!(tip_width(1440.), 360.);
        assert_eq!(tip_width(390.), 360.);
        assert_eq!(tip_width(360.), 336.);
        assert_eq!(tip_width(300.), 276.);
        // Never so narrow that a word cannot stand.
        assert_eq!(tip_width(10.), 48.);
    }
    #[test]
    fn easing_lands_exactly() {
        assert_eq!(ease_out(0.), 0.);
        assert_eq!(ease_out(1.), 1.);
        assert_eq!(ease_out(7.), 1.);
        assert_eq!(ease_out(f32::NAN), 1.);
        // Ease-out: well past half-way at half time, and always rising.
        assert!(ease_out(0.5) > 0.8);
        let mut last = 0.;
        for i in 1..=20 {
            let v = ease_out(i as f32 / 20.);
            assert!(v >= last);
            last = v;
        }
    }

    #[test]
    fn lift_rises_to_the_spec_and_a_press_sinks() {
        assert_eq!(lift_scale(0., 0.), 1.);
        assert!((lift_scale(1., 0.) - 1.048).abs() < 1e-6);
        assert!((lift_scale(1., 1.) - 0.97).abs() < 1e-6);
        assert!((lift_scale(0., 1.) - 0.97).abs() < 1e-6);
        assert!(lift_scale(0.5, 0.) > 1. && lift_scale(0.5, 0.) < 1.048);
    }

    #[test]
    fn glides_land_on_their_target() {
        assert_eq!(glide_at(0., 10., 0., 0.28), (0., false));
        let (mid, done) = glide_at(0., 10., 0.14, 0.28);
        assert!(!done && mid > 5. && mid < 10.);
        assert_eq!(glide_at(0., 10., 0.28, 0.28), (10., true));
        assert_eq!(glide_at(0., 10., 5., 0.28), (10., true));
        assert_eq!(glide_at(3., 3., 0., 0.28), (3., true));
        assert_eq!(glide_at(0., 10., 0.1, 0.), (10., true));
    }

    #[test]
    fn a_glide_stops_asking_for_frames_once_it_lands() {
        let ctx = quiet();
        let id = Id::unique("tab");
        let mut v = 0.;
        // First sight: it is where it is, and nothing moves.
        assert!(!frame(&ctx, 0., |c| v = glide(c, id, 52., 0.28)));
        assert_eq!(v, 52.);
        assert!(!frame(&ctx, 0.1, |c| v = glide(c, id, 52., 0.28)));
        // Aimed elsewhere it moves, and asks for frames while it does.
        assert!(frame(&ctx, 1.0, |c| v = glide(c, id, 140., 0.28)));
        assert_eq!(v, 52.);
        assert!(frame(&ctx, 1.1, |c| v = glide(c, id, 140., 0.28)));
        assert!(v > 52. && v < 140.);
        // Then it lands exactly (egui gives every request one trailing frame)...
        frame(&ctx, 1.3, |c| v = glide(c, id, 140., 0.28));
        assert_eq!(v, 140.);
        // ...and the screen goes quiet.
        assert!(!frame(&ctx, 1.32, |c| v = glide(c, id, 140., 0.28)));
        assert_eq!(v, 140.);
        assert!(!frame(&ctx, 5.0, |c| v = glide(c, id, 140., 0.28)));
        assert_eq!(v, 140.);
    }

    #[test]
    fn a_lift_settles_and_goes_quiet() {
        let ctx = quiet();
        let id = Id::unique("poster");
        let mut s = 0.;
        assert!(!frame(&ctx, 0., |c| s = lift(c, id, false, false)));
        assert_eq!(s, 1.);
        // Under the hand it rises over 280 ms, asking for frames...
        assert!(frame(&ctx, 0.1, |c| s = lift(c, id, true, false)));
        assert!(frame(&ctx, 0.2, |c| s = lift(c, id, true, false)));
        assert!(s > 1. && s < LIFT);
        let mut t = 0.2;
        let mut quiet = false;
        while t < 1. && !quiet {
            t += 1. / 60.;
            quiet = !frame(&ctx, t, |c| s = lift(c, id, true, false));
        }
        // ...and then stands still at exactly the lift, with no more frames.
        assert!(quiet && (s - LIFT).abs() < 1e-6, "{s} at {t}");
        assert!(!frame(&ctx, 3., |c| s = lift(c, id, true, false)));
    }

    #[test]
    fn touch_and_android_never_lift_posters() {
        assert!(!lifts(Hand::Touch));
        assert_eq!(lifts(Hand::Mouse), !cfg!(target_os = "android"));
        let ctx = Context::default();
        ctx.data_mut(|d| d.insert_temp(Id::unique(HAND), Hand::Touch));
        assert_eq!(lift(&ctx, Id::unique("p"), true, true), 1.);
        assert_eq!(lift(&ctx, Id::unique("p"), true, false), 1.);
    }
    #[test]
    fn shelf_pages_clamp_and_show_arrows_only_with_more() {
        assert_eq!(shelf_target(0., 1000., 3000., 1.), 750.);
        assert_eq!(shelf_target(1500., 1000., 3000., 1.), 2000.);
        assert_eq!(shelf_target(300., 1000., 3000., -1.), 0.);
        assert_eq!(shelf_target(0., 1000., 800., 1.), 0.);
        assert_eq!(shelf_more(0., 1000., 3000.), (false, true));
        assert_eq!(shelf_more(500., 1000., 3000.), (true, true));
        assert_eq!(shelf_more(2000., 1000., 3000.), (true, false));
        assert_eq!(shelf_more(0., 1000., 900.), (false, false));
    }
    #[test]
    fn nothing_moves_when_still() {
        let ctx = quiet();
        let (id, tab) = (Id::unique("poster"), Id::unique("tab"));
        let (mut s, mut v) = (0., 0.);
        assert!(!frame(&ctx, 0., |c| {
            set_still(c, true);
            v = glide(c, tab, 52., 0.28);
        }));
        for t in [0.5, 0.51, 0.6] {
            let asked = frame(&ctx, t, |c| {
                assert!(still(c));
                s = lift(c, id, true, true);
                v = glide(c, tab, 140., 0.28);
            });
            assert!(!asked, "still motion asked for a frame at {t}");
            assert_eq!((s, v), (1., 140.));
        }
    }

    #[test]
    fn switch_toggles_with_click_enter_and_space_and_reports_checkbox_info() {
        let ctx = Context::default();
        let mut on = false;
        let mut id = Id::NULL;
        let mut rect = Rect::ZERO;
        let run = |events: Vec<Event>, on: &mut bool, id: &mut Id, rect: &mut Rect| {
            crate::run_headless(
                &ctx,
                RawInput {
                    events,
                    ..Default::default()
                },
                |ui| {
                    egui::CentralPanel::default().show(ui, |ui| {
                        let resp = switch(ui, "night-mode", "Night mode", *on);
                        *id = resp.id;
                        *rect = resp.rect;
                        if activate(resp) {
                            *on = !*on;
                        }
                    });
                },
            )
        };
        run(vec![], &mut on, &mut id, &mut rect);
        assert!(!on);
        assert!(
            rect.height() >= 44.,
            "touch target height {}",
            rect.height()
        );

        // Pointer click toggles it on and emits Checkbox widget info with name and state.
        let at = rect.center();
        let press = |pressed| Event::PointerButton {
            pos: at,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: Modifiers::NONE,
        };
        run(vec![Event::PointerMoved(at)], &mut on, &mut id, &mut rect);
        run(vec![press(true)], &mut on, &mut id, &mut rect);
        let out = run(vec![press(false)], &mut on, &mut id, &mut rect);
        assert!(on, "click toggles switch on");
        let clicked = out.platform_output.events.iter().find_map(|e| match e {
            egui::output::OutputEvent::Clicked(info) => Some(info),
            _ => None,
        });
        let info = clicked.expect("checkbox widget_info on click");
        assert_eq!(info.role, egui::Role::CheckBox);
        assert_eq!(info.label.as_deref(), Some("Night mode"));
        assert_eq!(info.selected, Some(false));

        // Focus + Enter toggles it off.
        ctx.memory_mut(|m| m.request_focus(id));
        run(vec![], &mut on, &mut id, &mut rect);
        let key_ev = |key, pressed| Event::Key {
            key,
            physical_key: None,
            pressed,
            repeat: false,
            modifiers: Modifiers::NONE,
        };
        run(vec![key_ev(Key::Enter, true)], &mut on, &mut id, &mut rect);
        assert!(!on, "Enter toggles focused switch off");

        // Focus + Space toggles it back on.
        run(vec![key_ev(Key::Space, true)], &mut on, &mut id, &mut rect);
        assert!(on, "Space toggles focused switch on");
    }

    #[test]
    fn switch_slides_and_goes_quiet_and_jumps_when_still() {
        let ctx = quiet();
        let mut on = false;
        let draw = |c: &mut Ui, on: bool| {
            egui::CentralPanel::default().show(c, |ui| {
                let _ = switch(ui, "slide-test", "Slide test", on);
            });
        };
        // Settle initial layout.
        let mut t = 0.0;
        while frame(&ctx, t, |c| draw(c, on)) {
            t += 0.01;
            assert!(t < 0.5, "switch never went quiet initially");
        }
        // Flipping asks for frames for ~0.18 s, then stops.
        on = true;
        let start = t + 0.1;
        assert!(frame(&ctx, start, |c| draw(c, on)));
        assert!(frame(&ctx, start + 0.09, |c| draw(c, on)));
        // Past 0.18 s + trailing frame it must go quiet.
        frame(&ctx, start + 0.25, |c| draw(c, on));
        assert!(
            !frame(&ctx, start + 0.30, |c| draw(c, on)),
            "switch kept repainting after landing"
        );
        assert!(!frame(&ctx, start + 2.0, |c| draw(c, on)));

        // Under Reduce motion / software GL (`still`), flipping asks for no animation frames.
        set_still(&ctx, true);
        on = false;
        assert!(
            !frame(&ctx, start + 3.0, |c| draw(c, on)),
            "still switch requested animation frame"
        );
    }
}
