//! A background, a line around it and room at its edges for whatever is in it.

use crate::color::Color32;
use crate::math::Rect;
use crate::response::InnerResponse;
use crate::shape::{CornerRadius, Margin, RectShape, Shadow, Shape, Stroke, StrokeKind};
use crate::style::Style;
use crate::ui::{Ui, UiBuilder};

#[derive(Clone, Copy, Default, PartialEq, Debug)]
pub struct Frame {
    pub inner_margin: Margin,
    pub fill: Color32,
    pub stroke: Stroke,
    pub corner_radius: CornerRadius,
    pub shadow: Shadow,
}
impl Frame {
    pub const NONE: Self = Self {
        inner_margin: Margin::ZERO,
        fill: Color32::TRANSPARENT,
        stroke: Stroke::NONE,
        corner_radius: CornerRadius::ZERO,
        shadow: Shadow::NONE,
    };
    pub fn new() -> Self {
        Self::NONE
    }
    /// For what comes up over everything else, as a tooltip does.
    pub fn popup(style: &Style) -> Self {
        let looks = &style.visuals;
        Self {
            inner_margin: style.spacing.menu_margin,
            fill: looks.window_fill,
            stroke: looks.window_stroke,
            corner_radius: looks.menu_corner_radius,
            shadow: looks.popup_shadow,
        }
    }
    #[must_use]
    pub fn inner_margin(mut self, margin: impl Into<Margin>) -> Self {
        self.inner_margin = margin.into();
        self
    }
    #[must_use]
    pub fn fill(mut self, fill: Color32) -> Self {
        self.fill = fill;
        self
    }
    #[must_use]
    pub fn stroke(mut self, stroke: impl Into<Stroke>) -> Self {
        self.stroke = stroke.into();
        self
    }
    #[must_use]
    pub fn corner_radius(mut self, corners: impl Into<CornerRadius>) -> Self {
        self.corner_radius = corners.into();
        self
    }
    #[must_use]
    pub fn shadow(mut self, shadow: Shadow) -> Self {
        self.shadow = shadow;
        self
    }
    /// Around what is in it: the line lies outside of the free room.
    fn around(&self, contents: Rect) -> Rect {
        self.inner_margin.around(contents).expand(self.stroke.width)
    }
    pub(crate) fn paint(&self, contents: Rect) -> Shape {
        let rect = self.around(contents);
        let area = RectShape::new(
            rect,
            self.corner_radius,
            self.fill,
            self.stroke,
            StrokeKind::Inside,
        );
        if self.shadow == Shadow::NONE {
            return area.into();
        }
        vec![
            self.shadow.as_shape(rect, self.corner_radius).into(),
            area.into(),
        ]
        .into()
    }
    pub fn show<R>(self, ui: &mut Ui, contents: impl FnOnce(&mut Ui) -> R) -> InnerResponse<R> {
        let at = ui.painter().add(Shape::Noop);
        let mut room = self
            .inner_margin
            .inside(ui.available_rect_before_wrap())
            .shrink(self.stroke.width);
        room.max = room.max.max(room.min);
        let mut part = ui.new_child(UiBuilder::new().max_rect(room));
        part.behind = part.behind.blend(self.fill);
        let inner = contents(&mut part);
        let its = part.min_rect();
        drop(part);
        if ui.is_rect_visible(self.around(its)) {
            ui.painter().set(at, self.paint(its));
        }
        let response = ui.allocate_rect(self.around(its), crate::Sense::hover());
        InnerResponse { inner, response }
    }
}

/// All that is left of a window.
#[derive(Clone, Copy, Default, Debug)]
pub struct CentralPanel {
    frame: Option<Frame>,
}
impl CentralPanel {
    #[must_use]
    pub fn frame(mut self, frame: Frame) -> Self {
        self.frame = Some(frame);
        self
    }
    pub fn show<R>(self, ui: &mut Ui, contents: impl FnOnce(&mut Ui) -> R) -> InnerResponse<R> {
        let room = ui.available_rect_before_wrap();
        let builder = UiBuilder::new()
            .max_rect(room)
            .layout(crate::Layout::top_down(crate::Align::Min));
        let mut part = ui.new_child(builder);
        part.set_clip_rect(room.intersect(part.clip_rect()));
        let plain = Frame::new().inner_margin(8).fill(ui.visuals().panel_fill);
        let its = self.frame.unwrap_or(plain).show(&mut part, |ui| {
            ui.take_all();
            contents(ui)
        });
        drop(part);
        ui.advance_cursor_after_rect(its.response.rect);
        its
    }
}
