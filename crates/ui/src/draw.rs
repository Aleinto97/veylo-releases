//! Shapes become triangles. Every edge goes away over one pixel, so that none has steps: it is made of rows of points
//! along it, each row so far out from the edge and of its colour, and between two rows the colours go over into each
//! other.

use std::ops::Range;
use std::sync::{Arc, OnceLock};

use crate::color::Color32;
use crate::math::{pos2, remap, vec2, GuiRounding, Pos2, Rect, Rot2, Vec2};
use crate::picture::TextureId;
use crate::shape::{
    Call, CircleShape, ClippedShape, CornerRadius, Does, Drawing, Ends, Mesh, PathShape, RectShape,
    Shape, Sheet, Stamp, StampShape, Stroke, StrokeKind, TextShape, Vertex, WHITE_UV,
};
use crate::text::{Disc, Fonts};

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
/// Which way is out along a line from one point to the next. (Two that are as good as in one place, as where a bend
/// ends and comes back to where it began, have no line between them: it would go anywhere.)
fn beside(from: Pos2, to: Pos2) -> Vec2 {
    const NONE: f32 = 1e-3;
    let way = to - from;
    match way.length_sq() < NONE * NONE {
        true => Vec2::ZERO,
        false => way.normalized().rot90(),
    }
}
/// Which way is out at a corner between two lines. (A tip goes four times as far out as its sides at most.)
fn between(a: Vec2, b: Vec2) -> (Vec2, f32) {
    const LEAST: f32 = 1. / 16.;
    let middle = (a + b) * 0.5;
    let sharp = middle.length_sq();
    (middle / sharp.max(LEAST), sharp)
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

/// All of these stops, and some between them where they are far apart: what several sheets make of each other goes in a
/// curve from one to the next.
fn stops<'a>(all: impl Iterator<Item = &'a [f32]>, long: f32) -> Vec<f32> {
    /// So far apart at most, in points.
    const FAR: f32 = 48.;
    let mut its: Vec<f32> = all.flatten().copied().chain([0., 1.]).collect();
    its.sort_by(f32::total_cmp);
    its.dedup_by(|a, b| *a - *b < 1e-4);
    let mut out = Vec::with_capacity(its.len() + (long / FAR) as usize + 2);
    for two in its.windows(2) {
        let many = ((two[1] - two[0]) * long / FAR).ceil().clamp(1., 64.);
        out.extend((0..many as usize).map(|i| two[0] + (two[1] - two[0]) * i as f32 / many));
    }
    out.extend(its.last());
    out
}
/// Sheets that lie over each other, the first with this part of its picture, as one.
fn as_one(sheets: &[Arc<Sheet>], part: Rect) -> Mesh {
    let rect = sheets[0].rect;
    let across = stops(sheets.iter().map(|its| &its.across[..]), rect.width());
    let down = stops(sheets.iter().map(|its| &its.down[..]), rect.height());
    let places = |its: &Arc<Sheet>| {
        (
            Sheet::between(&its.across, &across),
            Sheet::between(&its.down, &down),
        )
    };
    let places: Vec<_> = sheets.iter().map(places).collect();
    let color = |i: usize, j: usize| {
        let (xs, ys) = &places[0];
        let first = |part| (sheets[0].part(part, xs[i], ys[j]) / 255.).clamp(0., 1.);
        let [mut r, mut g, mut b, mut a] = [0, 1, 2, 3].map(first);
        for (shade, (xs, ys)) in sheets[1..].iter().zip(&places[1..]) {
            let left = 1. - shade.part(3, xs[i], ys[j]) / 255.;
            (r, g, b) = (r * left, g * left, b * left);
            a = 1. - (1. - a) * left;
        }
        let [r, g, b, a] = [r, g, b, a].map(|part| (part * 255. + 0.5) as u8);
        Color32::from_rgba_premultiplied(r, g, b, a)
    };
    let mut mesh = Mesh::default();
    lay(&mut mesh, rect, part, [&across, &down], color);
    mesh
}
/// A grid of colours over a rectangle, and a part of a picture under it. The colours are asked for by the numbers of
/// their stops.
fn lay(
    mesh: &mut Mesh,
    rect: Rect,
    part: Rect,
    [across, down]: [&[f32]; 2],
    color: impl Fn(usize, usize) -> Color32,
) {
    let (first, wide) = (mesh.vertices.len() as u32, across.len() as u32);
    let at = |rect: Rect, x: f32, y: f32| rect.min + vec2(rect.width() * x, rect.height() * y);
    for (j, &y) in down.iter().enumerate() {
        for (i, &x) in across.iter().enumerate() {
            let (pos, uv, color) = (at(rect, x, y), at(part, x, y), color(i, j));
            mesh.vertices.push(Vertex { pos, uv, color });
        }
    }
    for j in 0..down.len() as u32 - 1 {
        for i in 0..wide - 1 {
            let a = first + j * wide + i;
            let b = a + wide;
            mesh.indices.extend([a, a + 1, b + 1, a, b + 1, b]);
        }
    }
}

/// What of an area (without corners that are bent inwards) lies to one side of a line from top to bottom: to the right
/// of it, or to the left where `way` is -1.
fn cut(area: &[Vertex], line: f32, way: f32, out: &mut Vec<Vertex>) {
    out.clear();
    let far = |its: &Vertex| (its.pos.x - line) * way;
    for (i, a) in area.iter().enumerate() {
        let b = &area[(i + 1) % area.len()];
        let (here, next) = (far(a), far(b));
        if here >= 0. {
            out.push(*a);
        }
        if (here > 0. && next < 0.) || (here < 0. && next > 0.) {
            let t = here / (here - next);
            out.push(Vertex {
                pos: pos2(line, a.pos.y + (b.pos.y - a.pos.y) * t),
                uv: a.uv + (b.uv - a.uv) * t,
                color: a.color.lerp_to_gamma(b.color, t),
            });
        }
    }
}

/// Makes triangles for a screen. (It is kept from one frame to the next, with all its room.)
pub(crate) struct Drawer {
    pixels_per_point: f32,
    /// One pixel, in points.
    soft: f32,
    /// All there is to be seen.
    screen: Rect,
    clip: Rect,
    /// Where what is drawn now goes away towards an edge.
    ends: Vec<Ends>,
    ending: Ending,
    /// One point of the picture of the letters, and of that of those which have colours of their own.
    letter: Vec2,
    coloured: Vec2,
    discs: Vec<Disc>,
    edge: Vec<Corner>,
    /// All corners of the frame, and their order.
    mesh: Mesh,
    /// Where the triangles of the last call lie, and whether it cuts something off them.
    last: (Rect, bool),
    /// Sheets that lie right over each other, and the part of the screen they are seen in: they wait for another one.
    sheets: Vec<Arc<Sheet>>,
    sheets_clip: Rect,
    /// What became of those that were laid down as one in the last frame: most are the same in the next.
    laid: Vec<Laid>,
}
/// What is needed to let something end softly.
#[derive(Default)]
struct Ending {
    its: Vec<u32>,
    before: Vec<Vertex>,
    rest: Vec<Vertex>,
    ending: Vec<Vertex>,
}
struct Laid {
    sheets: Vec<Arc<Sheet>>,
    mesh: Mesh,
    is_used: bool,
}
impl Default for Drawer {
    fn default() -> Self {
        Self {
            pixels_per_point: 1.,
            soft: 1.,
            screen: Rect::NOTHING,
            clip: Rect::EVERYTHING,
            ends: Vec::new(),
            ending: Ending::default(),
            letter: Vec2::ZERO,
            coloured: Vec2::ZERO,
            discs: Vec::new(),
            edge: Vec::new(),
            mesh: Mesh::default(),
            last: (Rect::NOTHING, false),
            sheets: Vec::new(),
            sheets_clip: Rect::NOTHING,
            laid: Vec::new(),
        }
    }
}
impl Drawer {
    pub fn all(
        &mut self,
        fonts: &Fonts,
        screen: Rect,
        shapes: Vec<ClippedShape>,
        to: &mut Drawing,
    ) {
        self.pixels_per_point = fonts.pixels_per_point;
        self.soft = 1. / fonts.pixels_per_point;
        self.screen = screen;
        let one = |[wide, high]: [usize; 2]| vec2(1. / wide as f32, 1. / high as f32);
        [self.letter, self.coloured] = fonts.sizes().map(one);
        self.discs.clear();
        self.discs.extend_from_slice(fonts.discs());
        to.clear();
        // (Its room is lent to what the triangles are put into.)
        self.mesh.vertices = std::mem::take(&mut to.vertices);
        self.mesh.indices = std::mem::take(&mut to.indices);
        for ClippedShape { clip_rect, shape } in shapes {
            if clip_rect.is_positive() {
                self.clip = clip_rect;
                self.one(shape, to);
            }
        }
        self.lay(to);
        (self.laid).retain_mut(|its| std::mem::take(&mut its.is_used));
        to.vertices = std::mem::take(&mut self.mesh.vertices);
        to.indices = std::mem::take(&mut self.mesh.indices);
    }
    /// Shapes of lines and areas as a stamp, where a point has so many pixels.
    pub fn stamp(&mut self, pixels_per_point: f32, shapes: Vec<Shape>) -> Stamp {
        let before = (self.pixels_per_point, self.soft, self.clip);
        (self.pixels_per_point, self.soft) = (pixels_per_point, 1. / pixels_per_point);
        self.clip = Rect::EVERYTHING;
        let frame = std::mem::take(&mut self.mesh);
        for shape in shapes {
            debug_assert!(
                matches!(shape, Shape::Path(_) | Shape::Mesh(_)),
                "only these are the same wherever they lie"
            );
            self.triangles(shape, TextureId::default());
        }
        let mesh = std::mem::replace(&mut self.mesh, frame);
        (self.pixels_per_point, self.soft, self.clip) = before;
        let bounds = mesh.calc_bounds();
        Stamp { mesh, bounds }
    }
    fn one(&mut self, shape: Shape, to: &mut Drawing) {
        let clip_rect = self.clip;
        match shape {
            Shape::Noop => {}
            Shape::Vec(all) => all.into_iter().for_each(|its| self.one(its, to)),
            Shape::Ending(its) => {
                self.lay(to);
                let (shape, ends) = *its;
                self.ends.push(ends);
                self.one(shape, to);
                self.lay(to);
                self.ends.pop();
            }
            Shape::Callback(its) => {
                self.lay(to);
                let does = Does::Callback(its);
                to.calls.push(Call { clip_rect, does });
            }
            Shape::Sheet(its) => {
                let is_seen = its.rect.intersects(clip_rect)
                    && its.colors.len() == its.across.len() * its.down.len()
                    && its.across.len().min(its.down.len()) > 1;
                if is_seen {
                    let takes = |first: &Arc<Sheet>| first.rect == its.rect && first.takes_shade();
                    let is_over = self.sheets_clip == clip_rect
                        && self.sheets.first().is_some_and(takes)
                        && its.is_shade();
                    if !is_over {
                        self.lay(to);
                    }
                    self.sheets_clip = clip_rect;
                    self.sheets.push(its);
                }
            }
            Shape::Clear(rect) => {
                if rect.intersects(clip_rect) {
                    self.lay(to);
                    let does = Does::Clear(rect);
                    to.calls.push(Call { clip_rect, does });
                }
            }
            shape => {
                if let Some(color) = self.covers_all(&shape) {
                    // Nothing of what is below it is seen.
                    let is_ours = |call: &Call| matches!(call.does, Does::Triangles(..));
                    if to.calls.iter().all(is_ours) {
                        self.sheets.clear();
                        to.clear();
                        self.mesh.vertices.clear();
                        self.mesh.indices.clear();
                        to.ground = Some(color);
                        return;
                    }
                }
                let id = shape.texture_id();
                let place = match &shape {
                    Shape::Mesh(its) => its.calc_bounds(),
                    its => its.visual_bounding_rect(),
                };
                if !place.intersects(clip_rect) {
                    return;
                }
                self.lay(to);
                // (Its edge goes half a pixel further, and the part that is seen ends at a whole one.)
                let place = place.expand(self.soft);
                let from = self.mesh.indices.len();
                let coloured = match &shape {
                    Shape::Text(its) if its.galley.has_colours() => Some(its.clone()),
                    _ => None,
                };
                self.triangles(shape, id);
                self.end_softly(from);
                let end = self.mesh.indices.len();
                if end > from {
                    self.call(id, place, from..end, to);
                }
                if let Some(its) = coloured {
                    let mut mesh = std::mem::take(&mut self.mesh);
                    self.text(&its, true, &mut mesh);
                    self.mesh = mesh;
                    self.end_softly(end);
                    let last = self.mesh.indices.len();
                    if last > end {
                        self.call(TextureId::COLOURED, place, end..last, to);
                    }
                }
            }
        }
    }
    /// Draws the sheets that waited, as one: what is seen through all the shades over the first is so much of it, and
    /// so much less of what lies below.
    fn lay(&mut self, to: &mut Drawing) {
        let Some(first) = self.sheets.first() else {
            return;
        };
        let rect = first.rect;
        let (id, part) = first.picture.unwrap_or((TextureId::default(), Rect::ZERO));
        let clip = std::mem::replace(&mut self.clip, self.sheets_clip);
        let sheets = std::mem::take(&mut self.sheets);
        let from = self.mesh.indices.len();
        match &sheets[..] {
            [_, _, ..] => {
                let known = self.laid.iter_mut().find(|its| its.sheets == sheets);
                if let Some(known) = known {
                    known.is_used = true;
                    self.mesh.add(&known.mesh);
                } else {
                    let mesh = as_one(&sheets, part);
                    self.mesh.add(&mesh);
                    self.laid.push(Laid {
                        sheets: sheets.clone(),
                        mesh,
                        is_used: true,
                    });
                }
            }
            all => {
                for its in all {
                    let color = |i: usize, j: usize| its.colors[j * its.across.len() + i];
                    lay(&mut self.mesh, rect, part, [&its.across, &its.down], color);
                }
            }
        }
        self.end_softly(from);
        let end = self.mesh.indices.len();
        self.call(id, rect.expand(self.soft), from..end, to);
        self.clip = clip;
        // (Its room stays for the next ones.)
        self.sheets = sheets;
        self.sheets.clear();
    }
    /// The triangles from here on go away towards the edges of [`Self::ends`]: they are cut where that begins, and
    /// less and less is left of them from there to the edge, where they end.
    fn end_softly(&mut self, from: usize) {
        for i in 0..self.ends.len() {
            let ends = self.ends[i];
            for (end, way) in [(0, 1.), (1, -1.)] {
                if ends.gone[end] > 0. {
                    self.end_at(from, &ends, end, way);
                }
            }
        }
    }
    fn end_at(&mut self, from: usize, ends: &Ends, end: usize, way: f32) {
        let edge = ends.at[end];
        let Mesh {
            vertices, indices, ..
        } = &mut self.mesh;
        let Ending {
            its,
            before,
            rest,
            ending,
        } = &mut self.ending;
        its.clear();
        its.extend(indices.drain(from..));
        let Some(first) = its.iter().min() else {
            return;
        };
        let own = *first as usize..vertices.len();
        // How far within the edge: where it goes away, and beside that.
        let within = |x: f32| (x - edge) * way;
        for three in its.chunks_exact(3) {
            let corners = [0, 1, 2].map(|i| vertices[three[i] as usize]);
            let [a, b, c] = corners.map(|its| within(its.pos.x));
            let (least, most) = (a.min(b).min(c), a.max(b).max(c));
            if least >= ends.wide || (least >= 0. && most <= ends.wide) {
                indices.extend_from_slice(three);
            } else if most > 0. {
                let begins = edge + way * ends.wide;
                cut(&corners, begins, way, before);
                cut(&corners, begins, -way, rest);
                cut(rest, edge, way, ending);
                for its in ending.iter_mut() {
                    its.color = its.color.gamma_multiply(ends.left(end, its.pos.x));
                }
                for part in [&*before, &*ending] {
                    let first = vertices.len() as u32;
                    vertices.extend_from_slice(part);
                    let others = 2..part.len().max(2) as u32;
                    indices.extend(others.flat_map(|i| [first, first + i - 1, first + i]));
                }
            }
        }
        // (Those that lie in it as a whole keep their corners.)
        for its in &mut vertices[own] {
            if (0.0..ends.wide).contains(&within(its.pos.x)) {
                its.color = its.color.gamma_multiply(ends.left(end, its.pos.x));
            }
        }
    }
    /// Whether this is one colour all over the screen, and nothing is seen through it.
    fn covers_all(&self, shape: &Shape) -> Option<Color32> {
        let Shape::Rect(its) = shape else { return None };
        let is_plain = its.corner_radius == CornerRadius::ZERO
            && its.stroke.is_empty()
            && its.blur_width == 0.
            && its.brush.is_none()
            && its.angle == 0.;
        // (Places are rounded: a part of a pixel is none.)
        let all = self.screen.shrink(0.25 * self.soft);
        let is_over = its.rect.contains_rect(all) && self.clip.contains_rect(all);
        (is_plain && is_over && its.fill.is_opaque()).then_some(its.fill)
    }
    /// Triangles of the same picture are drawn at once, as far as that is the same: where the part of the screen they
    /// are seen in is another one, neither of both may cut anything off the other's.
    fn call(&mut self, id: TextureId, place: Rect, its: Range<usize>, to: &mut Drawing) {
        let clip = self.clip;
        let is_cut = !clip.contains_rect(place);
        if let Some(Call {
            clip_rect,
            does: Does::Triangles(last_id, range),
        }) = to.calls.last_mut()
        {
            let (last, was_cut) = self.last;
            let both = match (was_cut, is_cut) {
                _ if *clip_rect == clip => Some(clip),
                (false, false) => Some(clip_rect.union(clip)),
                (false, true) if clip.contains_rect(last) => Some(clip),
                (true, false) if clip_rect.contains_rect(place) => Some(*clip_rect),
                _ => None,
            };
            if let Some(both) = both.filter(|_| *last_id == id) {
                *clip_rect = both;
                range.end = its.end;
                self.last = (last.union(place), was_cut || is_cut);
                return;
            }
        }
        self.last = (place, is_cut);
        to.calls.push(Call {
            clip_rect: clip,
            does: Does::Triangles(id, its),
        });
    }
    fn triangles(&mut self, shape: Shape, id: TextureId) {
        // (Nobody else needs it meanwhile.)
        let mut mesh = std::mem::take(&mut self.mesh);
        match shape {
            Shape::Circle(its) => self.circle(its, &mut mesh),
            Shape::LineSegment { points, stroke } => self.segment(points, stroke, &mut mesh),
            Shape::Path(its) => self.path(&its, &mut mesh),
            Shape::Rect(its) => self.rect(its, id, &mut mesh),
            Shape::Text(its) => self.text(&its, false, &mut mesh),
            Shape::Mesh(its) => {
                if its.is_valid() {
                    mesh.add(&its);
                }
            }
            Shape::Stamp(StampShape { stamp, to, color }) => {
                let first = mesh.vertices.len() as u32;
                let indices = stamp.mesh.indices.iter().map(|i| first + i);
                mesh.indices.extend(indices);
                let point = |its: &Vertex| Vertex {
                    pos: to * its.pos,
                    uv: WHITE_UV,
                    color: match its.color.a() {
                        255 => color,
                        0 => CLEAR,
                        much => color.gamma_multiply_u8(much),
                    },
                };
                mesh.vertices.extend(stamp.mesh.vertices.iter().map(point));
            }
            // (These are seen to elsewhere.)
            Shape::Noop
            | Shape::Vec(_)
            | Shape::Sheet(_)
            | Shape::Callback(_)
            | Shape::Clear(_)
            | Shape::Ending(_) => {}
        }
        self.mesh = mesh;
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
    fn rect(&mut self, its: RectShape, id: TextureId, mesh: &mut Mesh) {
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
        if its.angle == 0. && stroke.is_empty() && id == TextureId::default() {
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
        if its.is_hollow {
            let rows_of = [(-0.5 * soft, area), (0.5 * soft, CLEAR)];
            rows(mesh, &self.edge, true, &rows_of);
            return;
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
    /// `coloured`: those of its letters that have colours of their own; else all the others.
    fn text(&mut self, its: &TextShape, coloured: bool, mesh: &mut Mesh) {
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
            if row.mesh.is_empty() || coloured && row.coloured.is_empty() {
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
            if row.coloured.is_empty() {
                let indices = row.mesh.indices.iter().map(|i| first + i);
                mesh.indices.extend(indices);
            } else {
                // (All its corners go there, though only some are used: this is for the few lines with such letters.)
                let is_of = |i: u32| row.coloured.iter().any(|its| its.contains(&(i as usize)));
                let three = row.mesh.indices.chunks_exact(3);
                let those = three.filter(|three| is_of(three[0]) == coloured);
                mesh.indices.extend(those.flatten().map(|i| first + i));
            }
            let point = if coloured { self.coloured } else { self.letter };
            mesh.vertices
                .extend(row.mesh.vertices.iter().enumerate().map(|(i, vertex)| {
                    let is_letter = row.letters.contains(&i);
                    Vertex {
                        pos: at + turned(vertex.pos.to_vec2()),
                        uv: (vertex.uv.to_vec2() * point).to_pos2(),
                        color: color(vertex.color, is_letter, coloured),
                    }
                }));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::text::FontDefinitions;

    fn all(shapes: &[(Rect, Shape)]) -> Drawing {
        let mut fonts = Fonts::new(1024, FontDefinitions::empty());
        fonts.begin(1024, 2.);
        let shapes = shapes.iter().map(|(clip_rect, shape)| ClippedShape {
            clip_rect: *clip_rect,
            shape: shape.clone(),
        });
        let mut to = Drawing::default();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(200., 100.));
        Drawer::default().all(&fonts, screen, shapes.collect(), &mut to);
        to
    }
    fn drawn(shape: Shape) -> Mesh {
        let its = all(&[(Rect::EVERYTHING, shape)]);
        assert_eq!(its.calls.len(), 1, "{:?}", its.calls);
        Mesh {
            indices: its.indices,
            vertices: its.vertices,
            texture_id: TextureId::default(),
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
    fn a_shadow_below_something_is_drawn_only_around_it() {
        let rect = Rect::from_min_size(pos2(50., 20.), vec2(60., 50.));
        let shadow = crate::epaint::Shadow {
            offset: [0, 4],
            blur: 12,
            spread: 0,
            color: Color32::BLACK,
        };
        let (whole, hollow) = (shadow.as_shape(rect, 8.), shadow.below(rect, 8.));
        let (whole, hollow) = (drawn(whole.into()), drawn(hollow.into()));
        assert_eq!(cover(&hollow, rect.center() + vec2(0.1, 0.2)), 0.);
        // All of it that is not hidden is as it was.
        for (x, y) in [
            (80.2, 76.3),
            (80.1, 70.4),
            (46.3, 45.1),
            (51.2, 71.),
            (113., 30.2),
        ] {
            let at = pos2(x, y);
            assert!(
                (cover(&whole, at) - cover(&hollow, at)).abs() < 1e-3,
                "{at:?}"
            );
        }
        // One that hangs out further than it is soft is painted whole.
        let far = crate::epaint::Shadow {
            offset: [0, 30],
            ..shadow
        };
        assert!(!far.below(rect, 8.).is_hollow);
    }
    #[test]
    fn a_sharp_bend_does_not_reach_far_out() {
        let points = vec![pos2(0., 0.), pos2(100., 1.), pos2(0., 2.)];
        let mesh = drawn(Shape::line(points, (4., Color32::WHITE)));
        assert!(mesh.calc_bounds().max.x < 110., "{:?}", mesh.calc_bounds());
        assert!((cover(&mesh, pos2(50.1, -0.9)) - 1.).abs() < 0.02);
    }
    #[test]
    fn what_is_seen_is_drawn_at_once_where_that_changes_nothing() {
        let square = |x: f32| {
            let rect = Rect::from_min_size(pos2(x, 10.), vec2(20., 20.));
            Shape::rect_filled(rect, 0., Color32::WHITE)
        };
        let part = |x: f32, wide: f32| Rect::from_min_size(pos2(x, 0.), vec2(wide, 50.));
        let calls = |its: &[(Rect, Shape)]| {
            let its = all(its);
            let of = |call: &Call| match &call.does {
                Does::Triangles(_, range) => (call.clip_rect, range.len()),
                other => panic!("{other:?}"),
            };
            let all = its.calls.iter().map(of).collect::<Vec<_>>();
            assert_eq!(
                its.indices.len(),
                all.iter().map(|(_, many)| many).sum::<usize>()
            );
            all.into_iter().map(|(clip, _)| clip).collect::<Vec<_>>()
        };
        // Two that are seen as a whole, each in a part of its own.
        let both = calls(&[(part(0., 40.), square(5.)), (part(50., 40.), square(55.))]);
        assert_eq!(both, [part(0., 90.)]);
        // One that is cut off, and then one that is not, but would be.
        let apart = [(part(0., 10.), square(5.)), (part(50., 40.), square(55.))];
        assert_eq!(calls(&apart), [part(0., 10.), part(50., 40.)]);
        // One that is cut off in a part where the one before is seen as a whole; and the other way round.
        let wide = [(part(0., 40.), square(5.)), (part(0., 60.), square(50.))];
        assert_eq!(calls(&wide), [part(0., 60.)]);
        let narrow = [(part(0., 60.), square(50.)), (part(0., 40.), square(5.))];
        assert_eq!(calls(&narrow), [part(0., 60.)]);
        let nothing = [(part(0., 10.), square(50.))];
        assert!(calls(&nothing).is_empty());
    }
    #[test]
    fn shades_over_a_picture_are_worked_into_it() {
        let rect = Rect::from_min_size(pos2(0., 0.), vec2(200., 100.));
        let sheet = |picture, across: &[f32], down: &[f32], alphas: &[u8]| Sheet {
            rect,
            picture,
            is_opaque: true,
            across: across.to_vec(),
            down: down.to_vec(),
            colors: (alphas.iter())
                .map(|a| match picture {
                    Some(_) => Color32::from_white_alpha(*a),
                    None => Color32::from_black_alpha(*a),
                })
                .collect(),
        };
        let picture = (
            TextureId::Managed(7),
            Rect::from_min_max(pos2(0., 0.), pos2(1., 1.)),
        );
        let base = sheet(
            Some(picture),
            &[0., 1.],
            &[0., 0.5, 1.],
            &[255, 255, 255, 255, 0, 0],
        );
        let side = sheet(
            None,
            &[0., 0.5, 0.8],
            &[0., 1.],
            &[200, 100, 0, 200, 100, 0],
        );
        let foot = sheet(None, &[0., 1.], &[0., 0.3, 1.], &[0, 0, 50, 50, 230, 230]);
        let its = all(&[
            (Rect::EVERYTHING, base.clone().into()),
            (Rect::EVERYTHING, side.clone().into()),
            (Rect::EVERYTHING, foot.clone().into()),
        ]);
        assert_eq!(its.calls.len(), 1, "{:?}", its.calls);
        for v in &its.vertices {
            // As if one had been laid over the other: on white, and with what is below seen through.
            let (x, y) = (v.pos.x / 200., v.pos.y / 100.);
            let (mut light, mut below) = (0., 1.);
            for its in [&base, &side, &foot] {
                let (x, y) = (
                    Sheet::between(&its.across, &[x]),
                    Sheet::between(&its.down, &[y]),
                );
                let [r, a] = [0, 3].map(|part| its.part(part, x[0], y[0]) / 255.);
                (light, below) = (r + light * (1. - a), below * (1. - a));
            }
            let [r, g, _, a] = v.color.to_array().map(|part| f32::from(part) / 255.);
            assert!(
                (r - light).abs() < 0.004 && r == g,
                "{r} {light} at {x} {y}"
            );
            assert!((1. - a - below).abs() < 0.004, "{a} {below} at {x} {y}");
            assert!((v.uv.x - x).abs() < 1e-5 && (v.uv.y - y).abs() < 1e-5);
        }
        // One that ends in the midst with something left of it, or lies elsewhere, is laid over the others by itself.
        let edge = sheet(None, &[0., 0.5], &[0., 1.], &[200, 100, 200, 100]);
        let mut beside = foot.clone();
        beside.rect = rect.expand(1.);
        for other in [edge, beside] {
            let its = all(&[
                (Rect::EVERYTHING, base.clone().into()),
                (Rect::EVERYTHING, other.into()),
            ]);
            assert_eq!((its.calls.len(), its.vertices.len() < 20), (2, true));
        }
    }
    #[test]
    fn nothing_is_drawn_below_what_covers_everything() {
        let rect = |x: f32, color| {
            Shape::rect_filled(
                Rect::from_min_size(pos2(x, 0.), vec2(200., 100.)),
                0.,
                color,
            )
        };
        let every = |shape| (Rect::EVERYTHING, shape);
        let small = Shape::circle_filled(pos2(20., 20.), 9., Color32::RED);
        let its = all(&[
            every(small.clone()),
            every(rect(0., Color32::BLACK)),
            every(small.clone()),
        ]);
        assert_eq!((its.ground, its.calls.len()), (Some(Color32::BLACK), 1));
        assert!(its.vertices.iter().all(|v| v.color.r() == v.color.a()));
        for not in [
            rect(1., Color32::BLACK),
            rect(0., Color32::from_black_alpha(254)),
        ] {
            let its = all(&[every(small.clone()), every(not)]);
            assert_eq!(its.ground, None);
        }
        // Somebody else drew there, who is to be asked all the same.
        let callback = crate::PaintCallback {
            rect: Rect::EVERYTHING,
            callback: std::sync::Arc::new(()),
        };
        let its = all(&[every(callback.into()), every(rect(0., Color32::BLACK))]);
        assert_eq!((its.ground, its.calls.len()), (None, 2));
    }
    #[test]
    fn points_as_good_as_in_one_place_make_no_tip() {
        // (The end of a thumb, as the sums of its bends come out.)
        let points = [
            (4., 4.),
            (20., 4.),
            (20., 20.),
            (12.000_002, 20.),
            (12., 20.000_002),
        ];
        let points = points.map(|(x, y)| pos2(x, y)).to_vec();
        for shape in [
            Shape::closed_line(points.clone(), (2., Color32::WHITE)),
            Shape::line(points, (2., Color32::WHITE)),
        ] {
            let all = drawn(shape).calc_bounds();
            let most = Rect::from_min_max(pos2(4., 4.), pos2(20., 20.)).expand(4.);
            assert!(most.contains_rect(all), "{all:?}");
        }
    }
    /// What goes on beyond an edge goes away towards it, and the rest is as it was.
    #[test]
    fn a_row_ends_softly_where_it_is_cut_off() {
        let ends = Ends {
            at: [20., 120.],
            wide: 20.,
            gone: [0.5, 1.],
        };
        let whole = Shape::rect_filled(
            Rect::from_min_max(pos2(0., 10.), pos2(200., 40.)),
            6,
            Color32::from_white_alpha(200),
        );
        let sheet = Sheet {
            rect: Rect::from_min_max(pos2(0., 10.), pos2(200., 40.)),
            picture: None,
            is_opaque: false,
            across: vec![0., 1.],
            down: vec![0., 1.],
            colors: vec![Color32::from_white_alpha(200); 4],
        };
        for shape in [whole, sheet.into()] {
            let mesh = drawn(Shape::Ending(Box::new((shape, ends))));
            let at = |x: f32| cover(&mesh, pos2(x, 24.7)) * 255. / 200.;
            for (x, left) in [(10.3, 0.), (30.3, 0.757), (60.3, 1.), (110.3, 0.485)] {
                assert!((at(x) - left).abs() < 0.02, "{x}: {}", at(x));
            }
            assert!(at(119.).abs() < 0.07 && at(125.3) == 0.);
            assert!(mesh.is_valid());
        }
        assert!(ends.touches(Rect::from_min_max(pos2(99., 0.), pos2(101., 9.))));
        assert!(!ends.touches(Rect::from_min_max(pos2(41., 0.), pos2(99., 9.))));
        assert!(!ends.touches(Rect::NOTHING));
    }
    #[test]
    fn a_circle_has_its_size() {
        for radius in [12., 40., 300.] {
            let mesh = drawn(Shape::circle_filled(
                pos2(0.03, 0.04),
                radius,
                Color32::WHITE,
            ));
            let wide = mesh.calc_bounds().width();
            assert!((wide - 2. * radius - 0.5).abs() < 0.01, "{radius}: {wide}");
        }
        // A small one is a picture in a square, a little larger than itself.
        for radius in [1., 3.] {
            let mesh = drawn(Shape::circle_filled(Pos2::ZERO, radius, Color32::WHITE));
            let wide = mesh.calc_bounds().width();
            assert!(mesh.vertices.len() == 4 && wide > 2. * radius && wide < 2. * radius + 2.);
        }
    }
}
