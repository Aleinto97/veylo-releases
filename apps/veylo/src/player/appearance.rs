//! Picture and text caption appearance for the current session (FLUTTER-SPEC sheets, §6A.1).
//!
//! Plain data: no engine state, no GPU locks, no store writes. The player keeps one
//! [`Appearance`], turns sheet rows into [`Action`]s, calls [`Appearance::apply`] and, when it
//! answers [`Effect::Picture`], hands [`Appearance::apply_to`] the presenter's current settings
//! and gives the result to `VideoPresenter::set_settings` (the EGL renderer). Text captions are
//! drawn by [`Captions::paint`].
//!
//! Offered: brightness, contrast, saturation, gamma and bicubic scaling. Every other renderer
//! setting (zoom, sharpening, HDR) is carried through untouched.
use egui::{self, Color32 as C};
use veylo_player::render::VideoRenderSettings;
use veylo_player::SubtitlePlacement;

/// One press of a picture stepper, on the shared `-50..=50` scale.
pub const PICTURE_STEP: i8 = 5;
/// One press of the caption size stepper, in percent.
pub const CAPTION_SIZE_STEP: u16 = 10;
/// Caption size bounds, in percent.
pub const CAPTION_SIZE_MIN: u16 = 60;
pub const CAPTION_SIZE_MAX: u16 = 200;
/// One press of the caption position stepper, in percent of the picture height.
pub const CAPTION_POSITION_STEP: u8 = 2;
/// Caption position bounds: 100 sits on the bottom edge, smaller values rise.
pub const CAPTION_POSITION_MIN: u8 = 70;
pub const CAPTION_POSITION_MAX: u8 = 100;
/// The position that matches the player's original caption placement.
pub const CAPTION_POSITION_DEFAULT: u8 = 95;

/// Which way a stepper moves.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    /// The `−` button (for position: `Higher`).
    Down,
    /// The `+` button (for position: `Lower`).
    Up,
}

impl Step {
    fn sign(self) -> i32 {
        match self {
            Step::Down => -1,
            Step::Up => 1,
        }
    }
}

/// A picture level the wgpu renderer applies.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Adjust {
    Brightness,
    Contrast,
    Saturation,
    Gamma,
}

impl Adjust {
    /// Sheet order.
    pub const ALL: [Adjust; 4] = [
        Adjust::Brightness,
        Adjust::Contrast,
        Adjust::Saturation,
        Adjust::Gamma,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Adjust::Brightness => tr!("Brightness"),
            Adjust::Contrast => tr!("Contrast"),
            Adjust::Saturation => tr!("Saturation"),
            Adjust::Gamma => tr!("Gamma"),
        }
    }

    /// Level bounds on the `-50..=50` scale. Contrast and gamma stop where the renderer's own
    /// floor ([`VideoRenderSettings::clamped`]) would make further presses do nothing.
    pub fn range(self) -> (i8, i8) {
        match self {
            Adjust::Brightness | Adjust::Saturation => (-50, 50),
            Adjust::Contrast => (-40, 50),
            Adjust::Gamma => (-25, 50),
        }
    }
}

/// Text caption colours, as the subtitle sheet's swatches offer them.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum CaptionColor {
    Bone,
    /// The player's original caption colour.
    #[default]
    White,
    Yellow,
    Cyan,
}

impl CaptionColor {
    /// Swatch order.
    pub const ALL: [CaptionColor; 4] = [
        CaptionColor::Bone,
        CaptionColor::White,
        CaptionColor::Yellow,
        CaptionColor::Cyan,
    ];

    pub fn label(self) -> &'static str {
        match self {
            CaptionColor::Bone => tr!("Bone"),
            CaptionColor::White => tr!("White"),
            CaptionColor::Yellow => tr!("Yellow"),
            CaptionColor::Cyan => tr!("Cyan"),
        }
    }

    #[cfg(test)]
    pub fn hex(self) -> &'static str {
        match self {
            CaptionColor::Bone => "#F2EFEA",
            CaptionColor::White => "#FFFFFF",
            CaptionColor::Yellow => "#F5C518",
            CaptionColor::Cyan => "#7DD3FC",
        }
    }

    pub fn color(self) -> C {
        match self {
            CaptionColor::Bone => crate::glass::WHITE,
            CaptionColor::White => C::WHITE,
            CaptionColor::Yellow => C::from_rgb(0xF5, 0xC5, 0x18),
            CaptionColor::Cyan => C::from_rgb(0x7D, 0xD3, 0xFC),
        }
    }
}

/// Picture levels on the shared `-50..=50` scale (0 = neutral) and the scaling choice.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Picture {
    pub brightness: i8,
    pub contrast: i8,
    pub saturation: i8,
    pub gamma: i8,
    /// Bicubic instead of bilinear scaling.
    pub high_quality_scaling: bool,
}

impl Picture {
    pub fn level(&self, a: Adjust) -> i8 {
        match a {
            Adjust::Brightness => self.brightness,
            Adjust::Contrast => self.contrast,
            Adjust::Saturation => self.saturation,
            Adjust::Gamma => self.gamma,
        }
    }

    fn level_mut(&mut self, a: Adjust) -> &mut i8 {
        match a {
            Adjust::Brightness => &mut self.brightness,
            Adjust::Contrast => &mut self.contrast,
            Adjust::Saturation => &mut self.saturation,
            Adjust::Gamma => &mut self.gamma,
        }
    }

    /// Whether every level is neutral and scaling is the default.
    pub fn is_default(&self) -> bool {
        *self == Self::default()
    }

    /// `base` with these levels and scaling put in, clamped. Every other field of `base`
    /// (zoom, aspect, HDR, sharpening, ...) is kept as it is.
    pub fn apply_to(&self, base: VideoRenderSettings) -> VideoRenderSettings {
        let level = |a: Adjust| {
            let (lo, hi) = a.range();
            f32::from(self.level(a).clamp(lo, hi))
        };
        VideoRenderSettings {
            brightness: level(Adjust::Brightness) / 100.,
            contrast: 1. + level(Adjust::Contrast) / 50.,
            saturation: 1. + level(Adjust::Saturation) / 50.,
            gamma: 1. + level(Adjust::Gamma) / 50.,
            high_quality_scaling: self.high_quality_scaling,
            ..base
        }
        .clamped()
    }
}

/// Text caption preferences.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Captions {
    /// Size in percent of the base size, `60..=200`.
    pub size_pct: u16,
    /// Placement in percent of the picture height, `70..=100` (100 = bottom edge).
    pub position: u8,
    /// A dark box behind the text; without it the text gets a dark outline.
    pub boxed: bool,
    pub color: CaptionColor,
}

impl Default for Captions {
    /// The player's original look: white text on a dark box, 35 px above the bottom.
    fn default() -> Self {
        Self {
            size_pct: 100,
            position: CAPTION_POSITION_DEFAULT,
            boxed: true,
            color: CaptionColor::White,
        }
    }
}

/// What a sheet row does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    Adjust(Adjust, Step),
    ToggleHighQualityScaling,
    ResetPicture,
    CaptionSize(Step),
    CaptionPosition(Step),
    ToggleCaptionBox,
    CaptionColor(CaptionColor),
    ResetCaptions,
}

/// What changed after [`Appearance::apply`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Effect {
    /// Nothing (a stepper at its bound, or the value already chosen).
    None,
    /// Push [`Appearance::video`] to the renderer.
    Picture,
    /// Captions repaint with the new style on the next frame.
    Captions,
}

/// The session's picture and caption appearance.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Appearance {
    pub picture: Picture,
    pub captions: Captions,
}

impl Appearance {
    /// Renderer settings from neutral defaults plus the picture levels.
    #[cfg(test)]
    pub fn video(&self) -> VideoRenderSettings {
        self.picture.apply_to(VideoRenderSettings::default())
    }

    /// Renderer settings from `base` plus the picture levels (see [`Picture::apply_to`]).
    pub fn apply_to(&self, base: VideoRenderSettings) -> VideoRenderSettings {
        self.picture.apply_to(base)
    }

    /// Carries out `action`, keeping every value inside its bounds.
    pub fn apply(&mut self, action: Action) -> Effect {
        let before = *self;
        match action {
            Action::Adjust(a, step) => {
                let (lo, hi) = a.range();
                let v = self.picture.level_mut(a);
                *v = (i32::from(*v) + step.sign() * i32::from(PICTURE_STEP))
                    .clamp(i32::from(lo), i32::from(hi)) as i8;
            }
            Action::ToggleHighQualityScaling => {
                self.picture.high_quality_scaling = !self.picture.high_quality_scaling
            }
            Action::ResetPicture => self.picture = Picture::default(),
            Action::CaptionSize(step) => {
                let v =
                    i32::from(self.captions.size_pct) + step.sign() * i32::from(CAPTION_SIZE_STEP);
                self.captions.size_pct =
                    v.clamp(i32::from(CAPTION_SIZE_MIN), i32::from(CAPTION_SIZE_MAX)) as u16;
            }
            Action::CaptionPosition(step) => {
                let v = i32::from(self.captions.position)
                    + step.sign() * i32::from(CAPTION_POSITION_STEP);
                self.captions.position = v.clamp(
                    i32::from(CAPTION_POSITION_MIN),
                    i32::from(CAPTION_POSITION_MAX),
                ) as u8;
            }
            Action::ToggleCaptionBox => self.captions.boxed = !self.captions.boxed,
            Action::CaptionColor(c) => self.captions.color = c,
            Action::ResetCaptions => self.captions = Captions::default(),
        }
        if self.picture != before.picture {
            Effect::Picture
        } else if self.captions != before.captions {
            Effect::Captions
        } else {
            Effect::None
        }
    }

    /// Whether `action` would change anything now (a stepper at its bound would not).
    pub fn can(&self, action: Action) -> bool {
        let mut probe = *self;
        probe.apply(action) != Effect::None
    }

    /// A stepper's value text: `-5`, `0`, `15` for levels.
    pub fn level_value(&self, a: Adjust) -> String {
        self.picture.level(a).to_string()
    }

    /// `On` / `Off`.
    pub fn scaling_value(&self) -> &'static str {
        on_off(self.picture.high_quality_scaling)
    }

    /// `100%`.
    pub fn caption_size_value(&self) -> String {
        format!("{}%", self.captions.size_pct)
    }

    /// `95%`.
    pub fn caption_position_value(&self) -> String {
        format!("{}%", self.captions.position)
    }

    /// `On` / `Off`.
    pub fn caption_box_value(&self) -> &'static str {
        on_off(self.captions.boxed)
    }

    /// A short line for the OSD after `action`, read from the new state.
    pub fn notice(&self, action: Action) -> String {
        match action {
            Action::Adjust(a, _) => format!("{} {}", a.label(), self.level_value(a)),
            Action::ToggleHighQualityScaling => {
                tr!(
                    "High quality scaling {}",
                    self.scaling_value().to_lowercase()
                )
            }
            Action::ResetPicture => tr!("Picture reset").to_owned(),
            Action::CaptionSize(_) => tr!("Subtitle size {}", self.caption_size_value()),
            Action::CaptionPosition(_) => {
                tr!("Subtitle position {}", self.caption_position_value())
            }
            Action::ToggleCaptionBox => {
                tr!("Subtitle box {}", self.caption_box_value().to_lowercase())
            }
            Action::CaptionColor(c) => tr!("Subtitle colour {}", c.label().to_lowercase()),
            Action::ResetCaptions => tr!("Subtitle style reset").to_owned(),
        }
    }
}

pub fn on_off(on: bool) -> &'static str {
    if on {
        tr!("On")
    } else {
        tr!("Off")
    }
}

/// Space kept between a caption (with its box) and the window edges.
const EDGE: f32 = 8.;
/// The original gap under captions, which position 95 keeps.
const BASE_GAP: f32 = 35.;

impl Captions {
    /// Font size for a picture `rect`: the original `3.9 %` of its height (17..=40 px) times
    /// the size, but never taller than a tenth of a small window.
    pub fn font_size(&self, rect: egui::Rect) -> f32 {
        let base = (rect.height() * 0.039).clamp(17., 40.);
        let scaled =
            base * f32::from(self.size_pct.clamp(CAPTION_SIZE_MIN, CAPTION_SIZE_MAX)) / 100.;
        scaled.min((rect.height() * 0.1).max(12.))
    }

    /// Gap between the caption's bottom and the picture's bottom with no controls showing.
    fn gap(&self, rect: egui::Rect) -> f32 {
        let pos = f32::from(
            self.position
                .clamp(CAPTION_POSITION_MIN, CAPTION_POSITION_MAX),
        );
        let def = f32::from(CAPTION_POSITION_DEFAULT);
        if pos >= def {
            // 95 → 35 px, 100 → the edge margin.
            EDGE + (BASE_GAP - EDGE) * (100. - pos) / (100. - def)
        } else {
            BASE_GAP + (def - pos) / 100. * rect.height()
        }
    }

    /// Top-left corner of a caption of `size` inside `rect`. `lift` is the height the visible
    /// controls take; captions rise above it like before, and a caption already placed
    /// higher stays put. The result always lies inside `rect` (with an edge margin).
    pub fn origin(&self, rect: egui::Rect, size: egui::Vec2, lift: f32) -> egui::Pos2 {
        let lift = if lift.is_finite() { lift.max(0.) } else { 0. };
        let gap = self.gap(rect);
        let under = if lift > 0. {
            gap.max(BASE_GAP + lift)
        } else {
            gap
        };
        let top_min = rect.top() + EDGE;
        let top_max = (rect.bottom() - EDGE - size.y).max(top_min);
        let y = (rect.bottom() - under - size.y).clamp(top_min, top_max);
        let left_min = rect.left() + EDGE;
        let left_max = (rect.right() - EDGE - size.x).max(left_min);
        let x = (rect.center().x - size.x / 2.).clamp(left_min, left_max);
        egui::pos2(x, y)
    }

    /// Paints a plain text caption over the picture `rect`, above controls `lift` tall.
    /// Returns the area covered (box included).
    pub fn paint(&self, ui: &egui::Ui, rect: egui::Rect, text: &str, lift: f32) -> egui::Rect {
        let wrap = self.wrap_width(rect, rect.width());
        self.paint_with(ui, rect, text, egui::Align::Center, wrap, |size| {
            // Room for the 5 px box margin on every side.
            self.origin(rect.shrink(5.), size, lift)
        })
    }

    /// Paints a caption where its subtitle asked to be: the `\an` anchor, an explicit position
    /// and margins ([`SubtitlePlacement`]), measured on the displayed `picture` (the window
    /// `rect` is the area the caption may not leave). A default bottom-centre placement is
    /// painted by [`Captions::paint`], so the viewer's position setting still applies to it.
    pub fn paint_placed(
        &self,
        ui: &egui::Ui,
        rect: egui::Rect,
        picture: egui::Rect,
        text: &str,
        placement: &SubtitlePlacement,
        lift: f32,
    ) -> egui::Rect {
        if is_plain_bottom(placement) {
            return self.paint(ui, rect, text, lift);
        }
        let halign = match placement.horizontal() {
            0 => egui::Align::Min,
            1 => egui::Align::Center,
            _ => egui::Align::Max,
        };
        let sides = (placement.margin_l + placement.margin_r).clamp(0., 0.5);
        let wrap = self.wrap_width(rect, picture.width() * (1. - sides));
        self.paint_with(ui, rect, text, halign, wrap, |size| {
            self.placed_origin(rect, picture, size, placement, lift)
        })
    }

    /// Wrap width for a caption in `rect`, at most `room` wide.
    fn wrap_width(&self, rect: egui::Rect, room: f32) -> f32 {
        (room * 0.88).min(rect.width() - 2. * (EDGE + 5.)).max(40.)
    }

    /// Top-left corner of a caption of `size` for `placement` on `picture`, inside `rect`
    /// (with the box margin). Without an explicit position the anchor's edges are the picture's,
    /// less the margins; a bottom anchor without a margin keeps the viewer's position setting.
    pub fn placed_origin(
        &self,
        rect: egui::Rect,
        picture: egui::Rect,
        size: egui::Vec2,
        placement: &SubtitlePlacement,
        lift: f32,
    ) -> egui::Pos2 {
        let lift = if lift.is_finite() { lift.max(0.) } else { 0. };
        let col = placement.horizontal();
        // Rows from the bottom: 0 bottom, 1 middle, 2 top.
        let row = (placement.anchor.clamp(1, 9) - 1) / 3;
        let (w, h) = (picture.width(), picture.height());
        let (mut x, mut y) = match placement.position {
            Some([fx, fy]) => {
                let at = egui::pos2(
                    picture.left() + fx.clamp(0., 1.) * w,
                    picture.top() + fy.clamp(0., 1.) * h,
                );
                (
                    match col {
                        0 => at.x,
                        1 => at.x - size.x / 2.,
                        _ => at.x - size.x,
                    },
                    match row {
                        2 => at.y,
                        1 => at.y - size.y / 2.,
                        _ => at.y - size.y,
                    },
                )
            }
            None => {
                let left = picture.left() + placement.margin_l.clamp(0., 0.5) * w;
                let right = picture.right() - placement.margin_r.clamp(0., 0.5) * w;
                let x = match col {
                    0 => left,
                    1 => (left + right) / 2. - size.x / 2.,
                    _ => right - size.x,
                };
                let margin_v = placement.margin_v.clamp(0., 0.5) * h;
                let y = match row {
                    2 => picture.top() + margin_v.max(EDGE),
                    1 => picture.center().y - size.y / 2.,
                    _ => {
                        let under = if placement.margin_v > 0. {
                            margin_v.max(EDGE)
                        } else {
                            self.gap(rect)
                        };
                        let under = if lift > 0. {
                            under.max(BASE_GAP + lift)
                        } else {
                            under
                        };
                        picture.bottom() - under - size.y
                    }
                };
                (x, y)
            }
        };
        // Never leave the window.
        let inner = rect.shrink(5.);
        let (min, max) = (
            inner.min + egui::vec2(EDGE, EDGE),
            inner.max - size - egui::vec2(EDGE, EDGE),
        );
        x = x.clamp(min.x, max.x.max(min.x));
        y = y.clamp(min.y, max.y.max(min.y));
        egui::pos2(x, y)
    }

    fn paint_with(
        &self,
        ui: &egui::Ui,
        rect: egui::Rect,
        text: &str,
        halign: egui::Align,
        wrap: f32,
        origin: impl FnOnce(egui::Vec2) -> egui::Pos2,
    ) -> egui::Rect {
        let painter = ui.painter();
        let color = self.color.color();
        let mut job = egui::text::LayoutJob::simple(
            text.to_owned(),
            egui::FontId::proportional(self.font_size(rect)),
            color,
            wrap,
        );
        job.halign = halign;
        let galley = painter.layout_job(job);
        let size = galley.size();
        let at = origin(size);
        let area = egui::Rect::from_min_size(at, size).expand(5.);
        // Rows lay out from x = 0 (left), symmetrically around it (centre) or ending at it
        // (right).
        let share = match halign {
            egui::Align::Min => 0.,
            egui::Align::Center => 0.5,
            egui::Align::Max => 1.,
        };
        let draw_at = egui::pos2(at.x + size.x * share, at.y);
        if self.boxed {
            painter.rect_filled(area, 4, C::from_black_alpha(180));
        } else {
            let o = (self.font_size(rect) / 18.).clamp(1., 2.5);
            let shade = C::from_black_alpha(200);
            for d in [
                egui::vec2(-o, 0.),
                egui::vec2(o, 0.),
                egui::vec2(0., -o),
                egui::vec2(0., o),
                egui::vec2(-o, -o),
                egui::vec2(o, -o),
                egui::vec2(-o, o),
                egui::vec2(o, o),
            ] {
                painter.galley_with_override_text_color(draw_at + d, galley.clone(), shade);
            }
        }
        painter.galley(draw_at, galley, color);
        area
    }
}

/// The placement every plain subtitle has: bottom centre, nothing explicit.
fn is_plain_bottom(p: &SubtitlePlacement) -> bool {
    p.anchor == 2
        && p.position.is_none()
        && p.margin_v == 0.
        && p.margin_l == 0.
        && p.margin_r == 0.
}

#[cfg(test)]
mod tests {
    use super::*;

    fn press(a: &mut Appearance, action: Action, times: usize) {
        for _ in 0..times {
            a.apply(action);
        }
    }

    #[test]
    fn default_is_neutral() {
        let a = Appearance::default();
        assert_eq!(a.video(), VideoRenderSettings::default());
        assert!(a.picture.is_default());
        assert_eq!(a.level_value(Adjust::Brightness), "0");
        assert_eq!(a.scaling_value(), "Off");
        assert_eq!(a.caption_size_value(), "100%");
        assert_eq!(a.caption_position_value(), "95%");
        assert_eq!(a.caption_box_value(), "On");
        assert_eq!(a.captions.color, CaptionColor::White);
    }

    #[test]
    fn picture_steps_map_onto_renderer_scales() {
        let mut a = Appearance::default();
        assert_eq!(
            a.apply(Action::Adjust(Adjust::Brightness, Step::Up)),
            Effect::Picture
        );
        assert_eq!(a.level_value(Adjust::Brightness), "5");
        assert!((a.video().brightness - 0.05).abs() < 1e-6);
        press(&mut a, Action::Adjust(Adjust::Contrast, Step::Up), 5);
        assert!((a.video().contrast - 1.5).abs() < 1e-6);
        press(&mut a, Action::Adjust(Adjust::Saturation, Step::Down), 10);
        assert_eq!(a.video().saturation, 0.);
        assert_eq!(a.level_value(Adjust::Saturation), "-50");
        press(&mut a, Action::Adjust(Adjust::Gamma, Step::Up), 3);
        assert!((a.video().gamma - 1.3).abs() < 1e-6);
        a.apply(Action::ToggleHighQualityScaling);
        assert!(a.video().high_quality_scaling);
        assert_eq!(a.scaling_value(), "On");
        assert_eq!(a.apply(Action::ResetPicture), Effect::Picture);
        assert_eq!(a.video(), VideoRenderSettings::default());
        assert_eq!(a.apply(Action::ResetPicture), Effect::None);
    }

    #[test]
    fn every_level_step_inside_bounds_changes_the_picture() {
        for adj in Adjust::ALL {
            let (lo, hi) = adj.range();
            let mut a = Appearance::default();
            press(&mut a, Action::Adjust(adj, Step::Down), 40);
            assert_eq!(a.picture.level(adj), lo);
            assert!(!a.can(Action::Adjust(adj, Step::Down)));
            assert_eq!(a.apply(Action::Adjust(adj, Step::Down)), Effect::None);
            let mut last = a.video();
            while a.picture.level(adj) < hi {
                assert_eq!(a.apply(Action::Adjust(adj, Step::Up)), Effect::Picture);
                let now = a.video();
                assert_ne!(now, last, "{adj:?} at {}", a.picture.level(adj));
                assert_eq!(now, now.clamped());
                last = now;
            }
            assert!(!a.can(Action::Adjust(adj, Step::Up)));
        }
    }

    #[test]
    fn apply_to_keeps_other_settings() {
        let base = VideoRenderSettings {
            zoom: 2.,
            sharpness: 0.4,
            aspect_override: Some(2.39),
            ..VideoRenderSettings::default()
        };
        let mut a = Appearance::default();
        a.apply(Action::Adjust(Adjust::Gamma, Step::Down));
        let s = a.apply_to(base);
        assert_eq!(s.zoom, 2.);
        assert_eq!(s.sharpness, 0.4);
        assert_eq!(s.aspect_override, Some(2.39));
        assert!((s.gamma - 0.9).abs() < 1e-6);
    }

    #[test]
    fn caption_steps_are_bounded() {
        let mut a = Appearance::default();
        press(&mut a, Action::CaptionSize(Step::Up), 30);
        assert_eq!(a.caption_size_value(), "200%");
        assert!(!a.can(Action::CaptionSize(Step::Up)));
        press(&mut a, Action::CaptionSize(Step::Down), 30);
        assert_eq!(a.caption_size_value(), "60%");
        press(&mut a, Action::CaptionPosition(Step::Up), 30);
        assert_eq!(a.caption_position_value(), "100%");
        press(&mut a, Action::CaptionPosition(Step::Down), 30);
        assert_eq!(a.caption_position_value(), "70%");
        assert_eq!(a.apply(Action::ToggleCaptionBox), Effect::Captions);
        assert_eq!(a.caption_box_value(), "Off");
        assert_eq!(
            a.apply(Action::CaptionColor(CaptionColor::Yellow)),
            Effect::Captions
        );
        assert_eq!(
            a.apply(Action::CaptionColor(CaptionColor::Yellow)),
            Effect::None
        );
        assert_eq!(a.notice(Action::ToggleCaptionBox), "Subtitle box off");
        assert_eq!(a.apply(Action::ResetCaptions), Effect::Captions);
        assert_eq!(a.captions, Captions::default());
        assert_eq!(a.video(), VideoRenderSettings::default());
    }

    #[test]
    fn swatches_match_the_spec() {
        let hex: Vec<_> = CaptionColor::ALL.iter().map(|c| c.hex()).collect();
        assert_eq!(hex, ["#F2EFEA", "#FFFFFF", "#F5C518", "#7DD3FC"]);
        for c in CaptionColor::ALL {
            let [r, g, b, _] = c.color().to_array();
            assert_eq!(format!("#{r:02X}{g:02X}{b:02X}"), c.hex());
        }
    }

    #[test]
    fn default_placement_matches_the_original() {
        let rect = egui::Rect::from_min_size(egui::pos2(0., 0.), egui::vec2(1920., 1080.));
        let c = Captions::default();
        assert_eq!(c.font_size(rect), (1080. * 0.039_f32).clamp(17., 40.));
        let size = egui::vec2(600., 80.);
        for lift in [0., 140.] {
            let at = c.origin(rect, size, lift);
            let want = rect.center_bottom() - egui::vec2(size.x / 2., size.y + 35. + lift);
            assert!(
                (at - want).length() < 1e-3,
                "lift {lift}: {at:?} vs {want:?}"
            );
        }
    }

    #[test]
    fn captions_stay_inside_small_windows() {
        let rect = egui::Rect::from_min_size(egui::pos2(10., 20.), egui::vec2(320., 180.));
        for size_pct in [CAPTION_SIZE_MIN, 100, CAPTION_SIZE_MAX] {
            for position in [CAPTION_POSITION_MIN, 95, CAPTION_POSITION_MAX] {
                let c = Captions {
                    size_pct,
                    position,
                    ..Captions::default()
                };
                assert!(c.font_size(rect) <= 18.);
                for lift in [0., 120., 400., f32::NAN] {
                    for size in [egui::vec2(200., 40.), egui::vec2(900., 400.)] {
                        let at = c.origin(rect, size, lift);
                        assert!(at.x >= rect.left() && at.y >= rect.top(), "{at:?}");
                        if size.y < rect.height() - 16. {
                            assert!(at.y + size.y <= rect.bottom() - EDGE + 1e-3);
                        }
                        if size.x < rect.width() - 16. {
                            assert!(at.x + size.x <= rect.right() - EDGE + 1e-3);
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn higher_positions_rise_and_ignore_small_lifts() {
        let rect = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1280., 720.));
        let size = egui::vec2(400., 50.);
        let low = Captions::default().origin(rect, size, 0.);
        let high = Captions {
            position: 80,
            ..Captions::default()
        };
        let raised = high.origin(rect, size, 0.);
        assert!(raised.y < low.y);
        assert_eq!(high.origin(rect, size, 60.), raised);
    }

    #[test]
    fn placements_land_where_the_subtitle_asked() {
        let c = Captions::default();
        let rect = egui::Rect::from_min_size(egui::pos2(0., 0.), egui::vec2(1000., 500.));
        let size = egui::vec2(200., 40.);
        let at = |p: &SubtitlePlacement| c.placed_origin(rect, rect, size, p, 0.);

        // Top right with margins: hugging the corner.
        let mut p = SubtitlePlacement::from_anchor(9);
        p.margin_r = 0.05;
        p.margin_v = 0.1;
        let o = at(&p);
        assert!((o.x - (950. - 200.)).abs() < 1e-3, "{o:?}");
        assert!((o.y - 50.).abs() < 1e-3, "{o:?}");

        // An explicit position: the anchor point is the box's bottom-left corner.
        let mut p = SubtitlePlacement::from_anchor(1);
        p.position = Some([0.2, 0.6]);
        let o = at(&p);
        assert!(
            (o.x - 200.).abs() < 1e-3 && (o.y - (300. - 40.)).abs() < 1e-3,
            "{o:?}"
        );

        // Centre of the picture for anchor 5.
        let o = at(&SubtitlePlacement::from_anchor(5));
        assert!(
            (o.x - 400.).abs() < 1e-3 && (o.y - 230.).abs() < 1e-3,
            "{o:?}"
        );

        // A point past the corner is pulled back inside the window.
        let mut p = SubtitlePlacement::from_anchor(3);
        p.position = Some([1., 1.]);
        let o = at(&p);
        assert!(o.x + 200. <= 1000. && o.y + 40. <= 500., "{o:?}");

        assert!(is_plain_bottom(&SubtitlePlacement::default()));
        assert!(!is_plain_bottom(&SubtitlePlacement::from_anchor(8)));
    }
}
