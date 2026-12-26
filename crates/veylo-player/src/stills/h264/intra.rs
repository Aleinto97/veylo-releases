// The prediction of a macroblock and its parts from their neighbours (8.3); part of
// `macroblock.rs`.

impl Slice<'_> {
    /// A luma part of `n` x `n` samples whose first 4 x 4 block is (`bx`, `by`).
    fn predict_part(&mut self, bx: usize, by: usize, n: usize, mode: u8) {
        /// Where the corner stands among the neighbours: the row above goes on from it, the
        /// column to the left goes back from it.
        const O: usize = 8;
        let stride = self.pic.stride[0];
        let at = (self.y * 16 + by * 4) * stride + self.x * 16 + bx * 4;
        let depth = self.pic.depth[0];
        let plane = &mut self.pic.planes[0];
        let (left, up) = (bx > 0 || self.left, by > 0 || self.up);
        let corner = match (bx, by) {
            (0, 0) => self.up_left,
            (0, _) => self.left,
            (_, 0) => self.up,
            _ => true,
        };
        let wide = n / 4;
        let right = if bx + wide > 3 {
            by == 0 && self.up_right
        } else if by == 0 {
            self.up
        } else {
            // Made before it, in the order of the blocks.
            matches!((n, bx, by), (8, ..) | (_, 0 | 2, _) | (_, 1, 2))
        };
        let mut e = [1i32 << (depth - 1); 25];
        if up {
            let above = &plane[at - stride..];
            for (e, v) in e[O + 1..=O + n].iter_mut().zip(above) {
                *e = i32::from(*v);
            }
            if right {
                for (e, v) in e[O + 1 + n..=O + 2 * n].iter_mut().zip(&above[n..]) {
                    *e = i32::from(*v);
                }
            } else {
                let last = e[O + n];
                e[O + 1 + n..=O + 2 * n].fill(last);
            }
        }
        if left {
            for y in 0..n {
                e[O - 1 - y] = i32::from(plane[at + y * stride - 1]);
            }
        }
        if corner {
            e[O] = i32::from(plane[at - stride - 1]);
        }
        if n == 8 {
            smooth(&mut e, left, up, corner);
        }
        let g = |i: isize| e[(O as isize + i) as usize];
        let two = |a: isize, b: isize| (g(a) + g(b) + 1) >> 1;
        let three = |a: isize, b: isize, c: isize| (g(a) + 2 * g(b) + g(c) + 2) >> 2;
        let m = n as isize;
        let average = if mode == 2 {
            let above: i32 = e[O + 1..=O + n].iter().sum();
            let beside: i32 = e[O - n..O].iter().sum();
            let shift = if n == 4 { 2 } else { 3 };
            match (up, left) {
                (true, true) => (above + beside + n as i32) >> (shift + 1),
                (true, false) => (above + n as i32 / 2) >> shift,
                (false, true) => (beside + n as i32 / 2) >> shift,
                _ => 1 << (depth - 1),
            }
        } else {
            0
        };
        for y in 0..m {
            let row = &mut plane[at + y as usize * stride..][..n];
            for (x, v) in row.iter_mut().enumerate() {
                let x = x as isize;
                *v = match mode {
                    0 => g(1 + x),
                    1 => g(-1 - y),
                    2 => average,
                    3 if x == m - 1 && y == m - 1 => three(2 * m - 1, 2 * m, 2 * m),
                    3 => three(x + y + 1, x + y + 2, x + y + 3),
                    4 => three(x - y - 1, x - y, x - y + 1),
                    5 => {
                        let i = x - (y >> 1);
                        match 2 * x - y {
                            -1 => three(-1, 0, 1),
                            z if z < 0 => {
                                let k = y - 2 * x - 1;
                                three(-k - 1, -k, 1 - k)
                            }
                            z if z & 1 == 0 => two(i, i + 1),
                            _ => three(i - 1, i, i + 1),
                        }
                    }
                    6 => {
                        let i = y - (x >> 1);
                        match 2 * y - x {
                            -1 => three(-1, 0, 1),
                            z if z < 0 => {
                                let k = x - 2 * y - 1;
                                three(k + 1, k, k - 1)
                            }
                            z if z & 1 == 0 => two(-i, -i - 1),
                            _ => three(1 - i, -i, -i - 1),
                        }
                    }
                    7 => {
                        let i = x + (y >> 1);
                        if y & 1 == 0 {
                            two(i + 1, i + 2)
                        } else {
                            three(i + 1, i + 2, i + 3)
                        }
                    }
                    _ => {
                        let i = y + (x >> 1);
                        match x + 2 * y {
                            z if z > 2 * m - 3 => g(-m),
                            z if z == 2 * m - 3 => three(1 - m, -m, -m),
                            z if z & 1 == 0 => two(-i - 1, -i - 2),
                            _ => three(-i - 1, -i - 2, -i - 3),
                        }
                    }
                } as u16;
            }
        }
    }

    /// The luma of a whole macroblock, or one of its chroma planes. `mode`: 0 down from above, 1
    /// across from the left, 2 the average, 3 a slope.
    fn predict_whole(&mut self, c: usize, mode: u32) {
        let n = if c == 0 { 16 } else { 8 };
        let stride = self.pic.stride[c];
        let at = self.y * n * stride + self.x * n;
        let depth = self.pic.depth[usize::from(c > 0)];
        let middle = 1i32 << (depth - 1);
        let plane = &mut self.pic.planes[c];
        let (mut above, mut beside) = ([middle; 16], [middle; 16]);
        if self.up {
            for (a, v) in above[..n].iter_mut().zip(&plane[at - stride..]) {
                *a = i32::from(*v);
            }
        }
        if self.left {
            for (y, b) in beside[..n].iter_mut().enumerate() {
                *b = i32::from(plane[at + y * stride - 1]);
            }
        }
        let rows = plane[at..].chunks_mut(stride).take(n);
        match mode {
            0 => {
                for row in rows {
                    for (v, a) in row.iter_mut().zip(&above[..n]) {
                        *v = *a as u16;
                    }
                }
            }
            1 => {
                for (row, b) in rows.zip(beside) {
                    row[..n].fill(b as u16);
                }
            }
            2 => {
                // Luma has one average, chroma one for each 4 x 4 block.
                let part: usize = if c == 0 { 16 } else { 4 };
                let shift = part.trailing_zeros();
                let half = part as i32 / 2;
                let sum = |edge: &[i32; 16], from: usize| -> i32 {
                    edge[from..from + part].iter().sum()
                };
                let mut averages = [[0i32; 4]; 4];
                for (y, line) in averages[..n / part].iter_mut().enumerate() {
                    for (x, v) in line[..n / part].iter_mut().enumerate() {
                        let a = self.up.then(|| sum(&above, x * part));
                        let b = self.left.then(|| sum(&beside, y * part));
                        // Off the diagonal the nearer edge alone counts.
                        let (a, b) = match (x > 0, y > 0) {
                            (true, false) if a.is_some() => (a, None),
                            (false, true) if b.is_some() => (None, b),
                            _ => (a, b),
                        };
                        *v = match (a, b) {
                            (Some(a), Some(b)) => (a + b + 2 * half) >> (shift + 1),
                            (Some(v), None) | (None, Some(v)) => (v + half) >> shift,
                            _ => middle,
                        };
                    }
                }
                for (y, row) in rows.enumerate() {
                    for (x, v) in row[..n].iter_mut().enumerate() {
                        *v = averages[y / part][x / part] as u16;
                    }
                }
            }
            _ => {
                let corner = if self.up_left {
                    i32::from(plane[at - stride - 1])
                } else {
                    middle
                };
                let half = n / 2;
                let lean = |edge: &[i32; 16]| -> i32 {
                    let sum: i32 = (0..half)
                        .map(|k| {
                            let near = if half > k + 1 { edge[half - 2 - k] } else { corner };
                            (k as i32 + 1) * (edge[half + k] - near)
                        })
                        .sum();
                    if n == 16 {
                        (5 * sum + 32) >> 6
                    } else {
                        (34 * sum + 32) >> 6
                    }
                };
                let (across, down) = (lean(&above), lean(&beside));
                let base = 16 * (above[n - 1] + beside[n - 1]) + 16;
                let top = (1 << depth) - 1;
                for (y, row) in plane[at..].chunks_mut(stride).take(n).enumerate() {
                    for (x, v) in row[..n].iter_mut().enumerate() {
                        let x = across * (x as i32 + 1 - half as i32);
                        let y = down * (y as i32 + 1 - half as i32);
                        *v = ((base + x + y) >> 5).clamp(0, top) as u16;
                    }
                }
            }
        }
    }
}

/// The neighbours of an 8 x 8 part, smoothed before use (8.3.2.2.1); the corner at 8.
fn smooth(e: &mut [i32; 25], left: bool, up: bool, corner: bool) {
    let p = *e;
    let mix = |a: usize, b: usize, c: usize| (p[a] + 2 * p[b] + p[c] + 2) >> 2;
    if up {
        e[9] = if corner { mix(8, 9, 10) } else { mix(9, 9, 10) };
        for (i, e) in e.iter_mut().enumerate().take(24).skip(10) {
            *e = mix(i - 1, i, i + 1);
        }
        e[24] = mix(23, 24, 24);
    }
    if corner {
        e[8] = match (up, left) {
            (true, true) => mix(9, 8, 7),
            (true, false) => mix(8, 8, 9),
            (false, true) => mix(8, 8, 7),
            _ => p[8],
        };
    }
    if left {
        e[7] = if corner { mix(8, 7, 6) } else { mix(7, 7, 6) };
        for (i, e) in e.iter_mut().enumerate().take(7).skip(1) {
            *e = mix(i - 1, i, i + 1);
        }
        e[0] = mix(1, 0, 0);
    }
}
