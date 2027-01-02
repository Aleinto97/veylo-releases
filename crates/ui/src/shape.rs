//! What can be drawn: rectangles, circles, lines, pictures, text, and what somebody else draws in between.

use std::any::Any;
use std::ops::Range;
use std::sync::Arc;

use crate::color::Color32;
use crate::math::{pos2, vec2, Align2, Pos2, Rangef, Rect, Rot2, TSTransform, Vec2};
use crate::picture::TextureId;
use crate::text::Galley;

/// A line along an edge: how thick, and its colour.
#[derive(Clone, Copy, Default, PartialEq, Debug)]
pub struct Stroke {
    pub width: f32,
    pub color: Color32,
}
impl Stroke {
    pub const NONE: Self = Self {
        width: 0.,
        color: Color32::TRANSPARENT,
    };
    pub fn new(width: f32, color: impl Into<Color32>) -> Self {
        Self {
            width,
            color: color.into(),
        }
    }
    pub fn is_empty(&self) -> bool {
        self.width <= 0. || self.color == Color32::TRANSPARENT
    }
}
impl<C: Into<Color32>> From<(f32, C)> for Stroke {
    fn from((width, color): (f32, C)) -> Self {
        Self::new(width, color)
    }
}
/// Where a line along an edge lies.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum StrokeKind {
    Inside,
    Middle,
    Outside,
}

/// How round the corners are, in points: north-west and so on.
#[derive(Clone, Copy, Default, PartialEq, Eq, Hash, Debug)]
pub struct CornerRadius {
    pub nw: u8,
    pub ne: u8,
    pub sw: u8,
    pub se: u8,
}
impl CornerRadius {
    pub const ZERO: Self = Self::same(0);
    pub const fn same(all: u8) -> Self {
        Self {
            nw: all,
            ne: all,
            sw: all,
            se: all,
        }
    }
}
impl From<u8> for CornerRadius {
    fn from(all: u8) -> Self {
        Self::same(all)
    }
}
impl From<f32> for CornerRadius {
    fn from(all: f32) -> Self {
        Self::same(all.round() as u8)
    }
}

/// What stays free at each side, in points.
#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
pub struct Margin {
    pub left: i8,
    pub right: i8,
    pub top: i8,
    pub bottom: i8,
}
impl Margin {
    pub const ZERO: Self = Self::same(0);
    pub const fn same(all: i8) -> Self {
        Self::symmetric(all, all)
    }
    pub const fn symmetric(x: i8, y: i8) -> Self {
        Self {
            left: x,
            right: x,
            top: y,
            bottom: y,
        }
    }
    pub fn left_top(self) -> Vec2 {
        vec2(self.left.into(), self.top.into())
    }
    pub fn right_bottom(self) -> Vec2 {
        vec2(self.right.into(), self.bottom.into())
    }
    /// Of both sides, and of above and below.
    pub fn sum(self) -> Vec2 {
        self.left_top() + self.right_bottom()
    }
    pub(crate) fn around(self, rect: Rect) -> Rect {
        Rect::from_min_max(rect.min - self.left_top(), rect.max + self.right_bottom())
    }
    pub(crate) fn inside(self, rect: Rect) -> Rect {
        Rect::from_min_max(rect.min + self.left_top(), rect.max - self.right_bottom())
    }
}
impl From<i8> for Margin {
    fn from(all: i8) -> Self {
        Self::same(all)
    }
}
impl From<f32> for Margin {
    fn from(all: f32) -> Self {
        Self::same(all.round() as i8)
    }
}
impl From<Vec2> for Margin {
    fn from(its: Vec2) -> Self {
        Self::symmetric(its.x.round() as i8, its.y.round() as i8)
    }
}

/// Darker, or of any colour, around something that stands above the rest.
#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
pub struct Shadow {
    pub offset: [i8; 2],
    /// Over how many points it goes away.
    pub blur: u8,
    /// How much larger it is than what it is of.
    pub spread: u8,
    pub color: Color32,
}
impl Shadow {
    pub const NONE: Self = Self {
        offset: [0, 0],
        blur: 0,
        spread: 0,
        color: Color32::TRANSPARENT,
    };
    pub fn as_shape(&self, of: Rect, corners: impl Into<CornerRadius>) -> RectShape {
        let CornerRadius { nw, ne, sw, se } = corners.into();
        let spread = f32::from(self.spread);
        let rect = of.translate(vec2(self.offset[0].into(), self.offset[1].into()));
        let most = 0.5 * rect.size().min_elem();
        let round = |its: u8| (f32::from(its).min(most).max(0.) + spread).round() as u8;
        let corners = CornerRadius {
            nw: round(nw),
            ne: round(ne),
            sw: round(sw),
            se: round(se),
        };
        RectShape::filled(rect.expand(spread), corners, self.color)
            .with_blur_width(self.blur.into())
    }
    /// The same under something of this size that nobody sees through: what that hides of it is not painted.
    pub fn below(&self, of: Rect, corners: impl Into<CornerRadius>) -> RectShape {
        let mut its = self.as_shape(of, corners);
        // (Within its soft edge it is as round as what it is of, and has to lie behind that.)
        its.is_hollow = of.contains_rect(its.rect.shrink(0.5 * f32::from(self.blur)));
        its
    }
}

/// A corner of a triangle: where it is, where in its picture, and its colour.
#[repr(C)]
#[derive(Clone, Copy, Default, PartialEq, Debug)]
pub struct Vertex {
    pub pos: Pos2,
    /// From 0 to 1.
    pub uv: Pos2,
    pub color: Color32,
}
/// Where the picture of the letters is white: for whatever has a colour and no picture.
pub const WHITE_UV: Pos2 = Pos2::ZERO;

/// Triangles.
#[derive(Clone, Default, PartialEq, Debug)]
pub struct Mesh {
    /// Three to a triangle.
    pub indices: Vec<u32>,
    pub vertices: Vec<Vertex>,
    pub texture_id: TextureId,
}
impl Mesh {
    pub fn with_texture(texture_id: TextureId) -> Self {
        Self {
            texture_id,
            ..Self::default()
        }
    }
    pub fn is_empty(&self) -> bool {
        self.indices.is_empty() && self.vertices.is_empty()
    }
    /// Every index is one of its corners.
    pub fn is_valid(&self) -> bool {
        self.indices
            .iter()
            .all(|i| (*i as usize) < self.vertices.len())
    }
    pub fn calc_bounds(&self) -> Rect {
        let mut all = Rect::NOTHING;
        self.vertices.iter().for_each(|v| all.extend_with(v.pos));
        all
    }
    pub fn colored_vertex(&mut self, pos: Pos2, color: Color32) {
        let uv = WHITE_UV;
        self.vertices.push(Vertex { pos, uv, color });
    }
    pub fn add_triangle(&mut self, a: u32, b: u32, c: u32) {
        self.indices.extend([a, b, c]);
    }
    /// A part of its picture in a rectangle.
    pub fn add_rect_with_uv(&mut self, rect: Rect, uv: Rect, color: Color32) {
        self.add_box(
            [
                rect.left_top(),
                rect.right_top(),
                rect.left_bottom(),
                rect.right_bottom(),
            ],
            uv,
            color,
        );
    }
    /// The same between four corners, line by line.
    pub(crate) fn add_box(&mut self, at: [Pos2; 4], uv: Rect, color: Color32) {
        let first = self.vertices.len() as u32;
        self.indices.extend([0, 1, 2, 2, 1, 3].map(|i| first + i));
        let uv = [
            uv.left_top(),
            uv.right_top(),
            uv.left_bottom(),
            uv.right_bottom(),
        ];
        self.vertices.extend(
            at.into_iter()
                .zip(uv)
                .map(|(pos, uv)| Vertex { pos, uv, color }),
        );
    }
    pub fn add_colored_rect(&mut self, rect: Rect, color: Color32) {
        self.add_rect_with_uv(rect, Rect::ZERO, color);
    }
    /// Another one's triangles too; they are of the same picture.
    pub(crate) fn add(&mut self, other: &Self) {
        let first = self.vertices.len() as u32;
        self.indices.extend(other.indices.iter().map(|i| first + i));
        self.vertices.extend_from_slice(&other.vertices);
    }
    pub fn translate(&mut self, by: Vec2) {
        self.vertices.iter_mut().for_each(|v| v.pos += by);
    }
    pub fn transform(&mut self, to: TSTransform) {
        self.vertices.iter_mut().for_each(|v| v.pos = to * v.pos);
    }
    pub fn rotate(&mut self, by: Rot2, around: Pos2) {
        self.vertices
            .iter_mut()
            .for_each(|v| v.pos = around + by * (v.pos - around));
    }
}

#[derive(Clone, PartialEq, Debug)]
pub struct RectShape {
    pub rect: Rect,
    pub corner_radius: CornerRadius,
    pub fill: Color32,
    pub stroke: Stroke,
    pub stroke_kind: StrokeKind,
    /// Over how many points its edge goes away.
    pub blur_width: f32,
    /// What it is filled with instead of a colour alone: a picture, and which part of it.
    pub brush: Option<(TextureId, Rect)>,
    /// Turned around its middle, with the clock.
    pub angle: f32,
    /// Only its soft edge is drawn: something that nobody sees through lies over the rest.
    pub is_hollow: bool,
}
impl RectShape {
    pub fn new(
        rect: Rect,
        corner_radius: impl Into<CornerRadius>,
        fill: impl Into<Color32>,
        stroke: impl Into<Stroke>,
        stroke_kind: StrokeKind,
    ) -> Self {
        Self {
            rect,
            corner_radius: corner_radius.into(),
            fill: fill.into(),
            stroke: stroke.into(),
            stroke_kind,
            blur_width: 0.,
            brush: None,
            angle: 0.,
            is_hollow: false,
        }
    }
    pub fn filled(rect: Rect, corners: impl Into<CornerRadius>, fill: impl Into<Color32>) -> Self {
        Self::new(rect, corners, fill, Stroke::NONE, StrokeKind::Outside)
    }
    pub fn stroke(
        rect: Rect,
        corners: impl Into<CornerRadius>,
        stroke: impl Into<Stroke>,
        kind: StrokeKind,
    ) -> Self {
        Self::new(rect, corners, Color32::TRANSPARENT, stroke, kind)
    }
    #[must_use]
    pub fn with_blur_width(mut self, wide: f32) -> Self {
        self.blur_width = wide;
        self
    }
    #[must_use]
    pub fn with_texture(mut self, id: TextureId, uv: Rect) -> Self {
        self.brush = Some((id, uv));
        self
    }
    #[must_use]
    pub fn with_angle(mut self, angle: f32) -> Self {
        self.angle = angle;
        self
    }
    /// All of it that can be seen.
    pub fn visual_bounding_rect(&self) -> Rect {
        if self.fill == Color32::TRANSPARENT && self.stroke.is_empty() {
            return Rect::NOTHING;
        }
        let line = match self.stroke_kind {
            StrokeKind::Inside => 0.,
            StrokeKind::Middle => self.stroke.width * 0.5,
            StrokeKind::Outside => self.stroke.width,
        };
        let all = self.rect.expand(line + self.blur_width * 0.5);
        if self.angle == 0. {
            return all;
        }
        let around = Rect::from_center_size(Pos2::ZERO, all.size());
        around
            .rotate_bb(Rot2::from_angle(self.angle))
            .translate(self.rect.center().to_vec2())
    }
}
/// Lines from point to point. A closed one can be filled, if it is nowhere bent inwards.
#[derive(Clone, PartialEq, Debug)]
pub struct PathShape {
    pub points: Vec<Pos2>,
    pub closed: bool,
    pub fill: Color32,
    pub stroke: Stroke,
}
impl PathShape {
    pub fn visual_bounding_rect(&self) -> Rect {
        if self.fill == Color32::TRANSPARENT && self.stroke.is_empty() {
            return Rect::NOTHING;
        }
        Rect::from_points(&self.points).expand(self.stroke.width * 0.5)
    }
}
/// (Its line lies outside.)
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct CircleShape {
    pub center: Pos2,
    pub radius: f32,
    pub fill: Color32,
    pub stroke: Stroke,
}
#[derive(Clone, PartialEq, Debug)]
pub struct TextShape {
    /// The corner at the top left; for text set to the middle or the right, the middle or the right end of its top.
    pub pos: Pos2,
    pub galley: Arc<Galley>,
    /// The colour of what has [`Color32::PLACEHOLDER`].
    pub fallback_color: Color32,
    /// The colour of all letters, whatever they had.
    pub override_text_color: Option<Color32>,
    pub opacity_factor: f32,
    /// Turned around `pos`, with the clock.
    pub angle: f32,
}
impl TextShape {
    pub fn new(pos: Pos2, galley: Arc<Galley>, fallback_color: Color32) -> Self {
        Self {
            pos,
            galley,
            fallback_color,
            override_text_color: None,
            opacity_factor: 1.,
            angle: 0.,
        }
    }
    #[must_use]
    pub fn with_override_text_color(mut self, color: Color32) -> Self {
        self.override_text_color = Some(color);
        self
    }
    #[must_use]
    pub fn with_angle(mut self, angle: f32) -> Self {
        self.angle = angle;
        self
    }
    /// The same, and this corner, edge or middle of it stays where it is.
    #[must_use]
    pub fn with_angle_and_anchor(mut self, angle: f32, anchor: Align2) -> Self {
        self.angle = angle;
        let held = anchor.pos_in_rect(&self.galley.rect).to_vec2();
        self.pos += held - Rot2::from_angle(angle) * held;
        self
    }
    #[must_use]
    pub fn with_opacity_factor(mut self, opacity: f32) -> Self {
        self.opacity_factor = opacity;
        self
    }
    /// Larger or smaller, and elsewhere.
    pub fn transform(&mut self, to: TSTransform) {
        self.pos = to * self.pos;
        if to.scaling != 1. {
            Arc::make_mut(&mut self.galley).scale(to.scaling);
        }
    }
    pub fn visual_bounding_rect(&self) -> Rect {
        let all = self
            .galley
            .mesh_bounds
            .rotate_bb(Rot2::from_angle(self.angle));
        all.translate(self.pos.to_vec2())
    }
}

/// Light, shade or a picture over a rectangle, whose strength goes from stop to stop: how a picture goes over into the
/// page, and what makes words on it readable. Black ones that lie right over another one of the same place are worked
/// into that, so that the place is painted only once.
#[derive(Clone, PartialEq, Debug)]
pub struct Sheet {
    pub rect: Rect,
    /// A picture, and which part of it.
    pub picture: Option<(TextureId, Rect)>,
    /// Nothing is seen through the picture itself.
    pub is_opaque: bool,
    /// The stops, from 0 to 1, across and down; and the colour where they cross, line by line.
    pub across: Vec<f32>,
    pub down: Vec<f32>,
    pub colors: Vec<Color32>,
}
impl Sheet {
    /// For each of these places, between which two stops it lies (the first of them) and how far from that one.
    /// (Beside them all: nowhere.)
    pub(crate) fn between(stops: &[f32], places: &[f32]) -> Vec<Option<(usize, f32)>> {
        let last = stops.len().saturating_sub(2);
        let place = |at: f32| {
            if at < *stops.first()? || at > *stops.last()? {
                return None;
            }
            let i = stops[1..=last].partition_point(|stop| *stop <= at);
            let wide = stops[i + 1] - stops[i];
            Some((
                i,
                if wide > 0. {
                    (at - stops[i]) / wide
                } else {
                    0.
                },
            ))
        };
        places.iter().map(|at| place(*at)).collect()
    }
    /// One part of the colour (0 to 3: red, green, blue, how much of it there is) between four stops.
    pub(crate) fn part(
        &self,
        part: usize,
        x: Option<(usize, f32)>,
        y: Option<(usize, f32)>,
    ) -> f32 {
        let (Some((i, right)), Some((j, lower))) = (x, y) else {
            return 0.;
        };
        let wide = self.across.len();
        let (above, below) = (&self.colors[j * wide..], &self.colors[(j + 1) * wide..]);
        let of = |line: &[Color32]| {
            let [from, to] = [i, i + 1].map(|i| f32::from(line[i].to_array()[part]));
            from + (to - from) * right
        };
        let (above, below) = (of(above), of(below));
        above + (below - above) * lower
    }
    /// Where it ends within its rectangle nothing of it is left.
    fn has_no_edge(&self) -> bool {
        let wide = self.across.len();
        let is_gone = |line: &[Color32]| line.iter().all(|its| *its == Color32::TRANSPARENT);
        let lines = || self.colors.chunks_exact(wide);
        let [is_first, is_last] = [0, wide - 1].map(|i| lines().all(|line| is_gone(&line[i..=i])));
        (is_first || self.across[0] == 0.)
            && (is_last || self.across[wide - 1] == 1.)
            && (self.down[0] == 0. || lines().next().is_some_and(is_gone))
            && (self.down.last() == Some(&1.) || lines().next_back().is_some_and(is_gone))
    }
    /// It only makes darker what is there.
    pub(crate) fn is_shade(&self) -> bool {
        let is_black = |color: &Color32| color.to_array()[..3] == [0; 3];
        self.picture.is_none() && self.colors.iter().all(is_black) && self.has_no_edge()
    }
    /// A shade that lies over it can be worked into it.
    pub(crate) fn takes_shade(&self) -> bool {
        (self.is_opaque || self.picture.is_none()) && self.has_no_edge()
    }
}

/// Something that is drawn often, as triangles once and for all: white, and in a colour when it is laid down.
#[derive(Clone, PartialEq, Debug)]
pub struct Stamp {
    pub(crate) mesh: Mesh,
    pub(crate) bounds: Rect,
}
/// A stamp laid down somewhere.
#[derive(Clone, PartialEq, Debug)]
pub struct StampShape {
    pub stamp: Arc<Stamp>,
    pub to: TSTransform,
    pub color: Color32,
}

/// A place that somebody else draws in: whoever draws the interface finds out who, and lets them.
#[derive(Clone)]
pub struct PaintCallback {
    pub rect: Rect,
    pub callback: Arc<dyn Any + Send + Sync>,
}
impl std::fmt::Debug for PaintCallback {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "PaintCallback({:?})", self.rect)
    }
}
impl PartialEq for PaintCallback {
    fn eq(&self, other: &Self) -> bool {
        self.rect == other.rect && Arc::ptr_eq(&self.callback, &other.callback)
    }
}
/// What they are told of it.
#[derive(Clone, Copy, Debug)]
pub struct PaintCallbackInfo {
    pub viewport: Rect,
    pub clip_rect: Rect,
    pub pixels_per_point: f32,
    pub screen_size_px: [u32; 2],
}
/// A part of the screen in whole pixels.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct ViewportInPixels {
    pub left_px: i32,
    pub top_px: i32,
    /// (For who counts from below.)
    pub from_bottom_px: i32,
    pub width_px: i32,
    pub height_px: i32,
}
impl PaintCallbackInfo {
    fn in_pixels(&self, rect: Rect) -> ViewportInPixels {
        let [wide, high] = self.screen_size_px.map(|side| side as i32);
        let pixel = |v: f32, most: i32| ((v * self.pixels_per_point).round() as i32).clamp(0, most);
        let (left, right) = (pixel(rect.min.x, wide), pixel(rect.max.x, wide));
        let (top, bottom) = (pixel(rect.min.y, high), pixel(rect.max.y, high));
        ViewportInPixels {
            left_px: left,
            top_px: top,
            from_bottom_px: high - bottom,
            width_px: right - left,
            height_px: bottom - top,
        }
    }
    pub fn viewport_in_pixels(&self) -> ViewportInPixels {
        self.in_pixels(self.viewport)
    }
    pub fn clip_rect_in_pixels(&self) -> ViewportInPixels {
        self.in_pixels(self.clip_rect)
    }
}

#[derive(Clone, PartialEq, Debug)]
pub enum Shape {
    /// Nothing. (It keeps a place for what is known later.)
    Noop,
    Vec(Vec<Self>),
    Circle(CircleShape),
    LineSegment {
        points: [Pos2; 2],
        stroke: Stroke,
    },
    Path(PathShape),
    Rect(RectShape),
    Text(TextShape),
    Mesh(Arc<Mesh>),
    Sheet(Arc<Sheet>),
    Stamp(StampShape),
    Callback(PaintCallback),
    /// Whatever is there goes, and what lies behind the window is seen.
    Clear(Rect),
    /// Something that goes away towards an edge it is cut off at.
    Ending(Box<(Self, Ends)>),
}
/// Two edges, to the left and to the right, where what goes on beyond them goes away bit by bit instead of ending all
/// at once. (Whatever lies behind it is seen, be it a colour or a picture.)
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Ends {
    pub at: [f32; 2],
    /// How long before the edge it begins to.
    pub wide: f32,
    /// How much of it is gone at each edge (0..1).
    pub gone: [f32; 2],
}
impl Ends {
    /// Whether anything of this place is where it goes away.
    pub fn touches(&self, place: Rect) -> bool {
        let [left, right] = self.gone.map(|gone| gone > 0.);
        (left && place.min.x < self.at[0] + self.wide)
            || (right && place.max.x > self.at[1] - self.wide)
    }
    /// How much is left at one of the two edges, for a place this far along.
    pub(crate) fn left(&self, end: usize, x: f32) -> f32 {
        let far = (x - self.at[end]).abs() / self.wide;
        1. - self.gone[end] * (1. - far.min(1.))
    }
    pub fn transform(&mut self, to: TSTransform) {
        self.at = self.at.map(|x| to.scaling * x + to.translation.x);
        self.wide *= to.scaling;
    }
}
macro_rules! shapes {
    ($($of:ident $from:ty)*) => { $(
        impl From<$from> for Shape {
            fn from(its: $from) -> Self {
                Self::$of(its.into())
            }
        }
    )* };
}
shapes!(Vec Vec<Shape>  Circle CircleShape  Path PathShape  Rect RectShape  Text TextShape
    Mesh Mesh  Mesh Arc<Mesh>  Sheet Sheet  Stamp StampShape
    Callback PaintCallback);
impl Shape {
    pub fn line_segment(points: [Pos2; 2], stroke: impl Into<Stroke>) -> Self {
        let stroke = stroke.into();
        Self::LineSegment { points, stroke }
    }
    pub fn hline(x: impl Into<Rangef>, y: f32, stroke: impl Into<Stroke>) -> Self {
        let x = x.into();
        Self::line_segment([pos2(x.min, y), pos2(x.max, y)], stroke)
    }
    pub fn vline(x: f32, y: impl Into<Rangef>, stroke: impl Into<Stroke>) -> Self {
        let y = y.into();
        Self::line_segment([pos2(x, y.min), pos2(x, y.max)], stroke)
    }
    fn path(points: Vec<Pos2>, closed: bool, fill: Color32, stroke: Stroke) -> Self {
        Self::Path(PathShape {
            points,
            closed,
            fill,
            stroke,
        })
    }
    pub fn line(points: Vec<Pos2>, stroke: impl Into<Stroke>) -> Self {
        Self::path(points, false, Color32::TRANSPARENT, stroke.into())
    }
    pub fn closed_line(points: Vec<Pos2>, stroke: impl Into<Stroke>) -> Self {
        Self::path(points, true, Color32::TRANSPARENT, stroke.into())
    }
    /// (With no corner that is bent inwards.)
    pub fn convex_polygon(
        points: Vec<Pos2>,
        fill: impl Into<Color32>,
        stroke: impl Into<Stroke>,
    ) -> Self {
        Self::path(points, true, fill.into(), stroke.into())
    }
    pub fn circle_filled(center: Pos2, radius: f32, fill: impl Into<Color32>) -> Self {
        Self::Circle(CircleShape {
            center,
            radius,
            fill: fill.into(),
            stroke: Stroke::NONE,
        })
    }
    pub fn circle_stroke(center: Pos2, radius: f32, stroke: impl Into<Stroke>) -> Self {
        Self::Circle(CircleShape {
            center,
            radius,
            fill: Color32::TRANSPARENT,
            stroke: stroke.into(),
        })
    }
    pub fn rect_filled(
        rect: Rect,
        corners: impl Into<CornerRadius>,
        fill: impl Into<Color32>,
    ) -> Self {
        Self::Rect(RectShape::filled(rect, corners, fill))
    }
    pub fn rect_stroke(
        rect: Rect,
        corners: impl Into<CornerRadius>,
        stroke: impl Into<Stroke>,
        kind: StrokeKind,
    ) -> Self {
        Self::Rect(RectShape::stroke(rect, corners, stroke, kind))
    }
    pub fn galley(pos: Pos2, galley: Arc<Galley>, fallback_color: Color32) -> Self {
        TextShape::new(pos, galley, fallback_color).into()
    }
    pub fn mesh(mesh: impl Into<Arc<Mesh>>) -> Self {
        let mesh = mesh.into();
        debug_assert!(mesh.is_valid(), "triangles have the corners they name");
        Self::Mesh(mesh)
    }
    pub fn image(texture_id: TextureId, rect: Rect, uv: Rect, tint: Color32) -> Self {
        let mut mesh = Mesh::with_texture(texture_id);
        mesh.add_rect_with_uv(rect, uv, tint);
        Self::Mesh(mesh.into())
    }
    /// All of it that can be seen.
    pub fn visual_bounding_rect(&self) -> Rect {
        match self {
            Self::Noop => Rect::NOTHING,
            Self::Vec(all) => {
                let each = all.iter().map(Self::visual_bounding_rect);
                each.fold(Rect::NOTHING, Rect::union)
            }
            Self::Circle(its) if its.fill == Color32::TRANSPARENT && its.stroke.is_empty() => {
                Rect::NOTHING
            }
            Self::Circle(its) => Rect::from_center_size(
                its.center,
                Vec2::splat(2. * (its.radius + its.stroke.width)),
            ),
            Self::LineSegment { stroke, .. } if stroke.is_empty() => Rect::NOTHING,
            Self::LineSegment { points, stroke } => {
                Rect::from_two_pos(points[0], points[1]).expand(stroke.width * 0.5)
            }
            Self::Path(its) => its.visual_bounding_rect(),
            Self::Rect(its) => its.visual_bounding_rect(),
            Self::Text(its) => its.visual_bounding_rect(),
            Self::Mesh(its) => its.calc_bounds(),
            Self::Sheet(its) => its.rect,
            Self::Stamp(its) => its.to * its.stamp.bounds,
            Self::Callback(its) => its.rect,
            Self::Clear(rect) => *rect,
            Self::Ending(its) => its.0.visual_bounding_rect(),
        }
    }
    /// Of which picture its triangles are.
    pub fn texture_id(&self) -> TextureId {
        match self {
            Self::Mesh(its) => its.texture_id,
            Self::Sheet(its) => its.picture.map(|(id, _)| id).unwrap_or_default(),
            Self::Rect(its) => its.brush.map(|(id, _)| id).unwrap_or_default(),
            Self::Ending(its) => its.0.texture_id(),
            _ => TextureId::default(),
        }
    }
    pub fn translate(&mut self, by: Vec2) {
        self.transform(TSTransform::from_translation(by));
    }
    /// Larger or smaller, and elsewhere.
    pub fn transform(&mut self, to: TSTransform) {
        let by = to.scaling;
        match self {
            Self::Noop => {}
            Self::Vec(all) => all.iter_mut().for_each(|its| its.transform(to)),
            Self::Circle(its) => {
                its.center = to * its.center;
                its.radius *= by;
                its.stroke.width *= by;
            }
            Self::LineSegment { points, stroke } => {
                *points = points.map(|point| to * point);
                stroke.width *= by;
            }
            Self::Path(its) => {
                its.points.iter_mut().for_each(|point| *point = to * *point);
                its.stroke.width *= by;
            }
            Self::Rect(its) => {
                its.rect = to * its.rect;
                let CornerRadius { nw, ne, sw, se } = &mut its.corner_radius;
                for corner in [nw, ne, sw, se] {
                    *corner = (f32::from(*corner) * by) as u8;
                }
                its.stroke.width *= by;
                its.blur_width *= by;
            }
            Self::Text(its) => its.transform(to),
            Self::Mesh(its) => Arc::make_mut(its).transform(to),
            Self::Sheet(its) => {
                let its = Arc::make_mut(its);
                its.rect = to * its.rect;
            }
            Self::Stamp(its) => its.to = to * its.to,
            Self::Callback(its) => its.rect = to * its.rect,
            Self::Clear(rect) => *rect = to * *rect,
            Self::Ending(its) => {
                let (shape, ends) = &mut **its;
                shape.transform(to);
                ends.transform(to);
            }
        }
    }
}
pub mod shape_transform {
    use super::{Arc, Color32, Shape};

    /// Changes every colour of a shape.
    pub fn adjust_colors(shape: &mut Shape, how: impl Fn(&mut Color32) + Copy) {
        match shape {
            Shape::Noop | Shape::Callback(_) | Shape::Clear(_) => {}
            Shape::Vec(all) => all.iter_mut().for_each(|its| adjust_colors(its, how)),
            Shape::LineSegment { stroke, .. } => how(&mut stroke.color),
            Shape::Path(its) => [&mut its.fill, &mut its.stroke.color]
                .into_iter()
                .for_each(how),
            Shape::Circle(its) => [&mut its.fill, &mut its.stroke.color]
                .into_iter()
                .for_each(how),
            Shape::Rect(its) => [&mut its.fill, &mut its.stroke.color]
                .into_iter()
                .for_each(how),
            Shape::Text(its) => {
                how(&mut its.fallback_color);
                its.override_text_color.iter_mut().for_each(how);
                let rows = &mut Arc::make_mut(&mut its.galley).rows;
                let rows = rows.iter_mut().map(|row| Arc::make_mut(&mut row.row));
                rows.flat_map(|row| &mut row.mesh.vertices)
                    .for_each(|v| how(&mut v.color));
            }
            Shape::Mesh(its) => Arc::make_mut(its)
                .vertices
                .iter_mut()
                .for_each(|v| how(&mut v.color)),
            Shape::Sheet(its) => Arc::make_mut(its).colors.iter_mut().for_each(how),
            Shape::Stamp(its) => how(&mut its.color),
            Shape::Ending(its) => adjust_colors(&mut its.0, how),
        }
    }
}

/// A shape, and the part of the screen outside of which nothing of it is seen.
#[derive(Clone, PartialEq, Debug)]
pub struct ClippedShape {
    pub clip_rect: Rect,
    pub shape: Shape,
}
impl ClippedShape {
    pub fn transform(&mut self, to: TSTransform) {
        self.clip_rect = to * self.clip_rect;
        self.shape.transform(to);
    }
}
/// A frame as whoever draws it is given it: all corners side by side, the order they are drawn in, and what is done
/// with which of them. (It is kept from one frame to the next, so that its room is there already.)
#[derive(Clone, Default, Debug)]
pub struct Drawing {
    pub vertices: Vec<Vertex>,
    pub indices: Vec<u32>,
    pub calls: Vec<Call>,
    /// What the whole screen is painted in before anything else: whoever clears it clears it to this.
    pub ground: Option<Color32>,
}
#[derive(Clone, Debug)]
pub struct Call {
    /// Nothing is seen outside of it.
    pub clip_rect: Rect,
    pub does: Does,
}
#[derive(Clone, Debug)]
pub enum Does {
    /// These of the indices, three to a triangle, with this picture.
    Triangles(TextureId, Range<usize>),
    Callback(PaintCallback),
    Clear(Rect),
}
impl Drawing {
    pub(crate) fn clear(&mut self) {
        self.vertices.clear();
        self.indices.clear();
        self.calls.clear();
        self.ground = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_shape_goes_elsewhere_and_fades() {
        let rect = Rect::from_min_size(pos2(1., 2.), vec2(10., 20.));
        let mut shape: Shape = vec![
            Shape::rect_filled(rect, 4., Color32::WHITE),
            Shape::circle_stroke(pos2(5., 5.), 2., (1., Color32::RED)),
        ]
        .into();
        shape.transform(TSTransform::new(vec2(1., 1.), 2.));
        assert_eq!(
            shape.visual_bounding_rect(),
            Rect::from_min_max(pos2(3., 5.), pos2(23., 45.))
        );
        shape_transform::adjust_colors(&mut shape, |color| *color = color.gamma_multiply(0.));
        assert_eq!(shape.visual_bounding_rect(), Rect::NOTHING);
    }
    #[test]
    fn neighbours_in_pixels_have_no_gap() {
        for x in 0..2000 {
            let x = x as f32 / 19.;
            let all = Rect::from_min_max(Pos2::ZERO, pos2(100., 100.));
            let info = |viewport| PaintCallbackInfo {
                viewport,
                clip_rect: viewport,
                pixels_per_point: 1.37,
                screen_size_px: [100, 100],
            };
            let left = info(all.with_max_x(x)).viewport_in_pixels();
            let right = info(all.with_min_x(x)).viewport_in_pixels();
            assert_eq!(left.left_px + left.width_px, right.left_px);
        }
    }
}
