//! The outline of a glyph: closed lines of points, up is up.

/// What a point is to the line.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    On,
    /// The line only bends towards it: one of these between two on the line, and where two follow each other the
    /// middle between them is on the line.
    Bend,
    /// The same, always two between two on the line.
    Pair,
}
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Point {
    pub x: f32,
    pub y: f32,
    pub kind: Kind,
}
impl Point {
    pub fn new(x: f32, y: f32, kind: Kind) -> Self {
        Self { x, y, kind }
    }
}

#[derive(Clone, Default, PartialEq, Debug)]
pub struct Outline {
    pub points: Vec<Point>,
    /// Behind the last point of each closed line.
    pub ends: Vec<usize>,
}
impl Outline {
    /// More is no letter.
    pub const MOST: usize = 1 << 16;

    pub fn is_empty(&self) -> bool {
        self.points.is_empty()
    }
    /// The closed lines, each with the place of its first point.
    pub fn lines(&self) -> impl Iterator<Item = (usize, &[Point])> {
        let mut from = 0;
        self.ends.iter().filter_map(move |end| {
            let start = std::mem::replace(&mut from, *end);
            Some((start, self.points.get(start..*end)?))
        })
    }
    /// Closes a line that was begun behind the last closed one.
    pub fn close(&mut self) {
        let from = self.ends.last().copied().unwrap_or(0);
        // One that comes back to where it began does not need its last point.
        if self.points.len() > from + 1 {
            let (first, last) = (self.points[from], self.points[self.points.len() - 1]);
            if last == first && last.kind == Kind::On {
                self.points.pop();
            }
        }
        if self.points.len() > from {
            self.ends.push(self.points.len());
        }
    }
    pub fn change(&mut self, by: impl Fn(f32, f32) -> (f32, f32)) {
        for point in &mut self.points {
            (point.x, point.y) = by(point.x, point.y);
        }
    }
    /// Told as someone would draw it.
    pub fn draw(&self, pen: &mut impl Pen) {
        for (_, line) in self.lines() {
            draw_line(line, pen);
        }
    }
}

pub trait Pen {
    fn start(&mut self, x: f32, y: f32);
    fn line(&mut self, x: f32, y: f32);
    fn bend(&mut self, by: [f32; 2], x: f32, y: f32);
    fn curve(&mut self, by: [f32; 2], and: [f32; 2], x: f32, y: f32);
    fn close(&mut self);
}

fn draw_line(line: &[Point], pen: &mut impl Pen) {
    let (Some(first), Some(last)) = (line.first(), line.last()) else {
        return;
    };
    let middle = |a: &Point, b: &Point| Point::new((a.x + b.x) / 2., (a.y + b.y) / 2., Kind::On);
    // A line may begin where it only bends.
    let (start, rest) = match (first.kind, last.kind) {
        (Kind::On, _) => (*first, &line[1..]),
        (_, Kind::On) => (*last, &line[..line.len() - 1]),
        _ => (middle(first, last), line),
    };
    pen.start(start.x, start.y);
    let mut held: [Option<Point>; 2] = [None; 2];
    for point in rest.iter().chain([&start]) {
        match (point.kind, held) {
            (Kind::On, [None, _]) => pen.line(point.x, point.y),
            (Kind::On, [Some(by), None]) => pen.bend([by.x, by.y], point.x, point.y),
            (Kind::On, [Some(by), Some(and)]) => {
                pen.curve([by.x, by.y], [and.x, and.y], point.x, point.y);
            }
            (_, [None, _]) => {
                held = [Some(*point), None];
                continue;
            }
            (Kind::Pair, [Some(by), None]) => {
                held = [Some(by), Some(*point)];
                continue;
            }
            (_, [Some(by), _]) => {
                let on = middle(&by, point);
                pen.bend([by.x, by.y], on.x, on.y);
                held = [Some(*point), None];
                continue;
            }
        }
        held = [None; 2];
    }
    pen.close();
}

/// The least rectangle around all points: left, bottom, right, top.
pub fn around(points: impl IntoIterator<Item = (f32, f32)>) -> Option<[f32; 4]> {
    points.into_iter().fold(None, |all, (x, y)| {
        let [l, b, r, t] = all.unwrap_or([x, y, x, y]);
        Some([l.min(x), b.min(y), r.max(x), t.max(y)])
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Default)]
    struct Told(String);
    impl Pen for Told {
        fn start(&mut self, x: f32, y: f32) {
            self.0 += &format!("M{x},{y}");
        }
        fn line(&mut self, x: f32, y: f32) {
            self.0 += &format!("L{x},{y}");
        }
        fn bend(&mut self, [a, b]: [f32; 2], x: f32, y: f32) {
            self.0 += &format!("Q{a},{b},{x},{y}");
        }
        fn curve(&mut self, [a, b]: [f32; 2], [c, d]: [f32; 2], x: f32, y: f32) {
            self.0 += &format!("C{a},{b},{c},{d},{x},{y}");
        }
        fn close(&mut self) {
            self.0 += "Z";
        }
    }
    fn told(points: &[(f32, f32, Kind)]) -> String {
        let mut outline = Outline::default();
        let points = points.iter().map(|(x, y, kind)| Point::new(*x, *y, *kind));
        outline.points.extend(points);
        outline.close();
        let mut told = Told::default();
        outline.draw(&mut told);
        told.0
    }

    #[test]
    fn a_line_is_told_from_wherever_it_begins() {
        use Kind::{Bend, On, Pair};
        let square = [(0., 0., On), (8., 0., On), (8., 8., On)];
        assert_eq!(told(&square), "M0,0L8,0L8,8L0,0Z");
        // Round, of points beside the line alone.
        let round = [
            (0., 0., Bend),
            (8., 0., Bend),
            (8., 8., Bend),
            (0., 8., Bend),
        ];
        assert_eq!(told(&round), "M0,4Q0,0,4,0Q8,0,8,4Q8,8,4,8Q0,8,0,4Z");
        let late = [(4., 6., Bend), (8., 0., On), (0., 0., On)];
        assert_eq!(told(&late), "M0,0Q4,6,8,0L0,0Z");
        let pairs = [(0., 0., On), (0., 4., Pair), (8., 4., Pair), (8., 0., On)];
        assert_eq!(told(&pairs), "M0,0C0,4,8,4,8,0L0,0Z");
        assert_eq!(told(&[]), "");
    }
}
