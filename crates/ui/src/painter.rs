//! Draws into a layer, and only within a part of the screen.

use std::ops::Range;
use std::sync::Arc;

use crate::color::Color32;
use crate::context::Context;
use crate::layers::{GraphicLayers, PaintList, ShapeIdx};
use crate::math::{Align2, Pos2, Rangef, Rect};
use crate::names::LayerId;
use crate::picture::TextureId;
use crate::shape::{shape_transform, ClippedShape, CornerRadius, Ends, Shape, Stroke, StrokeKind};
use crate::text::{FontId, Galley, LayoutJob};

#[derive(Clone)]
pub struct Painter {
    ctx: Context,
    layer: LayerId,
    clip: Rect,
    /// How much of everything is seen.
    opacity: f32,
    /// Nothing is: it is only measured.
    is_unseen: bool,
}
impl Painter {
    pub fn new(ctx: Context, layer: LayerId, clip: Rect) -> Self {
        Self {
            ctx,
            layer,
            clip,
            opacity: 1.,
            is_unseen: false,
        }
    }
    #[must_use]
    pub fn with_layer_id(mut self, layer: LayerId) -> Self {
        self.layer = layer;
        self
    }
    /// The same, and nothing outside of this either.
    #[must_use]
    pub fn with_clip_rect(&self, rect: Rect) -> Self {
        Self {
            clip: rect.intersect(self.clip),
            ..self.clone()
        }
    }
    pub fn set_clip_rect(&mut self, clip: Rect) {
        self.clip = clip;
    }
    pub fn multiply_opacity(&mut self, opacity: f32) {
        if opacity.is_finite() {
            self.opacity *= opacity.clamp(0., 1.);
        }
    }
    pub fn opacity(&self) -> f32 {
        self.opacity
    }
    pub(crate) fn hide(&mut self) {
        self.is_unseen = true;
    }
    pub(crate) fn is_unseen(&self) -> bool {
        self.is_unseen
    }
    pub fn ctx(&self) -> &Context {
        &self.ctx
    }
    pub fn layer_id(&self) -> LayerId {
        self.layer
    }
    pub fn clip_rect(&self) -> Rect {
        self.clip
    }
    fn seen(&self, shape: impl Into<Shape>) -> Shape {
        if self.opacity == 0. || self.is_unseen {
            return Shape::Noop;
        }
        let mut shape = shape.into();
        if self.opacity < 1. {
            fade(&mut shape, self.opacity);
        }
        shape
    }
    pub fn add(&self, shape: impl Into<Shape>) -> ShapeIdx {
        let shape = self.seen(shape);
        self.ctx
            .graphics_mut(|all| all.entry(self.layer).add(self.clip, shape))
    }
    pub fn extend(&self, shapes: impl IntoIterator<Item = Shape>) {
        let shapes: Vec<_> = shapes.into_iter().map(|shape| self.seen(shape)).collect();
        self.ctx
            .graphics_mut(|all| all.entry(self.layer).extend(self.clip, shapes));
    }
    /// Something else in place of what was drawn before.
    pub fn set(&self, at: ShapeIdx, shape: impl Into<Shape>) {
        let shape = self.seen(shape);
        self.ctx
            .graphics_mut(|all| all.entry(self.layer).set(at, self.clip, shape));
    }
    /// How many shapes its layer has so far.
    pub fn many(&self) -> usize {
        let next = |all: &GraphicLayers| all.get(self.layer).map(PaintList::next_idx);
        self.ctx.graphics(next).map_or(0, |next| next.0)
    }
    /// These shapes of its layer go away towards these edges.
    pub fn end_softly(&self, shapes: Range<usize>, ends: Ends) {
        self.ctx.graphics_mut(|all| {
            let list = all.entry(self.layer);
            for at in shapes {
                list.mutate_shape(ShapeIdx(at), |its| {
                    if ends.touches(its.shape.visual_bounding_rect().intersect(its.clip_rect)) {
                        let shape = std::mem::replace(&mut its.shape, Shape::Noop);
                        its.shape = Shape::Ending(Box::new((shape, ends)));
                    }
                });
            }
        });
    }
    pub fn for_each_shape(&self, look: impl FnMut(&ClippedShape)) {
        self.ctx.graphics(|all| {
            if let Some(list) = all.get(self.layer) {
                list.all_entries().for_each(look);
            }
        });
    }

    pub fn line_segment(&self, points: [Pos2; 2], stroke: impl Into<Stroke>) -> ShapeIdx {
        self.add(Shape::line_segment(points, stroke))
    }
    pub fn line(&self, points: Vec<Pos2>, stroke: impl Into<Stroke>) -> ShapeIdx {
        self.add(Shape::line(points, stroke))
    }
    pub fn hline(&self, x: impl Into<Rangef>, y: f32, stroke: impl Into<Stroke>) -> ShapeIdx {
        self.add(Shape::hline(x, y, stroke))
    }
    pub fn vline(&self, x: f32, y: impl Into<Rangef>, stroke: impl Into<Stroke>) -> ShapeIdx {
        self.add(Shape::vline(x, y, stroke))
    }
    pub fn circle_filled(&self, center: Pos2, radius: f32, fill: impl Into<Color32>) -> ShapeIdx {
        self.add(Shape::circle_filled(center, radius, fill))
    }
    pub fn circle_stroke(&self, center: Pos2, radius: f32, stroke: impl Into<Stroke>) -> ShapeIdx {
        self.add(Shape::circle_stroke(center, radius, stroke))
    }
    pub fn rect_filled(
        &self,
        rect: Rect,
        corners: impl Into<CornerRadius>,
        fill: impl Into<Color32>,
    ) -> ShapeIdx {
        self.add(Shape::rect_filled(rect, corners, fill))
    }
    pub fn rect_stroke(
        &self,
        rect: Rect,
        corners: impl Into<CornerRadius>,
        stroke: impl Into<Stroke>,
        kind: StrokeKind,
    ) -> ShapeIdx {
        self.add(Shape::rect_stroke(rect, corners, stroke, kind))
    }
    /// A part of a picture in a rectangle, seen through a colour.
    pub fn image(&self, id: TextureId, rect: Rect, uv: Rect, tint: Color32) -> ShapeIdx {
        self.add(Shape::image(id, rect, uv, tint))
    }

    /// A line of text held at a place by a corner, an edge or its middle. Where it is then.
    pub fn text(
        &self,
        at: Pos2,
        anchor: Align2,
        text: impl ToString,
        font: FontId,
        color: Color32,
    ) -> Rect {
        let galley = self.layout_no_wrap(text.to_string(), font, color);
        let rect = anchor.anchor_size(at, galley.size());
        self.galley(rect.min, galley, color);
        rect
    }
    pub fn layout(&self, text: String, font: FontId, color: Color32, wide: f32) -> Arc<Galley> {
        self.ctx
            .fonts_mut(|fonts| fonts.layout(text, font, color, wide))
    }
    pub fn layout_no_wrap(&self, text: String, font: FontId, color: Color32) -> Arc<Galley> {
        self.layout(text, font, color, f32::INFINITY)
    }
    pub fn layout_job(&self, job: LayoutJob) -> Arc<Galley> {
        self.ctx.fonts_mut(|fonts| fonts.layout_job(job))
    }
    /// (The colour is for what has [`Color32::PLACEHOLDER`].)
    pub fn galley(&self, at: Pos2, galley: Arc<Galley>, fallback: Color32) {
        if !galley.is_empty() {
            self.add(Shape::galley(at, galley, fallback));
        }
    }
    pub fn galley_with_override_text_color(&self, at: Pos2, galley: Arc<Galley>, color: Color32) {
        if !galley.is_empty() {
            let text = crate::shape::TextShape::new(at, galley, color);
            self.add(text.with_override_text_color(color));
        }
    }
}
/// So much of a shape. A text keeps its letters shared: only how much of it is seen is written.
fn fade(shape: &mut Shape, much: f32) {
    match shape {
        Shape::Text(its) => its.opacity_factor *= much,
        Shape::Vec(all) => all.iter_mut().for_each(|its| fade(its, much)),
        its => shape_transform::adjust_colors(its, |color| {
            if *color != Color32::PLACEHOLDER {
                *color = color.gamma_multiply(much);
            }
        }),
    }
}
