//! Lucide 24 px stroke icons (ISC License), drawn by the app itself.
//! The table in `icons_data.rs` is generated from `tools/lucide_icons.txt`; this
//! module turns its SVG path data into polylines once and strokes them with egui.
#![allow(dead_code)] // the whole set is generated; a screen uses what it needs
use egui::emath::TSTransform;
use egui::epaint::{Mesh, StampShape};
use egui::{pos2, vec2, Color32, Id, Painter, Pos2, Rect, Shape, Stroke};
use std::{
    collections::HashMap,
    f32::consts::{PI, TAU},
    sync::{Mutex, OnceLock},
};

pub enum Prim {
    Path(&'static str),
    Circle(f32, f32, f32),
    /// x, y, width, height, corner radius
    Rect(f32, f32, f32, f32, f32),
}
pub struct Icon {
    pub prims: &'static [Prim],
    /// Drawn solid when it marks something that is on (a kept bookmark, Play).
    pub fillable: bool,
}
include!("icons_data.rs");

/// The stroke the set was drawn for, in its own 24-unit box.
const STROKE: f32 = 1.85;

#[derive(Clone)]
struct Contour {
    points: Vec<Pos2>,
    closed: bool,
}

/// Numbers and flags out of SVG path data ("M3 10a2 2 0 0 1 .709-1.528").
struct Reader<'a> {
    bytes: &'a [u8],
    at: usize,
}
impl Reader<'_> {
    fn skip(&mut self) {
        while self.at < self.bytes.len()
            && matches!(self.bytes[self.at], b' ' | b',' | b'\n' | b'\t')
        {
            self.at += 1;
        }
    }
    fn command(&mut self) -> Option<u8> {
        self.skip();
        let b = *self.bytes.get(self.at)?;
        b.is_ascii_alphabetic().then(|| {
            self.at += 1;
            b
        })
    }
    fn more(&mut self) -> bool {
        self.skip();
        self.bytes
            .get(self.at)
            .is_some_and(|b| b.is_ascii_digit() || matches!(b, b'-' | b'+' | b'.'))
    }
    fn number(&mut self) -> f32 {
        self.skip();
        let start = self.at;
        let mut dot = false;
        if matches!(self.bytes.get(self.at), Some(b'-' | b'+')) {
            self.at += 1;
        }
        while let Some(&b) = self.bytes.get(self.at) {
            if b.is_ascii_digit() {
                self.at += 1;
            } else if b == b'.' && !dot {
                dot = true;
                self.at += 1;
            } else if matches!(b, b'e' | b'E') {
                self.at += 1;
                if matches!(self.bytes.get(self.at), Some(b'-' | b'+')) {
                    self.at += 1;
                }
            } else {
                break;
            }
        }
        std::str::from_utf8(&self.bytes[start..self.at])
            .ok()
            .and_then(|s| s.parse().ok())
            .unwrap_or(0.)
    }
    /// An arc flag is one digit and may be glued to what follows ("0 01.5 2").
    fn flag(&mut self) -> bool {
        self.skip();
        let on = self.bytes.get(self.at) == Some(&b'1');
        self.at += 1;
        on
    }
}

fn cubic(out: &mut Vec<Pos2>, a: Pos2, b: Pos2, c: Pos2, d: Pos2) {
    const STEPS: usize = 12;
    for i in 1..=STEPS {
        let t = i as f32 / STEPS as f32;
        let u = 1. - t;
        out.push(
            (a.to_vec2() * (u * u * u)
                + b.to_vec2() * (3. * u * u * t)
                + c.to_vec2() * (3. * u * t * t)
                + d.to_vec2() * (t * t * t))
                .to_pos2(),
        );
    }
}

/// SVG endpoint arc (F.6.5 of the SVG implementation notes) as line segments.
fn arc(
    out: &mut Vec<Pos2>,
    from: Pos2,
    radii: (f32, f32),
    turn: f32,
    (large, sweep): (bool, bool),
    to: Pos2,
) {
    if from == to {
        return;
    }
    let (mut rx, mut ry) = (radii.0.abs(), radii.1.abs());
    if rx < 1e-4 || ry < 1e-4 {
        out.push(to);
        return;
    }
    let (sin, cos) = turn.to_radians().sin_cos();
    let half = (from - to) / 2.;
    let x1 = cos * half.x + sin * half.y;
    let y1 = -sin * half.x + cos * half.y;
    let grow = (x1 * x1) / (rx * rx) + (y1 * y1) / (ry * ry);
    if grow > 1. {
        rx *= grow.sqrt();
        ry *= grow.sqrt();
    }
    let num = (rx * rx * ry * ry - rx * rx * y1 * y1 - ry * ry * x1 * x1).max(0.);
    let den = rx * rx * y1 * y1 + ry * ry * x1 * x1;
    let mut k = if den > 0. { (num / den).sqrt() } else { 0. };
    if large == sweep {
        k = -k;
    }
    let cx1 = k * rx * y1 / ry;
    let cy1 = -k * ry * x1 / rx;
    let mid = (from.to_vec2() + to.to_vec2()) / 2.;
    let centre = pos2(cos * cx1 - sin * cy1 + mid.x, sin * cx1 + cos * cy1 + mid.y);
    let angle = |x: f32, y: f32| y.atan2(x);
    let start = angle((x1 - cx1) / rx, (y1 - cy1) / ry);
    let mut span = angle((-x1 - cx1) / rx, (-y1 - cy1) / ry) - start;
    if sweep && span < 0. {
        span += TAU;
    } else if !sweep && span > 0. {
        span -= TAU;
    }
    // One segment per 18 degrees. The small allowance keeps a half turn at ten segments where
    // the system's atan2 rounds pi one step differently (macOS), so every platform draws the
    // same outline and a circle's topmost point is one of its points.
    let steps = ((span.abs() / (PI / 10.) - 1e-3).ceil() as usize).max(2);
    for i in 1..steps {
        let a = start + span * i as f32 / steps as f32;
        let (s, c) = a.sin_cos();
        out.push(pos2(
            centre.x + cos * rx * c - sin * ry * s,
            centre.y + sin * rx * c + cos * ry * s,
        ));
    }
    out.push(to);
}

fn flatten(d: &str) -> Vec<Contour> {
    let mut r = Reader {
        bytes: d.as_bytes(),
        at: 0,
    };
    let mut done = vec![];
    let mut now: Vec<Pos2> = vec![];
    let mut at = Pos2::ZERO;
    let mut start = Pos2::ZERO;
    let finish = |now: &mut Vec<Pos2>, closed: bool, done: &mut Vec<Contour>| {
        if now.len() > 1 {
            // A line that comes back to where it began is an outline too (a thumb), and fills.
            let back = now.len() > 3 && now[0].distance(now[now.len() - 1]) < 0.03;
            let closed = closed || back;
            done.push(Contour {
                points: std::mem::take(now),
                closed,
            });
        } else {
            now.clear();
        }
    };
    while let Some(cmd) = r.command() {
        let rel = cmd.is_ascii_lowercase();
        let base = |at: Pos2| if rel { at.to_vec2() } else { vec2(0., 0.) };
        match cmd.to_ascii_lowercase() {
            b'm' => {
                finish(&mut now, false, &mut done);
                let b = base(at);
                at = pos2(r.number(), r.number()) + b;
                start = at;
                now.push(at);
                // Further pairs after a move are lines.
                while r.more() {
                    let b = base(at);
                    at = pos2(r.number(), r.number()) + b;
                    now.push(at);
                }
            }
            b'l' => {
                while r.more() {
                    let b = base(at);
                    at = pos2(r.number(), r.number()) + b;
                    now.push(at);
                }
            }
            b'h' => {
                while r.more() {
                    let x = r.number();
                    at.x = if rel { at.x + x } else { x };
                    now.push(at);
                }
            }
            b'v' => {
                while r.more() {
                    let y = r.number();
                    at.y = if rel { at.y + y } else { y };
                    now.push(at);
                }
            }
            b'c' => {
                while r.more() {
                    let b = base(at);
                    let c1 = pos2(r.number(), r.number()) + b;
                    let c2 = pos2(r.number(), r.number()) + b;
                    let to = pos2(r.number(), r.number()) + b;
                    cubic(&mut now, at, c1, c2, to);
                    at = to;
                }
            }
            b'a' => {
                while r.more() {
                    let (rx, ry, turn) = (r.number(), r.number(), r.number());
                    let (large, sweep) = (r.flag(), r.flag());
                    let b = base(at);
                    let to = pos2(r.number(), r.number()) + b;
                    arc(&mut now, at, (rx, ry), turn, (large, sweep), to);
                    at = to;
                }
            }
            b'z' => {
                finish(&mut now, true, &mut done);
                at = start;
                now.push(at);
            }
            _ => break,
        }
    }
    finish(&mut now, false, &mut done);
    done
}

fn outlines(icon: &'static Icon) -> std::sync::Arc<Vec<Contour>> {
    static CACHE: OnceLock<Mutex<HashMap<usize, std::sync::Arc<Vec<Contour>>>>> = OnceLock::new();
    let key = icon.prims.as_ptr() as usize;
    let mut cache = CACHE
        .get_or_init(Default::default)
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    cache
        .entry(key)
        .or_insert_with(|| {
            let mut all = vec![];
            for p in icon.prims {
                if let Prim::Path(d) = p {
                    all.extend(flatten(d));
                }
            }
            std::sync::Arc::new(all)
        })
        .clone()
}

/// The first `drawn` (0..1) of a line's length, from its left end.
fn part_of(mut points: Vec<Pos2>, drawn: f32) -> Vec<Pos2> {
    if points.first().map(|p| p.x) > points.last().map(|p| p.x) {
        points.reverse();
    }
    let length = |a: &Pos2, b: &Pos2| a.distance(*b);
    let whole: f32 = points.windows(2).map(|w| length(&w[0], &w[1])).sum();
    let mut left = whole * drawn.clamp(0., 1.);
    let mut out: Vec<Pos2> = points.first().copied().into_iter().collect();
    for w in points.windows(2) {
        let step = length(&w[0], &w[1]);
        if step >= left {
            if step > 0. {
                out.push(w[0] + (w[1] - w[0]) * (left / step));
            }
            break;
        }
        left -= step;
        out.push(w[1]);
    }
    out
}

/// Ear clipping: these outlines (a heart, a star, a bookmark) are simple but not convex.
fn fill(mesh: &mut Mesh, points: &[Pos2], colour: Color32) {
    let mut ring: Vec<Pos2> = points.to_vec();
    if ring.first() == ring.last() {
        ring.pop();
    }
    if ring.len() < 3 {
        return;
    }
    let area: f32 = (0..ring.len())
        .map(|i| {
            let (a, b) = (ring[i], ring[(i + 1) % ring.len()]);
            a.x * b.y - b.x * a.y
        })
        .sum();
    if area < 0. {
        ring.reverse();
    }
    let cross = |a: Pos2, b: Pos2, c: Pos2| (b.x - a.x) * (c.y - a.y) - (b.y - a.y) * (c.x - a.x);
    let base = mesh.vertices.len() as u32;
    for p in &ring {
        mesh.colored_vertex(*p, colour);
    }
    let mut left: Vec<u32> = (0..ring.len() as u32).collect();
    let mut guard = 0;
    while left.len() > 3 && guard < 4096 {
        guard += 1;
        let n = left.len();
        let mut cut = None;
        for i in 0..n {
            let (ia, ib, ic) = (left[(i + n - 1) % n], left[i], left[(i + 1) % n]);
            let (a, b, c) = (ring[ia as usize], ring[ib as usize], ring[ic as usize]);
            if cross(a, b, c) <= 0. {
                continue;
            }
            let inside = left.iter().any(|&j| {
                if j == ia || j == ib || j == ic {
                    return false;
                }
                let p = ring[j as usize];
                cross(a, b, p) >= 0. && cross(b, c, p) >= 0. && cross(c, a, p) >= 0.
            });
            if !inside {
                cut = Some((i, ia, ib, ic));
                break;
            }
        }
        let Some((i, ia, ib, ic)) = cut else { break };
        mesh.add_triangle(base + ia, base + ib, base + ic);
        left.remove(i);
    }
    if left.len() == 3 {
        mesh.add_triangle(base + left[0], base + left[1], base + left[2]);
    }
}

/// Draw `icon` inside the square `rect`. `solid` fills a fillable icon's closed shapes.
pub fn paint(p: &Painter, rect: Rect, icon: &'static Icon, colour: Color32, solid: bool) {
    let k = rect.width().min(rect.height()) / 24.;
    let solid = solid && icon.fillable;
    // (Its lines are the same wherever it stands: they are made once for its size.)
    let name = Id::unique(("icon", icon.prims.as_ptr() as usize, k.to_bits(), solid));
    let stamp = p.ctx().stamp(name, || {
        let white = Stroke::new(width(k), Color32::WHITE);
        lines(icon, white, solid, 1., |q| (q.to_vec2() * k).to_pos2())
    });
    let origin = rect.center() - vec2(12., 12.) * k;
    p.add(StampShape {
        stamp,
        to: TSTransform::from_translation(origin.to_vec2()),
        color: colour,
    });
    rounds(p, icon, Stroke::new(width(k), colour), solid, k, |q| {
        origin + q.to_vec2() * k
    });
}
/// How thick its lines are where a unit of its box is `k` points.
fn width(k: f32) -> f32 {
    (STROKE * k).max(1.25)
}
/// [`paint`] with every point moved by `to`, and only the first `drawn` (0..1) of each open line:
/// a tick on its way, from the end a hand would start at.
pub fn paint_as(
    p: &Painter,
    rect: Rect,
    icon: &'static Icon,
    colour: Color32,
    solid: bool,
    drawn: f32,
    to: impl Fn(Pos2) -> Pos2,
) {
    let k = rect.width().min(rect.height()) / 24.;
    let origin = rect.center() - vec2(12., 12.) * k;
    let place = |q: Pos2| to(origin + q.to_vec2() * k);
    let stroke = Stroke::new(width(k), colour);
    let solid = solid && icon.fillable;
    p.extend(lines(icon, stroke, solid, drawn, place));
    rounds(p, icon, stroke, solid, k, place);
}
/// What of an icon is written as paths.
fn lines(
    icon: &'static Icon,
    stroke: Stroke,
    solid: bool,
    drawn: f32,
    place: impl Fn(Pos2) -> Pos2,
) -> Vec<Shape> {
    let mut mesh = Mesh::default();
    let mut all = vec![];
    for c in outlines(icon).iter() {
        let mut points: Vec<Pos2> = c.points.iter().map(|q| place(*q)).collect();
        if solid && c.closed {
            fill(&mut mesh, &points, stroke.color);
        }
        if drawn < 1. && !c.closed {
            points = part_of(points, drawn);
        }
        all.push(if c.closed {
            Shape::closed_line(points, stroke)
        } else {
            Shape::line(points, stroke)
        });
    }
    if !mesh.is_empty() {
        all.push(Shape::mesh(mesh));
    }
    all
}
/// And what are circles and boxes.
fn rounds(
    p: &Painter,
    icon: &'static Icon,
    stroke: Stroke,
    solid: bool,
    k: f32,
    place: impl Fn(Pos2) -> Pos2,
) {
    for prim in icon.prims {
        match *prim {
            Prim::Circle(x, y, r) => {
                if solid || r < 1. {
                    let reach = r * k + stroke.width * 0.5;
                    p.circle_filled(place(pos2(x, y)), reach, stroke.color);
                } else {
                    p.circle_stroke(place(pos2(x, y)), r * k, stroke);
                }
            }
            Prim::Rect(x, y, w, h, radius) => {
                let r = Rect::from_min_size(place(pos2(x, y)), vec2(w, h) * k);
                if solid {
                    p.rect_filled(r, radius * k, stroke.color);
                }
                p.rect_stroke(r, radius * k, stroke, egui::StrokeKind::Middle);
            }
            Prim::Path(_) => (),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_icon_flattens_inside_its_box() {
        for (name, icon) in [
            ("house", &HOUSE),
            ("pause", &PAUSE),
            ("star", &STAR),
            ("heart", &HEART),
            ("thumb", &THUMB_UP),
            ("sliders", &SLIDERS),
        ] {
            let shapes = outlines(icon);
            assert!(
                !shapes.is_empty() || icon.prims.iter().any(|p| !matches!(p, Prim::Path(_))),
                "{name}"
            );
            for c in shapes.iter() {
                assert!(c.points.len() > 1, "{name}");
                for q in &c.points {
                    assert!(
                        (-0.5..=24.5).contains(&q.x) && (-0.5..=24.5).contains(&q.y),
                        "{name} {q:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn arcs_end_where_the_path_says() {
        // A full circle drawn as two half arcs returns to its start.
        let c = flatten("M2 12a10 10 0 1 0 20 0a10 10 0 1 0-20 0z");
        assert_eq!(c.len(), 1);
        assert!(c[0].closed);
        let last = *c[0].points.last().unwrap();
        assert!((last - pos2(2., 12.)).length() < 0.01);
        let top = c[0].points.iter().map(|p| p.y).fold(f32::MAX, f32::min);
        let bottom = c[0].points.iter().map(|p| p.y).fold(f32::MIN, f32::max);
        assert!(
            (top - 2.).abs() < 0.05 && (bottom - 22.).abs() < 0.05,
            "{top} {bottom}"
        );
    }

    #[test]
    fn a_tick_is_drawn_from_its_left_end() {
        let check = outlines(&CHECK)[0].points.clone();
        let far = |v: &[Pos2]| v.iter().map(|p| p.x).fold(f32::MIN, f32::max);
        let half = part_of(check.clone(), 0.5);
        assert!(half[0].x < 6. && far(&half) < far(&check) - 3., "{half:?}");
        let whole = part_of(check.clone(), 1.);
        assert!((far(&whole) - far(&check)).abs() < 1e-3);
        assert_eq!(part_of(check, 0.).len(), 2, "a point where it starts");
    }

    #[test]
    fn a_closed_outline_fills_with_triangles() {
        let mut mesh = Mesh::default();
        let star = outlines(&STAR);
        let ring = star
            .iter()
            .find(|c| c.closed)
            .expect("the star is one closed outline");
        fill(&mut mesh, &ring.points, Color32::WHITE);
        assert!(mesh.indices.len() >= 3 * (ring.points.len() - 3));
    }
}
