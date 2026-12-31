//! Words, a plain button, and something that turns while one waits.

use std::sync::Arc;

use crate::color::Color32;
use crate::controls::Sense;
use crate::marked;
use crate::math::{lerp, pos2, vec2, Align, Pos2, Rect};
use crate::output::{Role, WidgetInfo};
use crate::response::Response;
use crate::shape::{RectShape, Shape, StrokeKind, TextShape};
use crate::style::{Style, TextStyle};
use crate::text::{FontId, Galley, LayoutJob, TextFormat, TextWrapMode, TextWrapping};
use crate::ui::{Ui, Widget};

/// Words that say how they look.
#[derive(Clone, Default, Debug)]
pub struct RichText {
    text: String,
    font: Option<FontId>,
    size: Option<f32>,
    color: Option<Color32>,
    line_height: Option<f32>,
}
impl RichText {
    pub fn new(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            ..Self::default()
        }
    }
    #[must_use]
    pub fn font(mut self, font: FontId) -> Self {
        self.font = Some(font);
        self
    }
    #[must_use]
    pub fn size(mut self, size: f32) -> Self {
        self.size = Some(size);
        self
    }
    #[must_use]
    pub fn color(mut self, color: impl Into<Color32>) -> Self {
        self.color = Some(color.into());
        self
    }
    #[must_use]
    pub fn line_height(mut self, high: Option<f32>) -> Self {
        self.line_height = high;
        self
    }
    fn job(self, style: &Style) -> LayoutJob {
        let mut font_id = self.font.unwrap_or_else(|| style.font(TextStyle::Body));
        font_id.size = self.size.unwrap_or(font_id.size);
        let color = self.color.or(style.visuals.override_text_color);
        let format = TextFormat {
            font_id,
            color: color.unwrap_or(Color32::PLACEHOLDER),
            line_height: self.line_height,
            valign: Style::TEXT_ALIGN,
            ..TextFormat::default()
        };
        LayoutJob::single_section(self.text, format)
    }
}
/// Words of any kind.
#[derive(Clone, Debug)]
pub enum WidgetText {
    Rich(RichText),
    Job(LayoutJob),
    /// They are set already.
    Set(Arc<Galley>),
}
macro_rules! from {
    ($($of:ident $its:ty: $how:expr;)*) => { $(
        impl From<$its> for WidgetText {
            fn from(its: $its) -> Self {
                Self::$of($how(its))
            }
        }
    )* };
}
from! {
    Rich &str: RichText::new;
    Rich String: RichText::new;
    Rich &String: RichText::new;
    Rich RichText: std::convert::identity;
    Job LayoutJob: std::convert::identity;
    Set Arc<Galley>: std::convert::identity;
}
impl WidgetText {
    pub(crate) fn job(self, style: &Style) -> LayoutJob {
        match self {
            Self::Rich(its) => its.job(style),
            Self::Job(its) => its,
            Self::Set(its) => (*its.job).clone(),
        }
    }
}

/// Where the corner is that a set text is drawn from.
fn start(rect: Rect, galley: &Galley) -> Pos2 {
    match galley.job.halign {
        Align::Min => rect.left_top(),
        Align::Center => rect.center_top(),
        Align::Max => rect.right_top(),
    }
}
pub struct Label {
    text: WidgetText,
    wrap: Option<TextWrapMode>,
    sense: Option<Sense>,
}
impl Label {
    pub fn new(text: impl Into<WidgetText>) -> Self {
        Self {
            text: text.into(),
            wrap: None,
            sense: None,
        }
    }
    #[must_use]
    pub fn wrap_mode(mut self, mode: TextWrapMode) -> Self {
        self.wrap = Some(mode);
        self
    }
    #[must_use]
    pub fn wrap(self) -> Self {
        self.wrap_mode(TextWrapMode::Wrap)
    }
    #[must_use]
    pub fn truncate(self) -> Self {
        self.wrap_mode(TextWrapMode::Truncate)
    }
    #[must_use]
    pub fn sense(mut self, sense: Sense) -> Self {
        self.sense = Some(sense);
        self
    }
    fn place(self, ui: &mut Ui, sense: Sense) -> (Pos2, Arc<Galley>, Response) {
        if let WidgetText::Set(galley) = self.text {
            let (rect, response) = ui.allocate_exact_size(galley.size(), sense);
            return (start(rect, &galley), galley, response);
        }
        let mut job = self.text.job(ui.style());
        let wide = ui.available_width();
        let wrap = self.wrap.unwrap_or_else(|| ui.wrap_mode());
        let layout = *ui.layout();
        if wrap == TextWrapMode::Wrap && layout.flows() && wide.is_finite() {
            // It goes on where the row is, and fills the next ones as a paragraph does.
            let before = wide - ui.available_size_before_wrap().x;
            job.wrap.max_width = wide;
            job.first_row_min_height = ui.cursor().height();
            job.halign = Align::Min;
            if let Some(first) = job.sections.first_mut() {
                first.leading_space = before;
            }
            let galley = ui.fonts_mut(|fonts| fonts.layout_job(job));
            let at = pos2(ui.max_rect().left(), ui.cursor().top());
            let rects = galley.rows.iter().enumerate().map(|(i, row)| {
                let mut rect = row.rect();
                if i == 0 {
                    rect.min.x += row.glyphs.first().map_or(0., |glyph| glyph.pos.x);
                }
                rect.translate(at.to_vec2())
            });
            let rows = rects.map(|rect| ui.allocate_rect(rect, sense));
            let all = rows.reduce(Response::union).expect("a set text has a line");
            return (at, galley, all);
        }
        let limits = TextWrapping::from_wrap_mode_and_width(wrap, wide);
        job.wrap = match wrap {
            TextWrapMode::Truncate => limits,
            _ => TextWrapping {
                max_width: limits.max_width,
                ..job.wrap
            },
        };
        job.halign = layout.text_align();
        let galley = ui.fonts_mut(|fonts| fonts.layout_job(job));
        let (rect, response) = ui.allocate_exact_size(galley.size(), sense);
        (start(rect, &galley), galley, response)
    }
}
impl Widget for Label {
    fn ui(self, ui: &mut Ui) -> Response {
        let own = self.sense.unwrap_or(Sense::hover());
        let can_mark = ui.style().interaction.selectable_labels;
        // Its words can be chosen: with a finger only by a double tap, as that scrolls.
        let marks = match (can_mark, ui.ctx().input(|input| input.has_fingers)) {
            (false, _) => Sense::hover(),
            (true, true) => Sense::click().without_focus(),
            (true, false) => Sense::click_and_drag().without_focus(),
        };
        let (at, galley, mut response) = self.place(ui, own | marks);
        response.widget_info(|| WidgetInfo::labeled(Role::Label, ui.is_enabled(), galley.text()));
        if !ui.is_rect_visible(response.rect) {
            return response;
        }
        if galley.elided {
            // All of it, where it was cut.
            let whole = LayoutJob {
                text: galley.job.text.clone(),
                sections: galley.job.sections.clone(),
                ..LayoutJob::default()
            };
            response = response.on_hover_ui(|ui| {
                ui.set_max_width(ui.spacing().tooltip_width);
                ui.add(Label::new(whole));
            });
        }
        let color = match own == Sense::hover() {
            true => ui.visuals().text_color(),
            false => ui.style().interact(&response).fg_stroke.color,
        };
        if can_mark {
            marked::label(ui, &response, at, galley, color);
        } else {
            ui.painter().add(TextShape::new(at, galley, color));
        }
        response
    }
}

pub struct Button {
    text: WidgetText,
    has_frame: bool,
}
impl Button {
    pub fn new(text: impl Into<WidgetText>) -> Self {
        Self {
            text: text.into(),
            has_frame: true,
        }
    }
    #[must_use]
    pub fn frame(mut self, has_frame: bool) -> Self {
        self.has_frame = has_frame;
        self
    }
}
impl Widget for Button {
    fn ui(self, ui: &mut Ui) -> Response {
        let free = if self.has_frame {
            ui.spacing().button_padding
        } else {
            vec2(0., 0.)
        };
        let mut job = self.text.job(ui.style());
        job.wrap = TextWrapping::from_wrap_mode_and_width(
            ui.wrap_mode(),
            ui.available_width() - 2. * free.x,
        );
        let galley = ui.fonts_mut(|fonts| fonts.layout_job(job));
        let mut size = galley.size() + free * 2.;
        size.y = size.y.max(ui.spacing().interact_size.y);
        let response = ui.allocate_response(size, Sense::click());
        response.widget_info(|| WidgetInfo::labeled(Role::Button, ui.is_enabled(), galley.text()));
        let rect = response.rect;
        if ui.is_rect_visible(rect) {
            let look = *ui.style().interact(&response);
            if self.has_frame {
                let (fill, stroke) = (look.weak_bg_fill, look.bg_stroke);
                let kind = StrokeKind::Inside;
                ui.painter()
                    .add(RectShape::new(rect, look.corner_radius, fill, stroke, kind));
            }
            let at = rect.center() - galley.size() * 0.5;
            ui.painter().galley(at, galley, look.fg_stroke.color);
        }
        response
    }
}

/// It turns for as long as it is there.
#[derive(Clone, Copy, Default, Debug)]
pub struct Spinner {
    size: Option<f32>,
    color: Option<Color32>,
}
impl Spinner {
    pub fn new() -> Self {
        Self::default()
    }
    #[must_use]
    pub fn size(mut self, size: f32) -> Self {
        self.size = Some(size);
        self
    }
    #[must_use]
    pub fn color(mut self, color: impl Into<Color32>) -> Self {
        self.color = Some(color.into());
        self
    }
}
impl Widget for Spinner {
    fn ui(self, ui: &mut Ui) -> Response {
        let side = self.size.unwrap_or(ui.spacing().interact_size.y);
        let (rect, response) = ui.allocate_exact_size(vec2(side, side), Sense::hover());
        response.widget_info(|| WidgetInfo::new(Role::ProgressIndicator));
        if ui.is_rect_visible(rect) {
            ui.ctx().request_repaint();
            let color = self
                .color
                .unwrap_or(ui.visuals().widgets.active.fg_stroke.color);
            let radius = 0.5 * rect.size().min_elem() - 2.;
            let many = (radius.round() as u32).clamp(8, 128);
            // Once around in a second, and its tail becomes longer and shorter.
            let time = ui.ctx().input(|input| input.time);
            let start = time * std::f64::consts::TAU;
            let end = start + 240_f64.to_radians() * time.sin();
            let point = |i: u32| {
                let angle = lerp(start..=end, f64::from(i) / f64::from(many));
                rect.center() + vec2(angle.cos() as f32, angle.sin() as f32) * radius
            };
            let line = Shape::line((0..many).map(point).collect(), (3., color));
            ui.painter().add(line);
        }
        response
    }
}
