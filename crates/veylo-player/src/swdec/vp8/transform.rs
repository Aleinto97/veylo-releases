//! What coefficients add to a square (section 14).

/// (Everything on the way is kept in 16 bits.)
fn part(v: i16, by: i32) -> i32 {
    (i32::from(v) * by) >> 16
}
/// One step of the transform of four numbers: the two with even places and the two others are turned, and
/// their sums and differences make four.
#[inline(always)]
fn four([a, b, c, d]: [i16; 4]) -> [i32; 4] {
    /// The square root of two times the cosine and the sine of an eighth of a half turn, in parts of
    /// `2^16`; and one less.
    const COS_LESS_ONE: i32 = 20_091;
    const SIN: i32 = 35_468;
    let (sum, less) = (i32::from(a) + i32::from(c), i32::from(a) - i32::from(c));
    let one = part(b, SIN) - (i32::from(d) + part(d, COS_LESS_ONE));
    let other = i32::from(b) + part(b, COS_LESS_ONE) + part(d, SIN);
    [sum + other, less + one, less - one, sum - other]
}
/// Adds a block to the picture, from the first sample of `out` on. `many`: how many coefficients may be
/// something.
pub(super) fn add(c: &[i16; 16], many: u8, out: &mut [u8], stride: usize) {
    if many < 2 {
        let more = (i32::from(c[0]) + 4) >> 3;
        for line in out.chunks_mut(stride).take(4) {
            for out in &mut line[..4] {
                *out = (i32::from(*out) + more).clamp(0, 255) as u8;
            }
        }
        return;
    }
    let mut half = [[0i16; 4]; 4];
    for x in 0..4 {
        let made = four([c[x], c[x + 4], c[x + 8], c[x + 12]]);
        for (half, v) in half.iter_mut().zip(made) {
            half[x] = v as i16;
        }
    }
    for (line, half) in out.chunks_mut(stride).zip(half) {
        for (out, more) in line[..4].iter_mut().zip(four(half)) {
            *out = (i32::from(*out) + ((more + 4) >> 3)).clamp(0, 255) as u8;
        }
    }
}
/// The first coefficients of the sixteen blocks of luma, out of those of their own block.
pub(super) fn first_ones(c: &[i16; 16]) -> [i16; 16] {
    let step = |[a, b, c, d]: [i32; 4]| {
        let ([e, h], [f, g]) = ([a + d, a - d], [b + c, b - c]);
        [e + f, g + h, e - f, h - g]
    };
    let mut half = [0i16; 16];
    for x in 0..4 {
        let made = step([c[x], c[x + 4], c[x + 8], c[x + 12]].map(i32::from));
        for (y, v) in made.into_iter().enumerate() {
            half[y * 4 + x] = v as i16;
        }
    }
    let mut out = [0; 16];
    for (out, half) in out
        .as_chunks_mut::<4>()
        .0
        .iter_mut()
        .zip(half.as_chunks::<4>().0)
    {
        *out = step(half.map(i32::from)).map(|v| ((v + 3) >> 3) as i16);
    }
    out
}
