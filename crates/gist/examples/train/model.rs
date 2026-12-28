//! The model while it learns: a row of numbers for each word, in full precision, and the lessons.
use std::sync::atomic::{AtomicUsize, Ordering};
use veylo_gist::{near, unit, D};

/// The rows a text takes, in order, and how much of each.
pub type Feats = Vec<(u32, f32)>;
const THREADS: usize = 8;

pub struct Rng(pub u64);
impl Rng {
    pub fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    pub fn below(&mut self, n: usize) -> usize {
        (self.next() >> 11) as usize % n
    }
    /// 0 to 1.
    pub fn part(&mut self) -> f32 {
        (self.next() >> 40) as f32 / (1u64 << 24) as f32
    }
}

pub struct Model {
    pub rows: Vec<f32>,
    /// How much each row was moved so far: what is met often moves less (Adagrad).
    moved: Vec<f32>,
}
impl Model {
    pub fn new(rows: usize, r: &mut Rng) -> Self {
        Self {
            rows: (0..rows * D).map(|_| (r.part() - 0.5) * 0.02).collect(),
            moved: vec![1e-6; rows],
        }
    }
    fn sum(&self, text: &Feats) -> Vec<f32> {
        let mut v = vec![0f32; D];
        for (i, much) in text {
            let row = &self.rows[*i as usize * D..][..D];
            v.iter_mut().zip(row).for_each(|(v, x)| *v += much * x);
        }
        v
    }
    pub fn read(&self, text: &Feats) -> Vec<f32> {
        let mut v = self.sum(text);
        unit(&mut v);
        v
    }
    /// One lesson: `texts` are read, and `slope` tells from what they say how each is to turn.
    fn lesson(
        &mut self,
        texts: &[Feats],
        rate: f32,
        slope: impl Fn(&[Vec<f32>]) -> (f32, Vec<Vec<f32>>),
    ) -> f32 {
        let said: Vec<(Vec<f32>, f32)> = each(texts.len(), |t| {
            let mut v = self.sum(&texts[t]);
            let length = near(&v, &v).sqrt().max(1e-6);
            v.iter_mut().for_each(|x| *x /= length);
            (v, length)
        });
        let (lengths, said): (Vec<f32>, Vec<Vec<f32>>) = {
            let (v, n): (Vec<_>, Vec<_>) = said.into_iter().unzip();
            (n, v)
        };
        let (loss, mut slopes) = slope(&said);
        // Only what turns a text counts, not what makes it longer.
        for ((g, v), length) in slopes.iter_mut().zip(&said).zip(&lengths) {
            let along = near(g, v);
            g.iter_mut()
                .zip(v)
                .for_each(|(g, v)| *g = (*g - along * v) / length);
        }
        let sizes: Vec<f32> = slopes.iter().map(|g| near(g, g)).collect();
        // Each thread has its own stretch of the rows, so the same lesson always ends the same.
        let share = self.moved.len().div_ceil(THREADS);
        std::thread::scope(|s| {
            let stretches = self
                .rows
                .chunks_mut(share * D)
                .zip(self.moved.chunks_mut(share));
            for (n, (rows, moved)) in stretches.enumerate() {
                let (slopes, sizes) = (&slopes, &sizes);
                s.spawn(move || {
                    let (from, to) = (n * share, (n + 1) * share);
                    for ((text, g), size) in texts.iter().zip(slopes).zip(sizes) {
                        let first = text.partition_point(|x| (x.0 as usize) < from);
                        for (i, much) in &text[first..] {
                            if *i as usize >= to {
                                break;
                            }
                            let i = *i as usize - from;
                            moved[i] += size * much * much;
                            let go = rate * much / moved[i].sqrt();
                            let row = &mut rows[i * D..][..D];
                            row.iter_mut().zip(g).for_each(|(x, g)| *x -= go * g);
                        }
                    }
                });
            }
        });
        loss
    }
    /// Each text is to say what the teacher said of it, or of its film.
    pub fn imitate(&mut self, texts: &[Feats], told: &[&[f32]], rate: f32, weight: f32) -> f32 {
        self.lesson(texts, rate, |said| {
            let far = said.iter().zip(told).map(|(s, t)| 1. - near(s, t));
            let loss = far.sum::<f32>() / texts.len() as f32;
            let slopes = told.iter().map(|t| t.iter().map(|x| -x * weight).collect());
            (loss, slopes.collect())
        })
    }
    /// The texts are to stand to each other as the teacher sees their films stand: for each, the
    /// others by how near they are (`heat`: the smaller, the more only the nearest count).
    pub fn relate(
        &mut self,
        texts: &[Feats],
        told: &[&[f32]],
        heat: f32,
        rate: f32,
        weight: f32,
    ) -> f32 {
        let n = texts.len();
        let told: Vec<Vec<f32>> = told.iter().map(|t| t.to_vec()).collect();
        let shares = |v: &[Vec<f32>]| -> Vec<Vec<f32>> {
            each(n, |i| {
                share((0..n).map(|j| (i != j).then(|| near(&v[i], &v[j]) / heat)))
            })
        };
        let want = shares(&told);
        self.lesson(texts, rate, |said| {
            let got = shares(said);
            let lost = |(w, g): (&f32, &f32)| {
                if *w > 1e-9 {
                    w * (w / g.max(1e-9)).ln()
                } else {
                    0.
                }
            };
            let loss = want
                .iter()
                .zip(&got)
                .map(|(w, g)| w.iter().zip(g).map(lost).sum::<f32>());
            let slopes = each(n, |i| {
                mix((0..n).map(|j| {
                    let c = got[i][j] - want[i][j] + got[j][i] - want[j][i];
                    (c * weight / heat, said[j].as_slice())
                }))
            });
            (loss.sum::<f32>() / n as f32, slopes)
        })
    }
    /// The first half of the texts and the second belong together, one by one, and the others of
    /// the batch do not; but for those that `friends` says are no strangers either.
    pub fn pair(
        &mut self,
        texts: &[Feats],
        sharp: f32,
        rate: f32,
        weight: f32,
        friends: impl Fn(usize, usize) -> bool + Sync,
    ) -> f32 {
        let half = texts.len() / 2;
        self.lesson(texts, rate, |said| {
            let (a, b) = said.split_at(half);
            let s: Vec<Vec<f32>> =
                each(half, |i| b.iter().map(|y| near(&a[i], y) * sharp).collect());
            let over = each(half, |i| {
                share((0..half).map(|j| (i == j || !friends(i, j)).then(|| s[i][j])))
            });
            let down = each(half, |j| {
                share((0..half).map(|i| (i == j || !friends(i, j)).then(|| s[i][j])))
            });
            let lost = (0..half).map(|i| -(over[i][i].max(1e-9) * down[i][i].max(1e-9)).ln());
            let pull = |i: usize, j: usize| {
                0.5 * sharp * weight * (over[i][j] + down[j][i] - if i == j { 2. } else { 0. })
            };
            let mut slopes = each(half, |i| {
                mix((0..half).map(|j| (pull(i, j), b[j].as_slice())))
            });
            slopes.extend(each(half, |j| {
                mix((0..half).map(|i| (pull(i, j), a[i].as_slice())))
            }));
            (lost.sum::<f32>() / texts.len() as f32, slopes)
        })
    }
}
/// What part of the whole each has, by its power; `None` has none.
fn share(powers: impl Iterator<Item = Option<f32>>) -> Vec<f32> {
    let powers: Vec<Option<f32>> = powers.collect();
    let top = powers.iter().flatten().copied().fold(f32::MIN, f32::max);
    let parts: Vec<f32> = powers
        .iter()
        .map(|p| p.map_or(0., |p| (p - top).exp()))
        .collect();
    let whole: f32 = parts.iter().sum();
    parts.into_iter().map(|p| p / whole).collect()
}
fn mix<'a>(parts: impl Iterator<Item = (f32, &'a [f32])>) -> Vec<f32> {
    let mut sum = vec![0f32; D];
    for (much, row) in parts.filter(|p| p.0 != 0.) {
        sum.iter_mut().zip(row).for_each(|(s, x)| *s += much * x);
    }
    sum
}
/// `f` of each number below `n`, on every core, in order.
pub fn each<T: Send>(n: usize, f: impl Fn(usize) -> T + Sync) -> Vec<T> {
    let (next, stretch) = (AtomicUsize::new(0), (n / 64).max(1));
    let work = || {
        let mut mine = Vec::new();
        loop {
            let from = next.fetch_add(stretch, Ordering::Relaxed);
            if from >= n {
                return mine;
            }
            let to = (from + stretch).min(n);
            mine.push((from, (from..to).map(&f).collect::<Vec<T>>()));
        }
    };
    let mut parts: Vec<(usize, Vec<T>)> = std::thread::scope(|s| {
        let threads: Vec<_> = (0..THREADS).map(|_| s.spawn(work)).collect();
        let done = threads
            .into_iter()
            .flat_map(|t| t.join().expect("a thread"));
        done.collect()
    });
    parts.sort_unstable_by_key(|p| p.0);
    parts.into_iter().flat_map(|p| p.1).collect()
}
