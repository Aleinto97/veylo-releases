//! Signs of many strokes fitted to the rows of pixels: Chinese, Japanese and Korean at small sizes are a grey mush
//! where their bars fall between two rows. Each bar keeps its thickness and moves up or down by the least that puts
//! one of its edges between two rows, as long as it stays clear of its neighbours; what is between bars moves along
//! evenly. To the sides nothing moves.
//!
//! Other letters are drawn as they are: what is flat in them is at few heights, and those would have to go to the
//! same rows in every letter, or lines of text would look ragged.

use crate::outline::{Kind, Outline, Point};

/// A bend this flat (up to what there is to the side) lies flat.
const FLAT: f32 = 14.;
/// What stays free between two bars, in rows, where there was as much.
const FREE: f32 = 0.6;

/// Whether a letter is one of those that are fitted.
pub fn is_fitted(c: char) -> bool {
    matches!(c as u32,
        0x2e80..0x3400 | 0x3400..0xa4d0 | 0xac00..0xd7b0 | 0xf900..0xfb00 | 0xff00..0xffa0 | 0x20000..0x40000)
}

/// A flat place in an outline.
#[derive(Clone, Copy, PartialEq, Debug)]
struct Flat {
    y: f32,
    left: f32,
    right: f32,
    /// Drawn towards the right.
    to_right: bool,
}
fn flats(outline: &Outline, units: f32) -> Vec<Flat> {
    let near = units / 100.;
    let mut flats = Vec::new();
    let mut points: Vec<Point> = Vec::new();
    for (_, line) in outline.lines() {
        // Points next to each other are one.
        points.clear();
        for point in line {
            let is_near = |last: &Point| (last.x - point.x).abs() + (last.y - point.y).abs() < near;
            match points.last_mut() {
                Some(last) if is_near(last) => {
                    if point.kind == Kind::On {
                        last.kind = Kind::On;
                    }
                }
                _ => points.push(*point),
            }
        }
        let many = points.len();
        // Which way each piece of the line goes: to the right, to the left, or neither.
        let way = |i: usize| {
            let (from, to) = (points[i % many], points[(i + 1) % many]);
            let (dx, dy) = (to.x - from.x, to.y - from.y);
            (dx.abs() > FLAT * dy.abs()).then_some(dx > 0.)
        };
        let start = (0..many).find(|i| many > 2 && way(i + many - 1) != way(*i));
        let Some(start) = start else { continue };
        let mut i = start;
        while i < start + many {
            let (its, first) = (way(i), i);
            while i < start + many && way(i) == its {
                i += 1;
            }
            let Some(to_right) = its else { continue };
            let run = || (first..=i).map(|i| points[i % many]);
            let least = |of: fn(Point) -> f32| run().map(of).fold(f32::MAX, f32::min);
            let most = |of: fn(Point) -> f32| run().map(of).fold(f32::MIN, f32::max);
            flats.push(Flat {
                y: least(|p| p.y).midpoint(most(|p| p.y)),
                left: least(|p| p.x),
                right: most(|p| p.x),
                to_right,
            });
        }
    }
    flats
}
/// The bars: from where up to where.
fn bars(outline: &Outline, units: f32) -> Vec<[f32; 2]> {
    let flats = flats(outline, units);
    let area = |line: &[Point]| -> f32 {
        let next = line.iter().cycle().skip(1);
        line.iter()
            .zip(next)
            .map(|(a, b)| (b.x - a.x) * (b.y + a.y))
            .sum()
    };
    // Outlines have their inside to the right, or to the left.
    let has_inside_right = outline.lines().map(|(_, line)| area(line)).sum::<f32>() > 0.;
    let is_bottom = |flat: &Flat| flat.to_right != has_inside_right;
    let shared = |a: &Flat, b: &Flat| a.right.min(b.right) - a.left.max(b.left);
    // The other side of the bar: near, and as long.
    let other = |i: usize| {
        let its = &flats[i];
        let is_other = |other: &&(usize, &Flat)| {
            let other = other.1;
            other.to_right != its.to_right
                && (other.y > its.y) == is_bottom(its)
                && shared(its, other) >= units / 40.
        };
        let far = |other: &Flat| (other.y - its.y).abs() + units * 3. / shared(its, other);
        let others = flats.iter().enumerate();
        let others = others.filter(|other| is_other(&other));
        others
            .min_by(|a, b| far(a.1).total_cmp(&far(b.1)))
            .map(|(i, _)| i)
    };
    let others: Vec<_> = (0..flats.len()).map(other).collect();
    let bar = |(i, other): (usize, &Option<usize>)| {
        let other = other.filter(|other| others[*other] == Some(i) && is_bottom(&flats[i]))?;
        Some([flats[i].y, flats[other].y])
    };
    let mut bars: Vec<_> = others.iter().enumerate().filter_map(bar).collect();
    bars.sort_by(|a, b| a[0].total_cmp(&b[0]).then(a[1].total_cmp(&b[1])));
    bars.dedup();
    bars
}

/// The outline in pixels: `scale` of them for a unit of the typeface.
pub fn fit(outline: &Outline, units: f32, scale: f32) -> Outline {
    // What is known: heights in the outline, and where they go.
    let mut known: Vec<[f32; 2]> = Vec::new();
    for [low, high] in bars(outline, units) {
        let (from, to) = (low * scale, high * scale);
        // What is as thick as this is no bar.
        if to - from > 4. {
            continue;
        }
        let moves = [
            from.floor() - from,
            from.ceil() - from,
            to.floor() - to,
            to.ceil() - to,
        ];
        let is_free = |by: &f32| match known.last() {
            None => true,
            Some([last, at]) => {
                let free = from - last * scale;
                // (Bars beside each other may share their height.)
                free > 0. && from + by - at >= free.min(FREE) && (from + by - at) < free + 0.75
            }
        };
        let least = |a: &f32, b: &f32| a.abs().total_cmp(&b.abs());
        if let Some(by) = moves.into_iter().filter(is_free).min_by(least) {
            known.push([low, from + by]);
            known.push([high, to + by]);
        }
    }
    let of = |y: f32| {
        let after = known.partition_point(|known| known[0] < y);
        let near = |[its, to]: &[f32; 2]| to + (y - its) * scale;
        match (after.checked_sub(1).map(|i| known[i]), known.get(after)) {
            (None, None) => y * scale,
            (Some(below), None) => near(&below),
            (None, Some(above)) => near(above),
            (Some([y0, to0]), Some([y1, to1])) => to0 + (y - y0) * (to1 - to0) / (y1 - y0),
        }
    };
    let mut fitted = outline.clone();
    fitted.change(|x, y| (x * scale, of(y)));
    fitted
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Bars from the left to the right, each from where up to where.
    fn sign(bars: &[[f32; 2]], is_turned: bool) -> Outline {
        let mut outline = Outline::default();
        for [low, high] in bars {
            let mut corners = [(100., *low), (100., *high), (900., *high), (900., *low)];
            if is_turned {
                corners.reverse();
            }
            let corners = corners.map(|(x, y)| Point::new(x, y, Kind::On));
            outline.points.extend(corners);
            outline.close();
        }
        outline
    }
    fn heights(outline: &Outline) -> Vec<f32> {
        let mut heights: Vec<_> = outline
            .points
            .iter()
            .map(|p| (p.y * 100.).round() / 100.)
            .collect();
        heights.sort_by(f32::total_cmp);
        heights.dedup();
        heights
    }

    #[test]
    fn bars_go_to_rows_and_keep_their_thickness() {
        for is_turned in [false, true] {
            let sign = sign(&[[70., 160.], [430., 520.], [820., 910.]], is_turned);
            // Of ten rows: 0.7 to 1.6, 4.3 to 5.2, 8.2 to 9.1.
            let fitted = heights(&fit(&sign, 1000., 0.01));
            assert_eq!(fitted, [1., 1.9, 4.1, 5., 8.1, 9.]);
        }
    }
    #[test]
    fn bars_close_to_each_other_do_not_touch() {
        let near = sign(&[[0., 90.], [140., 230.], [280., 370.]], false);
        let heights = heights(&fit(&near, 1000., 0.01));
        for pair in heights.chunks_exact(2).collect::<Vec<_>>().windows(2) {
            assert!(pair[1][0] - pair[0][1] >= 0.49, "{heights:?}");
        }
    }
    #[test]
    fn what_has_no_bars_stays() {
        let mut outline = Outline::default();
        let points =
            [(0., 0.), (500., 700.), (900., 100.)].map(|(x, y)| Point::new(x, y, Kind::On));
        outline.points.extend(points);
        outline.close();
        let mut plain = outline.clone();
        plain.change(|x, y| (x * 0.02, y * 0.02));
        assert_eq!(fit(&outline, 1000., 0.02), plain);
        assert_eq!(fit(&Outline::default(), 1000., 0.02), Outline::default());
        assert!(is_fitted('尋') && is_fitted('기') && !is_fitted('a') && !is_fitted('ж'));
    }
}
