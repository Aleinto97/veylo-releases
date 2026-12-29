//! How a block is taken from other pictures: from which ones, how far it is moved, and what the blocks
//! around it and the last picture say of that (6.4.16 to 6.5).

use super::boolean::Bools;
use super::odds::*;
use super::read::*;
use super::tables::*;

/// What is above a block, and what is to the left of it.
pub(super) type Beside = (Option<Moved>, Option<Moved>);

/// Motions found so far.
#[derive(Default)]
struct Found {
    far: [Far; 2],
    many: usize,
}
impl Found {
    fn add(&mut self, far: Far) {
        if self.many == 0 || self.many == 1 && far != self.far[0] {
            self.far[self.many] = far;
            self.many += 1;
        }
    }
}
/// Fine steps are for short ways only.
fn short(far: Far) -> bool {
    far.iter().all(|v| v.unsigned_abs() >> 3 < 8)
}

impl Moved {
    fn still(&self) -> bool {
        self.refs[0] == 0
    }
    fn single(&self) -> bool {
        self.refs[1] == 0
    }
    fn of(&self, picture: u8) -> bool {
        self.refs.contains(&picture)
    }
}

impl Reading<'_> {
    /// Reads where a block comes from. `fixed`: its segment says which picture; `still`: and that it
    /// does not move.
    pub(super) fn taken(
        &mut self,
        tile: &mut Tile,
        b: &mut Block,
        beside: Beside,
        fixed: Option<i16>,
        still: bool,
    ) -> Done {
        b.refs = match fixed {
            Some(picture) => [picture as u8 & 3, 0],
            None => self.pictures(&mut tile.bools, beside),
        };
        let small = b.size < EIGHT;
        if still && small {
            return Err(Damaged);
        }
        let ctx = self.around(tile, b);
        let mut mode = STILL;
        if !still && !small {
            mode = self.inter_mode(&mut tile.bools, ctx);
        }
        b.filter = self.filter;
        if self.filter == 4 {
            // (One that is not taken from anywhere has none either: 3.)
            let of = |moved: Option<Moved>| moved.map_or(3, |moved| moved.filter);
            let (above, left) = (of(beside.0), of(beside.1));
            let ctx = usize::from(match (left, above) {
                _ if left == above => left,
                (3, _) => above,
                (_, 3) => left,
                _ => 3,
            });
            let filter = symbol(&mut tile.bools, &FILTER_KINDS, &self.odds.filter[ctx]);
            self.counts.filter[ctx][filter] += 1;
            b.filter = filter as u8;
        }
        if !small {
            b.modes = [mode; 4];
            b.far = [self.far(tile, b, mode, None)?; 4];
            return Ok(());
        }
        let (across, down) = fours(b.size);
        for y in (0..2).step_by(down) {
            for x in (0..2).step_by(across) {
                let mode = self.inter_mode(&mut tile.bools, ctx);
                let far = self.far(tile, b, mode, Some(2 * y + x))?;
                for i in 0..down {
                    b.modes[2 * (y + i) + x..][..across].fill(mode);
                    b.far[2 * (y + i) + x..][..across].fill(far);
                }
            }
        }
        Ok(())
    }
    fn inter_mode(&mut self, bools: &mut Bools, ctx: usize) -> u8 {
        let mode = symbol(bools, &INTER_MODES, &self.odds.inter_mode[ctx]);
        self.counts.inter_mode[ctx][mode] += 1;
        NEAREST + mode as u8
    }

    // -- which pictures ---------------------------------------------------------------------------

    fn pictures(&mut self, bools: &mut Bools, beside: Beside) -> [u8; 2] {
        let both = match self.both {
            Both::Never => false,
            Both::Always => true,
            Both::AsSaid => {
                let ctx = self.around_both(beside);
                let both = bools.read(self.odds.both[ctx]);
                self.counts.both[ctx][usize::from(both)] += 1;
                both
            }
        };
        if both {
            let ctx = self.around_other(beside);
            let which = usize::from(bools.read(self.odds.both_ref[ctx]));
            self.counts.both_ref[ctx][which] += 1;
            let mut refs = [self.fixed; 2];
            refs[self.varies()] = self.other[which];
            return refs;
        }
        let ctx = around_first(beside);
        let later = bools.read(self.odds.reference[ctx][0]);
        self.counts.reference[ctx][0][usize::from(later)] += 1;
        if !later {
            return [1, 0];
        }
        let ctx = around_second(beside);
        let third = bools.read(self.odds.reference[ctx][1]);
        self.counts.reference[ctx][1][usize::from(third)] += 1;
        [2 + u8::from(third), 0]
    }
    /// Which one of two pictures is the one that is not always the same.
    fn varies(&self) -> usize {
        usize::from(!self.header.ref_frame_sign_bias[usize::from(self.fixed) - 1])
    }
    fn around_both(&self, beside: Beside) -> usize {
        let fixed = |m: &Moved| m.refs[0] == self.fixed;
        match beside {
            (Some(a), Some(l)) => match (a.single(), l.single()) {
                (true, true) => usize::from(fixed(&a) != fixed(&l)),
                (true, false) => 2 + usize::from(fixed(&a) || a.still()),
                (false, true) => 2 + usize::from(fixed(&l) || l.still()),
                (false, false) => 4,
            },
            (Some(one), None) | (None, Some(one)) if one.single() => usize::from(fixed(&one)),
            (None, None) => 1,
            _ => 3,
        }
    }
    fn around_other(&self, beside: Beside) -> usize {
        let last = self.other[1];
        let of = |m: &Moved| m.refs[if m.single() { 0 } else { self.varies() }];
        let (a, l) = match beside {
            (Some(a), Some(l)) => (a, l),
            (Some(one), None) | (None, Some(one)) if !one.still() => {
                let many = if one.single() { 3 } else { 4 };
                return many * usize::from(of(&one) != last);
            }
            _ => return 2,
        };
        let (above, left) = (of(&a), of(&l));
        match (a.still(), l.still()) {
            (true, true) => return 2,
            (false, true) => return 1 + 2 * usize::from(above != last),
            (true, false) => return 1 + 2 * usize::from(left != last),
            _ if above == left && above == last => return 0,
            _ => {}
        }
        let (fixed, first) = (self.fixed, self.other[0]);
        // Of one that is taken from both, and of one that is not.
        let (both, one) = match (a.single(), l.single()) {
            (true, true) => {
                return match (above, left) {
                    _ if (above, left) == (fixed, first) || (left, above) == (fixed, first) => 4,
                    _ if above == left => 3,
                    _ => 1,
                }
            }
            (false, false) => return if above == left { 4 } else { 2 },
            (true, false) => (left, above),
            (false, true) => (above, left),
        };
        match (both == last, one == last) {
            (true, false) => 1,
            (false, true) => 2,
            _ => 4,
        }
    }

    // -- how far ----------------------------------------------------------------------------------

    /// The motion of a block or of a quarter of it, from either picture.
    fn far(
        &mut self,
        tile: &mut Tile,
        b: &Block,
        mode: u8,
        quarter: Option<usize>,
    ) -> Done<[Far; 2]> {
        let mut out = [[0; 2]; 2];
        if mode == STILL {
            return Ok(out);
        }
        for i in 0..1 + usize::from(b.refs[1] != 0) {
            let next = usize::from(mode == NEAR);
            out[i] = match quarter {
                Some(quarter) if mode != ANEW => self.like_a_quarter(tile, b, i, quarter, next),
                _ => self.like_others(tile, b, b.refs[i], next),
            };
            if mode == ANEW {
                out[i] = self.anew(&mut tile.bools, out[i])?;
            }
        }
        Ok(out)
    }
    /// A motion that is told by how it differs from another.
    fn anew(&mut self, bools: &mut Bools, from: Far) -> Done<Far> {
        let fine = self.header.allow_high_precision_mv && short(from);
        let joint = symbol(bools, &JOINTS, &self.odds.joint);
        self.counts.joint[joint] += 1;
        let mut out = from.map(i32::from);
        for (i, v) in out.iter_mut().enumerate() {
            if joint & (2 >> i) != 0 {
                *v += way(bools, &self.odds.ways[i], &mut self.counts.ways[i], fine);
            }
            if !(-(1 << 14) + 1..(1 << 14) - 1).contains(v) {
                return Err(Damaged);
            }
        }
        Ok(out.map(|v| v as i16))
    }

    /// What the modes of the two blocks next to one say of its own.
    fn around(&self, tile: &Tile, b: &Block) -> usize {
        let places = &PLACES[usize::from(b.size)];
        let modes = places[..2]
            .iter()
            .filter_map(|place| self.moved(tile, b, *place));
        let sum: u8 = modes.map(|m| COUNTER[usize::from(m.mode)]).sum();
        usize::from(CONTEXT[usize::from(sum)])
    }
    /// The block so many rows and columns from this one, if it may be asked.
    #[inline(always)]
    fn moved(&self, tile: &Tile, b: &Block, [down, across]: [i8; 2]) -> Option<&Moved> {
        let row = usize::from(b.row).checked_add_signed(isize::from(down))?;
        let column = usize::from(b.column).checked_add_signed(isize::from(across))?;
        if row >= self.rows || column < tile.first || column >= tile.end {
            return None;
        }
        self.moves.get(row * self.columns + column)
    }
    /// The most likely motions of a block from `picture`, the first `many` of two: as others from the
    /// same one, near ones first, then as others from other ones.
    fn likely(
        &self,
        tile: &Tile,
        b: &Block,
        picture: u8,
        quarter: Option<usize>,
        many: usize,
    ) -> [Far; 2] {
        let mut found = Found::default();
        self.look(tile, b, picture, quarter, many, &mut found);
        found.far.map(|far| self.within(b, far, 128))
    }
    fn look(
        &self,
        tile: &Tile,
        b: &Block,
        picture: u8,
        quarter: Option<usize>,
        many: usize,
        found: &mut Found,
    ) {
        let (row, column) = (usize::from(b.row), usize::from(b.column));
        let places = &PLACES[usize::from(b.size)];
        let before = self
            .earlier
            .then(|| &self.last[row * self.columns + column]);
        for (i, place) in places.iter().enumerate() {
            let Some(m) = self.moved(tile, b, *place) else {
                continue;
            };
            let which = match m.refs {
                [one, _] if one == picture => 0,
                [_, two] if two == picture => 1,
                _ => continue,
            };
            // (Next to a quarter there is a quarter.)
            found.add(match quarter {
                Some(quarter) if i < 2 && m.small && place[1] == 0 && quarter & 1 == 0 => {
                    self.above.far[column][which]
                }
                Some(quarter) if i < 2 && m.small && place[1] != 0 && quarter < 2 => {
                    tile.left.far[row & 7][which]
                }
                _ => m.far[which],
            });
            if found.many == many {
                return;
            }
        }
        if let Some(m) = before {
            if let Some(which) = m.refs.iter().position(|of| *of == picture) {
                found.add(m.far[which]);
            }
        }
        let bias = |of: u8| self.header.ref_frame_sign_bias[usize::from(of) - 1];
        let others = places
            .iter()
            .filter_map(|place| self.moved(tile, b, *place));
        for m in others.chain(before) {
            if found.many >= many {
                return;
            }
            for (i, of) in m.refs.into_iter().enumerate() {
                if of == 0 || of == picture || i == 1 && m.far[0] == m.far[1] {
                    continue;
                }
                // One that lies on the other side in time is moved the other way.
                let far = m.far[i];
                found.add(match bias(of) == bias(picture) {
                    true => far,
                    false => far.map(|v| -v),
                });
            }
        }
    }
    /// A motion that leads no further out of the picture than `more` eighths of a sample.
    fn within(&self, b: &Block, far: Far, more: i32) -> Far {
        let of = usize::from(b.size);
        let clamp = |v: i16, at: u16, long: u8, all: usize| {
            let at = i32::from(at);
            let end = all as i32 - i32::from(long) - at;
            i32::from(v).clamp(-64 * at - more, 64 * end + more) as i16
        };
        [
            clamp(far[0], b.row, HIGH[of], self.rows),
            clamp(far[1], b.column, WIDE[of], self.columns),
        ]
    }
    /// The most likely motion of a whole block, or the next one.
    fn like_others(&self, tile: &Tile, b: &Block, picture: u8, next: usize) -> Far {
        let far = self.likely(tile, b, picture, None, next + 1)[next];
        let fine = self.header.allow_high_precision_mv && short(far);
        // (Without fine steps: the next even one towards zero.)
        let far = if fine { far } else { far.map(|v| v - v % 2) };
        self.within(b, far, (160 - 4) << 3)
    }
    /// And of a quarter of one, whose other quarters may be known.
    fn like_a_quarter(
        &self,
        tile: &Tile,
        b: &Block,
        which: usize,
        quarter: usize,
        next: usize,
    ) -> Far {
        let of = |quarter: usize| b.far[quarter][which];
        let first = match quarter {
            0 => None,
            1 | 2 => Some(of(0)),
            _ => Some(of(2)),
        };
        if let (Some(first), 0) = (first, next) {
            return first;
        }
        let likely = self.likely(tile, b, b.refs[which], Some(quarter), 2);
        let Some(first) = first else {
            return likely[next];
        };
        let others = match quarter {
            3 => [of(1), of(0), likely[0], likely[1]],
            _ => [likely[0], likely[1], [0; 2], [0; 2]],
        };
        let next = others.into_iter().find(|far| *far != first);
        next.unwrap_or_default()
    }
}

/// One of the two directions of a motion.
fn way(bools: &mut Bools, odds: &Way, counts: &mut WayCounts, fine: bool) -> i32 {
    let back = bools.read(odds.sign);
    counts.sign[usize::from(back)] += 1;
    let class = symbol(bools, &CLASSES, &odds.class);
    counts.class[class] += 1;
    // (A step that is too fine to be told is one.)
    let last = |odds: u8, counts: &mut [u32; 2], bools: &mut Bools| {
        let one = usize::from(!fine || bools.read(odds));
        counts[one] += 1;
        one
    };
    let far = if class == 0 {
        let whole = usize::from(bools.read(odds.class0));
        counts.class0[whole] += 1;
        let part = symbol(bools, &QUARTERS, &odds.class0_part[whole]);
        counts.class0_part[whole][part] += 1;
        whole << 3 | part << 1 | last(odds.class0_fine, &mut counts.class0_fine, bools)
    } else {
        let mut whole = 0;
        for i in 0..class {
            let one = usize::from(bools.read(odds.bits[i]));
            counts.bits[i][one] += 1;
            whole |= one << i;
        }
        let part = symbol(bools, &QUARTERS, &odds.part);
        counts.part[part] += 1;
        let fine = last(odds.fine, &mut counts.fine, bools);
        (2 << (class + 2)) + (whole << 3 | part << 1 | fine)
    };
    let far = far as i32 + 1;
    if back {
        -far
    } else {
        far
    }
}

/// Whether the first of the three pictures is likely, by what is beside a block.
fn around_first(beside: Beside) -> usize {
    let has = |m: &Moved| usize::from(m.of(1));
    let alone = |m: &Moved| match (m.still(), m.single()) {
        (true, _) => 2,
        (_, true) => 4 * has(m),
        _ => 1 + has(m),
    };
    match beside {
        (Some(a), Some(l)) => match (a.still(), l.still()) {
            (true, true) => 2,
            (false, true) => alone(&a),
            (true, false) => alone(&l),
            _ => match (a.single(), l.single()) {
                (true, true) => 2 * has(&a) + 2 * has(&l),
                (false, false) => 1 + (has(&a) | has(&l)),
                (true, false) => 3 * has(&a) + has(&l),
                (false, true) => 3 * has(&l) + has(&a),
            },
        },
        (Some(one), None) | (None, Some(one)) => alone(&one),
        (None, None) => 2,
    }
}
/// And if not, which one of the others.
fn around_second(beside: Beside) -> usize {
    let has = |m: &Moved| usize::from(m.of(2));
    let first = |m: &Moved| m.refs[0] == 1;
    // Next to a block that is not taken from anywhere.
    let alone = |m: &Moved| match m.single() {
        true if first(m) => 3,
        true => 4 * has(m),
        false => 1 + 2 * has(m),
    };
    let mixed = |one: &Moved, both: &Moved| match one.refs[0] {
        2 => 3 + has(both),
        3 => has(both),
        _ => 1 + 2 * has(both),
    };
    match beside {
        (Some(a), Some(l)) => match (a.still(), l.still()) {
            (true, true) => 2,
            (false, true) => alone(&a),
            (true, false) => alone(&l),
            _ => match (a.single(), l.single()) {
                (true, true) => match (first(&a), first(&l)) {
                    (true, true) => 3,
                    (true, false) => 4 * has(&l),
                    (false, true) => 4 * has(&a),
                    _ => 2 * has(&a) + 2 * has(&l),
                },
                (false, false) if a.refs == l.refs => 3 * has(&a),
                (false, false) => 2,
                (true, false) => mixed(&a, &l),
                (false, true) => mixed(&l, &a),
            },
        },
        (Some(one), None) | (None, Some(one)) => match (one.still(), one.single()) {
            (true, _) => 2,
            (_, true) if first(&one) => 2,
            (_, true) => 4 * has(&one),
            _ => 3 * has(&one),
        },
        (None, None) => 2,
    }
}
