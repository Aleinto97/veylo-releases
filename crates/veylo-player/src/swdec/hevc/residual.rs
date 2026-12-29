//! The coefficients of a block (7.3.8.11), and what they add to it (8.6).

use std::ops::Range;

use super::contexts::*;
use super::picture::{Damaged, Done, Kind, Maker};
use super::tables::{place_at, sub_block_at, sub_blocks, LEVEL_SCALE, SCAN4, SIG_CTX};
use super::transform::{add, add_all, inverse_cosine, inverse_sine, only_first, Block, Wide};
use crate::bitstream::cabac::{Cabac, AHEAD};

/// What was read of a block.
struct Read {
    /// Only so many columns and rows of it are not zero.
    columns: usize,
    rows: usize,
    /// There is nothing but the first coefficient.
    alone: bool,
    /// It is not transformed, only made larger.
    skipped: bool,
    /// Each sample adds to the one above it (true), or to the one before it.
    summed: Option<bool>,
}

/// What the levels of a block become coefficients with (8.6.3).
struct Scale<'a> {
    by: i32,
    down: u32,
    most: i32,
    factors: Option<&'a [u8]>,
    /// Without factors of its own (all are 16) most of it fits a register of any processor.
    small: bool,
}
impl Scale<'_> {
    #[inline(always)]
    fn of(&self, v: i32, place: usize) -> i32 {
        if self.small && v.unsigned_abs() < 1 << 13 {
            let v = (v * self.by + (1 << (self.down - 5))) >> (self.down - 4);
            return v.clamp(-self.most - 1, self.most);
        }
        let factor = self.factors.map_or(16, |f| i64::from(f[place]));
        let v = i64::from(v) * factor * i64::from(self.by) + (1 << (self.down - 1));
        let most = i64::from(self.most);
        (v >> self.down).clamp(-most - 1, most) as i32
    }
}

/// How much larger a level is than what was said of it so far (9.3.3.11).
#[inline(always)]
fn level_beyond(cabac: &mut Cabac, rice: u32) -> Done<i32> {
    // The ones it begins with, a zero, and so many bits: mostly all of it lies ahead at once.
    let ahead = cabac.ahead();
    let ones = (ahead << (32 - AHEAD)).leading_ones();
    let (bits, base) = match ones {
        0..=3 => (rice, ones << rice),
        4.. => (ones - 3 + rice, ((1u32 << (ones.min(20) - 3)) + 2) << rice),
    };
    if ones + 1 + bits <= AHEAD {
        let all = ones + 1 + bits;
        cabac.skip(ahead, all);
        let more = (ahead >> (AHEAD - all)) & ((1 << bits) - 1);
        return Ok(base.wrapping_add(more).min(1 << 20) as i32);
    }
    let mut ones = 0;
    while cabac.bypass() {
        ones += 1;
        if ones > 19 {
            return Err(Damaged);
        }
    }
    let (bits, base) = match ones {
        0..=3 => (rice, ones << rice),
        _ => (ones - 3 + rice, ((1u32 << (ones - 3)) + 2) << rice),
    };
    let more = cabac.bypass_bits(bits.min(28));
    Ok(base.wrapping_add(more).min(1 << 20) as i32)
}
/// The same with more precision: `range` bits hold any level (9.3.3.4).
fn level_beyond_limited(cabac: &mut Cabac, rice: u32, range: u32) -> i32 {
    let mut ones = 0;
    while ones < 4 && cabac.bypass() {
        ones += 1;
    }
    if ones < 4 {
        return ((ones << rice) + cabac.bypass_bits(rice.min(24))) as i32;
    }
    let most = 28 - range;
    let mut more = 0;
    while more < most && cabac.bypass() {
        more += 1;
    }
    let bits = if more == most { range } else { more + rice + 1 };
    let base = (((1u32 << more) - 1) << (rice + 1)).wrapping_add(4 << rice);
    let more = cabac.bypass_bits(bits.min(30));
    base.wrapping_add(more).min(1 << 30) as i32
}

impl<K: Kind> Maker<'_, K> {
    /// Reads a block and adds what it holds to the prediction. `keep`: what luma adds is wanted for
    /// chroma as well.
    pub fn residual(
        &mut self,
        c: usize,
        at: (usize, usize),
        log2: u32,
        mode: u8,
        keep: bool,
    ) -> Done {
        let n = 1usize << log2;
        let read = self.read_block(c, log2, mode)?;
        let by = self.rounding(c);
        let (out, stride) = (self.first(c, at), self.stride[c]);
        let top = self.top[usize::from(c > 0)];
        let own = &mut *self.own;
        let block = &mut *own.coefficients;
        let plain = self.cu.bypass || read.skipped || read.summed.is_some();
        if read.alone && !plain && !keep && !(c == 0 && n == 4 && self.cu.still) {
            let all = only_first(block[0], by);
            block[0] = K::T::default();
            add_all(&mut own.now[c][out..], stride, n, all, top);
            return Ok(());
        }
        self.transform(c, log2, &read);
        let own = &mut *self.own;
        add(&mut own.now[c][out..], stride, n, &own.coefficients, top);
        if keep {
            own.luma[..n * n].copy_from_slice(&own.coefficients[..n * n]);
        }
        own.coefficients[..n * n].fill(K::T::default());
        Ok(())
    }
    /// The same for chroma that adds `scale` eighths of what luma does, too.
    pub fn residual_like(
        &mut self,
        c: usize,
        at: (usize, usize),
        log2: u32,
        mode: u8,
        scale: i32,
    ) -> Done {
        if scale == 0 {
            return self.residual(c, at, log2, mode, false);
        }
        let read = self.read_block(c, log2, mode)?;
        self.transform(c, log2, &read);
        self.liken(log2, scale);
        self.add_all_of(c, at, log2);
        Ok(())
    }
    /// And for one that has nothing but that.
    pub fn only_like(&mut self, c: usize, at: (usize, usize), log2: u32, scale: i32) {
        self.liken(log2, scale);
        self.add_all_of(c, at, log2);
    }
    fn liken(&mut self, log2: u32, scale: i32) {
        let depth = self.depth;
        let own = &mut *self.own;
        let all = 1usize << (2 * log2);
        for (v, luma) in own.coefficients[..all].iter_mut().zip(&own.luma[..all]) {
            let luma = (i64::from(luma.get()) << depth[1]) >> depth[0];
            *v = K::T::of(v.get() + ((i64::from(scale) * luma) >> 3) as i32);
        }
    }
    fn add_all_of(&mut self, c: usize, at: (usize, usize), log2: u32) {
        let n = 1usize << log2;
        let (out, stride) = (self.first(c, at), self.stride[c]);
        let top = self.top[usize::from(c > 0)];
        let own = &mut *self.own;
        add(&mut own.now[c][out..], stride, n, &own.coefficients, top);
        own.coefficients[..n * n].fill(K::T::default());
    }
    /// The first sample of a block in its plane.
    fn first(&self, c: usize, (x, line): (usize, usize)) -> usize {
        (line + 1) * self.stride[c] + x
    }
    /// The bits that hold any coefficient, but for the sign.
    fn range(&self, c: usize) -> u32 {
        match self.sps.extended_precision_processing_flag {
            true => (self.depth[usize::from(c > 0)] + 6).max(15),
            false => 15,
        }
    }
    /// By how much the last sums of a transform are divided, and the largest coefficient.
    fn rounding(&self, c: usize) -> (u32, i32) {
        let least = match self.sps.extended_precision_processing_flag {
            true => 11,
            false => 0,
        };
        let down = 20u32.saturating_sub(self.depth[usize::from(c > 0)]);
        (down.max(least), (1 << self.range(c)) - 1)
    }

    /// From the coefficients of a block to what they add.
    fn transform(&mut self, c: usize, log2: u32, read: &Read) {
        let n = 1usize << log2;
        let by = self.rounding(c);
        let block = &mut *self.own.coefficients;
        let turned = self.sps.transform_skip_rotation_enabled_flag && n == 4 && self.cu.still;
        if self.cu.bypass || read.skipped {
            if turned {
                block[..16].reverse();
            }
            if read.skipped {
                let (up, down) = (5 + log2, by.0);
                for v in &mut block[..n * n] {
                    let all = (i64::from(v.get()) << up) + (1 << (down - 1));
                    *v = K::T::of((all >> down).clamp(-1 << 30, 1 << 30) as i32);
                }
            }
            sum_up::<K::T>(block, n, read.summed);
        } else if c == 0 && n == 4 && self.cu.still {
            inverse_sine(block, by);
        } else {
            inverse_cosine(block, log2, (read.columns, read.rows), by);
        }
    }

    /// Reads the coefficients of a block into the room for them, which is all zeros.
    fn read_block(&mut self, c: usize, log2: u32, mode: u8) -> Done<Read> {
        if self.more {
            self.read_block_of::<true>(c, log2, mode)
        } else {
            self.read_block_of::<false>(c, log2, mode)
        }
    }
    /// `MORE`: the stream may have what only professional cameras' profiles do.
    fn read_block_of<const MORE: bool>(&mut self, c: usize, log2: u32, mode: u8) -> Done<Read> {
        let (sps, pps, plan) = (self.sps, self.pps, self.plan);
        let n = 1usize << log2;
        let chroma = usize::from(c > 0);
        let (still, bypass) = (self.cu.still, self.cu.bypass);
        let range = if MORE { self.range(c) } else { 15 };
        // (Kept in registers meanwhile.)
        let mut cabac = self.reader.cabac;
        let ctx = &mut self.reader.ctx;
        let rices = &mut self.reader.rice;

        let most_skipped = match MORE {
            true => pps.log2_max_transform_skip_block_size_minus2.min(3) + 2,
            false => 2,
        };
        let skipped = pps.transform_skip_enabled_flag
            && !bypass
            && log2 <= most_skipped
            && cabac.bin(&mut ctx[TRANSFORM_SKIP + chroma]);
        let mut summed = None;
        if MORE && (skipped || bypass) {
            if still {
                let straight = mode == 10 || mode == 26;
                summed = (sps.implicit_rdpcm_enabled_flag && straight).then_some(mode == 26);
            } else if sps.explicit_rdpcm_enabled_flag && cabac.bin(&mut ctx[RDPCM + chroma]) {
                summed = Some(cabac.bin(&mut ctx[RDPCM_DIR + chroma]));
            }
        }

        // The last coefficient.
        let (offset, shift) = if c == 0 {
            (3 * (log2 - 2) + ((log2 - 1) >> 2), (log2 + 1) >> 2)
        } else {
            (15, log2 - 2)
        };
        let most = (log2 << 1) - 1;
        let mut last = [0u32; 2];
        for (v, base) in last.iter_mut().zip([LAST_X_PREFIX, LAST_Y_PREFIX]) {
            while *v < most && cabac.bin(&mut ctx[base + (offset + (*v >> shift)) as usize]) {
                *v += 1;
            }
        }
        for v in &mut last {
            if *v > 3 {
                let bits = (*v >> 1) - 1;
                *v = (1 << bits) * (2 + (*v & 1)) + cabac.bypass_bits(bits);
            }
        }
        let small = log2 == 2 || log2 == 3 && (c == 0 || self.halved == [0; 2]);
        let scan = match mode {
            6..=14 if still && small => 2,
            22..=30 if still && small => 1,
            _ => 0,
        };
        let [lx, ly] = match scan {
            2 => [last[1], last[0]],
            _ => last,
        };
        let blocks = sub_blocks(log2, scan);
        let places = &SCAN4[scan];
        let last_block = sub_block_at(log2, scan, lx >> 2, ly >> 2);
        let last_place = place_at(scan, lx, ly);

        let depth = self.depth[chroma];
        let qp = self.cu.qps[c].max(0);
        let by = LEVEL_SCALE[(qp % 6) as usize] << (qp / 6);
        let down = depth + log2 + 10 - range;
        let factors = plan
            .factors
            .as_ref()
            .filter(|_| !(skipped && n > 4))
            .map(|f| f.of(!still, c, log2));
        let scale = Scale {
            by,
            down,
            most: (1 << range) - 1,
            factors,
            small: factors.is_none() && by < 1 << 17 && down > 4,
        };
        let coefficients = &mut *self.own.coefficients;

        // Whether the contexts are those for blocks without a transform.
        let apart = MORE && sps.transform_skip_context_enabled_flag && (skipped || bypass);
        let adapts = MORE && sps.persistent_rice_adaptation_enabled_flag;
        let limited = MORE && sps.extended_precision_processing_flag;
        let aligned = MORE && sps.cabac_bypass_alignment_enabled_flag;
        let kind = 2 * usize::from(c == 0) + usize::from(skipped || bypass);
        let hides = pps.sign_data_hiding_enabled_flag && !bypass && summed.is_none();

        // Which sub-blocks hold something, a row and a column to spare: a bit for each column.
        let mut coded = [0u8; 9];
        let mut greater = 1usize;
        let (mut columns, mut rows) = (0, 0);
        let sig = SIG_COEFF + chroma * 27;
        for i in (0..=last_block).rev() {
            let (bx, by) = (usize::from(blocks[i].0), usize::from(blocks[i].1));
            let right = usize::from(coded[by] >> 1 >> bx & 1);
            let below = usize::from(coded[by + 1] >> bx & 1);
            let told = i < last_block && i > 0;
            if told {
                let ctx = &mut ctx[CODED_SUB_BLOCK + chroma * 2 + (right | below)];
                if !cabac.bin(ctx) {
                    continue;
                }
            }
            coded[by] |= 1 << bx;
            // With nothing else in a sub-block that holds something, it is its first place.
            let mut set = 0u32;
            let mut from = 16;
            if i == last_block {
                set = 1 << last_place;
                from = last_place;
            }
            if from > 0 {
                // The first place has a context of its own in the first sub-block.
                let (near, base, first) = if apart {
                    (&[0u8; 16], sig + if c == 0 { 42 } else { 16 }, None)
                } else if log2 == 2 {
                    (&SIG_CTX[scan][4], sig, None)
                } else {
                    let area = match (c, log2) {
                        (0, 3) => usize::from(i > 0) * 3 + if scan == 0 { 9 } else { 15 },
                        (0, _) => usize::from(i > 0) * 3 + 21,
                        (_, 3) => 9,
                        _ => 12,
                    };
                    let near = &SIG_CTX[scan][right | below << 1];
                    (near, sig + area, (i == 0).then_some(sig))
                };
                // Mostly many in a row have the same context: all of them where both neighbours hold
                // something, and two stretches of the common scan where neither does.
                let run =
                    |cabac: &mut Cabac, ctx: &mut Contexts, places: Range<usize>, near: usize| {
                        let many = places.len() as u32;
                        cabac.bins(&mut ctx[base + near], many) << places.start
                    };
                match (right | below << 1, scan) {
                    _ if apart => set |= run(&mut cabac, ctx, 1..from, 0),
                    (3, _) if log2 > 2 => set |= run(&mut cabac, ctx, 1..from, 2),
                    (0, 0) if log2 > 2 => {
                        if from > 6 {
                            set |= run(&mut cabac, ctx, 6..from, 0);
                        }
                        set |= run(&mut cabac, ctx, 1..from.min(6), 1);
                    }
                    _ => {
                        for place in (1..from).rev() {
                            let ctx = &mut ctx[base + usize::from(near[place & 15])];
                            set |= u32::from(cabac.bin(ctx)) << place;
                        }
                    }
                }
                if told && set == 0 {
                    set = 1;
                } else {
                    let ctx = &mut ctx[first.unwrap_or(base + usize::from(near[0]))];
                    set |= u32::from(cabac.bin(ctx));
                }
            }
            if set == 0 {
                continue;
            }

            // The levels, from the last place to the first: which of the first eight are above one (the
            // first in the highest bit), and whether the first of those is above two.
            let count = set.count_ones() as usize;
            let group = usize::from(i > 0 && c == 0) * 2 + usize::from(greater == 0);
            let one = GT1 + chroma * 16 + group * 4;
            let flags = count.min(8) as u32;
            let mut above = 0u32;
            greater = 1;
            for k in 0..flags {
                if cabac.bin(&mut ctx[one + greater]) {
                    // From here on all have the first context.
                    let rest = flags - k - 1;
                    above = (1 << rest | cabac.bins(&mut ctx[one], rest)) << (32 - flags);
                    greater = 0;
                    break;
                }
                greater = (greater + 1).min(3);
            }
            let first_above = above.leading_zeros() as usize;
            let above_two = above != 0 && cabac.bin(&mut ctx[GT2 + chroma * 4 + group]);
            let escapes = count > 8 || above_two || above.count_ones() > 1;
            let (highest, lowest) = (31 - set.leading_zeros(), set.trailing_zeros());
            let hidden = hides && highest - lowest > 3;
            if aligned && escapes {
                cabac.align();
            }
            let told_signs = count as u32 - u32::from(hidden);
            // (The first one in the highest bit.)
            let mut signs = cabac.bypass_bits(told_signs) << (32 - told_signs);
            let mut rice = if adapts {
                u32::from(rices[kind]) / 4
            } else {
                0
            };
            let mut first_beyond = adapts;
            let mut sum = 0;
            for k in 0..count {
                let mut v = 1 + (above >> 31) as i32;
                above <<= 1;
                let mut most = if k < 8 { 2 } else { 1 };
                if k == first_above {
                    v += i32::from(above_two);
                    most = 3;
                }
                if v == most {
                    let beyond = if limited {
                        level_beyond_limited(&mut cabac, rice, range)
                    } else {
                        level_beyond(&mut cabac, rice)?
                    };
                    v += beyond;
                    if v > 3 << rice {
                        rice = (rice + 1).min(if adapts { 28 } else { 4 });
                    }
                    if std::mem::take(&mut first_beyond) {
                        let stat = &mut rices[kind];
                        let at = u32::from(*stat) / 4;
                        if beyond >= 3 << at {
                            *stat += 1;
                        } else if 2 * beyond < 1 << at && *stat > 0 {
                            *stat -= 1;
                        }
                    }
                }
                sum += v;
                let place = 31 - set.leading_zeros();
                set &= !(1 << place);
                let mut negative = signs >> 31 == 1;
                signs <<= 1;
                if hidden && k + 1 == count {
                    negative = sum & 1 == 1;
                }
                let v = if negative { -v } else { v };
                let (px, py) = places[place as usize & 15];
                let at = (by * 4 + usize::from(py)) * n + bx * 4 + usize::from(px);
                let v = if bypass { v } else { scale.of(v, at) };
                coefficients[at & 1023] = K::T::of(v);
            }
            columns = columns.max(bx * 4 + 4);
            rows = rows.max(by * 4 + 4);
        }
        self.reader.cabac = cabac;
        Ok(Read {
            columns,
            rows,
            alone: last_block == 0 && last_place == 0,
            skipped,
            summed,
        })
    }
}

/// Each sample adds to the one before it, or to the one above (8.6.5).
fn sum_up<T: Wide>(block: &mut Block<T>, n: usize, down: Option<bool>) {
    let add = |a: T, b: T| T::of(a.get().saturating_add(b.get()));
    match down {
        None => {}
        Some(true) => {
            for i in n..n * n {
                block[i] = add(block[i], block[i - n]);
            }
        }
        Some(false) => {
            for row in block[..n * n].chunks_exact_mut(n) {
                for x in 1..n {
                    row[x] = add(row[x], row[x - 1]);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::robust::Rng;

    /// Read all at once, a level is what it is when read bit by bit; and so are bins side by side.
    #[test]
    fn levels_are_the_same_however_they_are_read() {
        fn by_bits(cabac: &mut Cabac, rice: u32) -> Option<i32> {
            let mut ones = 0u32;
            while cabac.bypass() {
                ones += 1;
                if ones > 19 {
                    return None;
                }
            }
            let mut read = |n: u32| (0..n).fold(0u32, |v, _| v << 1 | u32::from(cabac.bypass()));
            Some(match ones {
                0..=3 => (ones << rice) + read(rice),
                _ => (((1 << (ones - 3)) + 2) << rice) + read(ones - 3 + rice),
            } as i32)
        }
        let mut rng = Rng(3);
        for round in 0..400 {
            let mut data = vec![0u8; 400];
            // (Many ones in a row now and then, for long prefixes.)
            data.fill_with(|| match rng.below(3 + round % 5) {
                0 => 0xff,
                _ => rng.next() as u8,
            });
            data[0] &= 0x7f;
            let (mut one, mut two) = (Cabac::new(&data, 0), Cabac::new(&data, 0));
            let mut states = [[17u8, 90], [17, 90]];
            for _ in 0..300 {
                let rice = rng.below(5) as u32;
                let (a, b) = (level_beyond(&mut one, rice).ok(), by_bits(&mut two, rice));
                assert_eq!(a, b.map(|b| b.min(1 << 20)), "{rice}");
                if a.is_none() {
                    break;
                }
                let n = rng.below(17) as u32;
                let bins = (0..n).fold(0, |v, _| v << 1 | u32::from(two.bypass()));
                assert_eq!(one.bypass_bits(n), bins, "{n}");
                let which = rng.below(2);
                assert_eq!(
                    one.bin(&mut states[0][which]),
                    two.bin(&mut states[1][which])
                );
                if one.overrun() {
                    break;
                }
            }
        }
    }
}
