//! An outline filled in: how much of each pixel is inside.
//!
//! Every line adds to each row of pixels it goes through what it covers to its right; summed up from the left that
//! is the area inside, exactly. Where parts of a glyph lie on each other there is more than all of a pixel, and all
//! is enough.

use crate::outline::{around, Outline, Pen};

/// How far a curve may lie beside the lines it is made of, in pixels.
const NEAR: f32 = 0.02;
/// The largest glyph, in pixels a side.
pub const MOST: usize = 1024;

/// How much of each pixel is covered, and where the first one lies from where the glyph was drawn: down is down.
#[derive(Clone, Default, PartialEq, Debug)]
pub struct Ink {
    pub wide: usize,
    pub high: usize,
    pub left: i32,
    pub top: i32,
    pub cover: Vec<u8>,
}

/// Fills an outline whose units are pixels, and up is up. None for what has nothing inside, or is too large.
pub fn fill(outline: &Outline) -> Option<Ink> {
    let is_near = |v: f32| v.abs() < 1e6;
    if !outline.points.iter().all(|p| is_near(p.x) && is_near(p.y)) {
        return None;
    }
    let [left, bottom, right, top] = around(outline.points.iter().map(|p| (p.x, p.y)))?;
    let (left, top) = (left.floor() as i32, (-top).floor() as i32);
    let wide = usize::try_from(right.ceil() as i32 - left).ok()?;
    let high = usize::try_from((-bottom).ceil() as i32 - top).ok()?;
    if !(1..=MOST).contains(&wide) || !(1..=MOST).contains(&high) {
        return None;
    }
    let mut field = Field::new(wide, high, [-left as f32, -top as f32]);
    outline.draw(&mut field);
    Some(Ink {
        wide,
        high,
        left,
        top,
        cover: field.covered(),
    })
}

/// Pixels to which lines add.
pub struct Field {
    wide: usize,
    high: usize,
    /// What each pixel has more than the one to its left; a row has two more than it shows.
    more: Vec<f32>,
    by: [f32; 2],
    start: [f32; 2],
    at: [f32; 2],
}
impl Field {
    /// `by`: how far everything is moved, down being down.
    pub fn new(wide: usize, high: usize, by: [f32; 2]) -> Self {
        Self {
            wide,
            high,
            more: vec![0.; (wide + 2) * high],
            by,
            start: [0.; 2],
            at: [0.; 2],
        }
    }
    pub fn covered(&self) -> Vec<u8> {
        let mut cover = Vec::with_capacity(self.wide * self.high);
        for row in self.more.chunks_exact(self.wide + 2) {
            let mut sum = 0.;
            cover.extend(row[..self.wide].iter().map(|more| {
                sum += more;
                (sum.abs().min(1.) * 255. + 0.5) as u8
            }));
        }
        cover
    }
    fn place(&self, x: f32, y: f32) -> [f32; 2] {
        [x + self.by[0], self.by[1] - y]
    }
    fn go(&mut self, to: [f32; 2]) {
        let from = std::mem::replace(&mut self.at, to);
        self.add(from, to);
    }
    fn add(&mut self, from: [f32; 2], to: [f32; 2]) {
        if from[1] == to[1] {
            return;
        }
        // Most are so short that they stay in one pixel: what is to the right of it there, and all of the next ones.
        let (column, row) = (from[0] as usize, from[1] as usize);
        if column == to[0] as usize && row == to[1] as usize && column < self.wide {
            let start = row * (self.wide + 2) + column;
            if let Some([here, next]) = self.more.get_mut(start..start + 2) {
                let high = to[1] - from[1];
                let inside = 1. - ((from[0] + to[0]) / 2. - column as f32);
                *here += high * inside;
                *next += high * (1. - inside);
            }
            return;
        }
        // Always downwards; upwards takes away what downwards gives.
        let (sign, [x0, y0], [x1, y1]) = match from[1] < to[1] {
            true => (1., from, to),
            false => (-1., to, from),
        };
        let slope = (x1 - x0) / (y1 - y0);
        let (top, bottom) = (y0.max(0.), y1.min(self.high as f32));
        let mut y = top;
        let mut x = x0 + (top - y0) * slope;
        while y < bottom {
            let row = y as usize;
            let end = ((row + 1) as f32).min(bottom);
            let next = if end == y1 {
                x1
            } else {
                x0 + (end - y0) * slope
            };
            let start = row * (self.wide + 2);
            across(
                &mut self.more[start..start + self.wide + 2],
                x,
                next,
                sign * (end - y),
            );
            (x, y) = (next, end);
        }
    }
}
/// A line through one row, which goes down by `high` of it.
fn across(row: &mut [f32], from: f32, to: f32, high: f32) {
    let last = row.len() - 2;
    let edge = last as f32;
    let (left, right) = (from.min(to).clamp(0., edge), from.max(to).clamp(0., edge));
    let (first, end) = (left as usize, right as usize);
    if first >= end || left == right {
        // In one pixel: what is to the right of it there, and all of the next ones.
        let inside = 1. - ((left + right) / 2. - first as f32);
        row[first] += high * inside;
        row[first + 1] += high * (1. - inside);
        return;
    }
    // Through several: what is gone down up to each pixel's right end, less what was up to the one before.
    let each = high / (right - left);
    let mut before = 0.;
    let mut whole = 0.;
    for (x, more) in row[first..=(end + 1).min(last + 1)].iter_mut().enumerate() {
        let x = (first + x) as f32;
        let (from, to) = (left.max(x), right.min(x + 1.));
        // The area right of the line in this pixel.
        let part = (to - from).max(0.);
        let inside = whole + part * each * (x + 1. - (from + to) / 2.);
        whole += part * each;
        *more += inside - before;
        before = inside;
    }
}
impl Pen for Field {
    fn start(&mut self, x: f32, y: f32) {
        self.start = self.place(x, y);
        self.at = self.start;
    }
    fn line(&mut self, x: f32, y: f32) {
        self.go(self.place(x, y));
    }
    fn bend(&mut self, [a, b]: [f32; 2], x: f32, y: f32) {
        let ([x0, y0], [x1, y1], [x2, y2]) = (self.at, self.place(a, b), self.place(x, y));
        // How far the curve is from a straight line grows with the square of its length.
        let far = (x0 - 2. * x1 + x2).hypot(y0 - 2. * y1 + y2) / 4.;
        let many = (far / NEAR).sqrt().ceil().clamp(1., 64.) as u32;
        for i in 1..many {
            let t = i as f32 / many as f32;
            let s = 1. - t;
            let of = |a: f32, b: f32, c: f32| s * s * a + 2. * s * t * b + t * t * c;
            self.go([of(x0, x1, x2), of(y0, y1, y2)]);
        }
        self.go([x2, y2]);
    }
    fn curve(&mut self, [a, b]: [f32; 2], [c, d]: [f32; 2], x: f32, y: f32) {
        let ([x0, y0], [x3, y3]) = (self.at, self.place(x, y));
        let ([x1, y1], [x2, y2]) = (self.place(a, b), self.place(c, d));
        let first = (x0 - 2. * x1 + x2).hypot(y0 - 2. * y1 + y2);
        let second = (x1 - 2. * x2 + x3).hypot(y1 - 2. * y2 + y3);
        let far = first.max(second) * 0.75;
        let many = (far / NEAR).sqrt().ceil().clamp(1., 64.) as u32;
        for i in 1..many {
            let t = i as f32 / many as f32;
            let s = 1. - t;
            let of = |a: f32, b: f32, c: f32, d: f32| {
                s * s * s * a + 3. * s * s * t * b + 3. * s * t * t * c + t * t * t * d
            };
            self.go([of(x0, x1, x2, x3), of(y0, y1, y2, y3)]);
        }
        self.go([x3, y3]);
    }
    fn close(&mut self) {
        self.go(self.start);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::outline::{Kind, Point};

    fn filled(lines: &[&[(f32, f32)]]) -> Ink {
        let mut outline = Outline::default();
        for line in lines {
            let points = line.iter().map(|(x, y)| Point::new(*x, *y, Kind::On));
            outline.points.extend(points);
            outline.close();
        }
        fill(&outline).unwrap()
    }

    #[test]
    fn a_pixel_is_as_dark_as_it_is_covered() {
        let ink = filled(&[&[(0.5, 0.), (0.5, 2.), (2., 2.), (2., 0.)]]);
        assert_eq!((ink.wide, ink.high, ink.left, ink.top), (2, 2, 0, -2));
        assert_eq!(ink.cover, [128, 255, 128, 255]);
        // Half of a square, cut from corner to corner.
        let ink = filled(&[&[(0., 0.), (4., 4.), (4., 0.)]]);
        let row = |y: usize| &ink.cover[4 * y..4 * y + 4];
        assert_eq!(row(0), [0, 0, 0, 128]);
        assert_eq!(row(3), [128, 255, 255, 255]);
        // A line that goes through many pixels of a row at once.
        let ink = filled(&[&[(0., 0.), (4., 1.), (4., 0.)]]);
        assert_eq!(ink.cover, [32, 96, 159, 223]);
    }
    #[test]
    fn a_hole_is_empty_and_what_lies_on_each_other_is_full() {
        let square = |from: f32, to: f32| [(from, from), (from, to), (to, to), (to, from)];
        let (outer, mut hole) = (square(0., 4.), square(1., 3.));
        let full = filled(&[&outer, &hole]);
        assert!(full.cover.iter().all(|v| *v == 255));
        hole.reverse();
        let ink = filled(&[&outer, &hole]);
        assert_eq!(ink.cover[4..8], [255, 0, 0, 255]);
    }
    #[test]
    fn a_circle_has_its_area() {
        let r = 20_f32;
        let k = r * 0.552_285;
        let mut outline = Outline::default();
        let mut add = |x: f32, y: f32, kind| outline.points.push(Point::new(x, y, kind));
        add(r, 0., Kind::On);
        for (a, b, c) in [
            ([r, k], [k, r], [0., r]),
            ([-k, r], [-r, k], [-r, 0.]),
            ([-r, -k], [-k, -r], [0., -r]),
            ([k, -r], [r, -k], [r, 0.]),
        ] {
            add(a[0], a[1], Kind::Pair);
            add(b[0], b[1], Kind::Pair);
            add(c[0], c[1], Kind::On);
        }
        outline.close();
        let ink = fill(&outline).unwrap();
        let sum: f32 = ink.cover.iter().map(|v| f32::from(*v) / 255.).sum();
        let area = std::f32::consts::PI * r * r;
        assert!((sum - area).abs() < 2., "{sum} is not {area}");
    }
    #[test]
    fn what_is_nothing_or_too_large_is_not_drawn() {
        assert_eq!(fill(&Outline::default()), None);
        let far = |x: f32| {
            let mut outline = Outline::default();
            for (x, y) in [(0., 0.), (x, 1.), (1., 0.)] {
                outline.points.push(Point::new(x, y, Kind::On));
            }
            outline.close();
            fill(&outline)
        };
        assert!(far(100.).is_some());
        assert_eq!(far(5000.), None);
        assert_eq!(far(f32::NAN), None);
        assert_eq!(far(f32::INFINITY), None);
    }
}
