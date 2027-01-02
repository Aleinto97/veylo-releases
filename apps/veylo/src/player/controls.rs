//! The player's on-screen controls: icons, buttons, the seek bar and volume slider, the
//! layout plan of the bars, notices and the title line.
use super::*;

/// Lucide `minimize`: leave full screen (the corners point inwards).
pub(super) static SHRINK: Icon = Icon {
    prims: &[Prim::Path(
        "M8 3v3a2 2 0 0 1-2 2H3m18 0h-3a2 2 0 0 1-2-2V3m0 18v-3a2 2 0 0 1 2-2h3M3 16h3a2 2 0 0 1 2 2v3",
    )],
    fillable: false,
};
/// How long a click that woke the hidden HUD waits for the button under it.
pub(super) const WAKE_CLICK: Duration = Duration::from_millis(800);
pub(super) const HUD_IDLE: Duration = Duration::from_secs(3);
/// One arrow press or ±10 s button.
pub(super) const KEY_SEEK: f64 = 10.;
/// One arrow press on the volume slider.
pub(super) const VOLUME_STEP: f64 = 0.05;
pub(super) const VOLUME_MAX: f64 = 1.5;
/// A seek the engine reports nowhere near its target, while not buffering,
/// has landed elsewhere (a keyframe, the end) after this long.
pub(super) const SEEK_SETTLE: Duration = Duration::from_millis(900);
/// A seek still buffering never holds the bar longer than this.
pub(super) const SEEK_HOLD: Duration = Duration::from_secs(8);
/// HUD controls whose keyboard focus is restored when a TV HUD wakes.
pub(super) const HUD_IDS: [&str; 22] = [
    "back",
    "episodes",
    "clips",
    "sources",
    "chapters",
    "speed",
    "pip",
    "sleep",
    "picture",
    "shortcuts",
    "info",
    "back10",
    "play",
    "fwd10",
    "seek",
    "audio",
    "subtitles",
    "fit",
    "full",
    "mute",
    "volume",
    "next",
];
/// Playback speeds offered by the speed sheet.
pub(super) const SPEEDS: [f64; 7] = [0.5, 0.75, 1., 1.25, 1.5, 1.75, 2.];
/// Sleep timer lengths, in minutes.
pub(super) const SLEEP_MINUTES: [u32; 5] = [15, 30, 45, 60, 90];
/// One step of the audio delay, in seconds.
pub(super) const AUDIO_DELAY_STEP: f64 = 0.05;
/// One step of the subtitle delay, in seconds.
pub(super) const SUBTITLE_DELAY_STEP: f64 = 0.1;
pub(super) const SUBTITLE_DELAY_MAX: f64 = 30.;
/// One step of Dialogue Boost, in dB.
/// Step size for Dialogue Boost in dB.
pub(super) const BOOST_STEP: f32 = 3.;
/// Step size for ReplayGain trim in dB.
pub(super) const REPLAY_GAIN_STEP: f32 = 1.;
/// 5-band EQ presets (60 Hz, 250 Hz, 1 kHz, 4 kHz, 12 kHz) in dB.
pub(super) const EQ_PRESETS: [(&str, [f32; 5]); 5] = [
    (word!("Flat"), [0.0, 0.0, 0.0, 0.0, 0.0]),
    (word!("Cinema"), [3.0, 1.0, -1.0, 2.0, 3.0]),
    (word!("Bass"), [6.0, 3.0, 0.0, -1.0, 0.0]),
    (word!("Vocal"), [-2.0, 0.0, 3.0, 4.0, 1.0]),
    (word!("Treble"), [-1.0, -1.0, 0.0, 3.0, 5.0]),
];

pub(super) fn eq_preset_index(gains: [f32; 5]) -> Option<usize> {
    EQ_PRESETS.iter().position(|(_, preset)| {
        preset
            .iter()
            .zip(gains.iter())
            .all(|(a, b)| (a - b).abs() <= 0.05)
    })
}

pub(super) fn eq_preset_name(gains: [f32; 5]) -> &'static str {
    eq_preset_index(gains).map_or(word!("Custom"), |i| EQ_PRESETS[i].0)
}

pub(super) fn eq_preset_step(gains: [f32; 5], dir: isize) -> [f32; 5] {
    let n = EQ_PRESETS.len() as isize;
    let next = match eq_preset_index(gains) {
        Some(i) => (i as isize + dir).rem_euclid(n) as usize,
        None if dir >= 0 => 0,
        None => EQ_PRESETS.len() - 1,
    };
    EQ_PRESETS[next].1
}

/// Cycles A-B loop state on a `B` key press.
///
/// Returns `(next_ab_mark, optional_set_ab_loop_command)`:
/// - No mark and no active loop: marks `pos` as A.
/// - Mark `a` and no active loop: if `pos > a`, sets `(a, pos)` and clears mark;
///   otherwise moves mark A to `pos`.
/// - Active loop: clears both the loop (`Some(None)`) and the mark.
pub(super) fn step_ab_loop(
    ab_mark: Option<f64>,
    ab_loop: Option<(f64, f64)>,
    pos: f64,
) -> (Option<f64>, Option<Option<(f64, f64)>>) {
    if ab_loop.is_some() {
        return (None, Some(None));
    }
    match ab_mark {
        None => (Some(pos), None),
        Some(a) if pos > a => (None, Some(Some((a, pos)))),
        Some(_) => (Some(pos), None),
    }
}

pub(super) fn ab_loop_badge(
    ab_mark: Option<f64>,
    ab_loop: Option<(f64, f64)>,
    long: bool,
) -> Option<String> {
    if let Some((a, b)) = ab_loop {
        Some(format!("A-B {} - {}", clock(a, long), clock(b, long)))
    } else {
        ab_mark.map(|a| format!("A {} ...", clock(a, long)))
    }
}

pub(super) fn tone(c: C, a: f32) -> C {
    c.gamma_multiply(a.clamp(0., 1.))
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Menu {
    Audio,
    Subtitles,
    Sources,
    Episodes,
    Clips,
    Chapters,
    Speed,
    Sleep,
    Picture,
    Details,
    Shortcuts,
}

impl Menu {
    #[cfg(test)]
    pub(super) const ALL: [Menu; 11] = [
        Menu::Audio,
        Menu::Subtitles,
        Menu::Sources,
        Menu::Episodes,
        Menu::Clips,
        Menu::Chapters,
        Menu::Speed,
        Menu::Sleep,
        Menu::Picture,
        Menu::Details,
        Menu::Shortcuts,
    ];
    /// The id of the HUD button that opens it, under the HUD's id.
    pub(super) fn key(self) -> &'static str {
        match self {
            Menu::Audio => "audio",
            Menu::Subtitles => "subtitles",
            Menu::Sources => "sources",
            Menu::Episodes => "episodes",
            Menu::Clips => "clips",
            Menu::Chapters => "chapters",
            Menu::Speed => "speed",
            Menu::Sleep => "sleep",
            Menu::Picture => "picture",
            Menu::Details => "info",
            Menu::Shortcuts => "shortcuts",
        }
    }
    pub(super) fn title(self) -> &'static str {
        match self {
            Menu::Audio => tr!("Audio"),
            Menu::Subtitles => tr!("Subtitles"),
            Menu::Sources => tr!("Switch source"),
            Menu::Episodes => tr!("Episodes"),
            Menu::Clips => tr!("Trailers & Clips"),
            Menu::Chapters => tr!("Chapters"),
            Menu::Speed => tr!("Playback speed"),
            Menu::Sleep => tr!("Sleep timer"),
            Menu::Picture => tr!("Picture"),
            Menu::Details => tr!("Details"),
            Menu::Shortcuts => tr!("Keyboard shortcuts"),
        }
    }
    pub(super) fn icon(self) -> &'static Icon {
        match self {
            Menu::Audio => &icons::HEADPHONES,
            Menu::Subtitles => &icons::SUBTITLES,
            Menu::Sources => &icons::LAYERS,
            Menu::Episodes => &icons::STACK,
            Menu::Clips => &icons::FILM,
            Menu::Chapters => &icons::LIST,
            Menu::Speed => &icons::GAUGE,
            Menu::Sleep => &icons::MOON,
            Menu::Picture => &icons::SLIDERS,
            Menu::Details => &icons::INFO,
            Menu::Shortcuts => &icons::KEYBOARD,
        }
    }
}

/// The HUD button that opens `menu`; focus returns to it when the menu closes.
pub(super) fn menu_button(hud: egui::Id, menu: Menu) -> egui::Id {
    hud.with(menu.key())
}

/// Focused option after `steps` Down (positive) or Up presses, clamped.
pub(super) fn menu_step(current: usize, steps: i32, len: usize) -> usize {
    let last = len.saturating_sub(1) as i64;
    (current as i64 + i64::from(steps)).clamp(0, last) as usize
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Item {
    Episodes,
    Clips,
    Sources,
    Chapters,
    Speed,
    Pip,
    Sleep,
    Picture,
    Shortcuts,
    Info,
    Back10,
    Play,
    Fwd10,
    Seek,
    Audio,
    Subtitles,
    Fit,
    Full,
    Mute,
    Volume,
    /// The Next episode / Next clip pill.
    Next,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Zone {
    Top,
    Transport,
    Bottom,
}

impl Item {
    pub(super) fn zone(self) -> Zone {
        match self {
            Item::Episodes
            | Item::Clips
            | Item::Sources
            | Item::Chapters
            | Item::Speed
            | Item::Pip
            | Item::Sleep
            | Item::Picture
            | Item::Shortcuts
            | Item::Info => Zone::Top,
            Item::Back10 | Item::Play | Item::Fwd10 => Zone::Transport,
            _ => Zone::Bottom,
        }
    }
    pub(super) fn menu(self) -> Option<Menu> {
        Some(match self {
            Item::Episodes => Menu::Episodes,
            Item::Clips => Menu::Clips,
            Item::Sources => Menu::Sources,
            Item::Chapters => Menu::Chapters,
            Item::Speed => Menu::Speed,
            Item::Sleep => Menu::Sleep,
            Item::Picture => Menu::Picture,
            Item::Shortcuts => Menu::Shortcuts,
            Item::Info => Menu::Details,
            Item::Audio => Menu::Audio,
            Item::Subtitles => Menu::Subtitles,
            _ => return None,
        })
    }
    /// Its id under the HUD's id (one of [`HUD_IDS`]).
    pub(super) fn key(self) -> &'static str {
        match self {
            Item::Back10 => "back10",
            Item::Play => "play",
            Item::Fwd10 => "fwd10",
            Item::Seek => "seek",
            Item::Fit => "fit",
            Item::Full => "full",
            Item::Mute => "mute",
            Item::Volume => "volume",
            Item::Next => "next",
            Item::Pip => "pip",
            _ => self.menu().map_or("", Menu::key),
        }
    }
}

/// Which optional HUD controls have something real behind them.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(super) struct Avail {
    pub(super) audio: bool,
    pub(super) subtitles: bool,
    pub(super) chapters: bool,
    pub(super) shortcuts: bool,
    /// Another source of the same video to switch to.
    pub(super) sources: bool,
    /// More than one episode of the series.
    pub(super) episodes: bool,
    /// More than one playable clip.
    pub(super) clips: bool,
    /// The GL presenter draws the picture, so its levels can change.
    pub(super) picture: bool,
    /// Android Picture-in-Picture is available on this device.
    pub(super) pip: bool,
    /// What the Next pill opens, if anything follows.
    pub(super) next: Option<NextKind>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum NextKind {
    Episode,
    Clip,
}

impl NextKind {
    /// What its button says on a screen so wide: a phone held upright has room for one word.
    pub(super) fn label(self, width: f32) -> &'static str {
        match self {
            NextKind::Episode if width < 640. => tr!("Next"),
            NextKind::Episode => tr!("Next episode"),
            NextKind::Clip => tr!("Next clip"),
        }
    }
}

/// Audio needs a track; subtitles a track, a loaded file or `more` to choose from (a film to
/// search for online, a file beside it); chapters at least two; shortcuts a keyboard (not a phone).
pub(super) fn avail(s: &EngineState, more: bool, android: bool) -> Avail {
    Avail {
        audio: !s.audio_tracks.is_empty(),
        subtitles: !s.subtitle_tracks.is_empty() || s.has_external_subtitle || more,
        chapters: s.chapters.len() >= 2,
        shortcuts: !android,
        ..Avail::default()
    }
}

/// Size class and metrics. A TV is read from across the room, so its HUD grows
/// with the screen; touch and narrow windows get 44 px targets.
pub(super) struct Hud {
    pub(super) u: f32,
    /// Margin between the bars and the edges of the picture.
    pub(super) m: f32,
    /// A top-bar orb.
    pub(super) orb: f32,
    /// A bottom-row orb, and the height of that row.
    pub(super) h: f32,
    /// The seek row: the whole of it takes the pointer.
    pub(super) seek_h: f32,
    pub(super) compact: bool,
    pub(super) touch: bool,
    pub(super) tv: bool,
    /// The lamp: the colour the film lends, kept bright enough to read on black.
    pub(super) light: C,
}

impl Hud {
    pub(super) fn new(width: f32, touch: bool, tv: bool, light: C) -> Self {
        let compact = width < 600.;
        let u = if tv && !compact {
            (width / 1280.).clamp(1., 2.)
        } else {
            1.
        };
        let fine = !(touch || compact);
        Self {
            u,
            m: if compact { 12. } else { 20. * u },
            orb: 48. * u,
            h: if fine { 42. * u } else { 44. },
            seek_h: if fine { 36. * u } else { 44. },
            compact,
            touch,
            tv,
            light: emissive(light),
        }
    }
    /// Gap between the centre play and its neighbours.
    pub(super) fn transport_gap(&self, width: f32) -> f32 {
        let discs = PLAY_ORB + 2. * SKIP_ORB;
        (52. * self.u).min(((width - 2. * self.m - discs * self.u) / 2.).max(8.))
    }
    /// Where a resting pointer keeps the HUD awake: over either bar or the transport.
    pub(super) fn holds(&self, rect: egui::Rect, p: egui::Pos2) -> bool {
        let u = self.u;
        let d = p - rect.center();
        p.y < rect.top() + 152. * u
            || p.y > rect.bottom() - (self.h + self.seek_h + 120. * u)
            || (d.y.abs() < 58. * u
                && d.x.abs()
                    < (PLAY_ORB / 2. + SKIP_ORB) * u + 28. * u + self.transport_gap(rect.width()))
    }
}

/// One line, truncated with an ellipsis instead of wrapping. `tracking` is extra
/// letter spacing (the display face is set tight).
pub(super) fn clipped(
    ui: &egui::Ui,
    s: &str,
    font: egui::FontId,
    color: C,
    max_w: f32,
    tracking: f32,
) -> Arc<egui::Galley> {
    let mut job = egui::text::LayoutJob::simple_singleline(s.to_owned(), font, color);
    if let Some(section) = job.sections.first_mut() {
        section.format.extra_letter_spacing = tracking;
    }
    job.wrap.max_width = max_w.max(1.);
    job.wrap.max_rows = 1;
    job.wrap.break_anywhere = true;
    job.wrap.overflow_character = Some('…');
    ui.painter().layout_job(job)
}

/// Inter's figures are proportional and egui cannot ask a font for tabular ones:
/// every digit is set in the widest digit's cell, so a running clock holds still.
pub(super) fn figures(
    p: &egui::Painter,
    text: &str,
    font: &egui::FontId,
) -> (Vec<(Arc<egui::Galley>, f32)>, egui::Vec2) {
    let lay = |s: String| p.layout_no_wrap(s, font.clone(), C::WHITE);
    let cell = (0..10)
        .map(|d| lay(d.to_string()).size().x)
        .fold(0., f32::max);
    let mut size = egui::Vec2::ZERO;
    let cells = text
        .chars()
        .map(|ch| {
            let g = lay(ch.to_string());
            let w = if ch.is_ascii_digit() {
                cell
            } else {
                g.size().x
            };
            size.x += w;
            size.y = size.y.max(g.size().y);
            (g, w)
        })
        .collect();
    (cells, size)
}

/// Paints `text` with tabular figures, anchored at `at`. Returns its size.
pub(super) fn paint_figures(
    p: &egui::Painter,
    at: egui::Pos2,
    anchor: Align2,
    text: &str,
    font: &egui::FontId,
    colour: C,
) -> egui::Vec2 {
    let (cells, size) = figures(p, text, font);
    let r = anchor.anchor_size(at, size);
    let mut x = r.left();
    for (g, w) in cells {
        let at = egui::pos2((x + (w - g.size().x) / 2.).round(), r.top().round());
        p.galley_with_override_text_color(at, g, colour);
        x += w;
    }
    size
}

/// Where the shade behind the controls is painted: it was taken before the subtitles were, so that
/// they stay as bright as they are without it.
#[derive(Clone, Copy)]
pub(super) struct Shade([egui::layers::ShapeIdx; 2]);
impl Shade {
    pub fn take(p: &egui::Painter) -> Self {
        Self([p.add(egui::Shape::Noop), p.add(egui::Shape::Noop)])
    }
    /// One soft band at the top edge and one at the bottom, each with how dark it is there.
    pub fn paint(self, p: &egui::Painter, top: (egui::Rect, f32), bottom: (egui::Rect, f32)) {
        p.set(self.0[0], scrim(top.0, true, top.1));
        p.set(self.0[1], scrim(bottom.0, false, bottom.1));
    }
}

/// Black edge gradient: `peak` on the screen edge, clear where it meets the picture.
fn scrim(r: egui::Rect, top_edge: bool, peak: f32) -> egui::Shape {
    const N: usize = 10;
    let mut m = egui::epaint::Mesh::default();
    for i in 0..=N {
        let f = i as f32 / N as f32;
        let y = r.top() + r.height() * f;
        let k = if top_edge { 1. - f } else { f };
        // A touch fuller where the controls sit, easing out into the picture.
        let a = peak.clamp(0., 1.) * (0.5 * k + 0.5 * k * (2. - k));
        let c = C::from_black_alpha((a * 255.) as u8);
        m.colored_vertex(egui::pos2(r.left(), y), c);
        m.colored_vertex(egui::pos2(r.right(), y), c);
        if i > 0 {
            let b = (i * 2) as u32;
            m.add_triangle(b - 2, b - 1, b);
            m.add_triangle(b - 1, b + 1, b);
        }
    }
    egui::Shape::mesh(m)
}

/// `glass::rim` faded by the HUD's `t`.
pub(super) fn rim(p: &egui::Painter, r: egui::Rect, radius: f32, t: f32) {
    crate::glass::rim(p, r, radius, tone(edge(), t), tone(sheen(), t), 1.);
}

/// A dense glass panel with its shadow and rim.
pub(super) fn panel(p: &egui::Painter, r: egui::Rect, radius: f32) {
    let s = drop_shadow();
    crate::glass::shadow(p, r, radius, s.color, s.blur, s.offset[1]);
    p.rect_filled(r, radius, dense());
    rim(p, r, radius, 1.);
}

/// The focus ring's width, as `glass::ring` draws it.
pub(super) fn ring_width(tv: bool) -> f32 {
    if tv {
        3.
    } else {
        2.
    }
}

/// `glass::ring` (a pearl ring standing just off the control) faded by the HUD's `t`.
pub(super) fn ring(p: &egui::Painter, r: egui::Rect, radius: f32, t: f32) {
    let mut p = p.clone();
    p.multiply_opacity(t.clamp(0., 1.));
    crate::glass::ring(&p, r, radius);
}

/// Arrow keys (keyboard, TV remote) move focus to the nearest control whose box
/// lines up with the focused one. `span` is the box `id` answers with when it is
/// looked for: it must contain the control, and may be wider or taller than what
/// the pointer can press, so the corners and the centre of the picture stay in
/// reach of each other. Tab order and the keys themselves are untouched.
pub(super) fn focus_span(ui: &egui::Ui, id: egui::Id, span: egui::Rect) {
    ui.ctx().set_focus_box(id, span);
}

/// The soft shadow under a round thumb.
pub(super) fn thumb_shadow(p: &egui::Painter, c: egui::Pos2, d: f32, alpha: f32) {
    let shade = C::from_black_alpha((255. * alpha.clamp(0., 1.)) as u8);
    crate::glass::shadow(
        p,
        egui::Rect::from_center_size(c, egui::Vec2::splat(d)),
        d / 2.,
        shade,
        6,
        1,
    );
}

/// A HUD control drawn with a Lucide icon. Bare at rest, it warms under the hand
/// or focus; `lit` marks a live state (menu open, full screen) with a pearl disc
/// and a black icon.
/// A `label` makes it a pill. The tooltip carries the accessible label.
#[allow(clippy::too_many_arguments)]
pub(super) fn icon_button(
    ui: &egui::Ui,
    id: egui::Id,
    r: egui::Rect,
    icon: &'static Icon,
    label: &str,
    tip: &str,
    lit: bool,
    hud: &Hud,
    t: f32,
) -> egui::Response {
    button(ui, id, r, Face::Icon(icon, label), tip, lit, false, hud, t)
}

/// The transport in the middle of the picture, which has no scrim behind it and so carries
/// its own dark disc with a thin edge: a sign, or words. `lit`: it is held, and shines like
/// the lamp beside a player's pause key.
#[allow(clippy::too_many_arguments)]
pub(super) fn disc_button(
    ui: &egui::Ui,
    id: egui::Id,
    r: egui::Rect,
    face: Face,
    tip: &str,
    lit: bool,
    hud: &Hud,
    t: f32,
) -> egui::Response {
    button(ui, id, r, face, tip, lit, true, hud, t)
}

/// What a control shows.
#[derive(Clone, Copy)]
pub(super) enum Face<'a> {
    /// An icon, with a word beside it where that is not empty.
    Icon(&'static Icon, &'a str),
    Word(&'a str),
}

#[allow(clippy::too_many_arguments)]
fn button(
    ui: &egui::Ui,
    id: egui::Id,
    r: egui::Rect,
    face: Face,
    tip: &str,
    lit: bool,
    disc: bool,
    hud: &Hud,
    t: f32,
) -> egui::Response {
    let resp = ui
        .interact(r, id, egui::Sense::click())
        .on_hover_cursor(egui::CursorIcon::PointingHand);
    resp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, tip));
    if resp.clicked() && ui.input(|i| i.pointer.any_released()) {
        // Mouse and touch clicks must not leave keyboard focus on the button,
        // otherwise Space would stop being play/pause.
        resp.surrender_focus();
    }
    let p = ui.painter();
    let down = resp.is_pointer_button_down_on();
    let hot = ui.ctx().animate_bool_with_time(
        id.with("hot"),
        resp.hovered() || down || resp.has_focus(),
        ui.style().animation_time.min(0.12),
    );
    let u = hud.u;
    // The centre play is the one large control: it moves a little more.
    let large = r.height() >= 70. * u;
    let (swell, sink) = if large { (0.06, 0.91) } else { (0.03, 0.94) };
    let scale = if down { sink } else { 1. + swell * hot };
    let body = egui::Rect::from_center_size(r.center(), r.size() * scale);
    let radius = body.height() / 2.;
    let ink = if disc {
        let time = ui.style().animation_time;
        let on = ui
            .ctx()
            .animate_bool_with_time(id.with("lit"), lit, time.min(0.16));
        let fill = rgba(10, 11, 15, DISC_REST).lerp_to_gamma(rgba(18, 19, 24, DISC_HOT), hot);
        p.rect_filled(body, radius, tone(fill.lerp_to_gamma(PEARL, on), t));
        p.rect_stroke(
            body,
            radius,
            egui::Stroke::new(1.0_f32, tone(edge().lerp_to_gamma(sheen(), hot), t)),
            egui::StrokeKind::Inside,
        );
        PEARL.lerp_to_gamma(C::BLACK, on)
    } else if lit {
        p.rect_filled(body, radius, tone(PEARL, t));
        C::BLACK
    } else {
        if hot > 0.01 {
            p.rect_filled(body, radius, tone(white(0.12 * hot), t));
        }
        PEARL
    };
    let ink = tone(ink, t);
    let c = body.center();
    let (icon, label) = match face {
        Face::Icon(icon, label) => (icon, label),
        Face::Word(word) => {
            let size = if large { 15. } else { 16. };
            let g = p.layout_no_wrap(word.to_owned(), strong(size * scale * u), C::WHITE);
            p.galley_with_override_text_color(c - g.size() / 2., g, ink);
            if resp.has_focus() {
                ring(p, body, radius, t);
            }
            crate::glass::orb_tip(ui, &resp, r, tip);
            return resp;
        }
    };
    let glyph = scale
        * u
        * if large {
            40.
        } else if !label.is_empty() {
            18.
        } else if r.height() >= 50. * u {
            30.
        } else if r.height() <= 40. * u {
            18.
        } else {
            22.
        };
    if label.is_empty() {
        icons::paint(
            p,
            egui::Rect::from_center_size(c, egui::Vec2::splat(glyph)),
            icon,
            ink,
            large || lit,
        );
    } else {
        let g = p.layout_no_wrap(label.to_owned(), strong(13.5 * u), C::WHITE);
        let gap = 6. * u;
        let x = c.x - (glyph + gap + g.size().x) / 2.;
        icons::paint(
            p,
            egui::Rect::from_center_size(egui::pos2(x + glyph / 2., c.y), egui::Vec2::splat(glyph)),
            icon,
            ink,
            lit,
        );
        p.galley_with_override_text_color(
            egui::pos2(x + glyph + gap, c.y - g.size().y / 2.),
            g,
            ink,
        );
    }
    if resp.has_focus() {
        ring(p, body, radius, t);
    }
    crate::glass::orb_tip(ui, &resp, r, tip);
    resp
}

/// The widest word the fit button shows, so the row never shifts as it cycles.
pub(super) const FIT_WIDEST: &str = word!("Stretch");

/// The fit button's width: the widest mode word in its outlined pill, never
/// narrower than a round orb of the row.
pub(super) fn word_button_width(ui: &egui::Ui, h: f32, u: f32) -> f32 {
    let g = ui.painter().layout_no_wrap(
        crate::lang::say(FIT_WIDEST).to_owned(),
        strong(13. * u),
        C::WHITE,
    );
    (g.size().x + 2. * 12. * u + 8. * u).max(h)
}

/// A HUD control that reads as a word in a thin outlined pill (the fit mode:
/// Fit, Fill, Stretch). The whole row height takes the pointer; it warms under
/// the hand or focus like the orbs and carries the same tooltip.
pub(super) fn word_button(
    ui: &egui::Ui,
    id: egui::Id,
    r: egui::Rect,
    word: &str,
    tip: &str,
    hud: &Hud,
    t: f32,
) -> egui::Response {
    let resp = ui
        .interact(r, id, egui::Sense::click())
        .on_hover_cursor(egui::CursorIcon::PointingHand);
    resp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, tip));
    if resp.clicked() && ui.input(|i| i.pointer.any_released()) {
        resp.surrender_focus();
    }
    let p = ui.painter();
    let down = resp.is_pointer_button_down_on();
    let hot = ui.ctx().animate_bool_with_time(
        id.with("hot"),
        resp.hovered() || down || resp.has_focus(),
        ui.style().animation_time.min(0.12),
    );
    let u = hud.u;
    let g = p.layout_no_wrap(word.to_owned(), strong(13. * u), C::WHITE);
    let h = (r.height() - 14. * u).clamp(24. * u, 30. * u);
    let w = (r.width() - 8. * u).max(g.size().x + 16. * u);
    let scale = if down { 0.94 } else { 1. + 0.03 * hot };
    let body = egui::Rect::from_center_size(r.center(), egui::vec2(w, h) * scale);
    let radius = body.height() / 2.;
    if hot > 0.01 {
        p.rect_filled(body, radius, tone(white(0.12 * hot), t));
    }
    p.rect_stroke(
        body,
        radius,
        egui::Stroke::new(1.5 * u, tone(PEARL, (0.62 + 0.38 * hot) * t)),
        egui::StrokeKind::Inside,
    );
    p.galley_with_override_text_color(body.center() - g.size() / 2., g, tone(PEARL, t));
    if resp.has_focus() {
        ring(p, body, radius, t);
    }
    crate::glass::orb_tip(ui, &resp, r, tip);
    resp
}

/// Where the click that woke a hidden HUD landed, if it is still fresh.
pub(super) fn wake_point(at: Option<(egui::Pos2, Instant)>, now: Instant) -> Option<egui::Pos2> {
    at.filter(|(_, when)| now.saturating_duration_since(*when) < WAKE_CLICK)
        .map(|(p, _)| p)
}

/// Controls a click on the hidden HUD presses once they appear under it:
/// the sheets and the harmless toggles. Never Back, Next, the transport or
/// the sliders, which would leave, skip or seek from a click meant to wake.
pub(super) fn takes_wake_click(item: Item) -> bool {
    item.menu().is_some() || matches!(item, Item::Fit | Item::Full | Item::Mute | Item::Pip)
}

/// The selected audio track, named as its sheet names it.
pub(super) fn audio_now(s: &EngineState) -> Option<String> {
    let n = s
        .audio_tracks
        .iter()
        .position(|tr| Some(tr.track_id) == s.selected_audio_id)?;
    let tr = &s.audio_tracks[n];
    Some(track_label(&tr.lang, &tr.title, n + 1))
}

/// The subtitles on screen, as the sheet reads them: Off, a downloaded file or a track.
pub(super) fn subtitles_now(s: &EngineState) -> String {
    if !s.subtitle_enabled {
        return tr!("Off").to_owned();
    }
    if s.using_external_subtitle {
        return tr!("Downloaded").to_owned();
    }
    s.subtitle_tracks
        .iter()
        .position(|tr| Some(tr.track_id) == s.selected_subtitle_id)
        .map_or_else(
            || tr!("Off").to_owned(),
            |n| {
                let tr = &s.subtitle_tracks[n];
                track_label(&tr.lang, &tr.title, n + 1)
            },
        )
}

/// Centre play and the ±10 s orbs: one dark glass for all three, opaque enough
/// that the picture behind (blue bars, a bright sky) never tints one differently.
pub(super) const DISC_REST: f32 = 0.9;
pub(super) const DISC_HOT: f32 = 0.95;
/// Diameters (at u = 1) of the centre play and the ±10 s orbs.
pub(super) const PLAY_ORB: f32 = 72.;
pub(super) const SKIP_ORB: f32 = 54.;

pub(super) struct SeekOut {
    /// Position under the finger/pointer while scrubbing, or the target the
    /// bar already shows on the frame a seek is committed.
    pub(super) shown: Option<f64>,
    /// Absolute position to seek to, when a press ends.
    pub(super) commit: Option<f64>,
    /// Arrow steps in seconds.
    pub(super) relative: f64,
}

/// Keeps Left/Right on a focused slider (Up/Down still move focus, and with
/// `vertical` those are kept too).
pub(super) fn lock_arrows(ui: &egui::Ui, id: egui::Id, vertical: bool) {
    ui.memory_mut(|m| {
        m.set_focus_lock_filter(
            id,
            egui::EventFilter {
                horizontal_arrows: true,
                vertical_arrows: vertical,
                ..Default::default()
            },
        )
    });
}

/// Right presses minus Left presses this frame (key repeats included).
pub(super) fn arrow_steps(ui: &egui::Ui) -> i32 {
    ui.input(|i| i.num_presses(Key::ArrowRight) as i32 - i.num_presses(Key::ArrowLeft) as i32)
}

/// Custom seek bar: hover preview with a time label, press/drag scrubbing,
/// one seek when the press ends. The hit area is the whole row (44 px on touch).
/// Focused (keyboard or TV remote), Left/Right step by [`KEY_SEEK`].
/// Chapter starts are marked on the line and named in the time bubble, under the picture there
/// (`peek`) where the film has one to show.
#[allow(clippy::too_many_arguments)]
pub(super) fn seek_bar(
    ui: &egui::Ui,
    id: egui::Id,
    r: egui::Rect,
    pos: f64,
    dur: f64,
    buffered: f64,
    chapters: &[ChapterInfo],
    skips: &[(f32, f32)],
    long: bool,
    hud: &Hud,
    t: f32,
    peek: &mut dyn FnMut(f64) -> Option<super::frames::Peek>,
) -> SeekOut {
    let resp = ui
        .interact(r, id, egui::Sense::click_and_drag())
        .on_hover_cursor(egui::CursorIcon::PointingHand);
    let u = hud.u;
    let (x0, x1) = (r.left() + 6. * u, r.right() - 6. * u);
    let span = (x1 - x0).max(1.);
    let frac_at = |x: f32| ((x - x0) / span).clamp(0., 1.);
    let known = dur.is_finite() && dur > 0.;
    let down = resp.is_pointer_button_down_on();
    let ptr = ui.input(|i| i.pointer.interact_pos().or(i.pointer.hover_pos()));
    let hover_f = if resp.hovered() && !down {
        ptr.map(|p| frac_at(p.x))
    } else {
        None
    };
    let (down_key, last_key) = (id.with("down"), id.with("last"));
    let was_down = ui.data(|d| d.get_temp::<bool>(down_key)).unwrap_or(false);
    ui.data_mut(|d| d.insert_temp(down_key, down));
    let mut scrub = None;
    if down {
        if let Some(p) = ptr {
            let f = frac_at(p.x);
            ui.data_mut(|d| d.insert_temp(last_key, f));
        }
        scrub = ui.data(|d| d.get_temp::<f32>(last_key));
    }
    // A quick tap can press and release within one UI frame: the bar never
    // saw it down, but egui still reports the click and where it landed.
    let tapped = resp.clicked_by(egui::PointerButton::Primary);
    let mut commit = None;
    if !down && (was_down || tapped) {
        let last = ui.data(|d| d.get_temp::<f32>(last_key));
        let tap = resp.interact_pointer_pos().map(|p| frac_at(p.x));
        commit = press_end(was_down, down, tapped, last, tap)
            .filter(|_| known)
            .map(|f| f64::from(f) * dur);
        resp.surrender_focus();
    }
    let focus = resp.has_focus();
    let mut relative = 0.;
    if focus {
        lock_arrows(ui, id, false);
        let steps = arrow_steps(ui);
        if steps != 0 && !down && commit.is_none() {
            relative = f64::from(steps) * KEY_SEEK;
        }
    }
    let gone = commit.or_else(|| (relative != 0.).then(|| seek_target(pos, relative, dur))?);
    let scrub = scrub.filter(|_| known);
    let base = if known {
        (pos / dur).clamp(0., 1.) as f32
    } else {
        0.
    };
    let base = if base.is_finite() { base } else { 0. };
    // The frame that commits already draws the target, so the bar never
    // flicks back to the old position while the seek is sent.
    let target = gone
        .filter(|_| known)
        .map(|v| (v / dur).clamp(0., 1.) as f32);
    let buffered = buffered.max(0.) as f32;
    let f = scrub.or(target).unwrap_or(base);

    let hv = ui.ctx().animate_bool_with_time(
        id.with("hv"),
        resp.hovered() || down || focus,
        ui.style().animation_time.min(0.12),
    );
    let held = ui.ctx().animate_bool_with_time(
        id.with("held"),
        down || scrub.is_some(),
        ui.style().animation_time.min(0.12),
    );
    // 4 at rest, 6 under the pointer, in the hand or focused: easy to see over
    // bright frames and to find with a finger.
    let th = seek_track(hv) * u;
    let cy = r.center().y;
    let p = ui.painter();
    let band = |a: f32, b: f32| {
        egui::Rect::from_min_max(egui::pos2(a, cy - th / 2.), egui::pos2(b, cy + th / 2.))
    };
    let fx = x0 + span * f;
    p.rect_filled(band(x0, x1), th / 2., tone(white(0.22), t));
    if known && dur > 0. {
        let ahead = (f64::from(buffered) / dur).clamp(0., 1.) as f32;
        let bx = (fx + span * ahead).min(x1);
        if bx > fx {
            p.rect_filled(band(x0, bx), th / 2., tone(PEARL, 0.36 * t));
        }
    }
    if let Some(h) = hover_f.filter(|h| *h > f) {
        p.rect_filled(band(x0, x0 + span * h), th / 2., tone(PEARL, 0.22 * t));
    }
    if fx > x0 + 0.5 {
        p.rect_filled(band(x0, fx), th / 2., tone(hud.light, t));
    }
    // Intro and recap: quiet pearl spans over the played fill.
    for (a, b) in skips {
        let (sa, sb) = (x0 + span * a.clamp(0., 1.), x0 + span * b.clamp(0., 1.));
        let sb = sb.max(sa + 2.).min(x1);
        p.rect_filled(band(sa, sb), th / 2., tone(rgba(242, 239, 234, 0.58), t));
    }
    for m in chapter_marks(chapters, dur) {
        let mx = x0 + span * m;
        p.rect_filled(
            egui::Rect::from_min_max(
                egui::pos2(mx - 0.75, cy - th / 2.),
                egui::pos2(mx + 0.75, cy + th / 2.),
            ),
            0.,
            tone(rgba(12, 12, 15, 0.74), t),
        );
    }
    // The knob: 14 at rest, a little more under the pointer, 18 while dragged,
    // with the lamp's glow once it is in the hand.
    let d = seek_knob(hv, held) * u;
    if hv > 0.01 {
        let glow = egui::Rect::from_center_size(egui::pos2(fx, cy), egui::Vec2::splat(d + 4. * u));
        crate::glass::shadow(
            p,
            glow,
            glow.height() / 2.,
            tone(hud.light, 0.45 * hv * t),
            10,
            0,
        );
    }
    thumb_shadow(p, egui::pos2(fx, cy), d, 0.6 * t);
    p.circle_filled(egui::pos2(fx, cy), d / 2., tone(PEARL, t));
    if focus {
        ring(p, seek_focus(x0, x1, cy, u), 9. * u, t);
    }
    if known {
        // Keyboard focus shows the time at the handle, so remote steps read.
        let at = hover_f.or(scrub).or(focus.then_some(f)).map(|h| {
            let secs = if hover_f.is_none() && scrub.is_none() {
                gone.unwrap_or(pos)
            } else {
                f64::from(h) * dur
            };
            (h, secs)
        });
        // It comes and goes in a moment, and goes where it was last.
        let bubble = id.with("bubble");
        let time = ui.style().animation_time.min(0.1);
        let there = ui.ctx().animate_bool_with_time(bubble, at.is_some(), time);
        let t = t * there;
        if let Some(at) = at {
            ui.data_mut(|d| d.insert_temp(bubble, at));
        }
        let last = || ui.data(|d| d.get_temp::<(f32, f64)>(bubble));
        if let Some((h, secs)) = at.or_else(|| last().filter(|_| there > 0.01)) {
            let hx = x0 + span * h;
            let (text, font) = (clock(secs, long), strong(12. * u));
            let size = figures(p, &text, &font).1;
            // Inside a chapter the bubble names it over the time.
            let name = (chapters.len() >= 2)
                .then(|| current_chapter(chapters, secs))
                .flatten()
                .map(|i| chapters[i].title.trim())
                .filter(|n| !n.is_empty())
                .map(|n| clipped(ui, n, font.clone(), tone(PEARL, t), 180. * u, 0.));
            let name_h = name.as_ref().map_or(0., |g| g.size().y + 2. * u);
            let inner = name.as_ref().map_or(size.x, |g| g.size().x.max(size.x));
            // The picture there, where a pointer or a finger points; the keys go by the time.
            let pointed = hover_f.is_some() || scrub.is_some() || at.is_none() && !focus;
            let still = pointed.then(|| peek(secs)).flatten().map(|it| {
                let w = 236. * u * (it.aspect / 1.778).clamp(0.6, 1.15).sqrt();
                (it.still, egui::vec2(w, w / it.aspect))
            });
            let pad = 5. * u;
            let picture = still.as_ref().map_or(egui::Vec2::ZERO, |s| s.1);
            let (bw, bh) = (
                (inner + 20. * u).max(picture.x + 2. * pad),
                size.y + name_h + 8. * u + if picture.y > 0. { picture.y + pad } else { 0. },
            );
            let lift = (if hud.touch { 30. } else { 14. }) * u;
            // Over the bar as far as it is wide enough, on a phone over the whole screen.
            let room = if bw <= r.width() { r } else { ui.max_rect() };
            let (least, most) = (room.left() + bw / 2., room.right() - bw / 2.);
            let cx = hx.min(most).max(least);
            let b = egui::Rect::from_min_size(
                egui::pos2(cx - bw / 2., cy - lift - bh),
                egui::vec2(bw, bh),
            );
            p.rect_filled(b, 10. * u, tone(rgba(12, 12, 15, 0.90), t));
            p.rect_stroke(
                b,
                10. * u,
                egui::Stroke::new(1.0_f32, tone(PEARL, 0.18 * t)),
                egui::StrokeKind::Inside,
            );
            if let Some((still, size)) = still {
                let min = egui::pos2(b.center().x - size.x / 2., b.top() + pad);
                let at = egui::Rect::from_min_size(min, size);
                match still {
                    Some((id, ink)) => {
                        p.add(super::frames::textured(id, at, 6. * u, tone(ink, t)));
                    }
                    None => {
                        p.rect_filled(at, 6. * u, tone(white(0.06), t));
                    }
                }
            }
            let words = b.bottom() - 4. * u - size.y - name_h;
            if let Some(g) = name {
                p.galley(egui::pos2(b.center().x - g.size().x / 2., words), g, PEARL);
            }
            paint_figures(
                p,
                egui::pos2(b.center().x, b.bottom() - 4. * u - size.y / 2.),
                Align2::CENTER_CENTER,
                &text,
                &font,
                tone(PEARL, t),
            );
        }
    }
    SeekOut {
        shown: scrub.map(|f| f64::from(f) * dur).or(gone),
        commit,
        relative,
    }
}

/// The seek track's thickness (points at u = 1): 4 at rest, 6 when `hot`
/// (hovered, dragged or focused).
pub(super) fn seek_track(hot: f32) -> f32 {
    4. + 2. * hot.clamp(0., 1.)
}

/// The seek knob's diameter (points at u = 1): 14 at rest, 15 under the
/// pointer, 18 while `held` (dragged).
pub(super) fn seek_knob(hot: f32, held: f32) -> f32 {
    let (hot, held) = (hot.clamp(0., 1.), held.clamp(0., 1.));
    (14. + hot).max(14. + 4. * held)
}

/// The ring drawn round a focused seek line.
pub(super) fn seek_focus(x0: f32, x1: f32, cy: f32, u: f32) -> egui::Rect {
    egui::Rect::from_min_max(
        egui::pos2(x0 - 8. * u, cy - 9. * u),
        egui::pos2(x1 + 8. * u, cy + 9. * u),
    )
}
/// Volume 0..=1.5, amber past 100 %. Returns the new value while changing.
/// Focused, Left/Right step by [`VOLUME_STEP`].
pub(super) fn volume_slider(
    ui: &egui::Ui,
    id: egui::Id,
    r: egui::Rect,
    v: f64,
    muted: bool,
    hud: &Hud,
    t: f32,
) -> Option<f64> {
    let resp = ui
        .interact(r, id, egui::Sense::click_and_drag())
        .on_hover_cursor(egui::CursorIcon::PointingHand);
    resp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Slider, true, tr!("Volume")));
    let u = hud.u;
    let (x0, x1) = (r.left() + 6. * u, r.right() - 6. * u);
    let span = (x1 - x0).max(1.);
    let down = resp.is_pointer_button_down_on();
    let focus = resp.has_focus();
    // Steps sent but not yet reported by the engine, so fast repeats add up.
    let key_id = id.with("key");
    let now = ui.input(|i| i.time);
    let held = ui
        .data(|d| d.get_temp::<(f64, f64)>(key_id))
        .filter(|(_, at)| now - at < 0.5)
        .map(|(x, _)| x);
    // A tap whose press and release share one UI frame is never seen down.
    let tapped = resp.clicked_by(egui::PointerButton::Primary);
    let mut out = None;
    if down || tapped {
        if let Some(p) = resp.interact_pointer_pos() {
            let nv = volume_at((p.x - x0) / span);
            if (nv - v).abs() > 0.004 {
                out = Some(nv);
            }
        }
    } else if focus {
        lock_arrows(ui, id, false);
        let steps = arrow_steps(ui);
        if steps != 0 {
            let nv = volume_step(held.unwrap_or(v), steps);
            if (nv - v).abs() > 1e-6 {
                out = Some(nv);
            }
            ui.data_mut(|d| d.insert_temp(key_id, (nv, now)));
        }
    }
    let shown = out.or(held.filter(|_| focus)).unwrap_or(v);
    let f = (shown / VOLUME_MAX).clamp(0., 1.) as f32;
    let hv = ui.ctx().animate_bool_with_time(
        id.with("hv"),
        resp.hovered() || down || focus,
        ui.style().animation_time.min(0.12),
    );
    let th = (3. + 1.5 * hv) * u;
    let cy = r.center().y;
    let p = ui.painter();
    let band = |a: f32, b: f32| {
        egui::Rect::from_min_max(egui::pos2(a, cy - th / 2.), egui::pos2(b, cy + th / 2.))
    };
    p.rect_filled(band(x0, x1), th / 2., tone(white(0.22), t));
    let fx = x0 + span * f;
    if fx > x0 + 0.5 {
        // Amber past 100 %: the boost is worth noticing.
        let fill = if muted {
            tone(PEARL, 0.36)
        } else if shown > 1.004 {
            AMBER
        } else {
            hud.light
        };
        p.rect_filled(band(x0, fx), th / 2., tone(fill, t));
    }
    let d = 11. * u * (1. + 0.2 * hv);
    thumb_shadow(p, egui::pos2(fx, cy), d, 0.55 * t);
    p.circle_filled(
        egui::pos2(fx, cy),
        d / 2.,
        tone(if muted { DUST } else { PEARL }, t),
    );
    if focus {
        ring(p, seek_focus(x0, x1, cy, u), 9. * u, t);
    }
    let tip = if muted {
        tr!("Volume: muted").to_owned()
    } else {
        tr!("Volume {}%", (shown * 100.).round() as i64)
    };
    crate::glass::orb_tip(ui, &resp, r, &tip);
    out
}

pub(super) struct Plan {
    /// Every control in the order Tab walks them: top bar, transport, seek
    /// bar, bottom row.
    pub(super) items: Vec<(Item, egui::Rect)>,
    pub(super) back: egui::Rect,
    pub(super) seek: egui::Rect,
    pub(super) left: egui::Rect,
    pub(super) right: egui::Rect,
    /// Top edge of the bottom block (the seek row).
    pub(super) top: f32,
    /// Where the title must stop, short of the orbs on the right.
    pub(super) title_end: f32,
    /// Between the centre play and Forward: where the two halves of the top bar
    /// meet for the arrow keys.
    pub(super) split: f32,
    /// How far the bars still have to slide in: 0 once the HUD is fully shown.
    pub(super) rise: f32,
}

impl Plan {
    /// The bars slide in from their edges and the transport grows into place.
    pub(super) fn ease(&mut self, t: f32, hud: &Hud) {
        self.rise = (1. - t) * 0.35;
        let drop = egui::vec2(0., self.rise * (hud.h + hud.seek_h));
        let lift = egui::vec2(0., -self.rise * hud.orb);
        for (item, r) in &mut self.items {
            *r = match item.zone() {
                Zone::Transport => {
                    egui::Rect::from_center_size(r.center(), r.size() * (0.94 + 0.06 * t))
                }
                Zone::Top => r.translate(lift),
                Zone::Bottom => r.translate(drop),
            };
        }
        self.back = self.back.translate(lift);
        for r in [&mut self.seek, &mut self.left, &mut self.right] {
            *r = r.translate(drop);
        }
    }
}

/// HUD geometry: Back, the title and the sheet orbs along the top; Rewind,
/// Play and Forward in the middle of the picture (at `centre_y`); and a
/// bottom block of the clocks either side of the seek bar over one
/// right-aligned row of orbs.
pub(super) fn hud_plan(
    ui: &egui::Ui,
    rect: egui::Rect,
    hud: &Hud,
    long: bool,
    centre_y: f32,
    avail: Avail,
) -> Plan {
    let u = hud.u;
    let cx = rect.center().x;
    // Top bar, left to right: what else to watch (Episodes, Clips, Sources,
    // Chapters), how it plays (Speed, Sleep, Picture), then Shortcuts and Info.
    // A narrow screen drops the gaps between the groups, shrinks the orbs and,
    // when they still crowd the title, leaves out the least needed ones.
    let orb = if hud.compact { 44. } else { hud.orb };
    // Both bars hang from the window's edges (Flutter: top 20, bottom 16), so
    // a letterboxed film keeps them on its black bands, over their scrims.
    let top = rect.top() + hud.m;
    let at = |x: f32| egui::Rect::from_min_size(egui::pos2(x, top), egui::Vec2::splat(orb));
    let mut bar = top_items(avail);
    let room = (rect.right() - hud.m) - (rect.left() + hud.m + orb + 10. * u + 60.);
    while top_width(&bar, orb, hud.compact, u) > room {
        let Some(drop) = TOP_DROP_ORDER
            .iter()
            .find_map(|d| bar.iter().position(|i| i == d))
        else {
            break;
        };
        bar.remove(drop);
    }
    let mut x = rect.right() - hud.m;
    let mut items = Vec::new();
    for (n, item) in bar.iter().enumerate().rev() {
        x -= orb;
        items.push((*item, at(x)));
        if n > 0 {
            x -= top_gap(bar[n - 1], *item, hud.compact, u);
        }
    }
    let title_end = x - 12. * u;
    items.reverse();

    let disc = |x: f32, d: f32| {
        egui::Rect::from_center_size(egui::pos2(x, centre_y), egui::Vec2::splat(d))
    };
    let gap = hud.transport_gap(rect.width());
    let step = (PLAY_ORB + SKIP_ORB) / 2. * u + gap;
    items.extend([
        (Item::Back10, disc(cx - step, SKIP_ORB * u)),
        (Item::Play, disc(cx, PLAY_ORB * u)),
        (Item::Fwd10, disc(cx + step, SKIP_ORB * u)),
    ]);

    // The bottom row reads audio, subtitles, fit, full screen, mute, volume:
    // the slider keeps Left/Right for itself, so it sits at the end of the
    // row where the arrow keys never have to cross it.
    let h = hud.h;
    let base = if hud.compact { 12. } else { 16. * u };
    let bottom = rect.bottom() - base;
    // Wide windows and landscape tablets read the timeline and the orbs as one
    // row (the Flutter layout); TV, portrait tablets and narrow windows keep two rows.
    let single = !hud.compact
        && !hud.tv
        && (rect.width() >= 900.
            || (hud.touch && rect.width() >= 720. && rect.width() >= rect.height()));
    let mut x = rect.right() - hud.m;
    let mut place = |item: Item, w: f32| {
        // (The narrowest phones have less room than the row asks for: its last button gives way.)
        let w = w.min(x - rect.left() - hud.m);
        x -= w;
        (
            item,
            egui::Rect::from_min_size(egui::pos2(x, bottom - h), egui::vec2(w, h)),
        )
    };
    let mut row: Vec<(Item, egui::Rect)> = Vec::new();
    row.extend((rect.width() >= 640.).then(|| place(Item::Volume, 90. * u)));
    row.push(place(Item::Mute, h));
    row.push(place(Item::Full, h));
    row.push(place(Item::Fit, word_button_width(ui, h, u)));
    if avail.subtitles {
        row.push(place(Item::Subtitles, h));
    }
    if avail.audio {
        row.push(place(Item::Audio, h));
    }
    // The Next pill leads the row: the slider at its end keeps Left/Right, so
    // anything after it would be out of the arrow keys' reach.
    if let Some(next) = avail.next {
        let w = pill_width(ui, next.label(rect.width()), hud);
        let (item, mut r) = place(Item::Next, w + 8. * u);
        r.max.x -= 8. * u;
        r = r.shrink2(egui::vec2(0., 4. * u));
        row.push((item, r));
    }
    row.reverse();

    let seek_top = if single {
        bottom - h / 2. - hud.seek_h / 2.
    } else {
        bottom - h - 2. * u - hud.seek_h
    };
    let orbs_left = row.first().map_or(rect.right() - hud.m, |(_, r)| r.left());
    let clock_font = strong(13. * u);
    let sample = if long { "8:88:88" } else { "88:88" };
    let pad = 16. * u;
    let left_w = (figures(ui.painter(), sample, &clock_font).1.x + pad).max(58. * u);
    let right_w = (figures(ui.painter(), &format!("-{sample}"), &clock_font)
        .1
        .x
        + pad)
        .max(62. * u);
    let (x0, mut x1) = (rect.left() + hud.m + 4. * u, rect.right() - hud.m);
    if single {
        x1 = orbs_left - 8. * u;
    }
    let band = |a: f32, b: f32| {
        egui::Rect::from_min_max(
            egui::pos2(a, seek_top),
            egui::pos2(b, seek_top + hud.seek_h),
        )
    };
    let seek = band(x0 + left_w + 2. * u, x1 - right_w - 2. * u);
    items.push((Item::Seek, seek));
    items.extend(row);
    Plan {
        items,
        back: at(rect.left() + hud.m),
        seek,
        left: band(x0, x0 + left_w),
        right: band(x1 - right_w, x1),
        top: seek_top,
        title_end,
        split: cx + PLAY_ORB / 2. * u + gap / 2.,
        rise: 0.,
    }
}

/// The top bar's orbs, left to right, for what is available.
pub(super) fn top_items(avail: Avail) -> Vec<Item> {
    [
        (avail.episodes, Item::Episodes),
        (avail.clips, Item::Clips),
        (avail.sources, Item::Sources),
        (avail.chapters, Item::Chapters),
        (true, Item::Speed),
        (avail.pip, Item::Pip),
        (true, Item::Sleep),
        (avail.picture, Item::Picture),
        (avail.shortcuts, Item::Shortcuts),
        (true, Item::Info),
    ]
    .into_iter()
    .filter_map(|(on, item)| on.then_some(item))
    .collect()
}

/// Which top-bar orbs a narrow screen gives up first. Episodes, Sources and Info always stay.
pub(super) const TOP_DROP_ORDER: [Item; 7] = [
    Item::Shortcuts,
    Item::Clips,
    Item::Chapters,
    Item::Sleep,
    Item::Pip,
    Item::Picture,
    Item::Speed,
];

/// The group a top-bar orb belongs to: 0 what to watch, 1 how it plays, 2 help.
pub(super) fn top_group(item: Item) -> u8 {
    match item {
        Item::Episodes | Item::Clips | Item::Sources | Item::Chapters => 0,
        Item::Speed | Item::Pip | Item::Sleep | Item::Picture => 1,
        _ => 2,
    }
}

/// Space between two neighbouring top-bar orbs: 12 between groups, 4 between Shortcuts and Info.
pub(super) fn top_gap(a: Item, b: Item, compact: bool, u: f32) -> f32 {
    if compact {
        return 0.;
    }
    let (ga, gb) = (top_group(a), top_group(b));
    u * if ga != gb {
        12.
    } else if ga == 2 {
        4.
    } else {
        0.
    }
}

pub(super) fn top_width(bar: &[Item], orb: f32, compact: bool, u: f32) -> f32 {
    bar.len() as f32 * orb
        + bar
            .windows(2)
            .map(|w| top_gap(w[0], w[1], compact, u))
            .sum::<f32>()
}

/// Width of a small pill with an icon and `label`.
pub(super) fn pill_width(ui: &egui::Ui, label: &str, hud: &Hud) -> f32 {
    let u = hud.u;
    let g = ui
        .painter()
        .layout_no_wrap(label.to_owned(), strong(13.5 * u), C::WHITE);
    g.size().x + 2. * 18. * u
}

/// A glass pill button over the picture, a word and nothing else: lamp-filled when `accent`, focus ring, accessible
/// label. Used by the prompts and the error panel.
#[allow(clippy::too_many_arguments)]
pub(super) fn pill_button(
    ui: &egui::Ui,
    id: egui::Id,
    r: egui::Rect,
    label: &str,
    accent: bool,
    glass: bool,
    hud: &Hud,
) -> egui::Response {
    pill_button_alpha(ui, id, r, label, accent, glass, hud, 1.)
}

#[allow(clippy::too_many_arguments)]
pub(super) fn pill_button_alpha(
    ui: &egui::Ui,
    id: egui::Id,
    r: egui::Rect,
    label: &str,
    accent: bool,
    glass: bool,
    hud: &Hud,
    t: f32,
) -> egui::Response {
    let resp = ui
        .interact(r, id, egui::Sense::click())
        .on_hover_cursor(egui::CursorIcon::PointingHand);
    resp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, label));
    if resp.clicked() && ui.input(|i| i.pointer.any_released()) {
        resp.surrender_focus();
    }
    let p = ui.painter();
    let hot = resp.hovered() || resp.has_focus() || resp.is_pointer_button_down_on();
    let radius = r.height() / 2.;
    let ink = if accent {
        p.rect_filled(
            r,
            radius,
            tone(
                if hot {
                    hud.light.gamma_multiply(0.9)
                } else {
                    hud.light
                },
                t,
            ),
        );
        tone(C::BLACK, t)
    } else {
        if glass {
            p.rect_filled(r, radius, tone(dense(), t));
            rim(p, r, radius, t);
        }
        p.rect_filled(r, radius, tone(white(if hot { 0.16 } else { 0.09 }), t));
        tone(PEARL, t)
    };
    let g = p.layout_no_wrap(label.to_owned(), strong(13.5 * hud.u), C::WHITE);
    p.galley_with_override_text_color(r.center() - g.size() / 2., g, ink);
    if resp.has_focus() {
        ring(p, r, radius, t);
    }
    resp
}

/// "Unable to play this source": an amber mark, two lines and the ways out (Retry, Switch
/// source, Close) in a glass panel.
pub(super) struct Notice {
    pub(super) title: Arc<egui::Galley>,
    pub(super) hint: Arc<egui::Galley>,
    pub(super) pad: f32,
    pub(super) size: egui::Vec2,
    /// `(button, width)`, laid out in rows of `rows`.
    pub(super) buttons: Vec<(NoticeButton, f32)>,
    pub(super) rows: Vec<std::ops::Range<usize>>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum NoticeButton {
    Retry,
    Switch,
    Close,
}

impl NoticeButton {
    pub(super) fn key(self) -> &'static str {
        match self {
            NoticeButton::Retry => "retry",
            NoticeButton::Switch => "switch",
            NoticeButton::Close => "close-player",
        }
    }
    pub(super) fn label(self) -> &'static str {
        match self {
            NoticeButton::Retry => tr!("Retry"),
            NoticeButton::Switch => tr!("Switch source"),
            NoticeButton::Close => tr!("Close"),
        }
    }
}

/// Buttons of `widths` in rows no wider than `max`, `gap` apart.
pub(super) fn wrap_rows(widths: &[f32], max: f32, gap: f32) -> Vec<std::ops::Range<usize>> {
    let mut rows = Vec::new();
    let (mut from, mut w) = (0, 0.);
    for (i, bw) in widths.iter().enumerate() {
        if i > from && w + gap + bw > max {
            rows.push(from..i);
            from = i;
            w = 0.;
        }
        w += if i > from { gap } else { 0. } + bw;
    }
    if from < widths.len() {
        rows.push(from..widths.len());
    }
    rows
}

impl Notice {
    pub(super) fn new(
        ui: &egui::Ui,
        rect: egui::Rect,
        hud: &Hud,
        hint: &str,
        buttons: &[NoticeButton],
    ) -> Self {
        let u = hud.u;
        let pad = if hud.compact { 20. } else { 28. * u };
        let wrap = ((rect.width() - 2. * hud.m).min(520. * u) - 2. * pad).max(120.);
        let centred = |text: &str, font: egui::FontId, colour: C| {
            let mut job = egui::text::LayoutJob::simple(text.to_owned(), font, colour, wrap);
            job.halign = egui::Align::Center;
            ui.painter().layout_job(job)
        };
        let title = centred(tr!("Unable to play this source"), strong(16. * u), PEARL);
        let hint = centred(hint, egui::FontId::proportional(14. * u), DUST);
        let buttons: Vec<(NoticeButton, f32)> = buttons
            .iter()
            .map(|b| (*b, pill_width(ui, b.label(), hud)))
            .collect();
        let widths: Vec<f32> = buttons.iter().map(|b| b.1).collect();
        let rows = wrap_rows(&widths, wrap, 10. * u);
        let row_w = rows
            .iter()
            .map(|r| widths[r.clone()].iter().sum::<f32>() + 10. * u * (r.len() as f32 - 1.))
            .fold(0., f32::max);
        let buttons_h = if rows.is_empty() {
            0.
        } else {
            16. * u + rows.len() as f32 * 40. * u + (rows.len() as f32 - 1.) * 10. * u
        };
        let size = egui::vec2(
            title.size().x.max(hint.size().x).max(row_w) + 2. * pad,
            2. * pad + 40. * u + title.size().y + 6. * u + hint.size().y + buttons_h,
        );
        Self {
            title,
            hint,
            pad,
            size,
            buttons,
            rows,
        }
    }
    /// The remote stays on the buttons: the button an arrow leads to, or the first when none has
    /// the focus. The controls behind the panel show no focus of their own on a television.
    pub(super) fn travel(&self, ctx: &egui::Context, hid: egui::Id) -> Option<egui::Id> {
        let ids: Vec<_> = self
            .buttons
            .iter()
            .map(|(b, _)| hid.with(b.key()))
            .collect();
        let focused = ctx.memory(|m| m.focused());
        let at = focused.and_then(|f| ids.iter().position(|i| *i == f));
        let step = ctx.input(|i| {
            let n = |k| i.num_presses(k) as i32;
            n(Key::ArrowRight) + n(Key::ArrowDown) - n(Key::ArrowLeft) - n(Key::ArrowUp)
        });
        ctx.memory_mut(|m| m.move_focus(egui::FocusDirection::None));
        let to = at.map_or(0, |at| {
            (at as i32 + step).clamp(0, ids.len() as i32 - 1) as usize
        });
        (at != Some(to)).then(|| ids[to])
    }
    /// Paints the panel and its buttons; returns the one pressed.
    pub(super) fn show(
        &self,
        ui: &egui::Ui,
        centre: egui::Pos2,
        hud: &Hud,
        hid: egui::Id,
    ) -> Option<NoticeButton> {
        let u = hud.u;
        let p = ui.painter();
        let r = egui::Rect::from_center_size(centre, self.size);
        panel(p, r, 24. * u);
        let mut y = r.top() + self.pad;
        icons::paint(
            p,
            egui::Rect::from_center_size(
                egui::pos2(centre.x, y + 15. * u),
                egui::Vec2::splat(30. * u),
            ),
            &icons::ALERT,
            AMBER,
            false,
        );
        y += 40. * u;
        p.galley(egui::pos2(centre.x, y), self.title.clone(), PEARL);
        y += self.title.size().y + 6. * u;
        p.galley(egui::pos2(centre.x, y), self.hint.clone(), DUST);
        y += self.hint.size().y + 16. * u;
        let mut pressed = None;
        for row in &self.rows {
            let items = &self.buttons[row.clone()];
            let w = items.iter().map(|b| b.1).sum::<f32>() + 10. * u * (items.len() as f32 - 1.);
            let mut x = centre.x - w / 2.;
            for (n, (b, bw)) in items.iter().enumerate() {
                let br = egui::Rect::from_min_size(egui::pos2(x, y), egui::vec2(*bw, 40. * u));
                let accent = row.start + n == 0;
                if pill_button(ui, hid.with(b.key()), br, b.label(), accent, false, hud).clicked() {
                    pressed = Some(*b);
                }
                x += bw + 10. * u;
            }
            y += 50. * u;
        }
        pressed
    }
}

/// Waiting on data: a pearl arc turning on a faint ring, just outside the centre play.
pub(super) fn spinner(p: &egui::Painter, c: egui::Pos2, time: f64, hud: &Hud) {
    let u = hud.u;
    let radius = 47. * u;
    p.circle_stroke(c, radius, egui::Stroke::new(2. * u, white(0.14)));
    let start = (time * 0.9 % 1.) as f32 * std::f32::consts::TAU;
    let arc: Vec<egui::Pos2> = (0..=24)
        .map(|i| {
            let a = start + 1.6 * i as f32 / 24.;
            c + egui::vec2(a.cos(), a.sin()) * radius
        })
        .collect();
    p.add(egui::Shape::line(arc, egui::Stroke::new(2.5 * u, PEARL)));
}

/// A short status line in a small glass pill, centred on `at`. One too long for the screen
/// goes on below. Returns where the pill is.
pub(super) fn note(p: &egui::Painter, at: egui::Pos2, text: &str, hud: &Hud) -> egui::Rect {
    let u = hud.u;
    let screen = p.clip_rect();
    let side = (at.x - screen.left()).min(screen.right() - at.x);
    let mut job = egui::text::LayoutJob::simple(
        text.to_owned(),
        strong(13. * u),
        PEARL,
        (2. * (side - hud.m) - 28. * u).max(120.),
    );
    job.halign = egui::Align::Center;
    let g = p.layout_job(job);
    let line = g.rows.first().map_or(0., |row| row.height());
    let r = egui::Rect::from_min_size(
        egui::pos2(at.x - g.size().x / 2. - 14. * u, at.y - line / 2. - 7. * u),
        g.size() + egui::vec2(28., 14.) * u,
    );
    let round = (line / 2. + 7. * u).min(r.height() / 2.);
    p.rect_filled(r, round, dense());
    rim(p, r, round, 1.);
    p.galley(egui::pos2(at.x, r.top() + 7. * u), g, PEARL);
    r
}

/// Metadata shown on the second line under the player title (Flutter parity):
/// episode subtitle / resolution / codec, HDR tag in lamp colour, and file size.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct TopMeta {
    pub(super) subtitle: Option<String>,
    pub(super) quality: Option<String>,
    pub(super) hdr: Option<String>,
    pub(super) size: Option<String>,
}

impl TopMeta {
    pub(super) fn is_empty(&self) -> bool {
        self.subtitle.is_none()
            && self.quality.is_none()
            && self.hdr.is_none()
            && self.size.is_none()
    }
}

pub(super) fn build_top_meta(
    s: &EngineState,
    diag: &PlaybackDiagnostics,
    lineup: &Lineup,
) -> TopMeta {
    let subtitle = lineup.episodes.current_episode().map(|ep| ep.line());
    let current_src = lineup.sources.current_source();
    let res = resolution_class(i64::from(s.width), i64::from(s.height));
    let quality = current_src
        .and_then(|src| src.quality.map(str::to_owned))
        .or_else(|| (!res.is_empty()).then(|| res.to_owned()))
        .map(|q| {
            if !s.codec.is_empty() && subtitle.is_none() && current_src.is_none() {
                format!("{q} · {}", s.codec.to_uppercase())
            } else {
                q
            }
        })
        .or_else(|| (!s.codec.is_empty()).then(|| s.codec.to_uppercase()));
    let hdr = current_src
        .and_then(|src| src.hdr.map(str::to_owned))
        .or_else(|| {
            if diag.source.dolby_vision {
                Some("DV".to_owned())
            } else {
                let tr = if diag.source.bit_depth > 0 {
                    diag.source.transfer
                } else {
                    s.transfer
                };
                match tr {
                    TransferFunction::Pq => Some("HDR10".to_owned()),
                    TransferFunction::Hlg => Some("HLG".to_owned()),
                    TransferFunction::Sdr => None,
                }
            }
        });
    let size = current_src.and_then(choices::source_size_label);
    TopMeta {
        subtitle,
        quality,
        hdr,
        size,
    }
}

pub(super) fn layout_top_meta(
    ui: &egui::Ui,
    meta: &TopMeta,
    max_w: f32,
    hud: &Hud,
    t: f32,
) -> Option<Arc<egui::Galley>> {
    if meta.is_empty() {
        return None;
    }
    let u = hud.u;
    let normal_col = tone(rgba(242, 239, 234, 0.72), t);
    let normal_fmt = egui::TextFormat::simple(egui::FontId::proportional(13. * u), normal_col);
    let hdr_fmt = egui::TextFormat::simple(strong(13. * u), tone(hud.light, t));
    let mut job = egui::text::LayoutJob::default();
    let mut first = true;
    let mut push = |text: &str, fmt: egui::TextFormat| {
        if !first {
            job.append(" · ", 0., normal_fmt.clone());
        }
        first = false;
        job.append(text, 0., fmt);
    };
    if let Some(sub) = meta.subtitle.as_deref() {
        push(sub, normal_fmt.clone());
    }
    if let Some(q) = meta.quality.as_deref() {
        push(q, normal_fmt.clone());
    }
    if let Some(hdr) = meta.hdr.as_deref() {
        push(hdr, hdr_fmt);
    }
    if let Some(sz) = meta.size.as_deref() {
        push(sz, normal_fmt.clone());
    }
    job.wrap.max_width = max_w.max(1.);
    job.wrap.max_rows = 1;
    job.wrap.break_anywhere = true;
    job.wrap.overflow_character = Some('…');
    Some(ui.painter().layout_job(job))
}
