//! Where in a variable typeface a weight (and a size) is, and how far everything moves there.

use veylo_base::ensure;
use veylo_base::error::{Context, Result};

use super::sfnt::{Table, Tables};

/// A place, from -1 to 1 on each axis, as the typeface itself counts.
pub type Place = Vec<f64>;
/// Where these values of its axes are; where nothing is said of one it stays where it is by itself.
pub fn place(tables: &Tables, wanted: &[(&str, f64)]) -> Result<Place> {
    let fvar = Table(tables.get(b"fvar").context("no axes")?);
    let (from, many, long) = (fvar.u16(4)?, fvar.u16(8)?, fvar.u16(10)?);
    let mut place = Place::new();
    for axis in 0..usize::from(many) {
        let axis = fvar.at(usize::from(from) + axis * usize::from(long))?;
        let name = axis.0.get(..4).context("an axis")?;
        let [least, own, most] = [4, 8, 12].map(|at| axis.fixed(at));
        let (least, own, most) = (least?, own?, most?);
        let wanted = wanted.iter().find(|(wanted, _)| wanted.as_bytes() == name);
        let v = wanted.map_or(own, |(_, v)| v.clamp(least, most));
        place.push(match v {
            v if v < own => (v - own) / (own - least),
            v if v > own => (v - own) / (most - own),
            _ => 0.,
        });
    }
    if let Some(avar) = tables.get(b"avar") {
        bend(Table(avar), &mut place)?;
    }
    // (As exact as a typeface tells it.)
    place
        .iter_mut()
        .for_each(|v| *v = (*v * 16384.).round_ties_even() / 16384.);
    Ok(place)
}
/// An axis may go slower here and faster there.
fn bend(avar: Table<'_>, place: &mut Place) -> Result<()> {
    let mut at = 8;
    for v in place {
        let many = usize::from(avar.u16(at)?);
        let steps = (0..many).map(|i| {
            let at = at + 2 + 4 * i;
            Ok((avar.f2dot14(at)?, avar.f2dot14(at + 2)?))
        });
        let steps = steps.collect::<Result<Vec<_>>>()?;
        at += 2 + 4 * many;
        let next = steps.iter().position(|(from, _)| from >= v);
        match next {
            Some(next) if steps[next].0 == *v => *v = steps[next].1,
            Some(next) if next > 0 => {
                let ((a, to_a), (b, to_b)) = (steps[next - 1], steps[next]);
                *v = to_a + (to_b - to_a) * (*v - a) / (b - a);
            }
            _ => {}
        }
    }
    Ok(())
}
/// How much of a change is there: all of it at its peak, and nothing outside of where it begins and ends.
fn much(v: f64, begins: f64, peak: f64, ends: f64) -> f64 {
    if peak == 0. || v == peak {
        return 1.;
    }
    if v <= begins || v >= ends {
        return 0.;
    }
    if v < peak {
        (v - begins) / (peak - begins)
    } else {
        (ends - v) / (ends - peak)
    }
}
/// Half a unit goes up.
pub fn round(v: f64) -> i16 {
    (v + 0.5).floor() as i16
}

/// Changes of single numbers (`ItemVariationStore`): of distances between letters and places of marks.
pub struct Changes(Vec<Vec<i16>>);
impl Changes {
    pub fn read(store: Table<'_>, place: &Place) -> Result<Self> {
        let regions = store.at(store.u32(2)?)?;
        let axes = usize::from(regions.u16(0)?);
        ensure!(axes == place.len(), "a store for other axes");
        let region = |region: usize| -> Result<f64> {
            let mut all = 1.;
            for (axis, v) in place.iter().enumerate() {
                let at = 4 + 6 * (region * axes + axis);
                let [begins, peak, ends] = [0, 2, 4].map(|more| regions.f2dot14(at + more));
                all *= much(*v, begins?, peak?, ends?);
            }
            Ok(all)
        };
        let many = usize::from(store.u16(6)?);
        let all = (0..many).map(|i| {
            let data = store.at(store.u32(8 + 4 * i)?)?;
            let (items, wide, used) = (data.u16(0)?, data.u16(2)?, data.u16(4)?);
            let parts = data.numbers(6, used.into())?;
            let parts = parts
                .iter()
                .map(|one| region((*one).into()))
                .collect::<Result<Vec<_>>>()?;
            // (So many of them have two bytes each, and the others one; or four and two.)
            let (is_long, wide) = (wide & 0x8000 != 0, usize::from(wide & 0x7fff));
            ensure!(!is_long, "changes of four bytes");
            let from = 6 + 2 * parts.len();
            let row = wide + parts.len();
            let item = |item: usize| -> Result<i16> {
                let at = from + item * row;
                let mut all = 0.;
                for (which, much) in parts.iter().enumerate() {
                    let change = match which < wide {
                        true => data.i16(at + 2 * which)?,
                        false => i16::from(data.u8(at + wide + which)? as i8),
                    };
                    all += f64::from(change) * much;
                }
                Ok(round(all))
            };
            (0..usize::from(items)).map(item).collect()
        });
        all.collect::<Result<_>>().map(Self)
    }
    /// By the two numbers a table names one with (its `VariationIndex`).
    pub fn get(&self, device: Option<Table<'_>>) -> Result<i16> {
        let Some(device) = device else { return Ok(0) };
        let (outer, inner, kind) = (device.u16(0)?, device.u16(2)?, device.u16(4)?);
        if kind != 0x8000 || (outer, inner) == (0xffff, 0xffff) {
            return Ok(0);
        }
        let change = self
            .0
            .get(usize::from(outer))
            .and_then(|all| all.get(usize::from(inner)));
        change.copied().context("a change that is not in the store")
    }
}

/// How far each point of a glyph goes (`gvar`), and the four behind its own that say how wide it is.
pub struct Moves<'a> {
    gvar: Table<'a>,
    place: Place,
}
impl<'a> Moves<'a> {
    pub fn new(tables: &'a Tables, place: &Place) -> Result<Self> {
        let gvar = Table(tables.get(b"gvar").context("no movements")?);
        ensure!(
            usize::from(gvar.u16(4)?) == place.len(),
            "movements of other axes"
        );
        Ok(Self {
            gvar,
            place: place.clone(),
        })
    }
    fn peak(&self, table: Table<'_>, at: usize) -> Result<Vec<f64>> {
        (0..self.place.len())
            .map(|axis| table.f2dot14(at + 2 * axis))
            .collect()
    }
    /// `points`: where they are by themselves; `ends`: the last one of each line around.
    pub fn of(&self, glyph: u16, points: &[[f64; 2]], ends: &[usize]) -> Result<Vec<[f64; 2]>> {
        let (gvar, glyph) = (self.gvar, usize::from(glyph));
        let mut moves = vec![[0.; 2]; points.len()];
        let offset = |glyph: usize| match gvar.u16(14)? & 1 {
            0 => Ok::<_, veylo_base::error::Error>(2 * usize::from(gvar.u16(20 + 2 * glyph)?)),
            _ => gvar.u32(20 + 4 * glyph),
        };
        let (from, to) = (offset(glyph)?, offset(glyph + 1)?);
        if from == to {
            return Ok(moves);
        }
        let data = gvar.at(gvar.u32(16)? + from)?;
        let (many, mut at) = (data.u16(0)?, usize::from(data.u16(2)?));
        let all: Vec<usize> = (0..points.len()).collect();
        let mut shared = all.clone();
        if many & 0x8000 != 0 {
            shared = packed_points(data, &mut at, points.len())?;
        }
        let axes = self.place.len();
        let mut head = 4;
        for _ in 0..many & 0x0fff {
            let (long, which) = (usize::from(data.u16(head)?), data.u16(head + 2)?);
            head += 4;
            let peak = if which & 0x8000 != 0 {
                head += 2 * axes;
                self.peak(data, head - 2 * axes)?
            } else {
                let shared = gvar.at(gvar.u32(8)?)?;
                self.peak(shared, 2 * axes * usize::from(which & 0x0fff))?
            };
            let (mut begins, mut ends_at) = (Vec::new(), Vec::new());
            if which & 0x4000 != 0 {
                begins = self.peak(data, head)?;
                ends_at = self.peak(data, head + 2 * axes)?;
                head += 4 * axes;
            }
            let scale = (0..axes).map(|axis| {
                let peak = peak[axis];
                let begins = begins.get(axis).copied().unwrap_or(peak.min(0.));
                let ends = ends_at.get(axis).copied().unwrap_or(peak.max(0.));
                much(self.place[axis], begins, peak, ends)
            });
            let scale: f64 = scale.product();
            let (mut here, next) = (at, at + long);
            at = next;
            if scale == 0. {
                continue;
            }
            let own = match which & 0x2000 != 0 {
                true => packed_points(data, &mut here, points.len())?,
                false => shared.clone(),
            };
            let x = packed_moves(data, &mut here, own.len())?;
            let y = packed_moves(data, &mut here, own.len())?;
            let mut told = vec![None; points.len()];
            for ((point, x), y) in own.iter().zip(x).zip(y) {
                *told.get_mut(*point).context("a point that is not there")? = Some([x, y]);
            }
            let own = between(&told, points, ends);
            for (all, own) in moves.iter_mut().zip(own) {
                (0..2).for_each(|way| all[way] += own[way] * scale);
            }
        }
        Ok(moves)
    }
}
/// Numbers of points, each told by how much it is more than the last one. None stands for all.
fn packed_points(data: Table<'_>, at: &mut usize, all: usize) -> Result<Vec<usize>> {
    let mut next = || {
        *at += 1;
        data.u8(*at - 1).map(usize::from)
    };
    let many = match next()? {
        0 => return Ok((0..all).collect()),
        first if first & 0x80 != 0 => (first & 0x7f) << 8 | next()?,
        first => first,
    };
    let (mut points, mut last) = (Vec::new(), 0);
    while points.len() < many {
        let run = next()?;
        for _ in 0..=run & 0x7f {
            last += if run & 0x80 != 0 {
                next()? << 8 | next()?
            } else {
                next()?
            };
            points.push(last);
        }
    }
    Ok(points)
}
fn packed_moves(data: Table<'_>, at: &mut usize, many: usize) -> Result<Vec<f64>> {
    let mut moves = Vec::with_capacity(many);
    while moves.len() < many {
        let run = data.u8(*at)?;
        *at += 1;
        for _ in 0..=run & 0x3f {
            moves.push(match run & 0xc0 {
                0x80 => 0.,
                0x40 => {
                    *at += 2;
                    data.i16(*at - 2)?.into()
                }
                _ => {
                    *at += 1;
                    (data.u8(*at - 1)? as i8).into()
                }
            });
        }
    }
    Ok(moves)
}
/// Those that nothing is said of go along with their neighbours in the same line, as far as they lie between them.
fn between(told: &[Option<[f64; 2]>], points: &[[f64; 2]], ends: &[usize]) -> Vec<[f64; 2]> {
    let mut all: Vec<[f64; 2]> = told.iter().map(|one| one.unwrap_or_default()).collect();
    let mut first = 0;
    for end in ends {
        let line: Vec<usize> = (first..=*end).collect();
        first = end + 1;
        let known: Vec<usize> = (0..line.len())
            .filter(|i| told[line[*i]].is_some())
            .collect();
        if known.is_empty() || known.len() == line.len() {
            continue;
        }
        for i in (0..line.len()).filter(|i| told[line[*i]].is_none()) {
            let after = known.partition_point(|known| *known < i);
            let (before, after) = (
                known[(after + known.len() - 1) % known.len()],
                known[after % known.len()],
            );
            let (before, after) = (line[before], line[after]);
            for way in 0..2 {
                let [a, b, v] = [before, after, line[i]].map(|point| points[point][way]);
                let (to_a, to_b) = (all[before][way], all[after][way]);
                all[line[i]][way] = along(v, (a, to_a), (b, to_b));
            }
        }
    }
    all
}
fn along(v: f64, one: (f64, f64), other: (f64, f64)) -> f64 {
    let ((a, to_a), (b, to_b)) = if one.0 <= other.0 {
        (one, other)
    } else {
        (other, one)
    };
    if a == b {
        return if to_a == to_b { to_a } else { 0. };
    }
    match v {
        v if v <= a => to_a,
        v if v >= b => to_b,
        v => to_a + (to_b - to_a) * (v - a) / (b - a),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_change_grows_towards_its_peak() {
        assert_eq!(
            [0., 0.25, 0.5, 0.75, 1.].map(|v| much(v, 0., 0.5, 1.)),
            [0., 0.5, 1., 0.5, 0.]
        );
        assert_eq!(
            (
                much(0.3, 0., 0., 0.),
                much(1., 0., 1., 1.),
                much(-0.5, 0., 1., 1.)
            ),
            (1., 1., 0.)
        );
        assert_eq!([0.5, -0.5, 1.4, -1.6].map(round), [1, 0, 1, -2]);
    }
    #[test]
    fn points_go_along_with_their_neighbours() {
        let points = [[0., 0.], [10., 0.], [20., 0.], [30., 5.]];
        let told = [Some([0., 0.]), None, Some([10., 2.]), None];
        let moves = between(&told, &points, &[3]);
        assert_eq!(moves, [[0., 0.], [5., 0.], [10., 2.], [10., 0.]]);
        assert_eq!(between(&[None; 4], &points, &[3]), [[0.; 2]; 4]);
    }
    #[test]
    fn numbers_are_unpacked() {
        let data = [3, 0x01, 2, 3, 0x80, 1, 0, 0x81, 0x40, 1, 0, 0x00, 0xff];
        let mut at = 0;
        assert_eq!(
            packed_points(Table(&data), &mut at, 999).unwrap(),
            [2, 5, 261]
        );
        assert_eq!(
            packed_moves(Table(&data), &mut at, 4).unwrap(),
            [0., 0., 256., -1.]
        );
        assert_eq!(at, data.len());
        assert_eq!(packed_points(Table(&[0]), &mut 0, 3).unwrap(), [0, 1, 2]);
    }
}
