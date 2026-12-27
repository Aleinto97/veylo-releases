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
use veylo_player::{StyledSubtitle, SubtitlePlacement, SubtitleSpan};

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

impl Captions {
    /// What was chosen before, on this device or another. (Every settings file written before
    /// anybody could choose here says the same of them: that is no choice.)
    pub fn from_settings(s: &crate::backend::Settings) -> Self {
        let hex = |c: &CaptionColor| c.hex().eq_ignore_ascii_case(&s.sub_color);
        let unasked = crate::backend::Settings::default();
        let same = (s.sub_scale, s.sub_pos, s.sub_bg)
            == (unasked.sub_scale, unasked.sub_pos, unasked.sub_bg);
        if same && s.sub_color == unasked.sub_color {
            return Self::default();
        }
        let step = f64::from(CAPTION_SIZE_STEP);
        let size = ((s.sub_scale * 100. / step).round() * step) as u16;
        Self {
            size_pct: size.clamp(CAPTION_SIZE_MIN, CAPTION_SIZE_MAX),
            position: s
                .sub_pos
                .clamp(CAPTION_POSITION_MIN.into(), CAPTION_POSITION_MAX.into())
                as u8,
            boxed: s.sub_bg,
            color: CaptionColor::ALL.into_iter().find(hex).unwrap_or_default(),
        }
    }
    pub fn write_to(&self, s: &mut crate::backend::Settings) {
        s.sub_scale = f64::from(self.size_pct) / 100.;
        s.sub_pos = self.position.into();
        s.sub_bg = self.boxed;
        s.sub_color = self.color.hex().to_owned();
    }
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
    /// What was chosen before.
    pub fn from_settings(s: &crate::backend::Settings) -> Self {
        let mut picture = Picture {
            high_quality_scaling: s.picture_fine_scaling,
            ..Picture::default()
        };
        for (a, saved) in Adjust::ALL.into_iter().zip(s.picture_levels) {
            let (lo, hi) = a.range();
            *picture.level_mut(a) = saved.clamp(lo, hi);
        }
        Self {
            picture,
            captions: Captions::from_settings(s),
        }
    }
    /// Keeps what `effect` says was changed.
    pub fn keep(&self, effect: Effect) {
        match effect {
            Effect::None => {}
            Effect::Picture => drop(crate::backend::update_settings(|s| {
                s.picture_levels = Adjust::ALL.map(|a| self.picture.level(a));
                s.picture_fine_scaling = self.picture.high_quality_scaling;
            })),
            Effect::Captions => {
                drop(crate::backend::update_settings(|s| {
                    self.captions.write_to(s)
                }));
            }
        }
    }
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
/// How tall a line of our typeface is, from the highest letter to the lowest, in its size.
const LINE: f32 = 1.21;

/// How large a caption's letters are, and whether they stand in a dark box (else in an outline).
#[derive(Clone, Copy, Debug, PartialEq)]
struct Look {
    size: f32,
    boxed: bool,
}

impl Captions {
    /// Font size for a picture `rect`: the original `3.9 %` of its height (17..=40 px) times
    /// the size, but never taller than a tenth of a small window. Held upright, a phone shows the
    /// film no higher than its width lets it: the letters are measured by that.
    pub fn font_size(&self, rect: egui::Rect) -> f32 {
        let high = rect.height().min(rect.width() * 9. / 16.);
        let base = (high * 0.039).clamp(17., 40.);
        let scaled =
            base * f32::from(self.size_pct.clamp(CAPTION_SIZE_MIN, CAPTION_SIZE_MAX)) / 100.;
        scaled.min((high * 0.1).max(12.))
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
        let plain = SubtitleSpan {
            text: text.to_owned(),
            ..SubtitleSpan::default()
        };
        self.paint_line(ui, rect, &[plain], lift)
    }
    fn paint_line(
        &self,
        ui: &egui::Ui,
        rect: egui::Rect,
        spans: &[SubtitleSpan],
        lift: f32,
    ) -> egui::Rect {
        let wrap = self.wrap_width(rect, rect.width());
        let look = self.look(rect);
        self.paint_with(ui, look, spans, (egui::Align::Center, wrap), |size| {
            // Room for the 5 px box margin on every side.
            self.origin(rect.shrink(5.), size, lift)
        })
    }

    /// Paints a caption as its subtitle asked for: its italics and colours, and where it is to be,
    /// by the `\an` anchor, an explicit position and margins ([`SubtitlePlacement`]), measured on
    /// the displayed `picture` (the window `rect` is the area the caption may not leave). One at
    /// the bottom centre without more is painted like [`Captions::paint`], so the viewer's position
    /// setting still applies to it. The controls take `lift` at the foot and `head` at the top.
    pub fn paint_placed(
        &self,
        ui: &egui::Ui,
        rect: egui::Rect,
        picture: egui::Rect,
        cue: &StyledSubtitle,
        (lift, head): (f32, f32),
    ) -> egui::Rect {
        let placement = &cue.placement;
        if is_plain_bottom(placement) {
            return self.paint_line(ui, rect, &cue.spans, lift);
        }
        let halign = match placement.horizontal() {
            0 => egui::Align::Min,
            1 => egui::Align::Center,
            _ => egui::Align::Max,
        };
        let sides = (placement.margin_l + placement.margin_r).clamp(0., 0.5);
        let wrap = self.wrap_width(rect, picture.width() * (1. - sides));
        let look = self.look_of(rect, picture, placement);
        self.paint_with(ui, look, &cue.spans, (halign, wrap), |size| {
            self.placed_origin(rect, picture, size, placement, (lift, head))
        })
    }

    fn look(&self, rect: egui::Rect) -> Look {
        Look {
            size: self.font_size(rect),
            boxed: self.boxed,
        }
    }

    /// A sign is as large as what it is laid on, and hides nothing of it: its script knows how
    /// large. What is only said there is as the viewer likes it.
    fn look_of(&self, rect: egui::Rect, picture: egui::Rect, p: &SubtitlePlacement) -> Look {
        let said = |[x, y]: [f32; 2]| p.horizontal() == 1 && (x - 0.5).abs() < 0.02 && y > 0.8;
        match p.size {
            Some(share) if !p.position.is_some_and(said) => {
                let high = picture.height();
                Look {
                    size: (share * high / LINE).clamp(6., (high * 0.25).max(6.)),
                    boxed: false,
                }
            }
            _ => self.look(rect),
        }
    }

    /// Wrap width for a caption in `rect`, at most `room` wide.
    fn wrap_width(&self, rect: egui::Rect, room: f32) -> f32 {
        (room * 0.88).min(rect.width() - 2. * (EDGE + 5.)).max(40.)
    }

    /// Top-left corner of a caption of `size` for `placement` on `picture`, inside `rect`
    /// (with the box margin). Without an explicit position the anchor's edges are the picture's,
    /// less the margins, and a bottom one is moved by what the viewer moved captions by. Where the
    /// controls are up it stands clear of them.
    pub fn placed_origin(
        &self,
        rect: egui::Rect,
        picture: egui::Rect,
        size: egui::Vec2,
        placement: &SubtitlePlacement,
        (lift, head): (f32, f32),
    ) -> egui::Pos2 {
        let tall = |v: f32| if v.is_finite() { v.max(0.) } else { 0. };
        let (lift, head) = (tall(lift), tall(head));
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
                            (margin_v + self.gap(rect) - BASE_GAP).max(EDGE)
                        } else {
                            self.gap(rect)
                        };
                        picture.bottom() - under - size.y
                    }
                };
                (x, y)
            }
        };
        // Out of the way of the bars, whichever half it is in.
        if y + size.y / 2. >= rect.center().y {
            if lift > 0. {
                y = y.min(rect.bottom() - lift - BASE_GAP - size.y);
            }
        } else if head > 0. {
            y = y.max(rect.top() + head);
        }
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
        look: Look,
        spans: &[SubtitleSpan],
        (halign, wrap): (egui::Align, f32),
        origin: impl FnOnce(egui::Vec2) -> egui::Pos2,
    ) -> egui::Rect {
        let painter = ui.painter();
        let color = self.color.color();
        let mut job = self.job(spans, look.size);
        if job.text.trim().is_empty() {
            return egui::Rect::NOTHING;
        }
        (job.halign, job.wrap.max_width) = (halign, wrap);
        let job = super::rtl::in_order(job, |text, format| {
            let word = egui::text::LayoutJob::single_section(text.to_owned(), format.clone());
            painter.layout_job(word).size().x
        });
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
        if look.boxed {
            painter.rect_filled(area, 4, C::from_black_alpha(180));
        } else {
            let o = (look.size / 18.).clamp(1., 2.5);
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

impl Captions {
    /// `spans` as their script draws them, in the viewer's colour where it names none of its own.
    fn job(&self, spans: &[SubtitleSpan], size: f32) -> egui::text::LayoutJob {
        let mut job = egui::text::LayoutJob::default();
        for span in spans {
            let color = match span.color_rgba.map(u32::to_be_bytes) {
                // Hidden on purpose.
                Some([.., 0]) => continue,
                Some([r, g, b, _]) => own_color(r, g, b).unwrap_or(self.color.color()),
                None => self.color.color(),
            };
            let line = if span.underline {
                (size / 16.).max(1.)
            } else {
                0.
            };
            let format = egui::TextFormat {
                font_id: match span.bold {
                    true => crate::glass::strong(size),
                    false => egui::FontId::proportional(size),
                },
                color,
                italics: span.italic,
                underline: egui::Stroke::new(line, color),
                ..Default::default()
            };
            job.append(&span.text, 0., format);
        }
        job
    }
}
/// The colour a script asks for, if that is one: white is what every script writes, and what is all
/// but black was made to stand on a light edge, not in our box.
fn own_color(r: u8, g: u8, b: u8) -> Option<C> {
    let white = r.min(g).min(b) >= 0xF0;
    let dark = r.max(g).max(b) < 0x60;
    (!white && !dark).then(|| C::from_rgb(r, g, b))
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
        let at = |p: &SubtitlePlacement| c.placed_origin(rect, rect, size, p, (0., 0.));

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

    /// Regression: what was chosen for captions was forgotten at every start, and what was saved
    /// or came from another device did nothing.
    #[test]
    fn the_look_of_captions_and_picture_is_kept() {
        let mut s = crate::backend::Settings::default();
        assert_eq!(Appearance::from_settings(&s), Appearance::default());
        let mut a = Appearance::default();
        press(&mut a, Action::CaptionSize(Step::Up), 4);
        press(&mut a, Action::CaptionPosition(Step::Down), 3);
        a.apply(Action::CaptionColor(CaptionColor::Yellow));
        a.captions.write_to(&mut s);
        assert_eq!(
            (s.sub_scale, s.sub_pos, s.sub_color.as_str()),
            (1.4, 89, "#F5C518")
        );
        assert_eq!(Captions::from_settings(&s), a.captions);
        // Reset is a choice too, and one from an older version comes near enough.
        Captions::default().write_to(&mut s);
        assert_eq!(Captions::from_settings(&s), Captions::default());
        s.sub_scale = 1.2;
        assert_eq!(Captions::from_settings(&s).size_pct, 120);
        s.picture_levels = [5, -90, 0, 10];
        s.picture_fine_scaling = true;
        let a = Appearance::from_settings(&s);
        assert_eq!(
            (a.picture.brightness, a.picture.contrast, a.picture.gamma),
            (5, -40, 10)
        );
        assert!(a.picture.high_quality_scaling);
    }

    /// Regression: held upright, a phone showed letters twice as large as lying down.
    #[test]
    fn letters_are_as_large_whichever_way_a_phone_is_held() {
        let size = |w: f32, h: f32| {
            let rect = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(w, h));
            Captions::default().font_size(rect)
        };
        assert_eq!(size(412., 915.), size(915., 412.));
        assert!(size(1920., 1080.) > 39.);
    }

    /// Regression: italics, colours and what a script hides on purpose were never minded.
    #[test]
    fn a_line_is_drawn_as_its_script_says() {
        let span = |text: &str, color_rgba: Option<u32>| SubtitleSpan {
            text: text.into(),
            color_rgba,
            ..SubtitleSpan::default()
        };
        let c = Captions {
            color: CaptionColor::Yellow,
            ..Captions::default()
        };
        let italic = SubtitleSpan {
            italic: true,
            ..span("Hi", None)
        };
        let spans = [
            italic,
            span(" there", Some(0xFFFF_FFFF)),
            span(" red", Some(0xFF20_20FF)),
            span(" hidden", Some(0x00FF_0000)),
            span(" black", Some(0x0000_00FF)),
        ];
        let job = c.job(&spans, 20.);
        assert_eq!(job.text, "Hi there red black");
        let drawn: Vec<(bool, C)> = (job.sections.iter())
            .map(|s| (s.format.italics, s.format.color))
            .collect();
        let ours = CaptionColor::Yellow.color();
        let red = C::from_rgb(0xFF, 0x20, 0x20);
        assert_eq!(
            drawn,
            [(true, ours), (false, ours), (false, red), (false, ours)]
        );
    }

    /// Regression: "Position" did nothing for a script with margins of its own, and lines with a
    /// place of their own lay under the controls.
    #[test]
    fn placed_lines_follow_the_position_and_make_way() {
        let rect = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1920., 1080.));
        let size = egui::vec2(600., 80.);
        let mut p = SubtitlePlacement::from_anchor(2);
        p.margin_v = 0.05;
        let y = |position: u8| {
            let c = Captions {
                position,
                ..Captions::default()
            };
            c.placed_origin(rect, rect, size, &p, (0., 0.)).y
        };
        assert!(
            (y(95) - (1080. - 54. - 80.)).abs() < 1e-3,
            "95 keeps the script's place"
        );
        assert!(y(80) < y(95) && y(100) > y(95));
        let c = Captions::default();
        let place = |anchor: u8, at: [f32; 2], bars: (f32, f32)| {
            let mut p = SubtitlePlacement::from_anchor(anchor);
            p.position = Some(at);
            c.placed_origin(rect, rect, size, &p, bars).y
        };
        assert!(place(2, [0.5, 0.95], (140., 90.)) + size.y <= 940.);
        assert!(place(8, [0.5, 0.01], (140., 90.)) >= 90.);
        // A sign in the middle of the picture stays, and so does everything without controls.
        assert_eq!(
            place(5, [0.5, 0.5], (140., 90.)),
            place(5, [0.5, 0.5], (0., 0.))
        );
        assert!(place(2, [0.5, 0.95], (0., 0.)) > 940.);
    }

    /// Regression: every sign of a script came in the size of dialogue, in a box of its own.
    #[test]
    fn a_sign_has_the_size_and_the_place_its_script_gives_it() {
        let rect = egui::Rect::from_min_size(egui::pos2(0., 0.), egui::vec2(1920., 1080.));
        let captions = Captions::default();
        let sign = |position, size| SubtitlePlacement {
            position: Some(position),
            size,
            ..SubtitlePlacement::from_anchor(5)
        };
        let small = captions.look_of(rect, rect, &sign([0.2, 0.2], Some(0.03)));
        assert!(!small.boxed);
        assert!((small.size * LINE - 32.4).abs() < 0.1, "{small:?}");
        // Over the picture in the window, not over the window.
        let half = egui::Rect::from_center_size(rect.center(), rect.size() / 2.);
        let there = captions.look_of(rect, half, &sign([0.2, 0.2], Some(0.03)));
        assert!((there.size * 2. - small.size).abs() < 0.01);
        // Without a size, or where dialogue stands: as the viewer has it.
        let usual = captions.look(rect);
        assert_eq!(captions.look_of(rect, rect, &sign([0.2, 0.2], None)), usual);
        assert_eq!(
            captions.look_of(rect, rect, &sign([0.5, 0.95], Some(0.03))),
            usual
        );
    }
}
