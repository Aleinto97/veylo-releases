//! The macroblocks of a slice (7.3.4, 7.3.5): what the bits say, and the samples made of it at once,
//! from neighbours no filter has touched yet.

use std::sync::Arc;

use super::super::kit::widest;
use super::bits::{how_many, levels, Bits, Damaged, Done, Levels};
use super::filter::Samples;
use super::frame::{Frame, Motion, Size};
use super::inter::{Room, Weight};
use super::motion::{fill, Near, Shape};
use super::picture::{Kind, Maker, Mb};
use super::residual::{add_plain, hadamard, scale, Factors, Number};
use super::switch::{self, Steps, Switch};
use super::tables::{
    CBP_INTER, CBP_INTER_CHROMA, CBP_INTRA, CBP_INTRA_CHROMA, CHROMA_QP, FIELD_4X4, FIELD_8X8,
    FIRST_STATES, LAST_COEFF_8X8, SIG_COEFF_8X8_FIELD, SIG_COEFF_8X8_FRAME,
};
use crate::bitstream::cabac::{first_state, Cabac};
use crate::bitstream::h264::{Pps, SliceHeader, SliceType, ZIGZAG_4X4, ZIGZAG_8X8};
use crate::bitstream::h264_dpb::Part;

/// A picture others are made from.
pub(super) struct Reference<S> {
    pub frame: Arc<Frame<S>>,
    /// All of it, or one of its fields.
    pub part: Part,
    /// When its two fields are shown.
    pub orders: [i32; 2],
    /// Kept for long: how far away it is means nothing.
    pub long: bool,
}
impl<S> Reference<S> {
    /// When it is shown, against the others.
    pub fn order(&self) -> i32 {
        self.part.order(self.orders[0], self.orders[1])
    }
    /// What the motion of a macroblock tells of it.
    pub fn number(&self) -> u32 {
        numbered(self.frame.number, self.part)
    }
    /// One of its fields.
    pub fn field(&self, part: Part) -> Self {
        Self {
            frame: Arc::clone(&self.frame),
            part,
            ..*self
        }
    }
}
/// A picture by its number, and which part of it.
pub(super) fn numbered(number: u32, part: Part) -> u32 {
    number << 2 | part as u32
}
/// The two lists of a slice.
pub(super) type Lists<S> = [Vec<Reference<S>>; 2];
/// The lists of a slice whose macroblocks come in pairs: for a pair in halves, and for the upper and
/// the lower macroblock of one in fields. These have both fields of each picture, that of their own
/// lines first (8.4.2.1).
pub(super) fn lists_of_pairs<S>(lists: Lists<S>) -> Vec<Lists<S>> {
    let of = |part: Part| -> Lists<S> {
        [&lists[0], &lists[1]].map(|list| {
            let both = list.iter().map(|r| [r.field(part), r.field(part.other())]);
            both.flatten().collect()
        })
    };
    let (upper, lower) = (of(Part::Top), of(Part::Bottom));
    vec![lists, upper, lower]
}

/// What the second and the third part of a slice say, where it comes in three: the coefficients of intra
/// macroblocks, and those of the others; and the bit each begins at.
pub(super) type Rest = [Option<(Vec<u8>, usize)>; 2];
/// A slice, and all it needs.
pub(super) struct Job<S> {
    pub header: SliceHeader,
    pub pps: Arc<Pps>,
    pub factors: Arc<Factors>,
    /// Without the bytes that keep start codes out of it.
    pub data: Vec<u8>,
    pub apart: Option<Rest>,
    /// One pair of lists, or three ([`lists_of_pairs`]).
    pub lists: Vec<Lists<S>>,
}
impl<S> Job<S> {
    /// It is like those of all films: its coefficients come with the rest, nothing in it is for going over to
    /// another stream, and `size` has chroma of half the size or none. (That its picture has no macroblocks
    /// without a transform is for that one to say.)
    pub fn of_films(&self, size: Size) -> bool {
        let switches = matches!(self.header.slice_type, SliceType::Sp | SliceType::Si);
        self.apart.is_none() && !switches && size.halved == [1, 1]
    }
}

/// The two ways the bits are written.
pub(super) enum Coded<'a> {
    Arithmetic(Cabac<'a>, Box<States>),
    Lengths(Bits<'a>),
}
/// The contexts, as far as they are numbered for luma, and four more: whether a block of 8 x 8 has any
/// coefficients, which is said only where chroma is made like luma. (There each plane of chroma has its own
/// for coefficients, which begin as those of luma: so it has all of them once more.)
pub(super) type States = [u8; 464];
const SOME_8X8: usize = 460;
fn first_states(table: usize, qp: i32) -> Box<States> {
    let mut states = Box::new([0; 464]);
    let first = &FIRST_STATES[table];
    // (Those four begin like the ones for blocks of 4 x 4.)
    let all = first.iter().chain(&first[93..97]);
    for (s, [m, n]) in states.iter_mut().zip(all) {
        *s = first_state(i32::from(*m), i32::from(*n), qp);
    }
    states
}

/// The kinds of residual blocks, numbered as in the standard.
const LUMA_AVERAGES: usize = 0;
const LUMA_REST: usize = 1;
const LUMA_4X4: usize = 2;
const CHROMA_AVERAGES: usize = 3;
const CHROMA_REST: usize = 4;
const LUMA_8X8: usize = 5;
/// The count of a block that is not there, or not to be seen: more than any two have.
const UNSEEN: u8 = 128;
/// The averages of chroma that has as many lines as luma. (Its number is not the standard's.)
const CHROMA_AVERAGES_8: usize = 6;

/// The places (x, y) of the 4 x 4 blocks in the order they are coded.
pub(super) const PLACES: [(usize, usize); 16] = [
    (0, 0),
    (1, 0),
    (0, 1),
    (1, 1),
    (2, 0),
    (3, 0),
    (2, 1),
    (3, 1),
    (0, 2),
    (1, 2),
    (0, 3),
    (1, 3),
    (2, 2),
    (3, 2),
    (2, 3),
    (3, 3),
];

/// From which lists a part is taken: bit 0 the first, bit 1 the second.
type From = u8;
/// The parts of a macroblock of a B slice, by its number from 1 on: 16 x 16, then two of 16 x 8 or of
/// 8 x 16, taking turns.
const PAIRS: [(From, From); 9] = [
    (1, 1),
    (2, 2),
    (1, 2),
    (2, 1),
    (1, 3),
    (2, 3),
    (3, 1),
    (3, 2),
    (3, 3),
];
/// The parts of a quarter in a B slice, by its number from 1 on.
const QUARTERS: [(Shape, From); 12] = [
    (Shape::Whole, 1),
    (Shape::Whole, 2),
    (Shape::Whole, 3),
    (Shape::Rows, 1),
    (Shape::Columns, 1),
    (Shape::Rows, 2),
    (Shape::Columns, 2),
    (Shape::Rows, 3),
    (Shape::Columns, 3),
    (Shape::Four, 1),
    (Shape::Four, 2),
    (Shape::Four, 3),
];

/// What a macroblock is.
enum Told {
    /// 0: in parts; 1 to 24: whole, with its mode and what has coefficients; 25: raw samples.
    Intra(u32),
    /// In parts, and made so that it comes to what a macroblock of another stream comes to.
    Switching,
    /// All as its neighbours have it (or the picture it is made from).
    Direct,
    /// One part, or two that halve it.
    Halves(Shape, [From; 2]),
    /// Four quarters, each with parts of its own; whether all are of the first picture of the list.
    Quarters(bool),
}

/// Who stands around the macroblock at hand (6.4.9, 6.4.10 and 6.4.12). A place is that of a
/// macroblock in its picture, row by row; what is not there has none that means anything.
#[derive(Clone, Copy, Default)]
pub(super) struct Around {
    /// Whether there is one of its own slice: to the left, above, and above on either side.
    pub left: bool,
    pub up: bool,
    pub up_left: bool,
    pub up_right: bool,
    /// What lies to the left of each of its rows of blocks: the place, and the row of blocks there.
    pub beside: [(usize, usize); 4],
    pub above: usize,
    /// Above to the left, the row of blocks as well.
    pub corner: (usize, usize),
    pub across: usize,
    /// To the left is a pair of the other kind; its upper macroblock is there.
    pub other_kind: Option<usize>,
}
/// Which of its neighbours' samples an intra macroblock may look at.
#[derive(Clone, Copy, Default)]
pub(super) struct Seen {
    /// Beside each of its rows of blocks.
    pub left: [bool; 4],
    pub up: bool,
    /// The one beside the line above each row of blocks.
    pub corner: [bool; 4],
    pub up_right: bool,
}

/// The macroblocks of a slice, one after the other. `FILM`: it has only what films have ([`Job::of_films`]). Known
/// beforehand for all that is done, this leaves the rest out of their way.
pub(super) struct Slice<'a, 'p, S: Samples, const FILM: bool> {
    pub job: &'a Job<S>,
    pub maker: &'a mut Maker<'p, S>,
    pub coded: Coded<'a>,
    /// Where coefficients come in parts of their own; one that is lost is not there.
    apart: Option<[Option<Bits<'a>>; 2]>,
    switch: Option<Switch>,
    /// The contexts of the two planes of chroma, where these are made like luma.
    more: Option<[Box<States>; 2]>,
    /// From 1 on, and 0 for no slice.
    pub id: u16,
    /// The macroblock at hand, by its number, and where it stands: its place, the row and the place
    /// there.
    pub mb: usize,
    pub at: usize,
    /// It is begun and not yet made.
    begun: bool,
    pub x: usize,
    pub y: usize,
    /// Of what it is made: of the lines of the picture, or of those of one field.
    pub part: Part,
    /// It has every other line of its pair.
    pub field: bool,
    /// Which lists it goes by ([`Job::lists`]).
    pub set: usize,
    /// Its first line of luma, among those of its part.
    pub line: usize,
    /// Its first sample in each plane of the band at hand, and from one line to the next.
    pub first: [usize; 3],
    pub step: [usize; 3],
    pub around: Around,
    pub seen: Seen,
    qp: i32,
    /// The last macroblock changed the quantiser.
    changed: bool,
    pub now: Mb,
    pub moves: Motion,
    pub near: Near,
    /// For each pair of lists, by the entries of both, where the slice weighs them.
    pub weights: Vec<Vec<Weight>>,
    /// How many coefficients the blocks of each plane have, and those around the macroblock: five to a row, one row
    /// above and one block to the left.
    cells: [[u8; 25]; 3],
    /// Which entries the slice itself gives a weight of their own ([`Self::odd_weights`]).
    pub odd: [u32; 2],
    /// Where blocks from other pictures are worked out.
    pub room: Option<Box<Room<S>>>,
}

impl<'a, 'p, S: Samples, const FILM: bool> Slice<'a, 'p, S, FILM> {
    pub fn new(job: &'a Job<S>, maker: &'a mut Maker<'p, S>) -> Done<Self> {
        let (header, pps) = (&job.header, &job.pps);
        let qp = pps
            .pic_init_qp_minus26
            .saturating_add(header.slice_qp_delta)
            .saturating_add(26);
        if !(-maker.deeper(0)..=51).contains(&qp) {
            return Err(Damaged);
        }
        let apart = job.apart.as_ref().map(|rest| {
            let bits = |part: &'a Option<(Vec<u8>, usize)>| {
                part.as_ref().map(|(data, at)| Bits::new(data, *at))
            };
            [bits(&rest[0]), bits(&rest[1])]
        });
        let switch = match header.slice_type {
            SliceType::Sp | SliceType::Si => {
                let kept = pps
                    .pic_init_qs_minus26
                    .saturating_add(header.slice_qs_delta);
                let kept = kept.saturating_add(26);
                let over = header.sp_for_switch_flag || header.slice_type == SliceType::Si;
                (0..=51)
                    .contains(&kept)
                    .then_some(Some(Switch { kept, over }))
            }
            _ => Some(None),
        };
        let switch = switch.ok_or(Damaged)?;
        // (No kind of stream has either of them together with arithmetic coding.)
        if pps.entropy_coding_mode_flag && (apart.is_some() || switch.is_some()) {
            return Err(Damaged);
        }
        let mut more = None;
        let coded = if pps.entropy_coding_mode_flag {
            let table = if header.slice_type.is_intra() {
                0
            } else {
                1 + header.cabac_init_idc as usize
            };
            let states = first_states(table, qp);
            if !FILM && maker.size.full() {
                more = Some([states.clone(), states.clone()]);
            }
            Coded::Arithmetic(
                Cabac::new(&job.data, header.header_bit_size.div_ceil(8)),
                states,
            )
        } else {
            Coded::Lengths(Bits::new(&job.data, header.header_bit_size))
        };
        let id = maker.new_slice(header, pps)?;
        let mut it = Self {
            id,
            mb: header.first_mb_in_slice as usize * maker.frame.rows.unit(),
            at: 0,
            begun: false,
            x: 0,
            y: 0,
            part: maker.part,
            field: false,
            set: 0,
            line: 0,
            first: [0; 3],
            step: [0, 1, 2].map(|c| maker.size.stride(c)),
            around: Around::default(),
            seen: Seen::default(),
            qp,
            changed: false,
            now: Mb::default(),
            moves: Motion::NONE,
            near: Near::default(),
            weights: Vec::new(),
            cells: [[0; 25]; 3],
            odd: [0; 2],
            room: None,
            job,
            maker,
            coded,
            apart,
            switch,
            more,
        };
        it.weights = it.weigh();
        it.odd = it.odd_weights();
        Ok(it)
    }

    /// The lists the macroblock at hand goes by.
    pub fn lists(&self) -> &'a Lists<S> {
        &self.job.lists[self.set]
    }
    /// Chroma has as many samples as luma, and is made like it.
    pub fn full(&self) -> bool {
        !FILM && self.maker.size.full()
    }
    /// Samples to a line of a macroblock in plane `c`, and its lines.
    #[inline(always)]
    pub fn side(&self, c: usize) -> [usize; 2] {
        match (FILM, c) {
            (_, 0) => [16; 2],
            (true, _) => [8; 2],
            _ => self.maker.size.side(c),
        }
    }
    /// The picture has chroma of fewer samples than luma has, which is made in its own way.
    fn colours(&self) -> bool {
        self.maker.size.planes > 1 && !self.full()
    }
    /// The macroblock at hand has no transform: what it says is what each sample gets.
    pub fn plain(&self) -> bool {
        !FILM && self.maker.plain && self.qp + self.maker.deeper(0) == 0
    }
    /// The macroblock at hand is of a slice that switches streams.
    fn switch(&self) -> Option<Switch> {
        self.switch.filter(|_| !FILM)
    }
    pub fn is_b(&self) -> bool {
        self.job.header.slice_type.is_b()
    }

    /// Makes its macroblocks, to the last one or to where it cannot be read.
    pub fn run(&mut self) -> Done {
        let done = self.make();
        if self.begun {
            // (What was half made is not there.)
            self.maker.mbs[self.at] = Mb::default();
        }
        done
    }
    fn make(&mut self) -> Done {
        let alone = self.job.header.slice_type.is_intra();
        let pairs = self.maker.pairs;
        // Where the upper macroblock of a pair said nothing: whether the lower one does either.
        let mut told = None;
        loop {
            if self.maker.stopped() {
                return Err(Damaged);
            }
            if !alone {
                if let Coded::Lengths(b) = &mut self.coded {
                    let many = b.ue()?;
                    for i in 0..many {
                        self.begin()?;
                        // (The lower one will say how the pair is divided, first of all.)
                        if pairs && self.mb % 2 == 0 && i + 1 == many {
                            self.divide()?;
                        }
                        self.skipped()?;
                        self.end();
                    }
                    if let Coded::Lengths(b) = &self.coded {
                        if many > 0 && !b.more() {
                            return Ok(());
                        }
                    }
                }
            }
            self.begin()?;
            let upper = pairs && self.mb % 2 == 0;
            let says_nothing = match told.take() {
                Some(told) => told,
                None => !alone && self.arithmetic() && self.read_skip(),
            };
            if says_nothing {
                if upper {
                    let lower = self.lower_says_nothing();
                    if !lower {
                        self.divide()?;
                    }
                    told = Some(lower);
                }
                self.skipped()?;
            } else {
                // (After an upper one that said nothing this is known.)
                if upper {
                    self.divide()?;
                }
                self.macroblock()?;
            }
            self.end();
            let over = match &mut self.coded {
                Coded::Arithmetic(c, _) => {
                    if c.overrun() {
                        return Err(Damaged);
                    }
                    !upper && c.terminate()
                }
                Coded::Lengths(b) => !b.more(),
            };
            if over {
                return Ok(());
            }
        }
    }

    /// On to the next macroblock.
    fn begin(&mut self) -> Done {
        self.maker.go_to(self.mb)?;
        (self.y, self.x) = self.maker.place(self.mb);
        self.at = self.y * self.maker.size.columns + self.x;
        self.begun = true;
        if self.maker.pairs && self.mb % 2 == 0 {
            // Until it says so, a pair is divided like the one before it (7.4.4).
            let [left, up] = self.pairs_beside();
            self.field = left.or(up).unwrap_or(false);
        }
        self.stand();
        Ok(())
    }
    fn end(&mut self) {
        self.now.qp = if self.now.kind == Kind::Raw {
            0
        } else {
            self.qp as i8
        };
        self.now.hard = self.now.kind != Kind::Inter || self.switch().is_some();
        self.maker.mbs[self.at] = self.now;
        let row = self.y - self.maker.row;
        self.maker.motion[row & 1][self.x] = self.moves;
        self.begun = false;
        self.mb = self.maker.after(self.mb);
    }

    /// Finds the lines of the macroblock at hand, and who stands around it.
    fn stand(&mut self) {
        let lower = self.y - self.maker.row;
        self.line = self.y * 16;
        if !self.maker.pairs {
            for c in 0..3 {
                self.first[c] = self.step[c] + self.x * self.side(c)[0];
            }
        } else {
            (self.set, self.part) = match (self.field, lower) {
                (false, _) => (0, Part::Whole),
                (true, 0) => (1, Part::Top),
                (true, _) => (2, Part::Bottom),
            };
            for c in 0..3 {
                let ([wide, high], stride) = (self.side(c), self.maker.size.stride(c));
                let (line, apart) = if self.field {
                    (lower, 2)
                } else {
                    (lower * high, 1)
                };
                self.first[c] = (2 + line) * stride + self.x * wide;
                self.step[c] = apart * stride;
            }
            if self.field {
                self.line = self.maker.row / 2 * 16;
            }
        }
        self.look_around(lower);
        self.now = Mb {
            slice: self.id,
            field: self.field,
            ..Mb::default()
        };
        self.moves = Motion {
            field: self.field,
            ..Motion::NONE
        };
    }
    fn look_around(&mut self, lower: usize) {
        let columns = self.maker.size.columns;
        let mbs = &self.maker.mbs;
        let ours =
            |there: bool, at: usize| there && mbs.get(at).is_some_and(|mb| mb.slice == self.id);
        let (first, last) = (self.x == 0, self.x + 1 == columns);
        if !self.maker.pairs {
            let above = self.at.wrapping_sub(columns);
            let left = self.at.wrapping_sub(1);
            self.around = Around {
                left: ours(!first, left),
                up: ours(self.y > 0, above),
                up_left: ours(!first && self.y > 0, above.wrapping_sub(1)),
                up_right: ours(!last && self.y > 0, above.wrapping_add(1)),
                beside: [0, 1, 2, 3].map(|row| (left, row)),
                above,
                corner: (above.wrapping_sub(1), 3),
                across: above.wrapping_add(1),
                other_kind: None,
            };
            return;
        }
        // The upper macroblocks of the pair and of those around it.
        let pair = self.at - lower * columns;
        let (left, up) = (pair.wrapping_sub(1), pair.wrapping_sub(2 * columns));
        let (up_left, up_right) = (up.wrapping_sub(1), up.wrapping_add(1));
        let is_field = |at: usize| mbs.get(at).is_some_and(|mb| mb.field);
        let there = [
            ours(!first, left),
            ours(self.y > 1, up),
            ours(!first && self.y > 1, up_left),
            ours(!last && self.y > 1, up_right),
        ];
        // The lowest lines of a pair above are those of its lower macroblock, but for the upper
        // field's lines of one that is in fields too.
        let lowest = |at: usize| match self.field && lower == 0 && is_field(at) {
            true => at,
            false => at.wrapping_add(columns),
        };
        let other_kind = there[0] && is_field(left) != self.field;
        let beside = |row: usize| match (other_kind, self.field) {
            (false, _) => (left.wrapping_add(lower * columns), row),
            // Every other line of a half is in the upper field, that of each first line among them.
            (true, false) => (left, lower * 2 + row / 2),
            (true, true) => (left + row / 2 * columns, row * 2 % 4),
        };
        self.around = Around {
            left: there[0],
            up: there[1],
            up_left: there[2],
            up_right: there[3],
            beside: [0, 1, 2, 3].map(beside),
            above: lowest(up),
            corner: (lowest(up_left), 3),
            across: lowest(up_right),
            other_kind: other_kind.then_some(left),
        };
        if lower == 1 && !self.field {
            // Above it is the other half of its pair.
            self.around.up = true;
            self.around.above = pair;
            self.around.up_left = there[0];
            self.around.corner = if other_kind {
                (left + columns, 1)
            } else {
                (left, 3)
            };
            self.around.up_right = false;
        }
    }

    pub fn beside(&self) -> [Option<&Mb>; 2] {
        let Around {
            left,
            up,
            beside,
            above,
            ..
        } = self.around;
        let told = |there: bool, at: usize| there.then(|| &self.maker.mbs[at]);
        [told(left, beside[0].0), told(up, above)]
    }
    /// How many of the neighbours to the left and above are so.
    fn count(&self, what: impl Fn(&Mb) -> bool) -> usize {
        self.beside()
            .into_iter()
            .flatten()
            .filter(|mb| what(mb))
            .count()
    }

    // -- pairs of macroblocks --------------------------------------------------------------------

    /// Whether the pairs to the left and above are divided into fields, those of this slice.
    fn pairs_beside(&self) -> [Option<bool>; 2] {
        let columns = self.maker.size.columns;
        let pair = self.at - (self.y - self.maker.row) * columns;
        let of = |there: bool, back: usize| {
            let mb = &self.maker.mbs[there.then(|| pair - back)?];
            (mb.slice == self.id).then_some(mb.field)
        };
        [of(self.x > 0, 1), of(self.y > 1, 2 * columns)]
    }
    /// Reads how the pair at hand is divided.
    fn divide(&mut self) -> Done {
        let of_fields = self.pairs_beside().into_iter().flatten();
        let ctx = of_fields.map(usize::from).sum::<usize>();
        let field = match &mut self.coded {
            Coded::Lengths(b) if !b.more() => return Err(Damaged),
            Coded::Lengths(b) => b.flag(),
            Coded::Arithmetic(c, states) => c.bin(&mut states[70 + ctx]),
        };
        if field != self.field {
            self.field = field;
            self.stand();
        }
        Ok(())
    }
    /// The upper macroblock of the pair at hand says nothing: does the lower one?
    fn lower_says_nothing(&mut self) -> bool {
        let columns = self.maker.size.columns;
        self.maker.mbs[self.at] = Mb {
            skipped: true,
            ..self.now
        };
        (self.at, self.y) = (self.at + columns, self.y + 1);
        self.look_around(1);
        let nothing = self.read_skip();
        (self.at, self.y) = (self.at - columns, self.y - 1);
        self.look_around(0);
        nothing
    }

    #[inline(always)]
    fn bin(&mut self, ctx: usize) -> bool {
        match &mut self.coded {
            Coded::Arithmetic(c, states) => c.bin(&mut states[ctx]),
            Coded::Lengths(_) => false,
        }
    }
    pub fn arithmetic(&self) -> bool {
        matches!(self.coded, Coded::Arithmetic(..))
    }

    // -- the kind of a macroblock ----------------------------------------------------------------

    fn read_skip(&mut self) -> bool {
        let ctx = self.count(|mb| !mb.skipped);
        self.bin(if self.is_b() { 24 } else { 11 } + ctx)
    }

    /// One that says nothing at all.
    fn skipped(&mut self) -> Done {
        self.now.skipped = true;
        self.now.kind = Kind::Inter;
        self.changed = false;
        if self.is_b() {
            (self.now.direct, self.now.all_direct) = (15, true);
            self.find_near();
            self.go_direct(15)?;
            self.take_quarters(&[Shape::Four; 4]);
        } else {
            self.now.one = true;
            self.find_near();
            self.go_as_skipped();
            self.take(0, 0, 4, 4);
            if let Some(switch) = self.switch() {
                self.switch_luma(switch, None)?;
                self.switch_chroma(switch)?;
            }
        }
        Ok(())
    }

    fn read_told(&mut self) -> Done<Told> {
        let kind = self.job.header.slice_type;
        let halves = |v: u32| match v {
            1..=3 => Told::Halves(Shape::Whole, [v as u8; 2]),
            _ => {
                let (one, two) = PAIRS[(v as usize - 4) / 2];
                let shape = if v % 2 == 0 {
                    Shape::Rows
                } else {
                    Shape::Columns
                };
                Told::Halves(shape, [one, two])
            }
        };
        if let Coded::Lengths(b) = &mut self.coded {
            let v = b.ue()?;
            if kind == SliceType::Si {
                return match v {
                    0 => Ok(Told::Switching),
                    1..=26 => Ok(Told::Intra(v - 1)),
                    _ => Err(Damaged),
                };
            }
            return match (kind.is_intra(), kind.is_b(), v) {
                (true, _, 0..=25) => Ok(Told::Intra(v)),
                (false, false, 0) => Ok(Told::Halves(Shape::Whole, [1; 2])),
                (false, false, 1) => Ok(Told::Halves(Shape::Rows, [1; 2])),
                (false, false, 2) => Ok(Told::Halves(Shape::Columns, [1; 2])),
                (false, false, 3 | 4) => Ok(Told::Quarters(v == 4)),
                (false, false, 5..=30) => Ok(Told::Intra(v - 5)),
                (false, true, 0) => Ok(Told::Direct),
                (false, true, 1..=21) => Ok(halves(v)),
                (false, true, 22) => Ok(Told::Quarters(false)),
                (false, true, 23..=48) => Ok(Told::Intra(v - 23)),
                _ => Err(Damaged),
            };
        }
        if kind.is_intra() {
            let ctx = self.count(|mb| matches!(mb.kind, Kind::Whole | Kind::Raw));
            return Ok(Told::Intra(self.read_intra(3 + ctx, 5, true)));
        }
        if !kind.is_b() {
            if self.bin(14) {
                return Ok(Told::Intra(self.read_intra(17, 17, false)));
            }
            return Ok(match self.bin(15) {
                false if self.bin(16) => Told::Quarters(false),
                false => Told::Halves(Shape::Whole, [1; 2]),
                true if self.bin(17) => Told::Halves(Shape::Rows, [1; 2]),
                true => Told::Halves(Shape::Columns, [1; 2]),
            });
        }
        let ctx = self.count(|mb| !mb.all_direct);
        if !self.bin(27 + ctx) {
            return Ok(Told::Direct);
        }
        if !self.bin(30) {
            return Ok(halves(1 + u32::from(self.bin(32))));
        }
        let mut v = u32::from(self.bin(31));
        for _ in 0..3 {
            v = v << 1 | u32::from(self.bin(32));
        }
        Ok(match v {
            0..=7 => halves(v + 3),
            13 => Told::Intra(self.read_intra(32, 32, false)),
            14 => halves(11),
            15 => Told::Quarters(false),
            _ => halves((v << 1 | u32::from(self.bin(32))) - 4),
        })
    }
    /// The kind of an intra one: its first bin's context, the one before the others, and whether
    /// these are of an I slice, which has more of them.
    fn read_intra(&mut self, first: usize, base: usize, alone: bool) -> u32 {
        if !self.bin(first) {
            return 0;
        }
        if let Coded::Arithmetic(c, _) = &mut self.coded {
            if c.terminate() {
                return 25;
            }
        }
        let more = usize::from(alone);
        let mut kind = 1 + 12 * u32::from(self.bin(base + 1));
        if self.bin(base + 2) {
            kind += 4 + 4 * u32::from(self.bin(base + 2 + more));
        }
        kind += 2 * u32::from(self.bin(base + 3 + more));
        kind + u32::from(self.bin(base + 3 + 2 * more))
    }

    fn macroblock(&mut self) -> Done {
        match self.read_told()? {
            Told::Intra(25) => self.raw(),
            Told::Intra(kind) => self.intra(kind),
            Told::Switching => {
                self.now.switching = true;
                self.intra(0)
            }
            Told::Direct => {
                self.now.kind = Kind::Inter;
                (self.now.direct, self.now.all_direct) = (15, true);
                self.find_near();
                self.go_direct(15)?;
                self.take_quarters(&[Shape::Four; 4]);
                self.rest(self.maker.inference)
            }
            Told::Halves(shape, lists) => {
                self.now.kind = Kind::Inter;
                self.find_near();
                self.halves(shape, lists)?;
                self.rest(true)
            }
            Told::Quarters(first) => {
                self.now.kind = Kind::Inter;
                self.find_near();
                let shapes = self.quarters(first)?;
                let own = shapes.iter().enumerate().all(|(i, shape)| {
                    if self.now.direct >> i & 1 == 1 {
                        self.maker.inference
                    } else {
                        *shape == Shape::Whole
                    }
                });
                self.rest(own)
            }
        }
    }

    // -- where the parts of an inter macroblock come from ----------------------------------------

    fn halves(&mut self, shape: Shape, lists: [From; 2]) -> Done {
        self.now.one = shape == Shape::Whole;
        let parts: &[(usize, usize, usize, usize)] = match shape {
            Shape::Rows => &[(0, 0, 4, 2), (0, 2, 4, 2)],
            Shape::Columns => &[(0, 0, 2, 4), (2, 0, 2, 4)],
            _ => &[(0, 0, 4, 4)],
        };
        for list in 0..2 {
            for (part, lists) in parts.iter().zip(lists) {
                let entry = if lists >> list & 1 == 1 {
                    self.read_entry(list, part.0, part.1)?
                } else {
                    -1
                };
                self.set_entry(list, *part, entry);
            }
        }
        for list in 0..2 {
            for (i, (part, lists)) in parts.iter().zip(lists).enumerate() {
                if lists >> list & 1 == 1 {
                    let likely = self.near.of_half(shape, i, list);
                    self.read_far(list, *part, likely)?;
                }
            }
        }
        for (bx, by, wide, high) in parts {
            self.take(*bx, *by, *wide, *high);
        }
        Ok(())
    }

    fn quarters(&mut self, first: bool) -> Done<[Shape; 4]> {
        let mut shapes = [Shape::Whole; 4];
        let mut lists = [1u8; 4];
        for i in 0..4 {
            let kind = self.read_quarter()?;
            if !self.is_b() {
                shapes[i] = [Shape::Whole, Shape::Rows, Shape::Columns, Shape::Four][kind];
            } else if kind == 0 {
                (shapes[i], lists[i]) = (Shape::Four, 0);
                self.now.direct |= 1 << i;
            } else {
                (shapes[i], lists[i]) = QUARTERS[kind - 1];
            }
        }
        if self.now.direct != 0 {
            self.go_direct(self.now.direct)?;
        }
        let place = |i: usize| (i % 2 * 2, i / 2 * 2);
        for list in 0..2 {
            for (i, from) in lists.iter().enumerate() {
                let (bx, by) = place(i);
                if self.now.direct >> i & 1 == 1 {
                    continue;
                }
                let entry = match from >> list & 1 {
                    0 => -1,
                    _ if first => 0,
                    _ => self.read_entry(list, bx, by)?,
                };
                self.set_entry(list, (bx, by, 2, 2), entry);
            }
        }
        for list in 0..2 {
            for i in 0..4 {
                if lists[i] >> list & 1 == 0 {
                    continue;
                }
                let (bx, by) = place(i);
                for (px, py, wide, high) in shapes[i].parts() {
                    let part = (bx + px, by + py, *wide, *high);
                    let likely = self.near.likely(list, part.0, part.1, part.2);
                    self.read_far(list, part, likely)?;
                }
            }
        }
        self.take_quarters(&shapes);
        Ok(shapes)
    }

    fn read_quarter(&mut self) -> Done<usize> {
        let most = if self.is_b() { 12 } else { 3 };
        if let Coded::Lengths(b) = &mut self.coded {
            let v = b.ue()?;
            return if v <= most {
                Ok(v as usize)
            } else {
                Err(Damaged)
            };
        }
        if !self.is_b() {
            return Ok(match self.bin(21) {
                true => 0,
                false if !self.bin(22) => 1,
                _ => 3 - usize::from(self.bin(23)),
            });
        }
        if !self.bin(36) {
            return Ok(0);
        }
        if !self.bin(37) {
            return Ok(1 + usize::from(self.bin(39)));
        }
        let mut v = 3;
        if self.bin(38) {
            if self.bin(39) {
                return Ok(11 + usize::from(self.bin(39)));
            }
            v = 7;
        }
        v += 2 * usize::from(self.bin(39));
        Ok(v + usize::from(self.bin(39)))
    }

    /// Which entry of a list the part that begins at a block is from.
    fn read_entry(&mut self, list: usize, bx: usize, by: usize) -> Done<i8> {
        let most = self.lists()[list].len() as u32;
        if most == 0 {
            return Err(Damaged);
        }
        if most == 1 {
            return Ok(0);
        }
        let ctx = self.near.later(list, bx, by);
        let v = match &mut self.coded {
            Coded::Lengths(b) if most == 2 => 1 - b.read(1),
            Coded::Lengths(b) => b.ue()?,
            Coded::Arithmetic(c, states) => {
                let (mut v, mut ctx) = (0, 54 + ctx);
                while c.bin(&mut states[ctx]) {
                    ctx = if v == 0 { 58 } else { 59 };
                    v += 1;
                    if v > 31 {
                        return Err(Damaged);
                    }
                }
                v
            }
        };
        if v < most {
            Ok(v as i8)
        } else {
            Err(Damaged)
        }
    }
    fn set_entry(
        &mut self,
        list: usize,
        (bx, by, wide, high): (usize, usize, usize, usize),
        entry: i8,
    ) {
        self.near
            .set_entry(list, (bx, by, wide, high), entry, entry > 0);
        let picture = self.number(list, entry);
        let (at, size) = ((by + bx / 2, 2), (wide / 2, high / 2));
        fill(&mut self.moves.refs[list], at, size, entry);
        fill(&mut self.moves.pictures[list], at, size, picture);
    }
    /// How far a part is from where it stands in that picture, told as how far from what was likely.
    fn read_far(
        &mut self,
        list: usize,
        part: (usize, usize, usize, usize),
        likely: [i16; 2],
    ) -> Done {
        let sums = self.near.told(list, part.0, part.1);
        let mut far = likely;
        let mut told = [0u8; 2];
        for i in 0..2 {
            let v = match &mut self.coded {
                Coded::Lengths(b) => b.se()?,
                Coded::Arithmetic(c, states) => {
                    let base = if i == 0 { 40 } else { 47 };
                    let ctx = usize::from(sums[i] > 2) + usize::from(sums[i] > 32);
                    let mut v = 0;
                    if c.bin(&mut states[base + ctx]) {
                        v = 1;
                        while v < 9 && c.bin(&mut states[base + 2 + (v as usize).min(4)]) {
                            v += 1;
                        }
                        if v == 9 {
                            let mut k = 3;
                            while c.bypass() {
                                v += 1 << k;
                                k += 1;
                                if k > 20 {
                                    return Err(Damaged);
                                }
                            }
                            v += c.bypass_bits(k) as i32;
                        }
                    }
                    told[i] = v.min(100) as u8;
                    if v > 0 && c.bypass() {
                        -v
                    } else {
                        v
                    }
                }
            };
            far[i] = far[i].wrapping_add(v as i16);
        }
        self.set_far(list, part, far, told);
        Ok(())
    }
    pub fn set_far(
        &mut self,
        list: usize,
        (bx, by, wide, high): (usize, usize, usize, usize),
        far: [i16; 2],
        told: [u8; 2],
    ) {
        self.near.set_far(list, (bx, by, wide, high), far, told);
        let (at, size) = ((by * 4 + bx, 4), (wide, high));
        fill(&mut self.moves.far[list], at, size, far);
        fill(&mut self.now.told[list], at, size, told);
    }

    // -- what an inter macroblock adds -----------------------------------------------------------

    /// `eight`: its parts are large enough for the transform of 8 x 8.
    fn rest(&mut self, eight: bool) -> Done {
        self.read_pattern(false)?;
        if self.now.luma != 0 && eight && self.job.pps.transform_8x8_mode_flag {
            self.now.eight = self.read_eight();
        }
        if self.now.luma != 0 || self.now.chroma != 0 {
            self.read_quantiser()?;
        } else {
            self.changed = false;
        }
        if let Some(switch) = self.switch() {
            self.now.eight = false;
            self.switch_luma(switch, None)?;
            return self.switch_chroma(switch);
        }
        self.luma(0, None, None)?;
        if self.full() {
            self.luma(1, None, None)?;
            return self.luma(2, None, None);
        }
        self.chroma(None)
    }

    fn read_eight(&mut self) -> bool {
        if let Coded::Lengths(b) = &mut self.coded {
            return b.flag();
        }
        let ctx = self.count(|mb| mb.eight);
        self.bin(399 + ctx)
    }

    // -- intra macroblocks -----------------------------------------------------------------------

    fn intra(&mut self, kind: u32) -> Done {
        let whole = (kind > 0).then(|| (kind - 1) & 3);
        if whole.is_some() {
            self.now.kind = Kind::Whole;
            self.now.luma = if kind >= 13 { 15 } else { 0 };
            self.now.chroma = ((kind - 1) >> 2) as u8 % 3;
        } else if self.job.pps.transform_8x8_mode_flag && !self.now.switching && self.read_eight() {
            self.now.kind = Kind::Parts8;
            self.now.eight = true;
        }
        self.look_at_samples();
        let mut modes = [0u8; 16];
        match self.now.kind {
            Kind::Parts4 => {
                for (i, (bx, by)) in PLACES.into_iter().enumerate() {
                    modes[i] = self.read_mode(bx, by, 1)?;
                }
            }
            Kind::Parts8 => {
                for (i, mode) in modes.iter_mut().take(4).enumerate() {
                    *mode = self.read_mode(i % 2 * 2, i / 2 * 2, 2)?;
                }
            }
            _ => {}
        }
        if self.colours() {
            self.now.chroma_mode = self.read_chroma_mode()?;
        } else {
            self.now.chroma = 0;
        }
        if whole.is_none() {
            self.read_pattern(true)?;
        }
        if whole.is_some() || self.now.luma != 0 || self.now.chroma != 0 {
            self.read_quantiser()?;
        } else {
            self.changed = false;
        }
        let switch = self.switch().filter(|_| self.now.switching);
        match switch {
            Some(switch) => self.switch_luma(switch, Some(&modes))?,
            None => self.luma(0, whole, Some(&modes))?,
        }
        if self.full() {
            self.luma(1, whole, Some(&modes))?;
            return self.luma(2, whole, Some(&modes));
        }
        if !self.colours() {
            return Ok(());
        }
        // The modes are numbered otherwise than luma's.
        let mode = [2, 1, 0, 3][usize::from(self.now.chroma_mode)];
        self.predict_whole(1, mode);
        self.predict_whole(2, mode);
        match switch {
            Some(switch) => self.switch_chroma(switch),
            None => self.chroma(Some(mode)),
        }
    }

    /// Whether intra prediction may look at a neighbour: not at an inter one, if the stream says so.
    fn may_see(&self, there: bool, at: usize) -> bool {
        there
            && (!self.job.pps.constrained_intra_pred_flag || self.maker.mbs[at].kind != Kind::Inter)
    }
    /// The same for its samples: those of the kind that switches streams are for their like alone then.
    fn may_take(&self, there: bool, at: usize) -> bool {
        self.may_see(there, at)
            && (!self.job.pps.constrained_intra_pred_flag
                || !self.maker.mbs[at].switching
                || self.now.switching)
    }
    fn look_at_samples(&mut self) {
        let around = self.around;
        let beside = |row: usize| self.may_take(around.left, around.beside[row].0);
        let up_left = self.may_take(around.up_left, around.corner.0);
        let mut seen = Seen {
            left: [0, 1, 2, 3].map(beside),
            up: self.may_take(around.up, around.above),
            corner: [up_left, beside(0), beside(1), beside(2)],
            up_right: self.may_take(around.up_right, around.across),
        };
        if let Some(upper) = around.other_kind.filter(|_| !self.field) {
            // Its lines lie beside those of both fields, by turns, the last one of each row of
            // blocks beside one of the lower field.
            let lower = self.may_take(true, upper + self.maker.size.columns);
            seen.left = [lower && self.may_take(true, upper); 4];
            seen.corner = [up_left, lower, lower, lower];
        }
        self.seen = seen;
    }

    /// The mode of a part of `n` x `n` blocks (8.3.1.1).
    fn read_mode(&mut self, bx: usize, by: usize, n: usize) -> Done<u8> {
        let around = &self.around;
        let of = |there: bool, at: usize, block: usize| -> Option<u8> {
            self.may_see(there, at)
                .then(|| self.maker.mbs[at].modes[block])
        };
        let a = if bx > 0 {
            Some(self.now.modes[by * 4 + bx - 1])
        } else {
            let (at, row) = around.beside[by];
            of(around.left, at, row * 4 + 3)
        };
        let b = if by > 0 {
            Some(self.now.modes[by * 4 + bx - 4])
        } else {
            of(around.up, around.above, 12 + bx)
        };
        let likely = match (a, b) {
            (Some(a), Some(b)) => a.min(b),
            _ => 2,
        };
        let (same, rest) = match &mut self.coded {
            Coded::Lengths(b) => match b.flag() {
                true => (true, 0),
                false => (false, b.read(3) as u8),
            },
            Coded::Arithmetic(c, states) => match c.bin(&mut states[68]) {
                true => (true, 0),
                false => {
                    let bits = c.bins(&mut states[69], 3) as u8;
                    // (The lowest one comes first.)
                    (false, bits >> 2 | bits & 2 | (bits & 1) << 2)
                }
            },
        };
        let mode = if same {
            likely
        } else {
            rest + u8::from(rest >= likely)
        };
        for y in by..by + n {
            self.now.modes[y * 4 + bx..][..n].fill(mode);
        }
        Ok(mode)
    }

    fn read_chroma_mode(&mut self) -> Done<u8> {
        if let Coded::Lengths(b) = &mut self.coded {
            let v = b.ue()?;
            return if v <= 3 { Ok(v as u8) } else { Err(Damaged) };
        }
        let ctx = self.count(|mb| mb.chroma_mode != 0);
        let mut v = 0;
        if self.bin(64 + ctx) {
            v = 1;
            while v < 3 && self.bin(67) {
                v += 1;
            }
        }
        Ok(v)
    }

    /// Which parts have coefficients (7.3.5, 9.3.3.1.1.4).
    fn read_pattern(&mut self, intra: bool) -> Done {
        let colours = self.colours();
        if let Coded::Lengths(b) = &mut self.coded {
            let table: &[u8] = match (colours, intra) {
                (true, true) => &CBP_INTRA_CHROMA,
                (true, false) => &CBP_INTER_CHROMA,
                (false, true) => &CBP_INTRA,
                (false, false) => &CBP_INTER,
            };
            let v = table.get(b.ue()? as usize).ok_or(Damaged)?;
            (self.now.luma, self.now.chroma) = (v & 15, v >> 4);
            return Ok(());
        }
        let near = self
            .beside()
            .map(|mb| mb.map(|mb| (mb.kind == Kind::Raw, mb.chroma)));
        // A raw one has everything; what is not there counts as if it had.
        let bare = |there: bool, at: usize, part: usize| {
            let mb = &self.maker.mbs;
            there && mb[at].kind != Kind::Raw && mb[at].luma >> part & 1 == 0
        };
        let around = &self.around;
        let left = [0, 2].map(|row| {
            let (at, row) = around.beside[row];
            bare(around.left, at, row / 2 * 2 + 1)
        });
        let up = [2, 3].map(|part| bare(around.up, around.above, part));
        for i in 0..4 {
            let own = self.now.luma;
            let a = if i & 1 == 1 {
                own >> (i - 1) & 1 == 0
            } else {
                left[i / 2]
            };
            let b = if i & 2 == 2 {
                own >> (i - 2) & 1 == 0
            } else {
                up[i]
            };
            if self.bin(73 + usize::from(a) + 2 * usize::from(b)) {
                self.now.luma |= 1 << i;
            }
        }
        if !colours {
            return Ok(());
        }
        let has = |n: usize, least: u8| {
            usize::from(near[n].is_some_and(|(raw, chroma)| raw || chroma >= least))
        };
        if self.bin(77 + has(0, 1) + 2 * has(1, 1)) {
            let more = self.bin(81 + has(0, 2) + 2 * has(1, 2));
            self.now.chroma = 1 + u8::from(more);
        }
        Ok(())
    }

    fn read_quantiser(&mut self) -> Done {
        let delta = match &mut self.coded {
            Coded::Lengths(b) => b.se()?,
            Coded::Arithmetic(c, states) => {
                let mut v = 0;
                let mut ctx = 60 + usize::from(self.changed);
                while c.bin(&mut states[ctx]) {
                    ctx = if v == 0 { 62 } else { 63 };
                    v += 1;
                    if v > 200 {
                        return Err(Damaged);
                    }
                }
                if v & 1 == 1 {
                    (v + 1) >> 1
                } else {
                    -(v >> 1)
                }
            }
        };
        self.changed = delta != 0;
        let more = self.maker.deeper(0);
        if delta.abs() > 26 + more {
            return Err(Damaged);
        }
        self.qp = (self.qp + delta + 52 + 2 * more).rem_euclid(52 + more) - more;
        Ok(())
    }

    /// Samples that stand in the stream as they are.
    fn raw(&mut self) -> Done {
        self.now.kind = Kind::Raw;
        (self.now.luma, self.now.chroma, self.now.averages) = (15, 2, 7);
        self.now.counts = [[16; 16]; 3];
        self.now.filled = u16::MAX;
        self.changed = false;
        let (data, start) = match &mut self.coded {
            Coded::Arithmetic(c, _) => (c.data(), c.byte_pos()),
            Coded::Lengths(b) => {
                // (They count as coefficients.)
                let b = match &mut self.apart {
                    Some([intra, _]) => intra.as_mut().ok_or(Damaged)?,
                    None => b,
                };
                let at = b.byte();
                (b.data(), at)
            }
        };
        let mut bit = start * 8;
        for c in 0..self.maker.size.planes {
            let bits = self.maker.depth[usize::from(c > 0)];
            let [wide, high] = self.side(c);
            let (at, stride) = (self.first[c], self.step[c]);
            for r in 0..high {
                for v in &mut self.maker.band.planes[c][at + r * stride..][..wide] {
                    let mut read = 0;
                    for _ in 0..bits {
                        let byte = data.get(bit >> 3).ok_or(Damaged)?;
                        read = read << 1 | i32::from(byte >> (7 - (bit & 7)) & 1);
                        bit += 1;
                    }
                    *v = S::of(read);
                }
            }
        }
        let end = bit.div_ceil(8);
        match &mut self.coded {
            Coded::Arithmetic(c, _) => *c = Cabac::new(data, end),
            Coded::Lengths(b) => match &mut self.apart {
                Some([Some(intra), _]) => intra.go_to_byte(end),
                _ => b.go_to_byte(end),
            },
        }
        Ok(())
    }

    // -- coefficients ----------------------------------------------------------------------------

    /// What a neighbour that is not to be seen counts as: in the arithmetic way some for an intra macroblock and
    /// none for others, and in the other way nothing at all.
    fn unseen(&self) -> u8 {
        match self.arithmetic() {
            true => u8::from(self.now.kind != Kind::Inter),
            false => UNSEEN,
        }
    }
    /// Puts the counts of the blocks around the macroblock in plane `c` into their cells.
    fn look_at_counts(&mut self, c: usize) {
        let (around, mbs, unseen) = (&self.around, &self.maker.mbs, self.unseen());
        // (Where the coefficients of inter macroblocks come apart they may be lost: an intra one that is to do
        // without such neighbours takes them for empty. The latest text of the standard has them as not there,
        // but the streams there are go by the older one.)
        let alone = !FILM && self.apart.is_some() && self.now.kind != Kind::Inter;
        let of = |there: bool, mb: usize, block: usize| match there {
            true if alone && !self.may_see(there, mb) => 0,
            true => mbs[mb].counts[c][block & 15],
            false => unseen,
        };
        // Chroma has two blocks beside each other, and half the rows, or all of them.
        let half = u32::from(self.side(c)[1] == 8);
        let (wide, last) = match c == 0 || self.full() {
            true => (4, 12),
            false => (2, (6 >> half) / 2 * 2),
        };
        // (Its own blocks have none until they say so.)
        let mut cells = [0; 25];
        for (row, cell) in (0..4 >> half).zip([5, 10, 15, 20]) {
            let (mb, row) = around.beside[row << half];
            cells[cell] = of(around.left, mb, (row >> half) * wide + wide - 1);
        }
        for bx in 0..wide {
            cells[1 + bx] = of(around.up, around.above, last + bx);
        }
        self.cells[c] = cells;
    }
    /// The counts to the left of a block and above it.
    #[inline(always)]
    fn counts_near(&self, c: usize, bx: usize, by: usize) -> [u8; 2] {
        let (cells, at) = (&self.cells[c], (by & 3) * 5 + (bx & 3) + 6);
        [cells[at - 1], cells[at - 5]]
    }
    /// So many coefficients has a block, those around it will want to know.
    #[inline(always)]
    fn counted(&mut self, c: usize, bx: usize, by: usize, count: u8) {
        self.cells[c][(by & 3) * 5 + (bx & 3) + 6] = count;
        let wide = if c == 0 || self.full() { 4 } else { 2 };
        self.now.counts[c][(by * wide + bx) & 15] = count;
    }
    /// The same for a block of 8 x 8, of which it is said whether it has any: only its like counts, and
    /// samples as they are.
    fn eights_near(&self, c: usize, bx: usize, by: usize) -> [u8; 2] {
        let around = &self.around;
        let [left, up] = self.counts_near(c, bx, by);
        let of = |there: bool, mb: usize, count: u8| {
            let Some(mb) = there.then(|| &self.maker.mbs[mb]) else {
                return self.unseen();
            };
            match (mb.eight, self.maker.own_way) {
                (true, _) => count,
                (false, true) => self.unseen(),
                (false, false) => u8::from(mb.kind == Kind::Raw),
            }
        };
        [
            match bx {
                0 => of(around.left, around.beside[by].0, left),
                _ => left,
            },
            match by {
                0 => of(around.up, around.above, up),
                _ => up,
            },
        ]
    }

    /// Reads one block of coefficients of plane `c` and puts those that are not 0 into `out`. `near`: what the
    /// blocks beside it have. Returns how many there are.
    #[inline(always)]
    fn block<N: Number, const KIND: usize, const L: usize>(
        &mut self,
        c: usize,
        near: [u8; 2],
        places: Places<L>,
        out: &mut [N; L],
    ) -> Done<u8> {
        let field = self.part != Part::Whole;
        let Coded::Arithmetic(cabac, states) = &mut self.coded else {
            return self.block_of_lengths::<N, KIND, L>(near, places, out);
        };
        let states = match (&mut self.more, c) {
            (Some(more), 1..) if !FILM => &mut more[(c - 1) & 1],
            _ => states,
        };
        let some = match KIND {
            LUMA_8X8 => SOME_8X8,
            CHROMA_AVERAGES_8 => 85 + CHROMA_AVERAGES * 4,
            kind => 85 + kind * 4,
        };
        if KIND != LUMA_8X8 || !FILM && self.maker.size.full() {
            let [a, b] = near.map(|n| usize::from(n > 0));
            if !cabac.bin(&mut states[some + a + 2 * b]) {
                return Ok(0);
            }
        }
        match field {
            false => coefficients::<N, KIND, L, false>(cabac, states, places, out),
            true => coefficients::<N, KIND, L, true>(cabac, states, places, out),
        }
    }
    /// The same where they are written in codes of their own length.
    #[inline(always)]
    fn block_of_lengths<N: Number, const KIND: usize, const L: usize>(
        &mut self,
        near: [u8; 2],
        places: Places<L>,
        out: &mut [N; L],
    ) -> Done<u8> {
        let chroma = matches!(KIND, CHROMA_AVERAGES | CHROMA_AVERAGES_8);
        // Their mean, or the one there is.
        let near = (!chroma).then_some(match u32::from(near[0]) + u32::from(near[1]) {
            sum @ 0..=127 => (sum + 1) >> 1,
            sum => sum & 127,
        });
        let most = match KIND {
            CHROMA_AVERAGES => 4,
            CHROMA_AVERAGES_8 => 8,
            LUMA_REST | CHROMA_REST => 15,
            _ => 16,
        };
        let mut read = Levels::default();
        let mut all = |bits: &mut Bits| {
            let many = how_many(bits, near, most)?;
            if many[0] > 0 {
                levels(bits, many, (most, chroma), &mut read)?;
            }
            Ok(many[0])
        };
        let count = match (&mut self.apart, &mut self.coded) {
            (Some(rest), _) if !FILM => {
                // What of them is lost or damaged is done without.
                let part = &mut rest[usize::from(self.now.kind == Kind::Inter)];
                let count = part.as_mut().map_or(Ok(0), all);
                if count.is_err() {
                    *part = None;
                }
                count.unwrap_or(0)
            }
            (_, Coded::Lengths(bits)) => all(bits)?,
            _ => return Err(Damaged),
        };
        for (at, v) in read.at.iter().zip(read.value).take(count) {
            places.put(out, usize::from(*at), v);
        }
        Ok(count as u8)
    }

    /// The order in which the coefficients of a block come, for its two sizes: where each belongs, line by line, or
    /// column by column.
    fn scans(&self, columns: bool) -> (&'static [u8; 16], &'static [u8; 64]) {
        static OF4: [[[u8; 16]; 2]; 2] = [turns(&ZIGZAG_4X4, 4), turns(&FIELD_4X4, 4)];
        static OF8: [[[u8; 64]; 2]; 2] = [turns(&ZIGZAG_8X8, 8), turns(&FIELD_8X8, 8)];
        let (field, columns) = (usize::from(self.part != Part::Whole), usize::from(columns));
        (&OF4[field][columns], &OF8[field][columns])
    }

    /// What the averages of the macroblocks beside this one and above it say of plane `c`: whether there are
    /// any, or, in the other way to write, how many coefficients its nearest blocks have.
    fn averages_near(&self, c: usize) -> [u8; 2] {
        if self.arithmetic() {
            let unseen = self.unseen();
            self.beside()
                .map(|mb| mb.map_or(unseen, |mb| mb.averages >> c & 1))
        } else {
            self.counts_near(c, 0, 0)
        }
    }
    /// Reads the coefficients of quarter `i` of plane `c`, which has one transform. Returns how many there are.
    #[inline(always)]
    fn eight<N: Number>(
        &mut self,
        c: usize,
        i: usize,
        mut places: Places<64>,
        out: &mut [N; 64],
    ) -> Done<u8> {
        let (bx, by) = (i % 2 * 2, i / 2 * 2);
        if self.arithmetic() {
            let near = match self.full() {
                true => self.eights_near(c, bx, by),
                false => [0; 2],
            };
            let count = self.block::<N, LUMA_8X8, 64>(c, near, places, out)?;
            // The block is coded: its neighbours count it as having some.
            for (x, y) in [(0, 0), (1, 0), (0, 1), (1, 1)] {
                self.counted(c, bx + x, by + y, u8::from(count > 0));
            }
            return Ok(count);
        }
        // Four blocks, each every fourth coefficient of it.
        let mut all = 0;
        places.apart = 4;
        for part in 0..4 {
            places.first = part;
            let (px, py) = (bx + part % 2, by + part / 2);
            let near = self.counts_near(c, px, py);
            let count = self.block::<N, LUMA_4X4, 64>(c, near, places, out)?;
            self.counted(c, px, py, count);
            all += count;
        }
        Ok(all)
    }

    /// By which of the three planes' lists the coefficients of plane `c` are weighed.
    fn weighed_as(&self, c: usize) -> usize {
        // (One that is made apart is the first one here.)
        (c + self.job.header.colour_plane_id as usize).min(2)
    }

    /// Luma, or a plane of chroma that is made like it. `whole`: the mode of a macroblock predicted at once;
    /// `modes`: of an intra one's parts.
    fn luma(&mut self, c: usize, whole: Option<u32>, modes: Option<&[u8; 16]>) -> Done {
        if self.plain() {
            return self.plain_luma(c, whole, modes);
        }
        // (Of a film it is luma itself.)
        let c = if FILM { 0 } else { c };
        let job = self.job;
        let qp = match c {
            0 => self.qp + self.maker.deeper(0),
            _ => {
                let deeper = self.maker.deeper(1);
                chroma_qp(&job.pps, self.qp, deeper)[c - 1] + deeper
            }
        };
        let (step, up, list) = ((qp % 6) as usize, qp / 6, self.weighed_as(c));
        let set = usize::from(self.now.kind == Kind::Inter);
        let top = self.maker.top[usize::from(c > 0)];
        let (corner, stride) = (self.first[c], self.step[c]);
        if self.now.luma != 0 || whole.is_some() {
            self.look_at_counts(c);
        }
        let mut averages = [0i32; 16];
        if let Some(mode) = whole {
            self.predict_whole(c, mode);
            let near = self.averages_near(c);
            let places = Places::plain(self.scans(false).0);
            if self.block::<_, LUMA_AVERAGES, 16>(c, near, places, &mut averages)? > 0 {
                self.now.averages |= 1 << c;
                hadamard(&mut averages);
                let by = job.factors.of4[list][step][0];
                averages = averages.map(|v| scale(v, by, up, 6));
            }
        }
        let (scan4, scan8) = self.scans(true);
        if self.now.eight {
            for i in 0..4 {
                let (bx, by) = (i % 2 * 2, i / 2 * 2);
                if let Some(modes) = modes {
                    self.predict_part(c, bx, by, 8, modes[i]);
                }
                if self.now.luma >> i & 1 == 0 {
                    continue;
                }
                let mut block = [S::Number::default(); 64];
                let places = Places {
                    scan: scan8,
                    first: 0,
                    apart: 1,
                    factors: &job.factors.of8[list * 2 + set][step],
                    up,
                    all: 6,
                };
                let count = self.eight(c, i, places, &mut block)?;
                if count > 0 {
                    self.now.fill(c, 0x33 << (by * 4 + bx));
                    let at = corner + by * 4 * stride + bx * 4;
                    let out = &mut self.maker.band.planes[c][at..];
                    if count == 1 && block[0] != S::Number::default() {
                        S::add_average::<8>(out, stride, block[0].get(), top);
                    } else {
                        S::add_8x8(out, stride, &block, top);
                    }
                }
            }
            return Ok(());
        }
        let places = Places {
            scan: scan4,
            first: usize::from(whole.is_some()),
            apart: 1,
            factors: &job.factors.of4[set * 3 + list][step],
            up,
            all: 4,
        };
        for (quarter, blocks) in PLACES.as_chunks::<4>().0.iter().enumerate() {
            let coded = self.now.luma >> quarter & 1 == 1;
            let parts = modes.filter(|_| whole.is_none());
            if !coded && parts.is_none() && whole.is_none() {
                continue;
            }
            for (i, (bx, by)) in blocks.iter().copied().enumerate() {
                if let Some(modes) = parts {
                    self.predict_part(c, bx, by, 4, modes[quarter * 4 + i]);
                }
                let at = corner + by * 4 * stride + bx * 4;
                let average = averages[(by * 4 + bx) & 15];
                if coded {
                    let near = self.counts_near(c, bx, by);
                    let mut block = [S::Number::default(); 16];
                    let count = match whole.is_some() {
                        true => self.block::<_, LUMA_REST, 16>(c, near, places, &mut block)?,
                        false => self.block::<_, LUMA_4X4, 16>(c, near, places, &mut block)?,
                    };
                    self.counted(c, bx, by, count);
                    if count > 0 {
                        self.now.fill(c, 1 << (by * 4 + bx));
                        let out = &mut self.maker.band.planes[c][at..];
                        if whole.is_some() {
                            block[0] = S::Number::of(average);
                        } else if count == 1 && block[0] != S::Number::default() {
                            S::add_average::<4>(out, stride, block[0].get(), top);
                            continue;
                        }
                        S::add_4x4(out, stride, &block, top);
                        continue;
                    }
                }
                if average != 0 {
                    let plane = &mut self.maker.band.planes[c][at..];
                    S::add_average::<4>(plane, stride, average, top);
                }
            }
        }
        Ok(())
    }

    /// The same of a macroblock without a transform.
    fn plain_luma(&mut self, c: usize, whole: Option<u32>, modes: Option<&[u8; 16]>) -> Done {
        let top = self.maker.top[usize::from(c > 0)];
        let (corner, stride) = (self.first[c], self.step[c]);
        let (scan4, scan8) = self.scans(false);
        // (Where it is predicted down or across, each sample says how it differs from the one before it.)
        let along = |mode: u8| (mode < 2).then_some(mode == 1);
        self.look_at_counts(c);
        // Of one predicted at once: all of it.
        let mut all = [0i32; 256];
        if let Some(mode) = whole {
            self.predict_whole(c, mode);
            let mut averages = [0i32; 16];
            let near = self.averages_near(c);
            let places = Places::plain(scan4);
            if self.block::<_, LUMA_AVERAGES, 16>(c, near, places, &mut averages)? > 0 {
                self.now.averages |= 1 << c;
            }
            for (i, v) in averages.into_iter().enumerate() {
                all[i / 4 * 64 + i % 4 * 4] = v;
            }
        }
        if self.now.eight {
            for i in 0..4 {
                let (bx, by) = (i % 2 * 2, i / 2 * 2);
                let mode = modes.map(|modes| modes[i]);
                if let Some(mode) = mode {
                    self.predict_part(c, bx, by, 8, mode);
                }
                if self.now.luma >> i & 1 == 0 {
                    continue;
                }
                let mut block = [0i32; 64];
                if self.eight(c, i, Places::plain(scan8), &mut block)? > 0 {
                    self.now.fill(c, 0x33 << (by * 4 + bx));
                    let out = &mut self.maker.band.planes[c][corner + by * 4 * stride + bx * 4..];
                    add_plain(out, stride, (&mut block, 8), mode.and_then(along), top);
                }
            }
            return Ok(());
        }
        let places = Places {
            first: usize::from(whole.is_some()),
            ..Places::plain(scan4)
        };
        for (i, (bx, by)) in PLACES.into_iter().enumerate() {
            let mode = modes.filter(|_| whole.is_none()).map(|modes| modes[i]);
            if let Some(mode) = mode {
                self.predict_part(c, bx, by, 4, mode);
            }
            if self.now.luma >> (i / 4) & 1 == 0 {
                continue;
            }
            let near = self.counts_near(c, bx, by);
            let mut block = [0i32; 16];
            let count = match whole.is_some() {
                true => self.block::<_, LUMA_REST, 16>(c, near, places, &mut block)?,
                false => self.block::<_, LUMA_4X4, 16>(c, near, places, &mut block)?,
            };
            self.counted(c, bx, by, count);
            if count == 0 {
                continue;
            }
            self.now.fill(c, 1 << (by * 4 + bx));
            if whole.is_some() {
                for (i, v) in block.into_iter().enumerate().skip(1) {
                    all[(by * 4 + i / 4) * 16 + bx * 4 + i % 4] = v;
                }
            } else {
                let out = &mut self.maker.band.planes[c][corner + by * 4 * stride + bx * 4..];
                add_plain(out, stride, (&mut block, 4), mode.and_then(along), top);
            }
        }
        if let Some(mode) = whole {
            let out = &mut self.maker.band.planes[c][corner..];
            add_plain(out, stride, (&mut all, 16), along(mode as u8), top);
        }
        Ok(())
    }

    /// Luma of a macroblock whose prediction goes through the transform as well ([`switch`]), also where the
    /// stream adds nothing. `modes`: of an intra one's parts.
    fn switch_luma(&mut self, switch: Switch, modes: Option<&[u8; 16]>) -> Done {
        let job = self.job;
        let steps = Steps {
            told: self.qp,
            kept: switch.kept,
            over: switch.over,
            factors: &job.factors.of4[if modes.is_some() { 0 } else { 3 }],
        };
        let (corner, stride, top) = (self.first[0], self.step[0], self.maker.top[0]);
        let (scan, _) = self.scans(false);
        self.look_at_counts(0);
        for (i, (bx, by)) in PLACES.into_iter().enumerate() {
            if let Some(modes) = modes {
                self.predict_part(0, bx, by, 4, modes[i]);
            }
            let mut block = [0i32; 16];
            if self.now.luma >> (i / 4) & 1 == 1 {
                let near = self.counts_near(0, bx, by);
                let places = Places::plain(scan);
                let count = self.block::<_, LUMA_4X4, 16>(0, near, places, &mut block)?;
                self.counted(0, bx, by, count);
            }
            let out = &mut self.maker.band.planes[0][corner + by * 4 * stride + bx * 4..];
            switch::luma(out, stride, &block, &steps, top);
        }
        Ok(())
    }
    /// The same for chroma, which is predicted already.
    fn switch_chroma(&mut self, switch: Switch) -> Done {
        if !self.colours() {
            return Ok(());
        }
        let job = self.job;
        let (told, kept) = (
            chroma_qp(&job.pps, self.qp, 0),
            chroma_qp(&job.pps, switch.kept, 0),
        );
        let set = if self.now.kind == Kind::Inter { 4 } else { 1 };
        let (scan, _) = self.scans(false);
        let mut averages = [[0i32; 4]; 2];
        let mut blocks = [[[0i32; 16]; 4]; 2];
        if self.now.chroma > 0 {
            for (c, averages) in averages.iter_mut().enumerate() {
                let places = Places::plain(&[0, 1, 2, 3]);
                self.block::<_, CHROMA_AVERAGES, 4>(c + 1, [0; 2], places, averages)?;
            }
        }
        if self.now.chroma == 2 {
            let places = Places {
                first: 1,
                ..Places::plain(scan)
            };
            for (c, blocks) in blocks.iter_mut().enumerate() {
                self.look_at_counts(c + 1);
                for (i, block) in blocks.iter_mut().enumerate() {
                    let near = self.counts_near(c + 1, i % 2, i / 2);
                    let count = self.block::<_, CHROMA_REST, 16>(c + 1, near, places, block)?;
                    self.counted(c + 1, i % 2, i / 2, count);
                }
            }
        }
        for c in 0..2 {
            let steps = Steps {
                told: told[c],
                kept: kept[c],
                over: switch.over,
                factors: &job.factors.of4[set + c],
            };
            let (corner, stride) = (self.first[c + 1], self.step[c + 1]);
            let out = &mut self.maker.band.planes[c + 1][corner..];
            switch::chroma(
                out,
                stride,
                averages[c],
                &blocks[c],
                &steps,
                self.maker.top[1],
            );
        }
        Ok(())
    }

    /// Chroma of fewer samples than luma. `mode`: of an intra macroblock.
    fn chroma(&mut self, mode: Option<u32>) -> Done {
        if self.now.chroma == 0 {
            return Ok(());
        }
        let high = self.side(1)[1] == 16;
        let blocks = if high { 8 } else { 4 };
        let (job, plain) = (self.job, self.plain());
        let set = if self.now.kind == Kind::Inter { 4 } else { 1 };
        let deeper = self.maker.deeper(1);
        let qp = chroma_qp(&job.pps, self.qp, deeper).map(|qp| qp + deeper);
        let top = self.maker.top[1];
        // The averages of its two or four rows of blocks, two to each.
        let mut averages = [[0i32; 8]; 2];
        for c in 0..2 {
            let near = self.averages_near(c + 1);
            let mut read = [0i32; 8];
            // (And the order they come in.)
            let some = if high {
                let places = Places::plain(&[0, 2, 1, 4, 6, 3, 5, 7]);
                self.block::<_, CHROMA_AVERAGES_8, 8>(c + 1, near, places, &mut read)?
            } else {
                let mut four = [0; 4];
                let places = Places::plain(&[0, 1, 2, 3]);
                let some = self.block::<_, CHROMA_AVERAGES, 4>(c + 1, near, places, &mut four)?;
                read[..4].copy_from_slice(&four);
                some
            };
            if some > 0 {
                self.now.averages |= 2 << c;
                let factor = |qp: i32| job.factors.of4[set + c][(qp % 6) as usize][0];
                averages[c] = match (plain, high) {
                    (true, _) => read,
                    (false, false) => {
                        let ([p, q, r, s, ..], by) = (read, factor(qp[c]));
                        let made = [p + q + r + s, p - q + r - s, p + q - r - s, p - q - r + s];
                        let made =
                            made.map(|v| (v.wrapping_mul(by).wrapping_shl(qp[c] as u32 / 6)) >> 5);
                        std::array::from_fn(|i| made.get(i).copied().unwrap_or(0))
                    }
                    (false, true) => {
                        let qp = qp[c] + 3;
                        averages_of_eight(read).map(|v| scale(v, factor(qp), qp / 6, 6))
                    }
                };
            }
        }
        if self.now.chroma == 2 {
            (1..3).for_each(|c| self.look_at_counts(c));
        }
        if plain {
            return self.plain_chroma(&averages, blocks, mode);
        }
        let (scan, _) = self.scans(true);
        for c in 0..2 {
            let (corner, stride) = (self.first[c + 1], self.step[c + 1]);
            let places = Places {
                scan,
                first: 1,
                apart: 1,
                factors: &job.factors.of4[set + c][(qp[c] % 6) as usize],
                up: qp[c] / 6,
                all: 4,
            };
            for (i, average) in averages[c].into_iter().enumerate().take(blocks) {
                let (bx, by) = (i % 2, i / 2);
                let at = corner + by * 4 * stride + bx * 4;
                if self.now.chroma == 2 {
                    let mut block = [S::Number::default(); 16];
                    let near = self.counts_near(c + 1, bx, by);
                    let count =
                        self.block::<_, CHROMA_REST, 16>(c + 1, near, places, &mut block)?;
                    self.counted(c + 1, i % 2, i / 2, count);
                    if count > 0 {
                        block[0] = S::Number::of(average);
                        let plane = &mut self.maker.band.planes[c + 1][at..];
                        S::add_4x4(plane, stride, &block, top);
                        continue;
                    }
                }
                if average != 0 {
                    let plane = &mut self.maker.band.planes[c + 1][at..];
                    S::add_average::<4>(plane, stride, average, top);
                }
            }
        }
        Ok(())
    }
    /// The same without a transform, once its averages are read, of so many blocks.
    #[cold]
    fn plain_chroma(&mut self, averages: &[[i32; 8]; 2], blocks: usize, mode: Option<u32>) -> Done {
        let places = Places {
            first: 1,
            ..Places::plain(self.scans(false).0)
        };
        for (c, averages) in (1..).zip(averages) {
            // All of it.
            let mut all = vec![0i32; blocks * 16];
            for (i, average) in averages.iter().enumerate().take(blocks) {
                let (bx, by) = (i % 2, i / 2);
                let mut block = [0i32; 16];
                if self.now.chroma == 2 {
                    let near = self.counts_near(c, bx, by);
                    let count = self.block::<_, CHROMA_REST, 16>(c, near, places, &mut block)?;
                    self.counted(c, bx, by, count);
                }
                block[0] = *average;
                for (i, v) in block.into_iter().enumerate() {
                    all[(by * 4 + i / 4) * 8 + bx * 4 + i % 4] = v;
                }
            }
            let along = mode.filter(|mode| *mode < 2).map(|mode| mode == 1);
            let out = &mut self.maker.band.planes[c][self.first[c]..];
            add_plain(out, self.step[c], (&mut all, 8), along, self.maker.top[1]);
        }
        Ok(())
    }
}
/// An order of places, line by line of `wide` places as it is written; and the same with columns for lines.
const fn turns<const L: usize>(scan: &[usize; L], wide: usize) -> [[u8; L]; 2] {
    let mut both = [[0; L]; 2];
    let mut i = 0;
    while i < L {
        both[0][i] = scan[i] as u8;
        both[1][i] = (scan[i] % wide * wide + scan[i] / wide) as u8;
        i += 1;
    }
    both
}
/// The chroma quantisers of a macroblock whose luma has `qp`, without what a deeper picture adds.
pub(super) fn chroma_qp(pps: &Pps, qp: i32, deeper: i32) -> [i32; 2] {
    [
        pps.chroma_qp_index_offset,
        pps.second_chroma_qp_index_offset,
    ]
    .map(|offset| {
        let i = qp.saturating_add(offset).clamp(-deeper, 51);
        if i < 0 {
            i
        } else {
            i32::from(CHROMA_QP[i as usize])
        }
    })
}
/// The eight averages of chroma that has as many lines as luma, two to a row, before their quantiser is taken
/// away (8-325).
fn averages_of_eight(c: [i32; 8]) -> [i32; 8] {
    let mut out = [0; 8];
    for x in 0..2 {
        let row = |y: usize| match x {
            0 => c[y * 2] + c[y * 2 + 1],
            _ => c[y * 2] - c[y * 2 + 1],
        };
        let [a, b, c, d] = [row(0), row(1), row(2), row(3)];
        let made = [a + b + c + d, a + b - c - d, a - b - c + d, a - b + c - d];
        for (y, v) in made.into_iter().enumerate() {
            out[y * 2 + x] = v;
        }
    }
    out
}

/// Where the coefficients of a block of `L` belong, in the order they come, and what each is multiplied with
/// on its way there (8.5.12.1).
#[derive(Clone, Copy)]
struct Places<'t, const L: usize> {
    scan: &'t [u8; L],
    /// Of the scan it has every so many places, from so many on.
    first: usize,
    apart: usize,
    factors: &'t [i32; L],
    /// Times `2^(up - all)`.
    up: i32,
    all: i32,
}
impl<'t, const L: usize> Places<'t, L> {
    /// As they come: they are worked on before that.
    fn plain(scan: &'t [u8; L]) -> Self {
        Self {
            scan,
            first: 0,
            apart: 1,
            factors: &[1; L],
            up: 0,
            all: 0,
        }
    }
    #[inline(always)]
    fn put<N: Number>(&self, out: &mut [N; L], i: usize, v: i32) {
        // (There are 4, 8, 16 or 64: no place is beyond them.)
        let at = usize::from(self.scan[(self.first + i * self.apart) & (L - 1)]) & (L - 1);
        out[at] = scale(v, self.factors[at], self.up, self.all);
    }
}

/// The coefficients of a block that has some (9.3.3.1.3): first where they are, then how large. (Each
/// kind has a function of its own, and one for lines of a field: which contexts it uses is known
/// beforehand then.)
#[inline(never)]
fn coefficients<N: Number, const KIND: usize, const L: usize, const FIELD: bool>(
    cabac: &mut Cabac,
    states: &mut States,
    places: Places<L>,
    out: &mut [N; L],
) -> Done<u8> {
    widest(
        #[inline(always)]
        || coefficients_read::<N, KIND, L, FIELD>(cabac, states, places, out),
    )
}
#[inline(always)]
fn coefficients_read<N: Number, const KIND: usize, const L: usize, const FIELD: bool>(
    cabac: &mut Cabac,
    states: &mut States,
    places: Places<L>,
    out: &mut [N; L],
) -> Done<u8> {
    const OFFSET: [usize; 7] = [0, 15, 29, 44, 47, 0, 44];
    const LEVEL: [usize; 7] = [227, 237, 247, 257, 266, 426, 257];
    // Where the contexts of whether there is one begin, and of whether it is the last.
    let (some, last, some8, last8) = if FIELD {
        (277, 338, 436, 451)
    } else {
        (105, 166, 402, 417)
    };
    let of8 = if FIELD {
        &SIG_COEFF_8X8_FIELD
    } else {
        &SIG_COEFF_8X8_FRAME
    };
    let most = [16, 15, 16, 4, 15, 64, 8][KIND];
    // (Kept in registers meanwhile.)
    let mut c = *cabac;
    let mut at = [0u8; 64];
    let mut count = 0;
    let mut i = 0;
    while i + 1 < most {
        let place = match KIND {
            CHROMA_AVERAGES => i.min(2),
            // (Each context for twice as many of them.)
            CHROMA_AVERAGES_8 => (i / 2).min(2),
            _ => i,
        };
        let some = match KIND {
            LUMA_8X8 => some8 + usize::from(of8[i]),
            _ => some + OFFSET[KIND] + place,
        };
        if c.bin(&mut states[some]) {
            at[count & 63] = i as u8;
            count += 1;
            let last = match KIND {
                LUMA_8X8 => last8 + usize::from(LAST_COEFF_8X8[i]),
                _ => last + OFFSET[KIND] + place,
            };
            if c.bin(&mut states[last]) {
                break;
            }
        }
        i += 1;
    }
    if i + 1 == most {
        at[count & 63] = i as u8;
        count += 1;
    }
    let base = LEVEL[KIND];
    let (mut ones, mut above) = (0usize, 0usize);
    for at in at[..count.min(64)].iter().rev() {
        let ctx = if above > 0 { 0 } else { (1 + ones).min(4) };
        let mut v = 1i32;
        if c.bin(&mut states[base + ctx]) {
            let most = 4 - usize::from(matches!(KIND, CHROMA_AVERAGES | CHROMA_AVERAGES_8));
            let ctx = &mut states[base + 5 + above.min(most)];
            v = 2;
            while v < 15 && c.bin(ctx) {
                v += 1;
            }
            if v == 15 {
                let mut k = 0;
                while c.bypass() {
                    v += 1 << k;
                    k += 1;
                    if k > 20 {
                        return Err(Damaged);
                    }
                }
                v += c.bypass_bits(k) as i32;
            }
            above += 1;
        } else {
            ones += 1;
        }
        let v = if c.bypass() { -v } else { v };
        places.put(out, usize::from(*at), v);
    }
    *cabac = c;
    Ok(count as u8)
}
