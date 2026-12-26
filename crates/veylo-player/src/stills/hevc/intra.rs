// The prediction of a block from its neighbours (8.4.4.2); part of `tree.rs`.

impl Tree<'_> {
    fn predict(&mut self, c: usize, x: usize, y: usize, log2: u32, mode: u8) {
        use super::tables::{ANGLE, INVERSE_ANGLE};
        let n = 1usize << log2;
        let half = usize::from(c > 0);
        let stride = self.pic.stride[c];
        let (w, h) = (self.pic.width >> half, self.pic.height >> half);
        let at = y * stride + x;
        let depth = self.pic.depth_of(c);
        // The samples around it, from the lowest on the left (0) over the corner (2n) to the
        // farthest on the right (4n).
        let mut r = [0i32; 129];
        let mut known = [false; 33];
        // Neighbours are here or not by 4 x 4 luma blocks.
        let step = 4 >> half;
        let runs = 2 * n / step;
        let plane = &self.pic.planes[c];
        let mut any = false;
        if x > 0 {
            for i in 0..runs {
                let top = y + i * step;
                if top < h && self.seen((x - 1) << half, top << half) {
                    for k in 0..step {
                        r[2 * n - 1 - i * step - k] =
                            i32::from(plane[at + (i * step + k) * stride - 1]);
                    }
                    known[runs - 1 - i] = true;
                    any = true;
                }
            }
        }
        let mut corner = false;
        if y > 0 {
            if x > 0 && self.seen((x - 1) << half, (y - 1) << half) {
                r[2 * n] = i32::from(plane[at - stride - 1]);
                corner = true;
                any = true;
            }
            for i in 0..runs {
                let left = x + i * step;
                if left < w && self.seen(left << half, (y - 1) << half) {
                    let above = &plane[at - stride + i * step..][..step];
                    for (r, v) in r[2 * n + 1 + i * step..].iter_mut().zip(above) {
                        *r = i32::from(*v);
                    }
                    known[runs + i] = true;
                    any = true;
                }
            }
        }
        let count = 4 * n + 1;
        if !any {
            r[..count].fill(1 << (depth - 1));
        } else {
            // What is not there takes the value before it, the first ones that of the first there.
            let start = |i: usize| if i < runs { i * step } else { i * step + 1 };
            if !known[0] {
                let first = (0..2 * runs).find(|&i| known[i]);
                let first = match first {
                    Some(i) if i < runs => start(i),
                    _ if corner => 2 * n,
                    Some(i) => start(i),
                    None => 2 * n,
                };
                r[0] = r[first];
            }
            let mut before = r[0];
            for (i, known) in known.iter().take(2 * runs).enumerate() {
                if i == runs {
                    if corner {
                        before = r[2 * n];
                    } else {
                        r[2 * n] = before;
                    }
                }
                let s = start(i);
                if *known {
                    before = r[s + step - 1];
                } else {
                    r[s..s + step].fill(before);
                }
            }
        }
        if c == 0 && mode != 1 && n != 4 {
            let far = (i32::from(mode) - 26).abs().min((i32::from(mode) - 10).abs());
            let least = match n {
                8 => 7,
                16 => 1,
                _ => 0,
            };
            // Planar (mode 0) is far from both.
            if far > least {
                self.smooth(&mut r, n, depth);
            }
        }

        let top = (1 << depth) - 1;
        let out = &mut self.pic.planes[c][at..];
        let corner = r[2 * n];
        let (left, above) = (|i: usize| r[2 * n - 1 - i], &r[2 * n + 1..]);
        match mode {
            0 => {
                let (right, low) = (above[n], r[n - 1]);
                for (j, row) in out.chunks_mut(stride).take(n).enumerate() {
                    let l = left(j);
                    for (i, (v, a)) in row[..n].iter_mut().zip(above).enumerate() {
                        let sum = (n - 1 - i) as i32 * l
                            + (i + 1) as i32 * right
                            + (n - 1 - j) as i32 * a
                            + (j + 1) as i32 * low
                            + n as i32;
                        *v = (sum >> (log2 + 1)) as u16;
                    }
                }
            }
            1 => {
                let sum: i32 = (0..n).map(|i| above[i] + left(i)).sum();
                let dc = (sum + n as i32) >> (log2 + 1);
                for row in out.chunks_mut(stride).take(n) {
                    row[..n].fill(dc as u16);
                }
                if c == 0 && n < 32 {
                    out[0] = ((left(0) + 2 * dc + above[0] + 2) >> 2) as u16;
                    for i in 1..n {
                        out[i] = ((above[i] + 3 * dc + 2) >> 2) as u16;
                        out[i * stride] = ((left(i) + 3 * dc + 2) >> 2) as u16;
                    }
                }
            }
            _ => {
                let angle = i32::from(ANGLE[usize::from(mode)]);
                let down = mode >= 18;
                // Along the edge the angle starts from, the corner at 32; before it the other
                // edge, as seen along the angle.
                let mut line = [0i32; 32 + 66];
                let along = |k: usize| if down { r[2 * n + k] } else { r[2 * n - k] };
                let far = if angle < 0 { n } else { 2 * n };
                for (k, v) in line[32..=32 + far].iter_mut().enumerate() {
                    *v = along(k);
                }
                let last = (n as i32 * angle) >> 5;
                if last < -1 {
                    let inverse = i32::from(INVERSE_ANGLE[usize::from(mode) - 11]);
                    for k in last..0 {
                        let t = ((k * inverse + 128) >> 8) as usize;
                        line[(32 + k) as usize] = if down { r[2 * n - t] } else { r[2 * n + t] };
                    }
                }
                for a in 0..n {
                    let place = (a as i32 + 1) * angle;
                    let part = place & 31;
                    let from = (33 + (place >> 5)) as usize;
                    let near = &line[from..from + n + 1];
                    let made = near
                        .windows(2)
                        .map(|v| (((32 - part) * v[0] + part * v[1] + 16) >> 5) as u16);
                    if down {
                        for (v, m) in out[a * stride..].iter_mut().zip(made) {
                            *v = m;
                        }
                    } else {
                        for (i, m) in made.enumerate() {
                            out[i * stride + a] = m;
                        }
                    }
                }
                // Straight along an edge, the other one still shines through a little.
                if c == 0 && n < 32 && mode == 26 {
                    for i in 0..n {
                        let v = above[0] + ((left(i) - corner) >> 1);
                        out[i * stride] = v.clamp(0, top) as u16;
                    }
                } else if c == 0 && n < 32 && mode == 10 {
                    for i in 0..n {
                        let v = left(0) + ((above[i] - corner) >> 1);
                        out[i] = v.clamp(0, top) as u16;
                    }
                }
            }
        }
    }

    /// The neighbours smoothed before use (8.4.4.2.3).
    fn smooth(&self, r: &mut [i32; 129], n: usize, depth: u32) {
        let (low, corner, right) = (r[0], r[2 * n], r[4 * n]);
        let flat = |end: i32, middle: i32| (corner + end - 2 * middle).abs() < 1 << (depth - 5);
        if self.sps.strong_intra_smoothing_enabled_flag
            && n == 32
            && flat(right, r[3 * n])
            && flat(low, r[n])
        {
            for i in 1..64 {
                let k = i as i32;
                r[64 - i] = ((64 - k) * corner + k * low + 32) >> 6;
                r[64 + i] = ((64 - k) * corner + k * right + 32) >> 6;
            }
            return;
        }
        let mut before = r[0];
        for i in 1..4 * n {
            let v = r[i];
            r[i] = (before + 2 * v + r[i + 1] + 2) >> 2;
            before = v;
        }
    }
}
