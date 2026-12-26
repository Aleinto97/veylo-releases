//! The inverse transforms of HEVC (8.6.4.2), by butterflies over whole rows at a time.

use super::tables::{ODD16, ODD32, ODD4, ODD8};

/// A transform block, row by row, `1 << log2` samples to a row.
pub(super) type Block = [i32; 1024];
type Lanes = [[i32; 32]; 32];

/// One pass down the columns: of `src` the first `rows` rows and `columns` columns are not zero.
fn pass(src: &Block, out: &mut Lanes, log2: u32, columns: usize, rows: usize) {
    let n = 1usize << log2;
    let row = |k: usize| &src[k * n..k * n + columns];
    {
        let (a, b) = out.split_at_mut(1);
        let (a, b) = (&mut a[0][..columns], &mut b[0][..columns]);
        for ((a, b), c) in a.iter_mut().zip(b.iter_mut()).zip(row(0)) {
            *a = 64 * c;
            *b = 64 * c;
        }
        if n / 2 < rows {
            for ((a, b), c) in a.iter_mut().zip(b.iter_mut()).zip(row(n / 2)) {
                *a += 64 * c;
                *b -= 64 * c;
            }
        }
    }
    let mut size = 4;
    while size <= n {
        let half = size / 2;
        let step = n / size;
        let mut odd = [[0i32; 32]; 16];
        for i in 0..half {
            let k = (2 * i + 1) * step;
            if k >= rows {
                break;
            }
            let c = row(k);
            for (j, odd) in odd[..half].iter_mut().enumerate() {
                let m = match size {
                    4 => ODD4[i][j],
                    8 => ODD8[i][j],
                    16 => ODD16[i][j],
                    _ => ODD32[i][j],
                };
                for (o, c) in odd[..columns].iter_mut().zip(c) {
                    *o += m * c;
                }
            }
        }
        // The even part stands in the first half; both halves come out of it.
        let (even, mirror) = out.split_at_mut(half);
        for j in 0..half {
            let (e, m) = (
                &mut even[j][..columns],
                &mut mirror[half - 1 - j][..columns],
            );
            for ((e, m), o) in e.iter_mut().zip(m).zip(&odd[j]) {
                let even = *e;
                *e = even + o;
                *m = even - o;
            }
        }
        size *= 2;
    }
}

/// The residual of the coefficients in `c`, whose first `rows` rows and `columns` columns are not
/// zero, in their place.
pub(super) fn inverse_dct(c: &mut Block, log2: u32, depth: u32, columns: usize, rows: usize) {
    let n = 1usize << log2;
    let mut out = [[0i32; 32]; 32];
    pass(c, &mut out, log2, columns, rows);
    // Turned on its side for the second pass.
    for (x, line) in c[..columns * n].chunks_exact_mut(n).enumerate() {
        for (v, row) in line.iter_mut().zip(&out) {
            *v = ((row[x] + 64) >> 7).clamp(-32768, 32767);
        }
    }
    pass(c, &mut out, log2, n, columns);
    let shift = 20 - depth;
    let half = 1 << (shift - 1);
    for (y, line) in c[..n * n].chunks_exact_mut(n).enumerate() {
        for (v, column) in line.iter_mut().zip(&out) {
            *v = (column[y] + half) >> shift;
        }
    }
}

/// The 4 x 4 sine transform of luma.
pub(super) fn inverse_dst(c: &mut Block, depth: u32) {
    const M: [[i32; 4]; 4] = [
        [29, 55, 74, 84],
        [74, 74, 0, -74],
        [84, -29, -74, 55],
        [55, -84, 74, -29],
    ];
    let mut turned = [0i32; 16];
    for x in 0..4 {
        for y in 0..4 {
            let sum: i32 = (0..4).map(|k| M[k][y] * c[k * 4 + x]).sum();
            turned[y * 4 + x] = ((sum + 64) >> 7).clamp(-32768, 32767);
        }
    }
    let shift = 20 - depth;
    let half = 1 << (shift - 1);
    for y in 0..4 {
        for x in 0..4 {
            let sum: i32 = (0..4).map(|k| M[k][x] * turned[y * 4 + k]).sum();
            c[y * 4 + x] = (sum + half) >> shift;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The transform as the standard writes it, a sum over the whole matrix.
    fn by_the_book(c: &Block, log2: u32, depth: u32) -> Vec<i32> {
        const COS: [i32; 33] = [
            64, 90, 90, 90, 89, 88, 87, 85, 83, 82, 80, 78, 75, 73, 70, 67, 64, 61, 57, 54, 50, 46,
            43, 38, 36, 31, 25, 22, 18, 13, 9, 4, 0,
        ];
        let n = 1usize << log2;
        let m = |k: usize, i: usize| match (k * (32 >> log2) * (2 * i + 1)) % 128 {
            a @ 0..=32 => COS[a],
            a @ 33..=64 => -COS[64 - a],
            a @ 65..=96 => -COS[a - 64],
            a => COS[128 - a],
        };
        let mut t = vec![0; n * n];
        for x in 0..n {
            for y in 0..n {
                let sum: i32 = (0..n).map(|k| m(k, y) * c[k * n + x]).sum();
                t[y * n + x] = ((sum + 64) >> 7).clamp(-32768, 32767);
            }
        }
        let shift = 20 - depth;
        let mut out = vec![0; n * n];
        for y in 0..n {
            for x in 0..n {
                let sum: i32 = (0..n).map(|k| m(k, x) * t[y * n + k]).sum();
                out[y * n + x] = (sum + (1 << (shift - 1))) >> shift;
            }
        }
        out
    }

    #[test]
    fn the_butterflies_give_what_the_matrix_gives() {
        let mut seed = 7u32;
        let mut next = || {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (seed >> 16) as i32 % 700 - 350
        };
        for log2 in 2..=5u32 {
            let n = 1usize << log2;
            for (columns, rows) in [(n, n), (4, 4), (4, n), (n, 4), (1, 1)] {
                let mut c = [0i32; 1024];
                for y in 0..rows {
                    for x in 0..columns {
                        c[y * n + x] = next();
                    }
                }
                let want = by_the_book(&c, log2, 10);
                inverse_dct(&mut c, log2, 10, columns, rows);
                assert_eq!(c[..n * n], want, "{n} with {columns} x {rows}");
            }
        }
    }
}
