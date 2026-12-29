//! How likely each symbol is: what a stream begins with, what a picture says of it (6.3), and what is
//! learned from the symbols of the last one (8.4).

use super::super::boolean::Bools;
use super::tables::*;
use crate::bitstream::vp9::{Vp9FrameHeader, Vp9InterpolationFilter};

/// Of the parts of a motion, across and down.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Way {
    pub sign: u8,
    pub class: [u8; 10],
    pub class0: u8,
    pub bits: [u8; 10],
    pub class0_part: [[u8; 3]; 2],
    pub part: [u8; 3],
    pub class0_fine: u8,
    pub fine: u8,
}
/// The odds of coefficients: by the size of the transform, luma or chroma, whether the block is taken
/// from another picture, the band, and what is around.
pub(super) type Coefficients = [[[[[[u8; 3]; 6]; 6]; 2]; 2]; 4];
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Odds {
    pub coefficients: Box<Coefficients>,
    pub skip: [u8; 3],
    /// By the largest transform there may be, less one.
    pub tx: [[[u8; 3]; 2]; 3],
    pub inter_mode: [[u8; 3]; 7],
    pub filter: [[u8; 2]; 4],
    pub inter: [u8; 4],
    pub both: [u8; 5],
    pub reference: [[u8; 2]; 5],
    pub both_ref: [u8; 5],
    pub mode: [[u8; 9]; 4],
    pub chroma_mode: [[u8; 9]; 10],
    pub partition: [[u8; 3]; 16],
    pub joint: [u8; 3],
    pub ways: [Way; 2],
}
impl Default for Odds {
    fn default() -> Self {
        Self {
            coefficients: Box::new(FIRST_COEFFICIENTS),
            skip: FIRST_SKIP,
            tx: [FIRST_TX[1], FIRST_TX[2], FIRST_TX[3]],
            inter_mode: FIRST_INTER_MODE,
            filter: FIRST_FILTER,
            inter: FIRST_INTER,
            both: FIRST_BOTH,
            reference: FIRST_REF,
            both_ref: FIRST_BOTH_REF,
            mode: FIRST_MODE,
            chroma_mode: FIRST_CHROMA_MODE,
            partition: FIRST_PARTITION,
            joint: FIRST_JOINT,
            ways: [0, 1].map(|i| Way {
                sign: FIRST_SIGN[i],
                class: FIRST_CLASS[i],
                class0: FIRST_CLASS0[i],
                bits: FIRST_BITS[i],
                class0_part: FIRST_CLASS0_PART[i],
                part: FIRST_PART[i],
                class0_fine: FIRST_CLASS0_FINE[i],
                fine: FIRST_FINE[i],
            }),
        }
    }
}

/// How often each symbol came.
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct WayCounts {
    pub sign: [u32; 2],
    pub class: [u32; 11],
    pub class0: [u32; 2],
    pub bits: [[u32; 2]; 10],
    pub class0_part: [[u32; 4]; 2],
    pub part: [u32; 4],
    pub class0_fine: [u32; 2],
    pub fine: [u32; 2],
}
/// Of the coefficients of one band (times eight) and context: zeros, ones, larger ones; from place 4
/// on how often there were no more, and how often there were.
pub(super) type CoefficientCounts = [[[Seen; 2]; 2]; 4];
pub(super) type Seen = [[u32; 8]; 64];
/// The odds of the coefficients of one kind of block, by the same places.
pub(super) type Likely = [[u8; 4]; 64];
#[derive(Clone, Debug, Default)]
pub(super) struct Counts {
    pub coefficients: SomeCounts,
    pub skip: [[u32; 2]; 3],
    pub tx: [[[u32; 4]; 2]; 3],
    pub inter_mode: [[u32; 4]; 7],
    pub filter: [[u32; 3]; 4],
    pub inter: [[u32; 2]; 4],
    pub both: [[u32; 2]; 5],
    pub reference: [[[u32; 2]; 2]; 5],
    pub both_ref: [[u32; 2]; 5],
    pub mode: [[u32; 10]; 4],
    pub chroma_mode: [[u32; 10]; 10],
    pub partition: [[u32; 4]; 16],
    pub joint: [u32; 4],
    pub ways: [WayCounts; 2],
}

/// (With a beginning of its own: the standard library has none for arrays that long.)
#[derive(Clone, Debug)]
pub(super) struct SomeCounts(Box<CoefficientCounts>);
const NONE: Seen = [[0; 8]; 64];
impl Default for SomeCounts {
    fn default() -> Self {
        Self(Box::new([[[NONE; 2]; 2]; 4]))
    }
}
impl std::ops::Deref for SomeCounts {
    type Target = CoefficientCounts;
    fn deref(&self) -> &CoefficientCounts {
        &self.0
    }
}
impl std::ops::DerefMut for SomeCounts {
    fn deref_mut(&mut self) -> &mut CoefficientCounts {
        &mut self.0
    }
}

impl Counts {
    pub fn clear(&mut self) {
        self.coefficients
            .as_flattened_mut()
            .as_flattened_mut()
            .fill(NONE);
        macro_rules! each {
            ($($field:ident)+) => { $(self.$field = Default::default();)+ };
        }
        each! { skip tx inter_mode filter inter both reference both_ref mode chroma_mode partition }
        each! { joint ways }
    }
    /// Those of another part of the same picture as well.
    pub fn add(&mut self, other: &Self) {
        let own = self.coefficients.iter_mut().flatten().flatten().flatten();
        let more = other.coefficients.iter().flatten().flatten().flatten();
        for (own, more) in own.flatten().zip(more.flatten()) {
            *own += more;
        }
        macro_rules! each {
            ($($field:ident: $($flat:ident)*;)+) => {$(
                let own = self.$field.iter_mut()$(.$flat())*;
                let more = other.$field.iter()$(.$flat())*;
                own.zip(more).for_each(|(own, more)| *own += more);
            )+};
        }
        each! {
            skip: flatten;
            tx: flatten flatten;
            inter_mode: flatten;
            filter: flatten;
            inter: flatten;
            both: flatten;
            reference: flatten flatten;
            both_ref: flatten;
            mode: flatten;
            chroma_mode: flatten;
            partition: flatten;
            joint: ;
        }
        for (own, more) in self.ways.iter_mut().zip(&other.ways) {
            own.add(more);
        }
    }
}
impl WayCounts {
    fn add(&mut self, other: &Self) {
        macro_rules! each {
            ($($field:ident: $($flat:ident)*;)+) => {$(
                let own = self.$field.iter_mut()$(.$flat())*;
                let more = other.$field.iter()$(.$flat())*;
                own.zip(more).for_each(|(own, more)| *own += more);
            )+};
        }
        each! {
            sign: ;
            class: ;
            class0: ;
            bits: flatten;
            class0_part: flatten;
            part: ;
            class0_fine: ;
            fine: ;
        }
    }
}

/// Trees: what a no and a yes lead to; from 0 on another branch, below it the symbol -1 - n.
type Tree<const N: usize> = [[i8; 2]; N];
/// The symbol `n` at the end of a branch.
const fn is(n: i8) -> i8 {
    -1 - n
}
pub(super) const MODES: Tree<9> = [
    [is(0), 1],
    [is(9), 2],
    [is(1), 3],
    [4, 6],
    [is(2), 5],
    [is(4), is(5)],
    [is(3), 7],
    [is(8), 8],
    [is(6), is(7)],
];
pub(super) const PARTITIONS: Tree<3> = [[is(0), 1], [is(1), 2], [is(2), is(3)]];
pub(super) const SEGMENTS: Tree<7> = [
    [1, 2],
    [3, 4],
    [5, 6],
    [is(0), is(1)],
    [is(2), is(3)],
    [is(4), is(5)],
    [is(6), is(7)],
];
/// As many of them as there are sizes to choose from.
pub(super) const TX_3: Tree<3> = [[is(0), 1], [is(1), 2], [is(2), is(3)]];
pub(super) const TX_2: Tree<2> = [[is(0), 1], [is(1), is(2)]];
pub(super) const TX_1: Tree<1> = [[is(0), is(1)]];
/// Standing still, as the nearest, as the next one, or anew.
pub(super) const INTER_MODES: Tree<3> = [[is(2), 1], [is(0), 2], [is(1), is(3)]];
pub(super) const FILTER_KINDS: Tree<2> = [[is(0), 1], [is(1), is(2)]];
pub(super) const JOINTS: Tree<3> = [[is(0), 1], [is(1), 2], [is(2), is(3)]];
pub(super) const CLASSES: Tree<10> = [
    [is(0), 1],
    [is(1), 2],
    [3, 4],
    [is(2), is(3)],
    [5, 6],
    [is(4), is(5)],
    [is(6), 7],
    [8, 9],
    [is(7), is(8)],
    [is(9), is(10)],
];
pub(super) const QUARTERS: Tree<3> = [[is(0), 1], [is(1), 2], [is(2), is(3)]];

/// The next symbol of a tree.
#[inline(always)]
pub(super) fn symbol<const N: usize>(bools: &mut Bools, tree: &Tree<N>, odds: &[u8; N]) -> usize {
    let mut at = 0;
    loop {
        let next = tree[at][bools.bit(odds[at])];
        if next < 0 {
            return (-1 - next) as usize;
        }
        at = next as usize;
    }
}

/// A probability a little nearer to what was seen, the nearer the more often.
fn learned(before: u8, [no, yes]: [u32; 2], most: u32, factor: u32) -> u8 {
    let all = no + yes;
    if all == 0 {
        return before;
    }
    let seen = ((u64::from(no) * 256 + u64::from(all >> 1)) / u64::from(all)).clamp(1, 255) as u32;
    let factor = factor * all.min(most) / most;
    ((u32::from(before) * (256 - factor) + seen * factor + 128) >> 8) as u8
}
fn bit(odds: &mut u8, counts: [u32; 2]) {
    *odds = learned(*odds, counts, 20, 128);
}
/// All of a tree's; says how often its symbols from branch `at` on came.
fn branch<const N: usize>(tree: &Tree<N>, at: usize, odds: &mut [u8], counts: &[u32]) -> u32 {
    let each = tree[at].map(|next| match usize::try_from(next) {
        Ok(next) => branch(tree, next, odds, counts),
        Err(_) => counts[(-1 - next) as usize],
    });
    bit(&mut odds[at], each);
    each[0] + each[1]
}
fn tree<const N: usize>(tree: &Tree<N>, odds: &mut [u8], counts: &[u32]) {
    branch(tree, 0, odds, counts);
}

impl Odds {
    /// What a picture says of its odds. `biases`: which of the three pictures it may be taken from
    /// come later. Returns the largest transforms (4: each block says its own), and how blocks are
    /// taken from two pictures: never, always or as they say.
    pub fn read(&mut self, r: &mut Bools, header: &Vp9FrameHeader) -> (u8, Both) {
        let mut tx_mode = 0;
        if !header.lossless() {
            tx_mode = r.number(2) as u8;
            if tx_mode == 3 {
                tx_mode += r.number(1) as u8;
            }
            if tx_mode == 4 {
                for (n, table) in self.tx.iter_mut().enumerate() {
                    for row in table {
                        for odds in &mut row[..n + 1] {
                            change(r, odds);
                        }
                    }
                }
            }
        }
        for table in &mut self.coefficients[..=usize::from(tx_mode.min(3))] {
            if r.number(1) == 0 {
                continue;
            }
            for bands in table.iter_mut().flatten() {
                for (k, contexts) in bands.iter_mut().enumerate() {
                    for odds in contexts[..if k == 0 { 3 } else { 6 }].iter_mut().flatten() {
                        change(r, odds);
                    }
                }
            }
        }
        each(r, &mut self.skip);
        let mut both = Both::Never;
        if !header.is_intra() {
            each(r, self.inter_mode.as_flattened_mut());
            if header.interpolation_filter == Vp9InterpolationFilter::Switchable {
                each(r, self.filter.as_flattened_mut());
            }
            each(r, &mut self.inter);
            let bias = header.ref_frame_sign_bias;
            if bias[1] != bias[0] || bias[2] != bias[0] {
                both = match r.number(1) {
                    0 => Both::Never,
                    _ if r.number(1) == 0 => Both::Always,
                    _ => Both::AsSaid,
                };
            }
            if both == Both::AsSaid {
                each(r, &mut self.both);
            }
            if both != Both::Always {
                each(r, self.reference.as_flattened_mut());
            }
            if both != Both::Never {
                each(r, &mut self.both_ref);
            }
            each(r, self.mode.as_flattened_mut());
            each(r, self.partition.as_flattened_mut());
            self.read_motion(r, header.allow_high_precision_mv);
        }
        (tx_mode, both)
    }
    fn read_motion(&mut self, r: &mut Bools, fine: bool) {
        let mut anew = |all: &mut [u8]| {
            for odds in all {
                if r.read(252) {
                    *odds = (r.number(7) << 1) as u8 | 1;
                }
            }
        };
        anew(&mut self.joint);
        for way in &mut self.ways {
            anew(std::slice::from_mut(&mut way.sign));
            anew(&mut way.class);
            anew(std::slice::from_mut(&mut way.class0));
            anew(&mut way.bits);
        }
        for way in &mut self.ways {
            anew(way.class0_part.as_flattened_mut());
            anew(&mut way.part);
        }
        if fine {
            for way in &mut self.ways {
                anew(std::slice::from_mut(&mut way.class0_fine));
                anew(std::slice::from_mut(&mut way.fine));
            }
        }
    }

    /// The odds of coefficients as whoever reads them wants them.
    pub fn likely(&self) -> Box<[[[Likely; 2]; 2]; 4]> {
        let mut out = Box::new([[[[[0; 4]; 64]; 2]; 2]; 4]);
        let kinds = self.coefficients.iter().flatten().flatten();
        for (bands, out) in kinds.zip(out.iter_mut().flatten().flatten()) {
            for (k, contexts) in bands.iter().enumerate() {
                for (odds, out) in contexts.iter().zip(&mut out[8 * k..]) {
                    out[..3].copy_from_slice(odds);
                }
            }
        }
        out
    }
    /// The odds of coefficients after a picture: from `before` it, by what came. `eager`: it follows
    /// a key picture.
    pub fn learn_coefficients(&mut self, before: &Self, counts: &Counts, eager: bool) {
        let factor = if eager { 128 } else { 112 };
        let own = self.coefficients.iter_mut().flatten().flatten();
        let old = before.coefficients.iter().flatten().flatten();
        let seen = counts.coefficients.iter().flatten().flatten();
        for ((own, old), seen) in own.zip(old).zip(seen) {
            for (k, (own, old)) in own.iter_mut().zip(old).enumerate() {
                let contexts = own.iter_mut().zip(old).zip(&seen[8 * k..]);
                for ((own, old), seen) in contexts.take(if k == 0 { 3 } else { 6 }) {
                    let [zero, one, larger, _, no_more, more, ..] = *seen;
                    let each = [[no_more, more], [zero, one + larger], [one, larger]];
                    for (i, counts) in each.into_iter().enumerate() {
                        own[i] = learned(old[i], counts, 24, factor);
                    }
                }
            }
        }
    }
    /// All others, if the picture is not made of itself alone.
    pub fn learn(&mut self, before: &Self, counts: &Counts, header: &Vp9FrameHeader, tx_mode: u8) {
        *self = Self {
            coefficients: std::mem::take(&mut self.coefficients),
            ..before.clone()
        };
        for (odds, counts) in self.inter.iter_mut().zip(counts.inter) {
            bit(odds, counts);
        }
        for (odds, counts) in self.both.iter_mut().zip(counts.both) {
            bit(odds, counts);
        }
        for (odds, counts) in self.both_ref.iter_mut().zip(counts.both_ref) {
            bit(odds, counts);
        }
        let pairs = counts.reference.as_flattened();
        for (odds, counts) in self.reference.as_flattened_mut().iter_mut().zip(pairs) {
            bit(odds, *counts);
        }
        for (odds, counts) in self.inter_mode.iter_mut().zip(&counts.inter_mode) {
            tree(&INTER_MODES, odds, counts);
        }
        for (odds, counts) in self.mode.iter_mut().zip(&counts.mode) {
            tree(&MODES, odds, counts);
        }
        for (odds, counts) in self.chroma_mode.iter_mut().zip(&counts.chroma_mode) {
            tree(&MODES, odds, counts);
        }
        for (odds, counts) in self.partition.iter_mut().zip(&counts.partition) {
            tree(&PARTITIONS, odds, counts);
        }
        for (odds, counts) in self.skip.iter_mut().zip(counts.skip) {
            bit(odds, counts);
        }
        if header.interpolation_filter == Vp9InterpolationFilter::Switchable {
            for (odds, counts) in self.filter.iter_mut().zip(&counts.filter) {
                tree(&FILTER_KINDS, odds, counts);
            }
        }
        if tx_mode == 4 {
            for i in 0..2 {
                tree(&TX_1, &mut self.tx[0][i], &counts.tx[0][i]);
                tree(&TX_2, &mut self.tx[1][i], &counts.tx[1][i]);
                tree(&TX_3, &mut self.tx[2][i], &counts.tx[2][i]);
            }
        }
        tree(&JOINTS, &mut self.joint, &counts.joint);
        for (way, counts) in self.ways.iter_mut().zip(&counts.ways) {
            bit(&mut way.sign, counts.sign);
            tree(&CLASSES, &mut way.class, &counts.class);
            bit(&mut way.class0, counts.class0);
            for (odds, counts) in way.bits.iter_mut().zip(counts.bits) {
                bit(odds, counts);
            }
            for (odds, counts) in way.class0_part.iter_mut().zip(&counts.class0_part) {
                tree(&QUARTERS, odds, counts);
            }
            tree(&QUARTERS, &mut way.part, &counts.part);
            if header.allow_high_precision_mv {
                bit(&mut way.class0_fine, counts.class0_fine);
                bit(&mut way.fine, counts.fine);
            }
        }
    }
}
/// Whether blocks are taken from two pictures.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Both {
    Never,
    Always,
    AsSaid,
}

fn each(r: &mut Bools, all: &mut [u8]) {
    for odds in all {
        change(r, odds);
    }
}
/// A probability may be changed, most often by little (6.3.3).
fn change(r: &mut Bools, odds: &mut u8) {
    if !r.read(252) {
        return;
    }
    let how = if r.number(1) == 0 {
        r.number(4)
    } else if r.number(1) == 0 {
        r.number(4) + 16
    } else if r.number(1) == 0 {
        r.number(5) + 32
    } else {
        match r.number(7) {
            v if v < 65 => v + 64,
            v => (v << 1) - 1 + r.number(1),
        }
    };
    let how = i32::from(AGAIN[how.min(254) as usize]);
    // As far from the old one, to either side by turns, as long as there are two sides.
    let around = |how: i32, m: i32| match how {
        _ if how > 2 * m => how,
        _ if how & 1 == 1 => m - ((how + 1) >> 1),
        _ => m + (how >> 1),
    };
    let m = i32::from(*odds) - 1;
    let new = if m << 1 <= 255 {
        1 + around(how, m)
    } else {
        255 - around(how, 254 - m)
    };
    *odds = new.clamp(1, 255) as u8;
}
