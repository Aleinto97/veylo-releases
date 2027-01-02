pub(super) mod addon_link;
mod chrome;
pub(super) mod collection;
mod details;
pub(super) mod discovery;
mod left_at;
mod lights;
mod motion;
mod place;
mod prints;
mod search;
mod stage;
mod tv_confirm;
mod tv_dial;
mod tv_empty;
mod tv_home;
mod tv_kit;
mod tv_library;
mod tv_light;
mod tv_picks;
mod tv_place;
mod tv_pointer;
mod tv_search;
mod tv_settings;
mod tv_spine;
mod tv_title;
pub(crate) mod tvnav;
/// Play's episode for a series, also for the title page's prefetch in `app.rs`.
pub(super) use chrome::InFull;
pub(super) use stage::series_primary_cta;
/// The television's own screens: Channels, the spine and pointer mode (see their modules).
#[derive(Default)]
pub(in crate::app) struct Tv {
    pub channels: tv_home::Channels,
    pub spine: tv_spine::Spine,
    pub pointer: tv_pointer::Pointer,
    /// The one-time pointer note was considered this run.
    pub hinted: bool,
    /// The remote, for a page that moves its own focus (see `tv_kit::Keys`).
    pub keys: tv_kit::Keys,
    /// The remote before any page reads it.
    pub remote: tv_kit::Remote,
    /// The place on the open title page.
    pub title: tv_title::TitleNav,
    pub search: tv_search::SearchNav,
    pub settings: tv_settings::SettingsNav,
    /// A card's actions, or the Library's sort and filter, open at the right edge.
    pub menu: Option<tv_library::Menu>,
    pub library: tv_library::Opts,
    /// A setting's choices, open at the right edge.
    pub choice: Option<(tv_kit::ChoiceAsk, tv_kit::TvPanel)>,
    /// The sources drawer's place while it is open.
    pub sources: Option<tv_kit::TvPanel>,
    /// Picks' Rate, while it is open.
    pub rate: Option<tv_picks::Rate>,
    /// A confirmation in the middle of the screen.
    pub confirm: Option<tv_confirm::Confirm>,
    /// A card's action waiting on its confirmation.
    pub asking: Option<(tv_library::Act, Film, Option<tv_library::Saved>)>,
}
use super::*;
pub(super) use crate::glass::BLACK;
use crate::glass::*;
use crate::icons;
use crate::reward::{self, Reward};
use egui::{emath::GuiRounding as _, Color32 as C};
pub(super) use left_at::LeftAt;
pub(super) use lights::{Lights, Step as LightStep};
pub(super) use motion::Motion;
use motion::{Pane, Part};
pub(super) use prints::Prints;
pub(super) use tv_home::Shelf;
pub(super) use tv_pointer::Hold;
pub(super) use tv_title::TitleNav;
/// Entry for `App::raw_input_hook` (see `tvnav::swallow`).
pub(super) use tvnav::swallow as swallow_travel;
pub(super) fn setup(ctx: &Context) {
    let mut defs = FontDefinitions::default();
    // Static weights cut from two variable fonts (`tools/do.sh fonts`): egui cannot set a
    // variable font's weight.
    for (name, data) in [
        (
            "Outfit ExtraBold",
            include_bytes!("../../assets/Outfit-ExtraBold.ttf").as_slice(),
        ),
        (
            "Outfit Bold",
            include_bytes!("../../assets/Outfit-Bold.ttf").as_slice(),
        ),
        (
            "Inter Semibold",
            include_bytes!("../../assets/Inter-SemiBold.ttf").as_slice(),
        ),
        (
            "Inter",
            include_bytes!("../../assets/Inter-Medium.ttf").as_slice(),
        ),
    ] {
        defs.font_data
            .insert(name.into(), Arc::new(FontData::from_static(data)));
    }
    defs.families
        .get_mut(&FontFamily::Proportional)
        .unwrap()
        .insert(0, "Inter".into());
    for (family, face) in [
        ("Display", "Outfit ExtraBold"),
        ("Head", "Outfit Bold"),
        ("Strong", "Inter Semibold"),
    ] {
        let mut faces = defs.families[&FontFamily::Proportional].clone();
        faces.insert(0, face.into());
        defs.families.insert(FontFamily::Name(family.into()), faces);
    }
    ctx.set_fonts(defs);
    ctx.all_styles_mut(|s| {
        s.visuals = Visuals::dark();
        s.visuals.panel_fill = BLACK;
        s.animation_time = 0.155;
        s.visuals.text_cursor.stroke = Stroke::new(1.7_f32, MIST);
        // A blinking cursor asks for a frame twice a second for as long as a field has focus
        // (Search sat on it): a steady one lets the screen go idle.
        s.visuals.text_cursor.blink = false;
        s.visuals.faint_bg_color = C::from_rgb(18, 23, 29);
        s.visuals.widgets.noninteractive.bg_stroke = Stroke::new(1.0_f32, C::from_white_alpha(30));
        s.visuals.window_corner_radius = 6.into();
        s.visuals.window_stroke = Stroke::new(1.0_f32, C::from_white_alpha(34));
        s.visuals.extreme_bg_color = C::from_rgb(14, 18, 22);
        s.visuals.hyperlink_color = MIST;
        s.visuals.selection.stroke = Stroke::new(1.50_f32, MIST);
        s.visuals.widgets.hovered.bg_stroke = Stroke::new(1.50_f32, MIST);
        s.visuals.widgets.active.bg_stroke = Stroke::new(2.0_f32, MIST);
        s.visuals.widgets.inactive.bg_stroke = Stroke::NONE;
        s.visuals.widgets.inactive.weak_bg_fill = C::from_rgb(32, 38, 44);
        s.visuals.widgets.hovered.weak_bg_fill = C::from_rgb(53, 61, 67);
        s.visuals.window_fill = C::from_rgb(16, 21, 26);
        s.visuals.selection.bg_fill = C::from_rgb(21, 78, 70);
        s.visuals.override_text_color = Some(WHITE);

        // Scroll bars are overlays that appear while scrolling, not furniture.
        let mut bars = egui::style::ScrollStyle::floating();
        bars.bar_width = 5.;
        bars.floating_width = 2.;
        bars.floating_allocated_width = 0.;
        bars.dormant_handle_opacity = 0.;
        bars.dormant_background_opacity = 0.;
        bars.active_background_opacity = 0.;
        bars.interact_background_opacity = 0.;
        s.spacing.scroll = bars;
        s.spacing.item_spacing = vec2(10., 10.);
        s.spacing.interact_size.y = 34.;
        s.spacing.button_padding = vec2(12., 7.);
        s.text_styles
            .insert(TextStyle::Body, FontId::proportional(15.));
        s.text_styles.insert(TextStyle::Button, strong(14.));
        // Every tooltip wears the shared glass (see `glass::tip_style`).
        tip_style(s);
    });
    // What a screen's interval has room for, beside everything else, on the slowest of its kind, until it is known what
    // this one can do: a picture of the size of a television's screen comes in some frames instead of holding up one.
    let most = match (super::super::is_tv(), cfg!(target_os = "android")) {
        (true, _) | (_, true) => 2 << 20,
        _ => 4 << 20,
    };
    ctx.options_mut(|o| o.picture_bytes_a_frame = most);
    if super::super::is_tv() {
        // The floor of a television's zoom; `App::update` raises it to the screen's height
        // (see `tv_zoom`).
        ctx.set_zoom_factor(1.25);
        // A slow press is a press: what holding OK does is told apart in `tv_pointer`.
        ctx.options_mut(|o| o.input_options.max_click_duration = f64::INFINITY);
    }
    // A tap survives the same wander a touch scroll needs to start (Android's slop).
    if cfg!(target_os = "android") {
        ctx.options_mut(|o| o.input_options.max_click_dist = crate::touch::SLOP);
    }
}
/// Keyboard and remote focus on a control that draws itself: the same pearl ring the
/// shared pills and orbs wear. A wide shape is a card; a low one is a pill.
fn focus(p: &Painter, r: Rect, _lamp: C) {
    ring(p, r, (r.height() / 2.).min(14.));
}
/// On a television the remote can only travel between focus stops, so a section with
/// nothing to press gets one on its name: landing there brings the section into view.
fn landing(ui: &mut Ui, name: &Response, key: &str) {
    if !crate::is_tv() {
        return;
    }
    let r = name.rect;
    // Keyed by where it sits in the page, not by widget count, which changes as rows scroll out.
    let stop = ui.interact(
        r,
        Id::unique(("landing", key)),
        Sense::focusable_noninteractive(),
    );
    tvnav::note(&stop);
    if !stop.has_focus() {
        return;
    }
    let bar = Rect::from_min_max(
        pos2(r.left() - 14., r.top() + 2.),
        pos2(r.left() - 11., r.bottom() - 2.),
    );
    ui.painter().rect_filled(bar, 1, WHITE);
    let id = Id::unique(MOVED);
    if ui.data(|d| d.get_temp::<Id>(id)) == Some(stop.id) {
        let room = safe(ui.ctx()).height() * 0.7;
        let section = Rect::from_min_size(r.min - vec2(0., 36.), vec2(r.width(), room));
        ui.scroll_to_rect(section, Some(Align::Center));
        ui.data_mut(|d| d.remove::<Id>(id));
    }
}
const SEED: &str = "seed-focus";
fn btn(ui: &mut Ui, label: &str, on: bool) -> bool {
    action(ui, label, on, MIST, false)
}
/// The icon a familiar action carries (by its English word), so the same word looks the same
/// everywhere.
fn emblem(label: &str) -> Option<&'static icons::Icon> {
    Some(match label {
        "Details" => &icons::INFO,
        "Sources" => &icons::LAYERS,
        "Download" | "Downloaded" => &icons::DOWNLOAD,
        "Trailer" => &icons::CLAPPER,
        "Mark watched" | "Watched" | "Already watched" => &icons::EYE_OFF,
        "Retry" | "Try again" => &icons::REFRESH,
        "Search" => &icons::SEARCH,
        "Close" => &icons::CLOSE,
        _ => return None,
    })
}
/// A pill action, named in English (`word!`) and said in the viewer's language. `play` is the
/// screen's one primary action, filled with the film's lamp.
fn action(ui: &mut Ui, label: &str, on: bool, lamp: C, play: bool) -> bool {
    let compact = ui.ctx().content_rect().width() < 700.;
    let mut it = Pill::new(say(label)).on(on);
    if play {
        it = it.look(Look::Accent);
        if !compact {
            it = it.size(Size::Big);
        }
    } else if let Some(icon) = emblem(label) {
        it = it.icon(icon);
    }
    let resp = pill(ui, lamp, it);
    if play
        && ui
            .ctx()
            .data_mut(|d| d.remove_temp::<bool>(Id::unique(SEED)))
            .unwrap_or(false)
    {
        resp.request_focus();
    }
    activate(resp)
}
/// A filter or tab: a small pill, filled pearl when it is the chosen one.
fn tab(ui: &mut Ui, label: &str, on: bool) -> bool {
    let it = Pill::new(label)
        .size(Size::Small)
        .look(if on { Look::Solid } else { Look::Glass });
    activate(pill(ui, MIST, it))
}
fn feedback(ui: &mut Ui, of: &Film, action: Change, on: bool, lamp: C) -> bool {
    let kind = match action {
        Change::Saved => Reward::Drop,
        Change::Like => Reward::Sparks,
        _ => Reward::Sink,
    };
    let id = ui.make_persistent_id(("turned on", of.key(), kind as u8));
    let answer = reward::since_on(ui.ctx(), id, on).map(|t| (kind, t));
    let (icon, name) = match action {
        Change::Saved => (
            &icons::BOOKMARK,
            if on {
                tr!("Remove from saved")
            } else {
                tr!("Save")
            },
        ),
        Change::Like => (
            &icons::THUMB_UP,
            if on { tr!("Remove like") } else { tr!("Like") },
        ),
        _ => (
            &icons::THUMB_DOWN,
            if on {
                tr!("Undo dismissal")
            } else {
                tr!("Not for me")
            },
        ),
    };
    let look = if on { Look::Solid } else { Look::Glass };
    activate(orb(
        ui,
        lamp,
        icon,
        name,
        Orb {
            look,
            answer,
            ..Default::default()
        },
    ))
}
fn line(ui: &mut Ui, text: &str) {
    ui.label(RichText::new(text).size(14.).color(GREY));
}
fn title(ui: &mut Ui, text: &str) {
    ui.label(heading(text, display(32.), WHITE));
}
/// The page margin, by width.
fn gutter(ui: &Ui) -> f32 {
    let w = ui.available_width();
    if w <= 760. {
        20.
    } else if w <= 899. {
        40.
    } else {
        48.
    }
}
fn inset(ui: &mut Ui, f: impl FnOnce(&mut Ui)) {
    let m = gutter(ui) as i8;
    Frame::NONE
        .inner_margin(Margin::symmetric(m, 0))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            f(ui);
        });
}
fn clip(s: &str, n: usize) -> String {
    if s.chars().count() <= n {
        return s.to_string();
    }
    let head = s.chars().take(n).collect::<String>();
    format!(
        "{}…",
        head.rsplit_once(' ').map_or(head.as_str(), |(a, _)| a)
    )
}
fn text(p: &Painter, at: Pos2, s: &str, size: f32, c: C) {
    p.text(at, Align2::LEFT_CENTER, s, FontId::proportional(size), c);
}
/// A poster's width on this screen: the one width every shelf, grid and strip uses.
/// Flutter's two steps (140 up to 999 points wide, else 156) and a larger card for the
/// ten-foot screen.
fn poster_width(ui: &Ui) -> f32 {
    poster_width_for(ui.ctx().content_rect().width(), crate::is_tv())
}
fn poster_width_for(screen: f32, tv: bool) -> f32 {
    if tv {
        176.
    } else if screen <= 999. {
        140.
    } else {
        156.
    }
}
const POSTER_RADIUS: f32 = 12.;
/// What a poster takes beneath its artwork for one line of facts.
const CAPTION: f32 = 28.;
/// The height of the artwork.
fn poster_height(width: f32) -> f32 {
    (width * 1.5).round()
}
/// The size a poster is fetched at, one on all pages of a screen: for the largest it is drawn on a
/// shelf, under the hand.
fn poster_side(ctx: &Context) -> u32 {
    art::poster_size(poster_height(156.) * LIFT * ctx.pixels_per_point())
}
/// The height a whole card takes: room for the lift above and below the artwork, then
/// the line of facts.
fn card_height(width: f32) -> f32 {
    poster_height(width) + 8. + CAPTION
}
/// Space between two rows of cards in a grid: a line of facts is nearer to its own poster than to
/// the next row's.
const GRID_LEAD: f32 = 12.;
/// Space between two posters beside each other.
const BESIDE: f32 = 16.;
/// How many posters stand beside each other in a column this wide, and how wide each is then: about
/// as wide as on a shelf, and so that they fill the column.
fn grid_of(column: f32, usual: f32) -> (usize, f32) {
    let many = ((column + BESIDE) / (usual + BESIDE)).round().max(2.);
    let wide = ((column + BESIDE) / many - BESIDE).floor();
    (many as usize, wide)
}
/// Posters in as many columns as fit. Only the rows on screen are built.
fn poster_grid(ui: &mut Ui, name: &str, items: &[Film], mut card: impl FnMut(&mut Ui, &Film, f32)) {
    let w = ui.available_width();
    let (many, width) = grid_of(w, poster_width(ui));
    let gap = (w - width * many as f32) / (many - 1) as f32;
    let high = card_height(width);
    ui.scope(|ui| {
        ui.spacing_mut().item_spacing = vec2(gap, 0.);
        for (i, row) in items.chunks(many).enumerate() {
            let outer = Rect::from_min_size(ui.next_widget_position(), vec2(w, high + GRID_LEAD));
            if !ui.is_rect_visible(outer.expand(high)) {
                ui.allocate_space(outer.size());
                continue;
            }
            ui.push_id((name, i), |ui| {
                let size = outer.size();
                ui.allocate_ui_with_layout(size, Layout::left_to_right(Align::Min), |ui| {
                    for f in row {
                        card(ui, f, width);
                    }
                })
            });
            ui.add_space(GRID_LEAD);
        }
    });
}
/// Whether a poster is a BetterPosters picture: those are stamped with the genre, the
/// rating and badges ("In Theaters", "#3 Today", "Oscar Nominee") inside the image. The
/// catalogs name them by URL (`btttr.cc/poster/...`, `poster-q`, `poster-n`).
pub(super) fn tagged_poster(url: &str) -> bool {
    url.strip_prefix("https://")
        .or_else(|| url.strip_prefix("http://"))
        .is_some_and(|rest| rest.starts_with("btttr.cc/poster"))
}
/// The facts under a card: the year, and the listed score unless the picture already
/// shows one.
fn caption_facts(m: &Media) -> (&str, Option<&str>) {
    let score = if tagged_poster(&m.poster) {
        None
    } else {
        search::score_of(m)
    };
    (m.year.as_str(), score)
}
/// A dark-glass orb over card artwork (Info, Trash, Close), readable on bright frames.
#[allow(clippy::too_many_arguments)]
pub(super) fn card_orb(
    ui: &mut Ui,
    centre: Pos2,
    id: Id,
    icon: &'static icons::Icon,
    tip: &str,
    size: f32,
    glyph: f32,
) -> Response {
    let resp = ui
        .interact(
            Rect::from_center_size(centre, Vec2::splat(size.max(36.))),
            id,
            Sense::click(),
        )
        .on_hover_cursor(egui::CursorIcon::PointingHand);
    resp.widget_info(|| WidgetInfo::labeled(Role::Button, ui.is_enabled(), tip));
    let r = Rect::from_center_size(centre, Vec2::splat(size));
    if ui.is_rect_visible(r.expand(8.)) {
        let hot = warm(ui, id.with("hot"), resp.hovered() || resp.has_focus());
        let p = ui.painter();
        let bg = C::from_rgba_unmultiplied(10, 11, 15, (186. + 36. * hot) as u8);
        p.rect_filled(r, size * 0.5, bg);
        p.rect_stroke(
            r,
            size * 0.5,
            Stroke::new(1.0_f32, edge().lerp_to_gamma(sheen(), hot)),
            StrokeKind::Inside,
        );
        icons::paint(
            p,
            Rect::from_center_size(centre, Vec2::splat(glyph)),
            icon,
            WHITE,
            false,
        );
        if resp.has_focus() {
            ring(p, r, size * 0.5);
        }
    }
    orb_tip(ui, &resp, r, tip);
    resp
}

/// The buttons in a card's corner are parts of this id: "arm", "yes" and "keep".
pub(super) const CORNER: &str = "corner";
/// Whether a card shows the buttons in its corner without a pointer over it: a finger has nothing
/// to rest there, and with keys they are reached from the card with Tab, which takes the focus
/// from it first.
pub(super) fn corner_wanted(ui: &Ui, card: &Response) -> bool {
    let cid = card.id.with(CORNER);
    let holds = |part: &str| ui.memory(|m| m.has_focus(cid.with(part)));
    cfg!(target_os = "android")
        || card.has_focus()
        || card.lost_focus()
        || ["arm", "yes", "keep"].into_iter().any(holds)
        || ui.input(|i| i.any_touches())
}
/// Delete on a card in hand asks to remove it: the red button has the focus next.
pub(super) fn delete_pressed(ui: &Ui, card: &Response) -> bool {
    let pressed = card.has_focus() && ui.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Delete));
    if pressed {
        ui.memory_mut(|m| m.request_focus(card.id.with(CORNER).with("yes")));
    }
    pressed
}
/// What waited for a second press does not any more.
pub(super) fn disarm(ctx: &Context) {
    arm(ctx, None);
}
/// A compact red confirmation pill (`Remove`) placed directly over card artwork, inside `card`.
pub(super) fn card_danger_pill(
    ui: &mut Ui,
    card: Rect,
    right_top: Pos2,
    id: Id,
    label: &str,
) -> Response {
    let text = ui
        .painter()
        .layout_no_wrap(label.to_owned(), strong(12.5), C::WHITE);
    let h = 34.;
    let inner = 14. + 6. + text.size().x;
    let w = 12. + inner + 12.;
    // A long word goes under the keep button rather than off the card.
    let left = (right_top.x - w).max((card.left() + 6.).min(card.right() - w - 6.));
    let r = Rect::from_min_size(pos2(left, right_top.y), vec2(w, h));
    let r = if r.right() > right_top.x + 1. {
        r.translate(vec2(0., h + 8.))
    } else {
        r
    };
    let resp = ui
        .interact(r, id, Sense::click())
        .on_hover_cursor(egui::CursorIcon::PointingHand);
    resp.widget_info(|| WidgetInfo::labeled(Role::Button, true, tr!("Confirm: {label}")));
    if ui.is_rect_visible(r.expand(8.)) {
        let hot = warm(ui, id.with("hot"), resp.hovered() || resp.has_focus());
        let p = ui.painter();
        p.rect_filled(
            r,
            h * 0.5,
            DANGER.lerp_to_gamma(C::from_rgb(222, 66, 66), hot),
        );
        let x = r.center().x - inner * 0.5;
        icons::paint(
            p,
            Rect::from_center_size(pos2(x + 7., r.center().y), Vec2::splat(14.)),
            &icons::TRASH,
            C::WHITE,
            false,
        );
        p.galley_with_override_text_color(
            pos2(x + 20., r.center().y - text.size().y * 0.5),
            text,
            C::WHITE,
        );
        if resp.has_focus() {
            ring(p, r, h * 0.5);
        }
    }
    resp
}

/// Fewest films a shelf keeps once the ones an earlier shelf showed are taken out.
const SHELF_MIN: usize = 4;
/// The shelves in order with each film shown once, whichever add-on lists it: the first shelf to
/// list a film keeps it, and a shelf left with fewer than `min` films is dropped (its films stay
/// free for the shelves after it). A Top 10 is the ten it says it is: it stays whole, and takes
/// nothing from the others.
fn one_of_each(shelves: Vec<(String, Films)>, min: usize) -> Vec<(String, Films)> {
    let same_film = |m: &Media| (m.kind == "movie", brain::id(m));
    let mut seen: HashSet<(bool, String)> = HashSet::new();
    let mut out = Vec::with_capacity(shelves.len());
    for (name, films) in shelves {
        if backend::is_top_ten(&name) {
            out.push((name, films));
            continue;
        }
        let mut here: HashSet<(bool, String)> = HashSet::new();
        let fresh: Films = films
            .into_iter()
            .filter(|m| !seen.contains(&same_film(m)) && here.insert(same_film(m)))
            .collect();
        if fresh.len() >= min {
            seen.extend(here);
            out.push((name, fresh));
        }
    }
    out
}
/// The first catalog row that has anything left once the titles `hidden` (already on the
/// page, or already kept) are taken out.
fn consider_for_tonight<'a>(
    rows: impl Iterator<Item = &'a Films>,
    hidden: impl Fn(&Media) -> bool,
) -> Option<Films> {
    rows.map(|r| r.iter().filter(|m| !hidden(m)).cloned().collect::<Films>())
        .find(|r| !r.is_empty())
}
/// The two-step Remove/Unsave control a Library card can carry.
pub(super) struct Removal<'a> {
    pub card_id: &'a str,
    pub label: &'a str,
    pub armed: &'a mut Option<String>,
}
impl App {
    /// A shelf whose films are on their way: its name, and boxes where the posters will be.
    fn shelf_to_come(&mut self, ui: &mut Ui, name: &str) {
        ui.add_space(26.);
        ui.label(heading(name, head(20.), white(0.6)));
        ui.add_space(4.);
        let width = poster_width(ui);
        let posters = (ui.available_width() / (width + 16.)).ceil() as usize;
        shelf_scroll(ui, (name, "to come"), |ui| {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 16.;
                for _ in 0..posters {
                    let size = vec2(width, card_height(width));
                    let (r, _) = ui.allocate_exact_size(size, Sense::hover());
                    let size = vec2(width, poster_height(width));
                    let r = Rect::from_min_size(r.min + vec2(0., 4.), size);
                    ui.painter().rect_filled(r, POSTER_RADIUS, white(0.05));
                }
            });
        });
    }
    fn shelf(&mut self, ui: &mut Ui, name: &str, items: &[Film]) {
        if items.is_empty() {
            return;
        }
        ui.add_space(26.);
        ui.label(heading(name, head(20.), WHITE));
        ui.add_space(4.);
        let salt = (name, items[0].id.as_str());
        shelf_scroll(ui, salt, |ui| self.poster_row(ui, items));
    }
    /// The posters of a shelf beside each other. Those far from what is seen only take their room:
    /// of the others the keyboard finds the next ones, and the one it is on stays there.
    fn poster_row(&mut self, ui: &mut Ui, items: &[Film]) {
        /// So many are there beyond what is seen, and so many after them are fetched.
        const BEYOND: usize = 2;
        let (width, side) = (poster_width(ui), poster_side(ui.ctx()));
        let (high, step) = (card_height(width), width + BESIDE);
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = BESIDE;
            let screen = ui.ctx().content_rect();
            let at = ui.next_widget_position();
            let place = |x: f32| ((x - at.x) / step).max(0.) as usize;
            let first = place(screen.left()).saturating_sub(BEYOND);
            let last = (place(screen.right()) + 1 + BEYOND).min(items.len());
            let is_near = at.y < screen.bottom() + screen.height()
                && at.y + high > screen.top() - screen.height();
            let mut here = if is_near { first.min(last)..last } else { 0..0 };
            if let Some(on) = ui.memory(|m| m.focused()) {
                if let Some(i) = (0..items.len()).find(|i| ui.id_ahead(*i) == on) {
                    // (With those beside it: they are where the keyboard goes next.)
                    let its = i.saturating_sub(BEYOND)..(i + 1 + BEYOND).min(items.len());
                    here = match here.is_empty() {
                        true => its,
                        false => here.start.min(its.start)..here.end.max(its.end),
                    };
                }
            }
            let room = |ui: &mut Ui, many: usize| {
                if many > 0 {
                    ui.allocate_space(vec2(many as f32 * step - BESIDE, high));
                    ui.skip_ids(many - 1);
                }
            };
            room(ui, here.start);
            for f in &items[here.clone()] {
                self.poster(ui, f, width);
            }
            room(ui, items.len() - here.end);
            if is_near {
                let next = items[here.end..].iter().take(BEYOND);
                next.for_each(|f| self.art.ahead(f, side));
            }
        });
    }
    /// The poster card every page uses: the artwork with rounded corners and a thin rim,
    /// and one line of facts beneath it (never over the picture).
    fn poster(&mut self, ui: &mut Ui, f: &Film, width: f32) {
        self.poster_card(ui, f, width, None);
    }
    /// A poster card with an optional corner two-step Remove/Unsave control (Library grids).
    /// Returns `true` when the user confirmed the destructive action on this card.
    pub(super) fn poster_with_remove(
        &mut self,
        ui: &mut Ui,
        f: &Film,
        width: f32,
        card_id: &str,
        action_label: &str,
        armed: &mut Option<String>,
    ) -> bool {
        self.poster_card(
            ui,
            f,
            width,
            Some(Removal {
                card_id,
                label: action_label,
                armed,
            }),
        )
    }
    fn poster_card(
        &mut self,
        ui: &mut Ui,
        f: &Film,
        width: f32,
        mut remove: Option<Removal>,
    ) -> bool {
        let (outer, resp) = ui.allocate_exact_size(vec2(width, card_height(width)), Sense::click());
        if !ui.is_rect_visible(outer.expand(24.)) {
            reveal(&resp);
            // The next ones along the shelf, and the shelf below.
            self.art.ahead(f, poster_side(ui.ctx()));
            return false;
        }
        resp.widget_info(|| {
            WidgetInfo::labeled(
                Role::Button,
                true,
                format!("{}, {}", f.title(), f.meta_line(true)),
            )
        });
        let is_armed = remove
            .as_ref()
            .is_some_and(|r| r.armed.as_deref() == Some(r.card_id));
        let pointer_in = remove.is_some() && ui.is_enabled() && ui.rect_contains_pointer(outer);
        let raised = resp.hovered() || resp.has_focus() || pointer_in || is_armed;
        if resp.hovered() || resp.has_focus() {
            self.dwell(ui.ctx(), f);
        }
        let hot =
            ui.ctx()
                .animate_bool_with_time(resp.id.with("hot"), raised, ui.style().animation_time);
        // The card stands up under the hand or the remote and sinks a little when pressed
        // (still under Reduce motion and on software GL).
        let scale = lift(ui.ctx(), resp.id, raised, resp.is_pointer_button_down_on());
        let seat = Rect::from_min_size(outer.min + vec2(0., 4.), vec2(width, poster_height(width)));
        let r = Rect::from_center_size(seat.center(), seat.size() * scale);
        let from = motion::painted(ui.ctx(), ui.layer_id());
        let p = ui.painter();
        let size = poster_side(ui.ctx());
        let poster = self.art.poster(ui.ctx(), f, size).map(|(t, _)| t);
        let ink = C::from_black_alpha((70. + 70. * hot) as u8);
        art::seat(p, r, POSTER_RADIUS, (ink, 22, 10), poster.as_ref());
        let named = self.art.name_seen(ui.ctx(), f, size, poster.as_ref());
        if named > 0. {
            // No picture: the film's name, centred, in the display face at 60 % white.
            let ink = white(0.6 * named);
            let mut job = heading(&f.title(), head(18.), ink);
            job.wrap.max_width = (width - 24.).max(24.);
            job.wrap.max_rows = 4;
            job.halign = Align::Center;
            let name = p.layout_job(job);
            p.galley(
                pos2(r.center().x, r.center().y - name.size().y * 0.5),
                name,
                ink,
            );
        }
        if let Some(tex) = &poster {
            art::cover(p, r, tex, POSTER_RADIUS as u8);
        }
        let status = self.known(f);
        if backend::in_progress(&status) {
            let track = Rect::from_min_max(
                r.left_bottom() + vec2(10., -12.),
                r.right_bottom() + vec2(-10., -8.),
            );
            p.rect_filled(track, 2, white(0.22));
            let mut lit = track;
            lit.set_width(track.width() * backend::progress_fraction(&status) as f32);
            p.rect_filled(lit, 2, self.accent);
        }
        p.rect_stroke(
            r,
            POSTER_RADIUS,
            Stroke::new(1.0_f32, edge().lerp_to_gamma(white(0.42), hot)),
            StrokeKind::Inside,
        );
        if resp.has_focus() {
            ring(p, r, POSTER_RADIUS);
        }
        // One line under the card, the same height for every card in a row.
        let (year, score) = caption_facts(f);
        facts(
            p,
            pos2(outer.left() + 1., seat.bottom() + 19.),
            year,
            score,
            13.,
            width - 2.,
        );

        let mut confirmed = false;
        let mut corner_clicked = false;
        if let Some(remove) = remove.as_mut() {
            let show_corner = is_armed || pointer_in || corner_wanted(ui, &resp);
            if !is_armed && delete_pressed(ui, &resp) {
                *remove.armed = Some(remove.card_id.to_owned());
            }
            if show_corner {
                let cid = resp.id.with(CORNER);
                if is_armed {
                    let keep = card_orb(
                        ui,
                        pos2(r.right() - 24., r.top() + 24.),
                        cid.with("keep"),
                        &icons::CLOSE,
                        tr!("Keep"),
                        34.,
                        15.,
                    );
                    let yes = card_danger_pill(
                        ui,
                        r,
                        pos2(r.right() - 46., r.top() + 7.),
                        cid.with("yes"),
                        tr!("Remove"),
                    );
                    if sure(yes) {
                        confirmed = true;
                        corner_clicked = true;
                        *remove.armed = None;
                    } else if activate(keep) {
                        corner_clicked = true;
                        *remove.armed = None;
                    }
                } else {
                    let trash = card_orb(
                        ui,
                        pos2(r.right() - 24., r.top() + 24.),
                        cid.with("arm"),
                        &icons::TRASH,
                        remove.label,
                        34.,
                        15.,
                    );
                    if activate(trash) {
                        corner_clicked = true;
                        *remove.armed = Some(remove.card_id.to_owned());
                    }
                }
            }
        }
        let pressed = !corner_clicked && activate(resp);
        if pressed || self.motion.awaits(|| f.key()) {
            // Its page grows out of here, and folds back into it.
            let pane = Pane {
                rect: r,
                radius: POSTER_RADIUS,
                picture: poster,
                keep: Vec2::splat(0.5),
                soft: false,
            };
            self.motion.card(ui.painter(), &f.key(), pane, from);
        }
        if pressed {
            if is_armed {
                if let Some(remove) = remove.as_mut() {
                    *remove.armed = None;
                }
            } else if self.detail.is_some() {
                // From a title's page: Back returns to it.
                self.go_to_title(f.clone());
            } else {
                self.open(f.clone());
            }
        }
        confirmed
    }
    fn grid(&mut self, ui: &mut Ui, items: &[Film]) {
        poster_grid(ui, "grid", items, |ui, f, width| self.poster(ui, f, width));
    }
}
#[cfg(test)]
mod poster_tests {
    use super::*;
    /// Regression: Search with its field focused repainted about 2.4 times a second, forever,
    /// for the cursor's blink.
    #[test]
    fn a_focused_field_lets_the_screen_go_idle() {
        let ctx = Context::default();
        setup(&ctx);
        let mut text = String::from("dune");
        let field = Id::unique("field");
        let mut frame = |at: f64| {
            crate::run_headless(
                &ctx,
                egui::RawInput {
                    time: Some(at),
                    ..Default::default()
                },
                |ui| {
                    egui::CentralPanel::default().show(ui, |ui| {
                        ui.add(egui::TextEdit::singleline(&mut text).id(field));
                    });
                    ui.memory_mut(|m| m.request_focus(field));
                },
            )
        };
        frame(0.);
        frame(0.1);
        let out = frame(2.);
        assert!(ctx.memory(|m| m.has_focus(field)));
        let delay = out.repaint_delay;
        assert!(delay > std::time::Duration::from_secs(60), "{delay:?}");
    }
    fn media(v: veylo_base::json::Value) -> Media {
        Media::from_json(&v, "https://example.invalid").unwrap()
    }
    #[test]
    fn one_width_per_breakpoint() {
        assert_eq!(poster_width_for(390., false), 140.);
        assert_eq!(poster_width_for(999., false), 140.);
        assert_eq!(poster_width_for(1440., false), 156.);
        assert_eq!(poster_width_for(1920., true), 176.);
        assert_eq!(poster_height(156.), 234.);
        assert_eq!(card_height(156.), 234. + 8. + CAPTION);
    }
    #[test]
    fn a_grid_fills_its_column_with_posters_about_as_wide_as_on_a_shelf() {
        for column in (280..3000).step_by(7) {
            let usual = if column < 900 { 140. } else { 156. };
            let (many, wide) = grid_of(column as f32, usual);
            let gap = (column as f32 - wide * many as f32) / (many - 1) as f32;
            assert!((BESIDE..BESIDE + 3.).contains(&gap), "{column}: {gap}");
            let widest = if column < 900 { 1.4 } else { 1.15 };
            let fits = usual / 1.25..usual * widest;
            assert!(fits.contains(&wide), "{column}: {wide}");
        }
    }
    #[test]
    fn tagged_posters_are_the_betterposters_pictures() {
        assert!(tagged_poster(
            "https://btttr.cc/poster/movie/tt1/auto~gr.png?r=3"
        ));
        assert!(tagged_poster(
            "https://btttr.cc/poster-q/imdb/poster-default/tt1.jpg"
        ));
        assert!(tagged_poster(
            "http://btttr.cc/poster-n/imdb/poster-default/tt1.jpg"
        ));
        assert!(!tagged_poster(
            "https://images.metahub.space/poster/medium/tt1/img"
        ));
        assert!(!tagged_poster("https://btttr.cc.example/poster/x"));
        assert!(!tagged_poster("https://btttr.cc/meta/movie/tt1.json"));
        assert!(!tagged_poster(""));
    }
    fn film(id: &str) -> Film {
        Arc::new(media(
            veylo_base::json!({"id": id, "type": "movie", "name": id}),
        ))
    }
    fn row(ids: &[&str]) -> Films {
        ids.iter().map(|i| film(i)).collect()
    }
    fn ids(shelves: &[(String, Films)]) -> Vec<(String, Vec<String>)> {
        shelves
            .iter()
            .map(|(n, f)| (n.clone(), f.iter().map(|m| m.id.clone()).collect()))
            .collect()
    }
    #[test]
    fn each_film_is_shown_on_one_shelf_the_first() {
        let shelves = vec![
            ("New".to_string(), row(&["a", "b", "c", "d", "e"])),
            (
                "Trending".to_string(),
                row(&["a", "b", "c", "d", "f", "g", "h", "i", "j"]),
            ),
            ("Archive".to_string(), row(&["k", "l", "m", "n"])),
        ];
        let out = one_of_each(shelves, 4);
        assert_eq!(
            ids(&out),
            [
                (
                    "New".to_string(),
                    ["a", "b", "c", "d", "e"].map(String::from).to_vec()
                ),
                (
                    "Trending".to_string(),
                    ["f", "g", "h", "i", "j"].map(String::from).to_vec()
                ),
                (
                    "Archive".to_string(),
                    ["k", "l", "m", "n"].map(String::from).to_vec()
                ),
            ]
        );
    }
    /// Regression: a second add-on's shelves repeated the films of the first one's, and "Top 10
    /// today" stood there without those an earlier shelf had.
    #[test]
    fn a_film_is_one_whichever_add_on_lists_it_and_a_top_ten_stays_whole() {
        let from = |addon: &str, names: &[u32]| -> Films {
            let film = |n: &u32| {
                let v = veylo_base::json!({"id": format!("tt000000{n}"), "type": "movie", "name": n.to_string()});
                Arc::new(Media::from_json(&v, addon).unwrap())
            };
            names.iter().map(film).collect()
        };
        let shelves = vec![
            ("Popular movies".to_string(), from("a", &[1, 2, 3, 4])),
            ("Top 10 movies today".to_string(), from("a", &[2, 5, 1, 6])),
            ("Theirs".to_string(), from("b", &[1, 2, 5, 6, 7, 8])),
        ];
        let out = one_of_each(shelves, 4);
        let ids = |films: &Films| films.iter().map(|m| m.name.clone()).collect::<String>();
        let out: Vec<_> = out.iter().map(|(_, films)| ids(films)).collect();
        assert_eq!(out, ["1234", "2516", "5678"]);
    }
    #[test]
    fn a_shelf_left_with_fewer_than_four_is_dropped_and_frees_its_films() {
        let shelves = vec![
            ("One".to_string(), row(&["a", "b", "c", "d"])),
            ("Two".to_string(), row(&["a", "b", "c", "x"])),
            ("Three".to_string(), row(&["x", "y", "z", "w", "a"])),
        ];
        let out = one_of_each(shelves, 4);
        // "Two" keeps only x (dropped); x is still free for "Three"; a stays on "One".
        assert_eq!(
            ids(&out),
            [
                (
                    "One".to_string(),
                    ["a", "b", "c", "d"].map(String::from).to_vec()
                ),
                (
                    "Three".to_string(),
                    ["x", "y", "z", "w"].map(String::from).to_vec()
                ),
            ]
        );
        // The same film twice inside one shelf shows once; no shelves is no shelves.
        let twice = one_of_each(
            vec![("Dup".to_string(), row(&["a", "a", "b", "c", "d"]))],
            4,
        );
        assert_eq!(twice[0].1.len(), 4);
        assert!(one_of_each(Vec::new(), 4).is_empty());
    }
    #[test]
    fn consider_for_tonight_leaves_out_what_the_page_already_shows() {
        let rows = [row(&["a", "b"]), row(&["b", "c", "d"]), row(&["e"])];
        let hidden = |m: &Media| ["a", "b", "c"].contains(&m.id.as_str());
        let pick = consider_for_tonight(rows.iter(), hidden).unwrap();
        assert_eq!(
            pick.iter().map(|m| m.id.as_str()).collect::<Vec<_>>(),
            ["d"]
        );
        assert!(consider_for_tonight(rows.iter(), |_| true).is_none());
        assert_eq!(
            consider_for_tonight(rows.iter(), |_| false).unwrap().len(),
            2
        );
    }
    #[test]
    fn a_tagged_poster_shows_the_year_only() {
        let tagged = media(
            veylo_base::json!({"id": "tt1", "name": "A", "releaseInfo": "1957", "imdbRating": "8.6",
            "poster": "https://btttr.cc/poster/movie/tt1/auto~gr.png"}),
        );
        assert_eq!(caption_facts(&tagged), ("1957", None));
        let plain = media(
            veylo_base::json!({"id": "tt2", "name": "B", "releaseInfo": "2016", "imdbRating": "7.9",
            "poster": "https://images.metahub.space/poster/medium/tt2/img"}),
        );
        assert_eq!(caption_facts(&plain), ("2016", Some("7.9")));
        let unrated = media(veylo_base::json!({"id": "tt3", "name": "C", "releaseInfo": "2001"}));
        assert_eq!(caption_facts(&unrated), ("2001", None));
    }
    /// Regression: in "Miloš" or "Kieślowski" the accented letter came from another typeface,
    /// thinner than the rest of the word.
    #[test]
    fn our_typefaces_have_the_letters_of_every_latin_alphabet() {
        let letters = "ąćęłńśźżčďěňřšťůžőűğışăâîșțđøåæœßñþð";
        for font in [
            include_bytes!("../../assets/Inter-Medium.ttf").as_slice(),
            include_bytes!("../../assets/Inter-SemiBold.ttf").as_slice(),
            include_bytes!("../../assets/Outfit-Bold.ttf").as_slice(),
            include_bytes!("../../assets/Outfit-ExtraBold.ttf").as_slice(),
        ] {
            let mut defs = FontDefinitions::empty();
            let data = Arc::new(FontData::from_static(font));
            defs.font_data.insert("one".into(), data);
            for family in [FontFamily::Proportional, FontFamily::Monospace] {
                defs.families.insert(family, vec!["one".into()]);
            }
            let ctx = Context::default();
            ctx.set_fonts(defs);
            let _ = crate::run_headless(&ctx, Default::default(), |_| {});
            let id = FontId::proportional(20.);
            for letter in letters
                .chars()
                .flat_map(|c| [c, c.to_uppercase().next().unwrap_or(c)])
            {
                assert!(ctx.fonts_mut(|f| f.has_glyph(&id, letter)), "{letter}");
            }
        }
    }
}
