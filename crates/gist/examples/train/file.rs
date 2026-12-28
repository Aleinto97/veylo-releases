//! From full precision to the file the app reads.
use crate::model::{each, Rng};
use veylo_gist::{hash, near, pack, unit, D, MAGIC, VERSION};

/// The directions some rows differ along the most, from their mean, and how far they spread there.
pub struct Lens {
    pub mean: Vec<f32>,
    pub along: Vec<Vec<f32>>,
    pub spread: Vec<f32>,
}
impl Lens {
    pub fn new(rows: &[&[f32]], keep: usize) -> Self {
        let (n, d) = (rows.len() as f32, rows[0].len());
        let mut mean = vec![0f32; d];
        for row in rows {
            mean.iter_mut().zip(*row).for_each(|(m, x)| *m += x / n);
        }
        let varies: Vec<Vec<f32>> = each(d, |i| {
            let mut sum = vec![0f64; d];
            for row in rows {
                let a = f64::from(row[i] - mean[i]);
                let b = row.iter().zip(&mean).map(|(x, m)| f64::from(x - m));
                sum.iter_mut().zip(b).for_each(|(s, b)| *s += a * b);
            }
            sum.into_iter().map(|s| (s / f64::from(n)) as f32).collect()
        });
        let mut r = Rng(7);
        let mut along: Vec<Vec<f32>> = (0..keep.min(d))
            .map(|_| (0..d).map(|_| r.part() - 0.5).collect())
            .collect();
        let mut spread = vec![0.; along.len()];
        for _ in 0..80 {
            along = each(along.len(), |k| {
                varies.iter().map(|row| near(row, &along[k])).collect()
            });
            for (k, spread) in spread.iter_mut().enumerate() {
                let (before, rest) = along.split_at_mut(k);
                for other in before {
                    let c = near(other, &rest[0]);
                    rest[0]
                        .iter_mut()
                        .zip(&*other)
                        .for_each(|(x, y)| *x -= c * y);
                }
                *spread = near(&rest[0], &rest[0]).sqrt().sqrt();
                unit(&mut rest[0]);
            }
        }
        Self {
            mean,
            along,
            spread,
        }
    }
    /// A row along these directions, at length one.
    pub fn see(&self, row: &[f32]) -> Vec<f32> {
        let from_mean: Vec<f32> = row.iter().zip(&self.mean).map(|(x, m)| x - m).collect();
        self.turn(&from_mean)
    }
    /// The same of what is the distance from a mean already.
    pub fn turn(&self, from_mean: &[f32]) -> Vec<f32> {
        let mut seen: Vec<f32> = self.along.iter().map(|a| near(a, from_mean)).collect();
        seen.resize(D, 0.);
        unit(&mut seen);
        seen
    }
}

/// Turns all rows alike so that no number holds more than the others (signs, then sums and
/// differences, twice). What is near stays near, and three bits a number do.
struct Turn([Vec<f32>; 2]);
impl Turn {
    fn new() -> Self {
        let mut r = Rng(0x5eed);
        let mut signs = || {
            (0..D)
                .map(|_| if r.part() < 0.5 { 1. } else { -1. })
                .collect()
        };
        Self([signs(), signs()])
    }
    fn turn(&self, row: &[f32]) -> Vec<f32> {
        let mut v = row.to_vec();
        for signs in &self.0 {
            v.iter_mut().zip(signs).for_each(|(x, s)| *x *= s);
            let mut half = 1;
            while half < D {
                for both in v.chunks_exact_mut(half * 2) {
                    let (a, b) = both.split_at_mut(half);
                    for (a, b) in a.iter_mut().zip(b) {
                        (*a, *b) = (*a + *b, *a - *b);
                    }
                }
                half *= 2;
            }
            v.iter_mut().for_each(|x| *x /= (D as f32).sqrt());
        }
        v
    }
}
/// A row in steps of 0 to 7, and what one step is worth: the best of a few ways.
fn steps(row: &[f32]) -> ([u8; D], f32) {
    let mut best = (f32::MIN, [4u8; D], 0.);
    let spread = (near(row, row) / D as f32).sqrt();
    if spread < 1e-12 {
        return (best.1, 0.);
    }
    for reach in [1f32, 1.2, 1.4, 1.6, 1.8, 2., 2.2, 2.4, 2.7, 3., 3.4] {
        let one = reach * spread / 3.5;
        let mut to = [0u8; D];
        for (to, x) in to.iter_mut().zip(row) {
            *to = ((x / one).floor() + 4.).clamp(0., 7.) as u8;
        }
        let stands = |s: &u8| f32::from(*s) - 3.5;
        let along: f32 = to.iter().zip(row).map(|(s, x)| stands(s) * x).sum();
        let size: f32 = to.iter().map(|s| stands(s) * stands(s)).sum();
        // The larger, the less is lost.
        if along * along / size > best.0 {
            best = (along * along / size, to, along / size);
        }
    }
    (best.1, best.2)
}

/// `words` and their rows, `titles` (IMDb numbers) and theirs, the best known first; the space is
/// that of the first `space` titles along `directions` directions.
pub fn write(
    words: &[(&str, &[f32])],
    titles: &[(u32, Vec<f32>)],
    space: usize,
    directions: usize,
) -> Vec<u8> {
    let turn = Turn::new();
    // (Of two words with one hash the more common one stays.)
    let mut seen = std::collections::HashSet::new();
    let mut packed: Vec<(u32, f32, Vec<u8>)> = Vec::new();
    for (word, row) in words {
        if seen.insert(hash(word)) {
            let (steps, worth) = steps(&turn.turn(row));
            packed.push((hash(word), worth, pack(&steps).to_vec()));
        }
    }
    packed.sort_unstable_by_key(|p| p.0);
    let top = packed.iter().map(|p| p.1).fold(0., f32::max);
    let turned: Vec<(u32, Vec<f32>)> = titles.iter().map(|(n, row)| (*n, turn.turn(row))).collect();
    let lens = Lens::new(
        &turned
            .iter()
            .take(space)
            .map(|t| t.1.as_slice())
            .collect::<Vec<_>>(),
        directions,
    );
    let mut rows: Vec<(u32, Vec<u8>)> = turned
        .iter()
        .map(|(n, row)| (*n, pack(&steps(row).0).to_vec()))
        .collect();
    rows.sort_by_key(|r| r.0);
    rows.dedup_by_key(|r| r.0);
    let mut out = MAGIC.to_vec();
    for n in [
        VERSION,
        packed.len() as u32,
        rows.len() as u32,
        lens.along.len() as u32,
        top.to_bits(),
    ] {
        out.extend(n.to_le_bytes());
    }
    packed.iter().for_each(|p| out.extend(p.0.to_le_bytes()));
    packed
        .iter()
        .for_each(|p| out.extend(((p.1 / top * 65535.).round() as u16).to_le_bytes()));
    packed.iter().for_each(|p| out.extend(&p.2));
    rows.iter().for_each(|r| out.extend(r.0.to_le_bytes()));
    rows.iter().for_each(|r| out.extend(&r.1));
    for (along, spread) in lens.along.iter().zip(&lens.spread) {
        out.extend(spread.to_le_bytes());
        along.iter().for_each(|x| out.extend(x.to_le_bytes()));
    }
    lens.mean.iter().for_each(|x| out.extend(x.to_le_bytes()));
    out
}
