//! Shapes become triangles. Every edge goes away over one pixel, so that none has steps: it is made of rows of points
//! along it, each row so far out from the edge and of its colour, and between two rows the colours go over into each
//! other.

use std::sync::OnceLock;

use crate::color::Color32;
use crate::math::{pos2, remap, vec2, GuiRounding, Pos2, Rect, Rot2, Vec2};
use crate::picture::TextureId;
use crate::shape::{
    CircleShape, ClippedPrimitive, ClippedShape, CornerRadius, Mesh, PathShape, Primitive,
    RectShape, Shape, Stroke, StrokeKind, TextShape, Vertex, WHITE_UV,
};
use crate::text::Disc;

const CLEAR: Color32 = Color32::TRANSPARENT;

/// A point of an edge, and which way is out there. (Longer than one at a corner, so that lines beside the edge stay
/// as far from it as they are elsewhere.)
#[derive(Clone, Copy, Debug)]
pub(crate) struct Corner {
    at: Pos2,
    out: Vec2,
}
/// So far out from an edge, and of which colour there.
type Row = (f32, Color32);

/// A circle of 128 points, and the first one again.
fn circle() -> &'static [Vec2; 129] {
    static CIRCLE: OnceLock<[Vec2; 129]> = OnceLock::new();
    CIRCLE.get_or_init(|| {
        let angle = |i: usize| std::f64::consts::TAU * i as f64 / 128.;
        std::array::from_fn(|i| vec2(angle(i).cos() as f32, angle(i).sin() as f32))
    })
}
/// Of how many of them a circle this large is made: every how many-th.
fn step(radius: f32) -> usize {
    match radius {
        r if r <= 2. => 16,
        r if r <= 5. => 8,
        r if r < 18. => 4,
        r if r < 50. => 2,
        _ => 1,
    }
}
/// The edge of a rectangle with round corners (north-west, north-east, south-west, south-east).
fn round_rect(edge: &mut Vec<Corner>, rect: Rect, corners: [f32; 4]) {
    edge.clear();
    let known = |at: Pos2, out: Vec2| Corner { at, out };
    let most = 0.5 * rect.size().min_elem();
    let corners = corners.map(|radius| radius.min(most).max(0.));
    let [nw, ne, sw, se] = corners;
    let near = f32::EPSILON * rect.size().max_elem();
    // Where the next corner begins right where this one ends, that point is there already.
    let quarters = [
        (
            pos2(rect.max.x - se, rect.max.y - se),
            se,
            rect.width() <= se + sw + near,
        ),
        (
            pos2(rect.min.x + sw, rect.max.y - sw),
            sw,
            rect.height() <= sw + nw + near,
        ),
        (
            pos2(rect.min.x + nw, rect.min.y + nw),
            nw,
            rect.width() <= nw + ne + near,
        ),
        (
            pos2(rect.max.x - ne, rect.min.y + ne),
            ne,
            rect.height() <= ne + se + near,
        ),
    ];
    for (quarter, (center, radius, meets_next)) in quarters.into_iter().enumerate() {
        if radius <= 0. {
            edge.push(known(center, Vec2::ZERO));
        } else {
            let its = &circle()[quarter * 32..=quarter * 32 + 32];
            let step = step(radius);
            // Out is where the circle's middle is not, but at its two ends: there something else begins.
            let far = beyond(step);
            let first = edge.len();
            edge.extend(
                its.iter()
                    .step_by(step)
                    .map(|way| known(center + *way * radius, *way * far)),
            );
            let last = edge.len() - 1;
            (edge[first].out, edge[last].out) = (Vec2::ZERO, Vec2::ZERO);
        }
        if meets_next && corners != [0.; 4] {
            edge.pop();
        }
    }
    let many = edge.len();
    let mut before = None;
    for i in 0..many {
        if edge[i].out != Vec2::ZERO {
            before = None;
            continue;
        }
        let (previous, at) = (edge[(i + many - 1) % many].at, edge[i].at);
        let next = edge[(i + 1) % many].at;
        let from = before.unwrap_or_else(|| beside(previous, at));
        let (out, to) = turn(from, beside(at, next));
        edge[i].out = out;
        before = Some(to);
    }
}
/// How far out the corners are of lines as far out from a circle as one: it is made of every how many-th point.
fn beyond(step: usize) -> f32 {
    static FAR: OnceLock<[f32; 5]> = OnceLock::new();
    let far = |i: usize| 1. / (std::f64::consts::PI * (1 << i) as f64 / 128.).cos();
    FAR.get_or_init(|| std::array::from_fn(|i| far(i) as f32))[step.trailing_zeros() as usize]
}
/// Which way is out where a line goes on another way, and the way after it.
fn turn(mut before: Vec2, mut after: Vec2) -> (Vec2, Vec2) {
    // (Two points in the same place have no line between them.)
    if before == Vec2::ZERO {
        before = after;
    } else if after == Vec2::ZERO {
        after = before;
    }
    (between(before, after).0, after)
}
/// Which way is out along a line from one point to the next.
fn beside(from: Pos2, to: Pos2) -> Vec2 {
    (to - from).normalized().rot90()
}
/// Which way is out at a corner between two lines.
fn between(a: Vec2, b: Vec2) -> (Vec2, f32) {
    let middle = (a + b) * 0.5;
    let sharp = middle.length_sq();
    (middle / sharp, sharp)
}
/// The corners of a line that comes back to where it began. Out is out, whichever way it goes.
fn closed(corners: &mut Vec<Corner>, points: &[Pos2]) {
    corners.clear();
    let [first, .., last] = points else {
        return;
    };
    let mut before = beside(*last, *first);
    let mut area = 0.;
    let nexts = points[1..].iter().chain([first]);
    corners.extend(points.iter().zip(nexts).map(|(&at, &next)| {
        let out;
        (out, before) = turn(before, beside(at, next));
        area += f64::from(at.x * next.y - next.x * at.y);
        Corner { at, out }
    }));
    if area < 0. {
        let corners = corners.iter_mut();
        corners.for_each(|corner| corner.out = -corner.out);
    }
}
/// The corners of a line from one end to the other.
fn open(corners: &mut Vec<Corner>, points: &[Pos2]) {
    corners.clear();
    let mut before = beside(points[0], points[1]);
    corners.push(Corner {
        at: points[0],
        out: before,
    });
    for three in points.windows(3) {
        let at = three[1];
        let mut after = beside(at, three[2]);
        if before == Vec2::ZERO {
            before = after;
        } else if after == Vec2::ZERO {
            after = before;
        }
        let (out, sharp) = between(before, after);
        if sharp < 0.5 {
            // Sharper than a right angle: the tip would reach far out, so it is cut off.
            let middle = ((before + after) * 0.5).normalized();
            for side in [before, after] {
                corners.push(Corner {
                    at,
                    out: between(side, middle).0,
                });
            }
        } else {
            corners.push(Corner { at, out });
        }
        before = after;
    }
    corners.push(Corner {
        at: points[points.len() - 1],
        out: before,
    });
}
/// Rows of points along an edge, joined by triangles. How the points of a row are numbered: the first one, and from
/// one to the next.
fn rows<const EACH: usize>(
    mesh: &mut Mesh,
    edge: &[Corner],
    is_closed: bool,
    rows: &[Row; EACH],
) -> (u32, u32) {
    let first = mesh.vertices.len() as u32;
    let each = EACH as u32;
    mesh.vertices.reserve(edge.len() * EACH);
    for corner in edge {
        let points = rows.map(|(far, color)| Vertex {
            pos: corner.at + corner.out * far,
            uv: WHITE_UV,
            color,
        });
        mesh.vertices.extend_from_slice(&points);
    }
    // (All the places at once: there are many of them on every screen.)
    let joins = edge.len() - usize::from(!is_closed);
    let from = mesh.indices.len();
    let six = 6 * (EACH - 1);
    mesh.indices.resize(from + joins * six, 0);
    let mut a = first;
    let mut places = mesh.indices[from..].chunks_exact_mut(six);
    while let Some(place) = places.next() {
        let is_round = is_closed && places.len() == 0;
        let b = if is_round { first } else { a + each };
        for (row, two) in (0..).zip(place.chunks_exact_mut(6)) {
            let (a, b) = (a + row, b + row);
            two.copy_from_slice(&[a, a + 1, b, a + 1, b, b + 1]);
        }
        a = b;
    }
    (first, each)
}
/// All that lies inside of a row.
fn inside(mesh: &mut Mesh, many: usize, (first, each): (u32, u32)) {
    let points = (2..many as u32).map(|i| first + each * i);
    mesh.indices
        .extend(points.flat_map(|at| [first, at - each, at]));
}
/// An area with a soft edge.
fn fill(mesh: &mut Mesh, edge: &[Corner], soft: f32, color: Color32) {
    if color != CLEAR && edge.len() > 2 {
        let (first, each) = rows(
            mesh,
            edge,
            true,
            &[(-0.5 * soft, color), (0.5 * soft, CLEAR)],
        );
        inside(mesh, edge.len(), (first, each));
    }
}
/// A line along an edge, and what is inside of it if it is closed and has a colour.
fn line(
    mesh: &mut Mesh,
    edge: &mut [Corner],
    is_closed: bool,
    soft: f32,
    stroke: Stroke,
    kind: StrokeKind,
    area: Color32,
) {
    if stroke.is_empty() {
        return fill(mesh, edge, soft, area);
    }
    let wide = stroke.width;
    let mut shift = |by: f32| {
        edge.iter_mut()
            .for_each(|corner| corner.at += corner.out * by)
    };
    let middle = match kind {
        StrokeKind::Inside => -0.5 * wide,
        StrokeKind::Middle => 0.,
        StrokeKind::Outside => 0.5 * wide,
    };
    shift(middle);
    if wide <= 0.9 * soft {
        // Thinner than a pixel: a line of one, and less of it.
        if area != CLEAR {
            shift(0.5 * (soft - wide));
        }
        let color = stroke.color.gamma_multiply(wide / soft);
        let made = rows(
            mesh,
            edge,
            is_closed,
            &[(soft, CLEAR), (0., color), (-soft, area)],
        );
        if area != CLEAR {
            inside(mesh, edge.len(), (made.0 + 2, made.1));
        }
        return;
    }
    let (inner, outer) = (0.5 * (wide - soft), 0.5 * (wide + soft));
    let color = stroke.color;
    let its = [
        (outer, CLEAR),
        (inner, color),
        (-inner, color),
        (-outer, area),
    ];
    let (first, each) = rows(mesh, edge, is_closed, &its);
    if is_closed {
        if area != CLEAR {
            inside(mesh, edge.len(), (first + 3, each));
        }
        return;
    }
    // Its two ends are as soft as its sides.
    let last = first + (edge.len() as u32 - 1) * each;
    for (from, way) in [(first, 1.), (last, -1.)] {
        let out = edge[((from - first) / each) as usize].out;
        let by = out.rot90() * (soft * way);
        for i in [0, 3] {
            mesh.vertices[(from + i) as usize].pos += by;
        }
        mesh.add_triangle(from, from + 1, from + 2);
        mesh.add_triangle(from, from + 2, from + 3);
    }
}
/// Text lies in backgrounds and has lines under and through it: these, for a row of it.
pub(crate) fn flat_line(mesh: &mut Mesh, [from, to]: [Pos2; 2], soft: f32, stroke: Stroke) {
    let mut edge = Vec::with_capacity(2);
    open(&mut edge, &[from, to]);
    line(
        mesh,
        &mut edge,
        false,
        soft,
        stroke,
        StrokeKind::Middle,
        CLEAR,
    );
}

/// Whether a line this thick has a pixel in its middle, or two that meet there.
fn is_odd(pixels: f32) -> bool {
    pixels <= 1. || (pixels * 0.5 + 0.25).fract() > 0.5
}
/// The middle of a line as thick as `wide` goes where its sides fall between pixels.
pub(crate) fn sharp(middle: f32, wide: f32, pixels_per_point: f32) -> f32 {
    if is_odd(pixels_per_point * wide) {
        middle.round_to_pixel_center(pixels_per_point)
    } else {
        middle.round_to_pixels(pixels_per_point)
    }
}

/// Makes triangles for a screen.
pub(crate) struct Drawer {
    pixels_per_point: f32,
    /// One pixel, in points.
    soft: f32,
    clip: Rect,
    /// One point of the picture of the letters.
    letter: Vec2,
    discs: Vec<Disc>,
    edge: Vec<Corner>,
}
impl Drawer {
    pub fn new(pixels_per_point: f32, letters: [usize; 2], discs: Vec<Disc>) -> Self {
        Self {
            pixels_per_point,
            soft: 1. / pixels_per_point,
            clip: Rect::EVERYTHING,
            letter: vec2(1. / letters[0] as f32, 1. / letters[1] as f32),
            discs,
            edge: Vec::new(),
        }
    }
    pub fn all(&mut self, shapes: Vec<ClippedShape>) -> Vec<ClippedPrimitive> {
        let mut made = Vec::new();
        for ClippedShape { clip_rect, shape } in shapes {
            if clip_rect.is_positive() {
                self.clip = clip_rect;
                self.one(shape, &mut made);
            }
        }
        made.retain(|its| match &its.primitive {
            Primitive::Mesh(mesh) => !mesh.indices.is_empty(),
            Primitive::Callback(_) => true,
            Primitive::Clear(rect) => rect.intersects(its.clip_rect),
        });
        made
    }
    fn one(&mut self, shape: Shape, made: &mut Vec<ClippedPrimitive>) {
        let clip_rect = self.clip;
        let mut other = |primitive| {
            made.push(ClippedPrimitive {
                clip_rect,
                primitive,
            })
        };
        match shape {
            Shape::Noop => {}
            Shape::Vec(all) => all.into_iter().for_each(|its| self.one(its, made)),
            Shape::Callback(its) => other(Primitive::Callback(its)),
            Shape::Clear(rect) => other(Primitive::Clear(rect)),
            shape => {
                let id = shape.texture_id();
                // Triangles of the same picture in the same part of the screen are drawn at once.
                let is_same = made.last().is_some_and(|last| {
                    last.clip_rect == clip_rect
                        && matches!(&last.primitive, Primitive::Mesh(mesh) if mesh.texture_id == id)
                });
                if !is_same {
                    let primitive = Primitive::Mesh(Mesh::with_texture(id));
                    made.push(ClippedPrimitive {
                        clip_rect,
                        primitive,
                    });
                }
                if let Some(Primitive::Mesh(mesh)) = made.last_mut().map(|last| &mut last.primitive)
                {
                    self.triangles(shape, mesh);
                }
            }
        }
    }
    fn triangles(&mut self, shape: Shape, mesh: &mut Mesh) {
        match shape {
            Shape::Circle(its) => self.circle(its, mesh),
            Shape::LineSegment { points, stroke } => self.segment(points, stroke, mesh),
            Shape::Path(its) => self.path(&its, mesh),
            Shape::Rect(its) => self.rect(its, mesh),
            Shape::Text(its) => self.text(&its, mesh),
            Shape::Mesh(its) => {
                if self.clip.intersects(its.calc_bounds()) && its.is_valid() {
                    mesh.add(&its);
                }
            }
            Shape::Noop | Shape::Vec(_) | Shape::Callback(_) | Shape::Clear(_) => {}
        }
    }
    fn circle(&mut self, its: CircleShape, mesh: &mut Mesh) {
        let CircleShape {
            center,
            radius,
            fill: mut area,
            stroke,
        } = its;
        if radius <= 0. || !self.clip.expand(radius + stroke.width).contains(center) {
            return;
        }
        if area != CLEAR {
            // A small one is a picture that is there already.
            let pixels = radius * self.pixels_per_point;
            // (Half of the way to the next one, which is by the square root of two larger.)
            let large_enough = |disc: &&Disc| pixels * 1.189_207_1 <= disc.radius;
            if let Some(disc) = self.discs.iter().find(large_enough) {
                let side = radius * disc.wide / disc.radius;
                let rect = Rect::from_center_size(center, Vec2::splat(side));
                let uv = Rect::from_min_size(
                    (disc.at.to_vec2() * self.letter).to_pos2(),
                    Vec2::splat(disc.wide) * self.letter,
                );
                mesh.add_rect_with_uv(rect, uv, area);
                area = CLEAR;
                if stroke.is_empty() {
                    return;
                }
            }
        }
        self.edge.clear();
        let points = circle()[..128].iter().step_by(step(radius));
        self.edge.extend(points.map(|way| Corner {
            at: center + *way * radius,
            out: *way,
        }));
        line(
            mesh,
            &mut self.edge,
            true,
            self.soft,
            stroke,
            StrokeKind::Outside,
            area,
        );
    }
    fn segment(&mut self, [mut a, mut b]: [Pos2; 2], stroke: Stroke, mesh: &mut Mesh) {
        if stroke.is_empty()
            || !self
                .clip
                .intersects(Rect::from_two_pos(a, b).expand(stroke.width))
        {
            return;
        }
        // One that goes straight across or down is as sharp as can be.
        let ppp = self.pixels_per_point;
        let ends = |from: &mut f32, to: &mut f32| {
            let quarter = 0.25 * (*to - *from).signum() / ppp;
            *from = (*from + quarter).round_to_pixel_center(ppp);
            *to = (*to - quarter).round_to_pixel_center(ppp);
        };
        if a.x == b.x {
            a.x = sharp(a.x, stroke.width, ppp);
            b.x = a.x;
            ends(&mut a.y, &mut b.y);
        }
        if a.y == b.y {
            a.y = sharp(a.y, stroke.width, ppp);
            b.y = a.y;
            ends(&mut a.x, &mut b.x);
        }
        open(&mut self.edge, &[a, b]);
        line(
            mesh,
            &mut self.edge,
            false,
            self.soft,
            stroke,
            StrokeKind::Middle,
            CLEAR,
        );
    }
    fn path(&mut self, its: &PathShape, mesh: &mut Mesh) {
        if its.points.len() < 2 || !its.visual_bounding_rect().intersects(self.clip) {
            return;
        }
        let area = if its.closed {
            closed(&mut self.edge, &its.points);
            its.fill
        } else {
            open(&mut self.edge, &its.points);
            CLEAR
        };
        line(
            mesh,
            &mut self.edge,
            its.closed,
            self.soft,
            its.stroke,
            StrokeKind::Middle,
            area,
        );
    }
    fn rect(&mut self, its: RectShape, mesh: &mut Mesh) {
        if !its.visual_bounding_rect().intersects(self.clip) {
            return;
        }
        let ppp = self.pixels_per_point;
        let (mut rect, mut area, mut stroke, kind) =
            (its.rect, its.fill, its.stroke, its.stroke_kind);
        if stroke.width == 0. {
            stroke.color = CLEAR;
        }
        // (So far out numbers have no room for parts of a pixel.)
        rect = Rect::from_min_max(rect.min.max(pos2(-1e7, -1e7)), rect.max.min(pos2(1e7, 1e7)));
        let out = match kind {
            StrokeKind::Inside => 0.,
            StrokeKind::Middle => 0.5,
            StrokeKind::Outside => 1.,
        };
        if !stroke.is_empty() {
            let all = rect.expand(stroke.width * out);
            if all.size().min_elem() <= 2. * stroke.width + 0.5 * self.soft {
                // There is nothing but line.
                (rect, area, stroke) = (all, stroke.color, Stroke::NONE);
            }
        }
        if its.angle == 0. && stroke.is_empty() && mesh.texture_id == TextureId::default() {
            // A thin one is a line.
            if rect.width() <= 2. * self.soft {
                let ends = [rect.center_top(), rect.center_bottom()];
                return self.segment(ends, Stroke::new(rect.width(), area), mesh);
            }
            if rect.height() <= 2. * self.soft {
                let ends = [rect.left_center(), rect.right_center()];
                return self.segment(ends, Stroke::new(rect.height(), area), mesh);
            }
        }
        let is_between =
            kind == StrokeKind::Middle && stroke.width > 0. && is_odd(ppp * stroke.width);
        rect = match is_between {
            true => rect.round_to_pixel_center(ppp),
            false => rect.round_to_pixels(ppp),
        };
        let mut soft = self.soft;
        let mut more = 0.;
        if soft < its.blur_width {
            let most = rect.size().min_elem() - 0.1 - 2. * stroke.width;
            let blur = its.blur_width.min(most).max(0.);
            more = 0.5 * blur;
            soft = soft.max(blur);
        }
        rect = rect.expand(stroke.width * out);
        // (A little rounder than asked: a line around it is as thick in the corners as elsewhere to the eye.)
        let CornerRadius { nw, ne, sw, se } = its.corner_radius;
        let corners = [nw, ne, sw, se].map(|radius| match f32::from(radius) + more {
            0. => 0.,
            radius => (radius + stroke.width * out + 0.4).max(stroke.width + 0.1),
        });
        round_rect(&mut self.edge, rect, corners);
        if its.angle != 0. {
            let (turn, middle) = (Rot2::from_angle(its.angle), rect.center());
            for corner in &mut self.edge {
                corner.at = middle + turn * (corner.at - middle);
                corner.out = turn * corner.out;
            }
        }
        let Some((_, uv)) = its.brush else {
            return line(
                mesh,
                &mut self.edge,
                true,
                soft,
                stroke,
                StrokeKind::Inside,
                area,
            );
        };
        if rect.shrink(stroke.width).is_positive() {
            let first = mesh.vertices.len();
            fill(mesh, &self.edge, soft, area);
            for vertex in &mut mesh.vertices[first..] {
                vertex.uv = pos2(
                    remap(vertex.pos.x, rect.x_range(), uv.x_range()),
                    remap(vertex.pos.y, rect.y_range(), uv.y_range()),
                );
            }
        }
        if !stroke.is_empty() {
            line(
                mesh,
                &mut self.edge,
                true,
                soft,
                stroke,
                StrokeKind::Inside,
                CLEAR,
            );
        }
    }
    fn text(&mut self, its: &TextShape, mesh: &mut Mesh) {
        if its.opacity_factor <= 0. {
            return;
        }
        let pos = its.pos.round_to_pixels(self.pixels_per_point);
        let turn = (its.angle != 0.).then(|| Rot2::from_angle(its.angle));
        let turned = |way: Vec2| turn.map_or(way, |turn| turn * way);
        let color = |color: Color32, is_letter: bool, is_coloured: bool| {
            let mut color = match its.override_text_color {
                Some(instead) if is_letter => instead,
                _ if color == Color32::PLACEHOLDER => its.fallback_color,
                _ => color,
            };
            if is_coloured {
                // An emoji has colours of its own.
                color = Color32::from_white_alpha(color.a());
            }
            if its.opacity_factor < 1. {
                color = color.gamma_multiply(its.opacity_factor);
            }
            color
        };
        for row in &its.galley.rows {
            if row.mesh.is_empty() {
                continue;
            }
            let at = pos + turned(row.pos.to_vec2());
            let mut all = row.mesh_bounds;
            if let Some(turn) = turn {
                all = all.rotate_bb(turn);
            }
            if !self.clip.intersects(all.translate(at.to_vec2())) {
                continue;
            }
            let first = mesh.vertices.len() as u32;
            mesh.indices
                .extend(row.mesh.indices.iter().map(|i| first + i));
            mesh.vertices
                .extend(row.mesh.vertices.iter().enumerate().map(|(i, vertex)| {
                    let is_letter = row.letters.contains(&i);
                    let is_coloured = is_letter && row.coloured.iter().any(|its| its.contains(&i));
                    Vertex {
                        pos: at + turned(vertex.pos.to_vec2()),
                        uv: (vertex.uv.to_vec2() * self.letter).to_pos2(),
                        color: color(vertex.color, is_letter, is_coloured),
                    }
                }));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn drawn(shape: Shape) -> Mesh {
        let discs = Vec::new();
        let shape = ClippedShape {
            clip_rect: Rect::EVERYTHING,
            shape,
        };
        let all = Drawer::new(2., [1, 1], discs).all(vec![shape]);
        match all.into_iter().next().map(|its| its.primitive) {
            Some(Primitive::Mesh(mesh)) => mesh,
            other => panic!("{other:?}"),
        }
    }
    /// How much of a place the triangles cover, by their colours.
    fn cover(mesh: &Mesh, at: Pos2) -> f32 {
        let mut all = 0.;
        for three in mesh.indices.chunks_exact(3) {
            let [a, b, c] = [0, 1, 2].map(|i| mesh.vertices[three[i] as usize]);
            let cross = |a: Vec2, b: Vec2| a.x * b.y - a.y * b.x;
            let whole = cross(b.pos - a.pos, c.pos - a.pos);
            let parts =
                [(b, c), (c, a), (a, b)].map(|(u, v)| cross(u.pos - at, v.pos - at) / whole);
            if whole != 0. && parts.iter().all(|part| *part > 0.) {
                all += (0..3)
                    .map(|i| parts[i] * f32::from([a, b, c][i].color.a()) / 255.)
                    .sum::<f32>();
            }
        }
        all
    }

    #[test]
    fn a_rectangle_is_full_inside_and_soft_at_its_edge() {
        let rect = Rect::from_min_size(pos2(10., 10.), vec2(40., 20.));
        for corners in [0., 6.] {
            let mesh = drawn(Shape::rect_filled(rect, corners, Color32::WHITE));
            assert!((cover(&mesh, pos2(30.1, 20.2)) - 1.).abs() < 0.01);
            assert!((cover(&mesh, pos2(10., 20.1)) - 0.5).abs() < 0.02);
            assert_eq!(cover(&mesh, pos2(9.7, 20.1)), 0.);
            assert_eq!(cover(&mesh, pos2(10.5, 10.6)) > 0.9, corners == 0.);
        }
    }
    #[test]
    fn a_line_goes_around_and_what_is_inside_shows_no_gap() {
        let rect = Rect::from_min_size(pos2(10., 10.), vec2(40., 20.));
        for (kind, x) in [
            (StrokeKind::Inside, 11.),
            (StrokeKind::Outside, 9.),
            (StrokeKind::Middle, 10.),
        ] {
            let shape = RectShape::new(rect, 5., Color32::WHITE, (2., Color32::BLACK), kind);
            let mesh = drawn(shape.into());
            for along in [pos2(x, 20.1), pos2(x + 3.03, 19.3), pos2(30.2, 20.3)] {
                assert!(
                    (cover(&mesh, along) - 1.).abs() < 0.02,
                    "{kind:?} {along:?}"
                );
            }
        }
    }
    #[test]
    fn a_sharp_bend_does_not_reach_far_out() {
        let points = vec![pos2(0., 0.), pos2(100., 1.), pos2(0., 2.)];
        let mesh = drawn(Shape::line(points, (4., Color32::WHITE)));
        assert!(mesh.calc_bounds().max.x < 110., "{:?}", mesh.calc_bounds());
        assert!((cover(&mesh, pos2(50.1, -0.9)) - 1.).abs() < 0.02);
    }
    #[test]
    fn a_circle_has_its_size() {
        for radius in [1., 4., 12., 40., 300.] {
            let mesh = drawn(Shape::circle_filled(
                pos2(0.03, 0.04),
                radius,
                Color32::WHITE,
            ));
            let wide = mesh.calc_bounds().width();
            assert!((wide - 2. * radius - 0.5).abs() < 0.01, "{radius}: {wide}");
        }
    }
}
