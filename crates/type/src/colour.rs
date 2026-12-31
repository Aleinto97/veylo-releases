//! Glyphs in colours: emoji. Drawn, as layers of shapes filled with colours and gradients (`COLR`), or photographed,
//! as pictures of a few sizes (`CBDT`, `sbix`).

use crate::file::Numbers;
use crate::ink::{Field, MOST};
use crate::letters::first;
use crate::outline::Outline;
use crate::Face;

/// A colour with what shines through already taken off (premultiplied): red, green, blue, and how much it covers.
type Colour = [f32; 4];
/// Points of the typeface to pixels, down being down: `x' = a x + c y + e`, `y' = b x + d y + f`.
type Way = [f32; 6];

/// A glyph in colours, and where its first pixel lies from where the glyph was drawn; down is down.
#[derive(Clone, Default, PartialEq, Debug)]
pub struct Painted {
    pub wide: usize,
    pub high: usize,
    pub left: i32,
    pub top: i32,
    /// Four bytes a pixel, premultiplied.
    pub pixels: Vec<[u8; 4]>,
}
/// Reads a PNG: how wide and how high it is, and its pixels, not premultiplied.
pub type ReadPng = fn(&[u8]) -> Option<(usize, usize, Vec<[u8; 4]>)>;

impl Face {
    /// Whether a glyph has colours of its own.
    pub fn is_coloured(&self, glyph: u16) -> bool {
        self.has_colours() && (self.layers(glyph).is_some() || self.photo(glyph, 64.).is_some())
    }
    fn has_colours(&self) -> bool {
        [b"COLR", b"CBDT", b"sbix"]
            .iter()
            .any(|name| self.table(name).is_some())
    }
    /// The glyph in its colours at a size in pixels; none if it has no colours.
    pub fn paint(&self, glyph: u16, size: f32, read: ReadPng) -> Option<Painted> {
        if !self.has_colours() || !(1. ..=MOST as f32).contains(&size) {
            return None;
        }
        match self.layers(glyph) {
            Some(layers) => self.draw(layers, size),
            None => self.develop(&self.photo(glyph, size)?, size, read),
        }
    }
}

/// How a glyph is drawn.
enum Layers<'a> {
    /// Shapes on each other, each of one colour: the rows of which glyph and which colour.
    Plain(&'a [u8]),
    /// A tree of them, and the box it stays in if one is told.
    Tree(&'a [u8], Option<[f32; 4]>),
}
impl Face {
    fn layers(&self, glyph: u16) -> Option<Layers<'_>> {
        let table = self.table(b"COLR")?;
        if table.u16(0)? >= 1 {
            let tree = || {
                let glyphs = table.to32(14)?;
                let many = glyphs.u32(0)? as usize;
                let its = |i: usize| glyphs.u16(4 + 6 * i);
                let i = first(many, |i| its(i).is_some_and(|its| its >= glyph))?;
                (its(i)? == glyph).then(|| glyphs.to32(6 + 6 * i))?
            };
            if let Some(tree) = tree() {
                return Some(Layers::Tree(tree, clip(table, glyph)));
            }
        }
        let (many, glyphs) = (usize::from(table.u16(2)?), table.to32(4)?);
        let its = |i: usize| glyphs.u16(6 * i);
        let i = first(many, |i| its(i).is_some_and(|its| its >= glyph))?;
        if its(i)? != glyph {
            return None;
        }
        let (from, many) = (glyphs.u16(6 * i + 2)?, glyphs.u16(6 * i + 4)?);
        let layers = table.to32(8)?;
        Some(Layers::Plain(
            layers.part(4 * usize::from(from), 4 * usize::from(many))?,
        ))
    }
    /// One of the typeface's colours. (The colour of the text is white: it is put on later.)
    fn colour(&self, which: u16, covers: f32) -> Colour {
        let colour = || {
            let table = self.table(b"CPAL")?;
            let first = table.u16(12)?;
            table
                .to32(8)?
                .part(4 * (usize::from(first) + usize::from(which)), 4)
        };
        let [b, g, r, a] = match colour() {
            Some([b, g, r, a]) if which != 0xffff => [*b, *g, *r, *a],
            _ => [255; 4],
        };
        let a = f32::from(a) / 255. * covers.clamp(0., 1.);
        let of = |v: u8| f32::from(v) / 255. * a;
        [of(r), of(g), of(b), a]
    }
    fn draw(&self, layers: Layers, size: f32) -> Option<Painted> {
        // It may go beyond its size a little to every side.
        let side = ((3. * size).ceil() as usize).min(MOST);
        let scale = size / self.units();
        let (x, y) = (size, 2. * size);
        let way = [scale, 0., 0., -scale, x, y];
        let mut brush = Brush {
            face: self,
            table: self.table(b"COLR")?,
            side,
            work: 4_000,
        };
        let mut canvas = brush.canvas();
        match layers {
            Layers::Plain(rows) => {
                for row in rows.chunks_exact(4) {
                    let colour = self.colour(row.u16(2)?, 1.);
                    let shape = self
                        .outline(row.u16(0)?)
                        .and_then(|shape| brush.shape(&shape, way));
                    if let Some(shape) = shape {
                        put(&mut canvas, &shape, |_| colour);
                    }
                }
            }
            Layers::Tree(tree, clip) => {
                brush.paint(tree, way, &mut canvas, 0)?;
                if let Some([l, b, r, t]) = clip {
                    let inside = [l * scale + x, y - t * scale, r * scale + x, y - b * scale];
                    cut(&mut canvas, side, inside);
                }
            }
        }
        crop(&canvas, side, [x, y])
    }
}
/// The box that a glyph stays in.
fn clip(table: &[u8], glyph: u16) -> Option<[f32; 4]> {
    let clips = table.to32(22)?;
    let many = clips.u32(1)? as usize;
    let i = first(many, |i| {
        clips.u16(7 + 7 * i).is_some_and(|end| end >= glyph)
    })?;
    if clips.u16(5 + 7 * i)? > glyph {
        return None;
    }
    let its = clips.to24(9 + 7 * i)?;
    let v = |i: usize| its.i16(1 + 2 * i).map(f32::from);
    Some([v(0)?, v(1)?, v(2)?, v(3)?])
}
/// Leaves what is outside of a box empty.
fn cut(canvas: &mut [Colour], side: usize, [l, t, r, b]: [f32; 4]) {
    for (i, pixel) in canvas.iter_mut().enumerate() {
        let (x, y) = ((i % side) as f32, (i / side) as f32);
        if x + 1. <= l.floor() || x >= r.ceil() || y + 1. <= t.floor() || y >= b.ceil() {
            *pixel = [0.; 4];
        }
    }
}
/// What is painted of a canvas, as bytes.
fn crop(canvas: &[Colour], side: usize, [x, y]: [f32; 2]) -> Option<Painted> {
    let mut ends: Option<[usize; 4]> = None;
    for (i, pixel) in canvas.iter().enumerate() {
        if pixel[3] * 255. >= 0.5 {
            let (x, y) = (i % side, i / side);
            let [l, t, r, b] = ends.unwrap_or([x, y, x, y]);
            ends = Some([l.min(x), t.min(y), r.max(x), b.max(y)]);
        }
    }
    let [l, t, r, b] = ends?;
    let row = |y: usize| canvas[y * side + l..=y * side + r].iter().map(bytes);
    Some(Painted {
        wide: r + 1 - l,
        high: b + 1 - t,
        left: l as i32 - x.round() as i32,
        top: t as i32 - y.round() as i32,
        pixels: (t..=b).flat_map(row).collect(),
    })
}
fn bytes(colour: &Colour) -> [u8; 4] {
    colour.map(|v| (v.clamp(0., 1.) * 255. + 0.5) as u8)
}
/// Paints a shape: each pixel as much as the shape covers of it.
fn put(canvas: &mut [Colour], shape: &[u8], colour: impl Fn(usize) -> Colour) {
    for (i, (pixel, covered)) in canvas.iter_mut().zip(shape).enumerate() {
        if *covered > 0 {
            let its = colour(i).map(|v| v * f32::from(*covered) / 255.);
            *pixel = over(its, *pixel);
        }
    }
}
fn over(top: Colour, below: Colour) -> Colour {
    let left = 1. - top[3];
    [0, 1, 2, 3].map(|i| top[i] + below[i] * left)
}

/// One way after another: first `inner`, then `outer`.
fn both(outer: Way, inner: Way) -> Way {
    let [a, b, c, d, ..] = outer;
    let [x, y] = through(outer, inner[4], inner[5]);
    [
        a * inner[0] + c * inner[1],
        b * inner[0] + d * inner[1],
        a * inner[2] + c * inner[3],
        b * inner[2] + d * inner[3],
        x,
        y,
    ]
}
fn through([a, b, c, d, e, f]: Way, x: f32, y: f32) -> [f32; 2] {
    [a * x + c * y + e, b * x + d * y + f]
}
/// The way back; none if it is flat.
fn back([a, b, c, d, e, f]: Way) -> Option<Way> {
    let area = a * d - b * c;
    let [a, b, c, d] = [d / area, -b / area, -c / area, a / area];
    let way = [a, b, c, d, -(a * e + c * f), -(b * e + d * f)];
    way.iter().all(|v| v.is_finite()).then_some(way)
}

struct Brush<'a> {
    face: &'a Face,
    table: &'a [u8],
    side: usize,
    /// How much more may be painted. (And of those that need a canvas of their own, only so many on each other.)
    work: u32,
}
impl Brush<'_> {
    fn canvas(&mut self) -> Vec<Colour> {
        self.work = self.work.saturating_sub(5);
        vec![[0.; 4]; self.side * self.side]
    }
    fn shape(&self, shape: &Outline, way: Way) -> Option<Vec<u8>> {
        // (`Field` turns the picture over; `way` has done that already.)
        let mut shape = shape.clone();
        shape.change(|x, y| {
            let [x, y] = through(way, x, y);
            (x, -y)
        });
        let is_near = |v: f32| v.abs() < 1e6;
        if !shape.points.iter().all(|p| is_near(p.x) && is_near(p.y)) {
            return None;
        }
        let mut field = Field::new(self.side, self.side, [0.; 2]);
        shape.draw(&mut field);
        Some(field.covered())
    }
    fn paint(&mut self, paint: &[u8], way: Way, canvas: &mut [Colour], deep: u32) -> Option<()> {
        self.work = self.work.checked_sub(1)?;
        if deep > 32 {
            return None;
        }
        let kind = paint.u8(0)?;
        let v = |at: usize| paint.i16(at).map(f32::from);
        let part = |at: usize| paint.f2dot14(at);
        // What is painted through another way; around a point if one is told.
        let mut changed = |brush: &mut Self, its: Way, around: Option<[f32; 2]>| {
            let its = match around {
                Some([x, y]) => both(both([1., 0., 0., 1., x, y], its), [1., 0., 0., 1., -x, -y]),
                None => its,
            };
            brush.paint(paint.to24(1)?, both(way, its), canvas, deep + 1)
        };
        let point = |at: usize| Some([v(at)?, v(at + 2)?]);
        match kind {
            1 => {
                let layers = self.table.to32(18)?;
                let (many, from) = (paint.u8(1)?, paint.u32(2)?);
                for i in 0..u32::from(many) {
                    let at = 4 + 4 * from.checked_add(i)? as usize;
                    if let Some(layer) = layers.to32(at) {
                        self.paint(layer, way, canvas, deep + 1);
                    }
                }
            }
            2 | 3 => {
                let colour = self.face.colour(paint.u16(1)?, part(3)?);
                canvas
                    .iter_mut()
                    .for_each(|pixel| *pixel = over(colour, *pixel));
            }
            4..=9 => {
                let fill = Fill::read(self.face, paint, way)?;
                for (i, pixel) in canvas.iter_mut().enumerate() {
                    *pixel = over(fill.at(i % self.side, i / self.side), *pixel);
                }
            }
            10 => {
                let shape = self.face.outline(paint.u16(4)?)?;
                let shape = self.shape(&shape, way)?;
                let its = paint.to24(1)?;
                match its.u8(0)? {
                    2 | 3 => {
                        let colour = self.face.colour(its.u16(1)?, its.f2dot14(3)?);
                        put(canvas, &shape, |_| colour);
                    }
                    4..=9 => {
                        let fill = Fill::read(self.face, its, way)?;
                        let side = self.side;
                        put(canvas, &shape, |i| fill.at(i % side, i / side));
                    }
                    _ => {
                        let mut inside = self.canvas();
                        self.paint(its, way, &mut inside, deep + 4)?;
                        put(canvas, &shape, |i| inside[i]);
                    }
                }
            }
            11 => {
                let Layers::Tree(tree, _) = self.face.layers(paint.u16(1)?)? else {
                    return None;
                };
                self.paint(tree, way, canvas, deep + 1)?;
            }
            12 | 13 => {
                let its = paint.to24(4)?;
                let v = |i: usize| its.fixed(4 * i);
                changed(self, [v(0)?, v(1)?, v(2)?, v(3)?, v(4)?, v(5)?], None)?;
            }
            14 | 15 => changed(self, [1., 0., 0., 1., v(4)?, v(6)?], None)?,
            16 | 17 => changed(self, [part(4)?, 0., 0., part(6)?, 0., 0.], None)?,
            18 | 19 => changed(self, [part(4)?, 0., 0., part(6)?, 0., 0.], Some(point(8)?))?,
            20 | 21 => changed(self, [part(4)?, 0., 0., part(4)?, 0., 0.], None)?,
            22 | 23 => changed(self, [part(4)?, 0., 0., part(4)?, 0., 0.], Some(point(6)?))?,
            24..=27 => {
                let (sin, cos) = (part(4)? * std::f32::consts::PI).sin_cos();
                let around = if kind >= 26 { Some(point(6)?) } else { None };
                changed(self, [cos, sin, -sin, cos, 0., 0.], around)?;
            }
            28..=31 => {
                let tan = |at: usize| Some((part(at)? * std::f32::consts::PI).tan());
                let around = if kind >= 30 { Some(point(8)?) } else { None };
                changed(self, [1., tan(6)?, -tan(4)?, 1., 0., 0.], around)?;
            }
            32 => {
                let (mut top, mut below) = (self.canvas(), self.canvas());
                self.paint(paint.to24(5)?, way, &mut below, deep + 4);
                self.paint(paint.to24(1)?, way, &mut top, deep + 4);
                let mode = paint.u8(4)?;
                for (pixel, (top, below)) in canvas.iter_mut().zip(top.iter().zip(&below)) {
                    *pixel = over(mix(mode, *top, *below), *pixel);
                }
            }
            _ => return None,
        }
        Some(())
    }
}

/// Colours that go over into each other.
struct Fill {
    /// Pixels to where the gradient was drawn.
    back: Way,
    shape: Shape,
    /// 0: the last colour goes on; 1: from the beginning again; 2: and back.
    goes_on: u8,
    stops: Vec<(f32, Colour)>,
}
enum Shape {
    /// Along a line: a point, and how much of the way each step to the side and up is.
    Line([f32; 2], [f32; 2]),
    /// Between two circles.
    Circles([f32; 3], [f32; 3]),
    /// Around a point: from an angle, over an angle.
    Around([f32; 2], f32, f32),
}
impl Fill {
    fn read(face: &Face, paint: &[u8], way: Way) -> Option<Self> {
        let kind = paint.u8(0)?;
        let v = |i: usize| paint.i16(4 + 2 * i).map(f32::from);
        let line = paint.to24(1)?;
        // (Those that can vary have where their variations are after each stop.)
        let long = if kind % 2 == 0 { 6 } else { 10 };
        let stop = |i: usize| {
            let row = line.part(3 + long * i, long)?;
            Some((row.f2dot14(0)?, face.colour(row.u16(2)?, row.f2dot14(4)?)))
        };
        let mut stops = (0..usize::from(line.u16(1)?))
            .map(stop)
            .collect::<Option<Vec<_>>>()?;
        stops.sort_by(|a, b| a.0.total_cmp(&b.0));
        let shape = match kind {
            4 | 5 => {
                let [x0, y0, x1, y1, x2, y2] = [v(0)?, v(1)?, v(2)?, v(3)?, v(4)?, v(5)?];
                // Its lines of one colour go along the third point: only what is across them counts.
                let (nx, ny) = (y2 - y0, x0 - x2);
                let along = (x1 - x0) * nx + (y1 - y0) * ny;
                let by = if along == 0. {
                    return None;
                } else {
                    [nx / along, ny / along]
                };
                Shape::Line([x0, y0], by)
            }
            6 | 7 => {
                let r = |i: usize| paint.u16(4 + 2 * i).map(f32::from);
                Shape::Circles([v(0)?, v(1)?, r(2)?], [v(3)?, v(4)?, r(5)?])
            }
            _ => {
                let angle = |i: usize| Some((paint.f2dot14(4 + 2 * i)? + 1.) / 2.);
                let (from, to) = (angle(2)?, angle(3)?);
                Shape::Around([v(0)?, v(1)?], from, to - from)
            }
        };
        Some(Self {
            back: back(way)?,
            shape,
            goes_on: line.u8(0)?,
            stops,
        })
    }
    fn at(&self, x: usize, y: usize) -> Colour {
        let [x, y] = through(self.back, x as f32 + 0.5, y as f32 + 0.5);
        let t = match self.shape {
            Shape::Line([x0, y0], [dx, dy]) => Some((x - x0) * dx + (y - y0) * dy),
            Shape::Circles(a, b) => self.between(x, y, a, b),
            Shape::Around([cx, cy], from, over) => {
                let turn = (y - cy).atan2(x - cx) / std::f32::consts::TAU;
                let turn = turn.rem_euclid(1.);
                Some(if over == 0. {
                    f32::from(turn >= from)
                } else {
                    (turn - from) / over
                })
            }
        };
        t.map_or([0.; 4], |t| self.colour(t))
    }
    /// Which circle between two goes through a point: the last one that does, and is one.
    fn between(
        &self,
        x: f32,
        y: f32,
        [x0, y0, r0]: [f32; 3],
        [x1, y1, r1]: [f32; 3],
    ) -> Option<f32> {
        let (dx, dy, dr) = (x1 - x0, y1 - y0, r1 - r0);
        let (px, py) = (x - x0, y - y0);
        let a = dx * dx + dy * dy - dr * dr;
        let b = px * dx + py * dy + r0 * dr;
        let c = px * px + py * py - r0 * r0;
        let is_one = |t: &f32| t.is_finite() && r0 + t * dr >= 0.;
        if a.abs() < 1e-6 {
            return Some(c / (2. * b)).filter(is_one);
        }
        let under = b * b - a * c;
        if under < 0. {
            return None;
        }
        let root = under.sqrt();
        let ends = [(b + root) / a, (b - root) / a];
        let ends = if ends[0] > ends[1] {
            ends
        } else {
            [ends[1], ends[0]]
        };
        ends.into_iter().find(is_one)
    }
    fn colour(&self, t: f32) -> Colour {
        let (Some(first), Some(last)) = (self.stops.first(), self.stops.last()) else {
            return [0.; 4];
        };
        let long = last.0 - first.0;
        let t = match self.goes_on {
            1 if long > 0. => first.0 + (t - first.0).rem_euclid(long),
            2 if long > 0. => {
                let t = (t - first.0).rem_euclid(2. * long);
                first.0 + if t > long { 2. * long - t } else { t }
            }
            _ => t,
        };
        let after = self.stops.partition_point(|stop| stop.0 <= t);
        match (
            after.checked_sub(1).map(|i| self.stops[i]),
            self.stops.get(after),
        ) {
            (Some(a), Some(b)) => {
                let part = (t - a.0) / (b.0 - a.0);
                [0, 1, 2, 3].map(|i| a.1[i] + (b.1[i] - a.1[i]) * part)
            }
            (Some(a), None) => a.1,
            (None, _) => first.1,
        }
    }
}

/// Two layers put together in one of the 28 ways that there are.
fn mix(mode: u8, s: Colour, b: Colour) -> Colour {
    let (sa, ba) = (s[3], b[3]);
    let of = |fs: f32, fb: f32| [0, 1, 2, 3].map(|i| (s[i] * fs + b[i] * fb).min(1.));
    match mode {
        0 => [0.; 4],
        1 => s,
        2 => b,
        3 => over(s, b),
        4 => over(b, s),
        5 => of(ba, 0.),
        6 => of(0., sa),
        7 => of(1. - ba, 0.),
        8 => of(0., 1. - sa),
        9 => of(ba, 1. - sa),
        10 => of(1. - ba, sa),
        11 => of(1. - ba, 1. - sa),
        12 => of(1., 1.),
        _ => {
            // The colours themselves are mixed where both are.
            let plain = |c: Colour| [0, 1, 2].map(|i| if c[3] > 0. { c[i] / c[3] } else { 0. });
            let (cs, cb) = (plain(s), plain(b));
            let mixed = match mode {
                24 => with_light(with_strength(cs, strength(cb)), light(cb)),
                25 => with_light(with_strength(cb, strength(cs)), light(cb)),
                26 => with_light(cs, light(cb)),
                27 => with_light(cb, light(cs)),
                _ => [0, 1, 2].map(|i| one(mode, cs[i], cb[i])),
            };
            let of = |i: usize| s[i] * (1. - ba) + b[i] * (1. - sa) + sa * ba * mixed[i];
            [of(0), of(1), of(2), sa + ba - sa * ba]
        }
    }
}
fn one(mode: u8, s: f32, b: f32) -> f32 {
    let hard = |s: f32, b: f32| {
        if s <= 0.5 {
            2. * s * b
        } else {
            1. - 2. * (1. - s) * (1. - b)
        }
    };
    match mode {
        13 => s + b - s * b,
        14 => hard(b, s),
        15 => s.min(b),
        16 => s.max(b),
        17 if b == 0. => 0.,
        17 if s >= 1. => 1.,
        17 => (b / (1. - s)).min(1.),
        18 if b >= 1. => 1.,
        18 if s <= 0. => 0.,
        18 => 1. - ((1. - b) / s).min(1.),
        19 => hard(s, b),
        20 if s <= 0.5 => b - (1. - 2. * s) * b * (1. - b),
        20 => {
            let d = if b <= 0.25 {
                ((16. * b - 12.) * b + 4.) * b
            } else {
                b.sqrt()
            };
            b + (2. * s - 1.) * (d - b)
        }
        21 => (s - b).abs(),
        22 => s + b - 2. * s * b,
        _ => s * b,
    }
}
fn light([r, g, b]: [f32; 3]) -> f32 {
    0.3 * r + 0.59 * g + 0.11 * b
}
fn strength(c: [f32; 3]) -> f32 {
    c.iter().copied().fold(f32::MIN, f32::max) - c.iter().copied().fold(f32::MAX, f32::min)
}
fn with_light(c: [f32; 3], new: f32) -> [f32; 3] {
    let by = new - light(c);
    let c = c.map(|v| v + by);
    let (least, most) = (
        c.iter().copied().fold(f32::MAX, f32::min),
        c.iter().copied().fold(f32::MIN, f32::max),
    );
    let l = light(c);
    c.map(|v| {
        let v = if least < 0. {
            l + (v - l) * l / (l - least)
        } else {
            v
        };
        if most > 1. {
            l + (v - l) * (1. - l) / (most - l)
        } else {
            v
        }
    })
}
fn with_strength(c: [f32; 3], new: f32) -> [f32; 3] {
    let (least, its) = (c.iter().copied().fold(f32::MAX, f32::min), strength(c));
    if its <= 0. {
        return [0.; 3];
    }
    c.map(|v| (v - least) * new / its)
}

/// A glyph's picture, and where it lies: from the line to its lower left end, in pixels of the size it was made for.
struct Photo<'a> {
    png: &'a [u8],
    made_for: f32,
    left: f32,
    /// Up is up. Of the lower end, or of the upper one.
    height: Height,
}
enum Height {
    Bottom(f32),
    Top(f32),
}
impl Face {
    fn photo(&self, glyph: u16, size: f32) -> Option<Photo<'_>> {
        self.googles(glyph, size)
            .or_else(|| self.apples(glyph, size, 0))
    }
    /// (`CBLC` says where in `CBDT` each picture is.)
    fn googles(&self, glyph: u16, size: f32) -> Option<Photo<'_>> {
        let (places, data) = (self.table(b"CBLC")?, self.table(b"CBDT")?);
        let many = places.u32(4)? as usize;
        let sizes = (0..many).map_while(|i| places.part(8 + 48 * i, 48));
        let sizes = sizes.filter(|row| {
            let ends = row.u16(40).zip(row.u16(42));
            ends.is_some_and(|(first, last)| (first..=last).contains(&glyph))
                && row.u8(46) == Some(32)
        });
        let of = |row: &&[u8]| f32::from(row.u8(45).unwrap_or(0));
        let row = nearest(sizes, of, size)?;
        let lists = places.from(row.u32(0)? as usize)?;
        let parts = 0..row.u32(8)? as usize;
        let list = parts.map_while(|i| lists.part(8 * i, 8)).find(|part| {
            let ends = part.u16(0).zip(part.u16(2));
            ends.is_some_and(|(first, last)| (first..=last).contains(&glyph))
        })?;
        let table = lists.from(list.u32(4)? as usize)?;
        let i = usize::from(glyph - list.u16(0)?);
        let (kind, format, base) = (table.u16(0)?, table.u16(2)?, table.u32(4)? as usize);
        let pair = |a: Option<usize>, b: Option<usize>| Some((a?, b?));
        let (from, to) = match kind {
            1 => {
                let place = |i: usize| table.u32(8 + 4 * i).map(|at| at as usize);
                pair(place(i), place(i + 1))?
            }
            3 => {
                let place = |i: usize| table.u16(8 + 2 * i).map(usize::from);
                pair(place(i), place(i + 1))?
            }
            2 => {
                let long = table.u32(8)? as usize;
                (i * long, (i + 1) * long)
            }
            4 => {
                let many = table.u32(8)? as usize;
                let row = |i: usize| 12 + 4 * i;
                let i = first(many, |i| table.u16(row(i)).is_some_and(|its| its >= glyph))?;
                if table.u16(row(i))? != glyph {
                    return None;
                }
                (
                    table.u16(row(i) + 2)?.into(),
                    table.u16(row(i + 1) + 2)?.into(),
                )
            }
            5 => {
                let long = table.u32(8)? as usize;
                let many = table.u32(20)? as usize;
                let its = |i: usize| table.u16(24 + 2 * i);
                let i = first(many, |i| its(i).is_some_and(|its| its >= glyph))?;
                if its(i)? != glyph {
                    return None;
                }
                (i * long, (i + 1) * long)
            }
            _ => return None,
        };
        let its = data.part(base.checked_add(from)?, to.checked_sub(from)?)?;
        // How large and where it is, in the picture's own words or in those of its size.
        let (measures, png) = match format {
            17 => (its, its.from(5)?),
            18 => (its, its.from(8)?),
            19 => (table.from(12)?, its),
            _ => return None,
        };
        let long = png.u32(0)? as usize;
        Some(Photo {
            png: png.part(4, long)?,
            made_for: of(&row),
            left: measures.i8(2)?.into(),
            height: Height::Top(measures.i8(3)?.into()),
        })
    }
    fn apples(&self, glyph: u16, size: f32, deep: u32) -> Option<Photo<'_>> {
        let table = self.table(b"sbix")?;
        let many = table.u32(4)? as usize;
        let its = |strike: &[u8]| -> Option<(usize, usize)> {
            let at = 4 + 4 * usize::from(glyph);
            let (from, to) = (strike.u32(at)? as usize, strike.u32(at + 4)? as usize);
            (glyph < self.many() && to > from + 8).then_some((from, to))
        };
        let strikes = (0..many).map_while(|i| table.to32(8 + 4 * i));
        let strikes = strikes.filter(|strike| its(strike).is_some());
        let of = |strike: &&[u8]| f32::from(strike.u16(0).unwrap_or(0));
        let strike = nearest(strikes, of, size)?;
        let (from, to) = its(strike)?;
        let data = strike.get(from..to)?;
        match data.part(4, 4)? {
            b"dupe" if deep < 4 => self.apples(data.u16(8)?, size, deep + 1),
            b"png " => Some(Photo {
                png: data.from(8)?,
                made_for: of(&strike),
                left: data.i16(0)?.into(),
                height: Height::Bottom(data.i16(2)?.into()),
            }),
            _ => None,
        }
    }
    /// The picture at the size that is wanted.
    fn develop(&self, photo: &Photo, size: f32, read: ReadPng) -> Option<Painted> {
        let (wide, high, pixels) = read(photo.png)?;
        if wide == 0 || high == 0 || pixels.len() < wide * high || photo.made_for <= 0. {
            return None;
        }
        let scale = size / photo.made_for;
        let (w, h) = (wide as f32 * scale, high as f32 * scale);
        let left = photo.left * scale;
        let top = match photo.height {
            Height::Top(top) => -top * scale,
            Height::Bottom(bottom) => -bottom * scale - h,
        };
        let (x0, y0) = (left.floor(), top.floor());
        let new = [(left + w).ceil() - x0, (top + h).ceil() - y0].map(|v| v as usize);
        if new.iter().any(|v| !(1..=MOST).contains(v)) {
            return None;
        }
        // Each new pixel is all that lies under it: first along the rows, then down.
        let clear = |[r, g, b, a]: [u8; 4]| {
            let a = f32::from(a) / 255.;
            [
                f32::from(r) / 255. * a,
                f32::from(g) / 255. * a,
                f32::from(b) / 255. * a,
                a,
            ]
        };
        let old: Vec<Colour> = pixels[..wide * high]
            .iter()
            .map(|pixel| clear(*pixel))
            .collect();
        let across = shrink(&old, [wide, high], new[0], left - x0, scale);
        let down = shrink(&across, [high, new[0]], new[1], top - y0, scale);
        Some(Painted {
            wide: new[0],
            high: new[1],
            left: x0 as i32,
            top: y0 as i32,
            pixels: down.iter().map(bytes).collect(),
        })
    }
}
/// The picture made for the size that is wanted: the smallest that is not too small, or the largest.
fn nearest<T>(all: impl Iterator<Item = T>, of: impl Fn(&T) -> f32, size: f32) -> Option<T> {
    let far = |its: &T| {
        let its = of(its);
        if its >= size {
            its - size
        } else {
            1e6 - its
        }
    };
    all.min_by(|a, b| far(a).total_cmp(&far(b)))
}
/// Rows of `wide` pixels made `new` long, and turned: what was a row is a column. `from`: where the first old pixel
/// begins.
fn shrink(
    old: &[Colour],
    [wide, high]: [usize; 2],
    new: usize,
    from: f32,
    scale: f32,
) -> Vec<Colour> {
    let mut out = vec![[0.; 4]; new * high];
    // A pixel that becomes larger goes over into the next one; one that becomes smaller is added up.
    for x in 0..new {
        let middle = (x as f32 + 0.5 - from) / scale;
        let far = (0.5 / scale).max(0.5) + if scale > 1. { 0.5 } else { 0. };
        let first = (middle - far).floor().max(0.) as usize;
        let last = ((middle + far).ceil() as usize).min(wide);
        let weight = |i: usize| {
            let at = i as f32 + 0.5 - middle;
            if scale > 1. {
                (1. - at.abs()).max(0.)
            } else {
                // How much of the old pixel is under the new one.
                let half = 0.5 / scale;
                ((at + 0.5).min(half) - (at - 0.5).max(-half)).max(0.) * scale
            }
        };
        let weights: Vec<f32> = (first..last.max(first)).map(weight).collect();
        for y in 0..high {
            let row = &old[y * wide..(y + 1) * wide];
            let its = row[first.min(wide)..last.max(first).min(wide)]
                .iter()
                .zip(&weights);
            let sum = its.fold([0.; 4], |sum, (pixel, weight)| {
                [0, 1, 2, 3].map(|i| sum[i] + pixel[i] * weight)
            });
            out[x * high + y] = sum;
        }
    }
    out
}
