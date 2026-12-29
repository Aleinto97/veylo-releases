//! The macroblocks of a slice (7.3.4, 7.3.5): what the bits say, and the samples made of it at once,
//! from neighbours no filter has touched yet.

use std::sync::Arc;

use super::super::bands::Sample;
use super::bits::{levels, Bits, Damaged, Done};
use super::frame::{side, Frame, Motion};
use super::inter::{Room, Weight};
use super::motion::{Near, Shape};
use super::picture::{Kind, Maker, Mb};
use super::residual::{add_4x4, add_8x8, add_average, hadamard, scale, Factors};
use super::tables::{
    CBP_INTER, CBP_INTER_CHROMA, CBP_INTRA, CBP_INTRA_CHROMA, CHROMA_QP, FIELD_4X4, FIELD_8X8,
    FIRST_STATES, LAST_COEFF_8X8, SIG_COEFF_8X8_FIELD, SIG_COEFF_8X8_FRAME,
};
use crate::bitstream::cabac::{first_state, Cabac};
use crate::bitstream::h264::{Pps, SliceHeader, ZIGZAG_4X4, ZIGZAG_8X8};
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

/// A slice, and all it needs.
pub(super) struct Job<S> {
    pub header: SliceHeader,
    pub pps: Arc<Pps>,
    pub factors: Arc<Factors>,
    /// Without the bytes that keep start codes out of it.
    pub data: Vec<u8>,
    /// One pair of lists, or three ([`lists_of_pairs`]).
    pub lists: Vec<Lists<S>>,
}

/// The two ways the bits are written.
pub(super) enum Coded<'a> {
    Arithmetic(Cabac<'a>, Box<[u8; 460]>),
    Lengths(Bits<'a>),
}

/// The kinds of residual blocks, numbered as in the standard.
const LUMA_AVERAGES: usize = 0;
const LUMA_REST: usize = 1;
const LUMA_4X4: usize = 2;
const CHROMA_AVERAGES: usize = 3;
const CHROMA_REST: usize = 4;
const LUMA_8X8: usize = 5;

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

pub(super) struct Slice<'a, 'p, S: Sample> {
    pub job: &'a Job<S>,
    pub maker: &'a mut Maker<'p, S>,
    pub coded: Coded<'a>,
    /// From 1 on, and 0 for no slice.
    pub id: u16,
    /// The macroblock at hand, by its number, and where it stands: its place, the row and the place
    /// there.
    pub mb: usize,
    pub at: usize,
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
    /// Where blocks from other pictures are worked out.
    pub room: Option<Box<Room<S>>>,
}

impl<'a, 'p, S: Sample> Slice<'a, 'p, S> {
    pub fn new(job: &'a Job<S>, maker: &'a mut Maker<'p, S>) -> Done<Self> {
        let (header, pps) = (&job.header, &job.pps);
        let qp = pps
            .pic_init_qp_minus26
            .saturating_add(header.slice_qp_delta)
            .saturating_add(26);
        if !(-maker.deeper(0)..=51).contains(&qp) {
            return Err(Damaged);
        }
        let coded = if pps.entropy_coding_mode_flag {
            let table = if header.slice_type.is_intra() {
                0
            } else {
                1 + header.cabac_init_idc as usize
            };
            let mut states = Box::new([0u8; 460]);
            for (s, [m, n]) in states.iter_mut().zip(FIRST_STATES[table]) {
                *s = first_state(i32::from(m), i32::from(n), qp);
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
            room: None,
            job,
            maker,
            coded,
        };
        it.weights = it.weigh();
        Ok(it)
    }

    /// The lists the macroblock at hand goes by.
    pub fn lists(&self) -> &'a Lists<S> {
        &self.job.lists[self.set]
    }
    /// The picture has more than its luma.
    fn colours(&self) -> bool {
        self.maker.size.planes > 1
    }
    pub fn is_b(&self) -> bool {
        self.job.header.slice_type.is_b()
    }

    pub fn run(&mut self) -> Done {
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
        self.maker.mbs[self.at] = self.now;
        let row = self.y - self.maker.row;
        self.maker.motion[row * self.maker.size.columns + self.x] = self.moves;
        self.mb += 1;
        self.maker.next = self.mb;
    }

    /// Finds the lines of the macroblock at hand, and who stands around it.
    fn stand(&mut self) {
        let lower = self.y - self.maker.row;
        self.line = self.y * 16;
        if !self.maker.pairs {
            for c in 0..3 {
                self.first[c] = self.step[c] + self.x * side(c);
            }
        } else {
            (self.set, self.part) = match (self.field, lower) {
                (false, _) => (0, Part::Whole),
                (true, 0) => (1, Part::Top),
                (true, _) => (2, Part::Bottom),
            };
            for c in 0..3 {
                let (n, stride) = (side(c), self.maker.size.stride(c));
                let (line, apart) = if self.field {
                    (lower, 2)
                } else {
                    (lower * n, 1)
                };
                self.first[c] = (2 + line) * stride + self.x * n;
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
    fn arithmetic(&self) -> bool {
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
        for y in (by..by + high).step_by(2) {
            for x in (bx..bx + wide).step_by(2) {
                self.moves.refs[list][y + x / 2] = entry;
                self.moves.pictures[list][y + x / 2] = picture;
            }
        }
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
        for y in by..by + high {
            self.moves.far[list][y * 4 + bx..][..wide].fill(far);
            self.now.told[list][y * 4 + bx..][..wide].fill(told);
        }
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
        self.luma(None, None)?;
        self.chroma()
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
        } else if self.job.pps.transform_8x8_mode_flag && self.read_eight() {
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
        self.luma(whole, Some(&modes))?;
        if !self.colours() {
            return Ok(());
        }
        // The modes are numbered otherwise than luma's.
        let mode = [2, 1, 0, 3][usize::from(self.now.chroma_mode)];
        self.predict_whole(1, mode);
        self.predict_whole(2, mode);
        self.chroma()
    }

    /// Whether intra prediction may look at a neighbour: not at an inter one, if the stream says so.
    fn may_see(&self, there: bool, at: usize) -> bool {
        there
            && (!self.job.pps.constrained_intra_pred_flag || self.maker.mbs[at].kind != Kind::Inter)
    }
    fn look_at_samples(&mut self) {
        let around = self.around;
        let beside = |row: usize| self.may_see(around.left, around.beside[row].0);
        let up_left = self.may_see(around.up_left, around.corner.0);
        let mut seen = Seen {
            left: [0, 1, 2, 3].map(beside),
            up: self.may_see(around.up, around.above),
            corner: [up_left, beside(0), beside(1), beside(2)],
            up_right: self.may_see(around.up_right, around.across),
        };
        if let Some(upper) = around.other_kind.filter(|_| !self.field) {
            // Its lines lie beside those of both fields, by turns, the last one of each row of
            // blocks beside one of the lower field.
            let lower = self.may_see(true, upper + self.maker.size.columns);
            seen.left = [lower && self.may_see(true, upper); 4];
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
                    let mut bit = || u8::from(c.bin(&mut states[69]));
                    (false, bit() | bit() << 1 | bit() << 2)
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
        self.now.counts = [16; 24];
        self.now.filled = u16::MAX;
        self.changed = false;
        let (data, start) = match &mut self.coded {
            Coded::Arithmetic(c, _) => (c.data(), c.byte_pos()),
            Coded::Lengths(b) => {
                let at = b.byte();
                (b.data(), at)
            }
        };
        let mut bit = start * 8;
        for c in 0..self.maker.size.planes {
            let (n, bits) = (side(c), self.maker.depth[usize::from(c > 0)]);
            let (at, stride) = (self.first[c], self.step[c]);
            for r in 0..n {
                for v in &mut self.maker.band.planes[c][at + r * stride..][..n] {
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
            Coded::Lengths(b) => b.go_to_byte(end),
        }
        Ok(())
    }

    // -- coefficients ----------------------------------------------------------------------------

    /// The counts to the left of a block and above it, where those are to be seen.
    fn counts_near(&self, c: usize, bx: usize, by: usize) -> [Option<u8>; 2] {
        let around = &self.around;
        // The place of the block, and of those beside and above it.
        let (at, (mb, beside), above, back) = if c == 0 {
            let (mb, row) = around.beside[by];
            (by * 4 + bx, (mb, row * 4 + 3), 12 + bx, 4)
        } else {
            // (Chroma has half the rows.)
            let base = 12 + 4 * c;
            let (mb, row) = around.beside[by * 2];
            let beside = base + row / 2 * 2 + 1;
            (base + by * 2 + bx, (mb, beside), base + 2 + bx, 2)
        };
        let of = |mb: usize, block: usize| self.maker.mbs[mb].counts[block];
        [
            match bx {
                0 => around.left.then(|| of(mb, beside)),
                _ => Some(self.now.counts[at - 1]),
            },
            match by {
                0 => around.up.then(|| of(around.above, above)),
                _ => Some(self.now.counts[at - back]),
            },
        ]
    }

    /// Reads one block of coefficients and puts those that are not 0 into `out`. `near`: what the blocks
    /// beside it have. Returns how many there are.
    fn block(
        &mut self,
        kind: usize,
        near: [Option<u8>; 2],
        places: Places,
        out: &mut [i32],
    ) -> Done<u8> {
        let inter = self.now.kind == Kind::Inter;
        let field = self.part != Part::Whole;
        match &mut self.coded {
            Coded::Lengths(bits) => {
                let near = (kind != CHROMA_AVERAGES).then_some(match near {
                    [Some(a), Some(b)] => (a + b + 1) >> 1,
                    [a, b] => a.or(b).unwrap_or(0),
                });
                let most = match kind {
                    CHROMA_AVERAGES => 4,
                    LUMA_REST | CHROMA_REST => 15,
                    _ => 16,
                };
                let mut read = [0i32; 16];
                let count = levels(bits, near, most, &mut read)?;
                if count > 0 {
                    for (i, v) in read.iter().enumerate().filter(|(_, v)| **v != 0) {
                        places.put(out, i, *v);
                    }
                }
                Ok(count)
            }
            Coded::Arithmetic(c, states) => {
                if kind != LUMA_8X8 {
                    // What cannot be seen counts as having some for an intra block.
                    let [a, b] = near.map(|n| usize::from(n.map_or(!inter, |n| n > 0)));
                    if !c.bin(&mut states[85 + kind * 4 + a + 2 * b]) {
                        return Ok(0);
                    }
                }
                macro_rules! read {
                    ($kind:ident) => {
                        match field {
                            false => coefficients::<$kind, false>(c, states, places, out),
                            true => coefficients::<$kind, true>(c, states, places, out),
                        }
                    };
                }
                match kind {
                    LUMA_AVERAGES => read!(LUMA_AVERAGES),
                    LUMA_REST => read!(LUMA_REST),
                    LUMA_4X4 => read!(LUMA_4X4),
                    CHROMA_AVERAGES => read!(CHROMA_AVERAGES),
                    CHROMA_REST => read!(CHROMA_REST),
                    _ => read!(LUMA_8X8),
                }
            }
        }
    }

    /// The order in which the coefficients of a block come, for its two sizes.
    fn scans(&self) -> (&'static [usize; 16], &'static [usize; 64]) {
        if self.part == Part::Whole {
            (&ZIGZAG_4X4, &ZIGZAG_8X8)
        } else {
            (&FIELD_4X4, &FIELD_8X8)
        }
    }

    /// `whole`: the mode of a macroblock predicted at once; `modes`: of an intra one's parts.
    fn luma(&mut self, whole: Option<u32>, modes: Option<&[u8; 16]>) -> Done {
        let qp = self.qp + self.maker.deeper(0);
        let (step, up) = ((qp % 6) as usize, qp / 6);
        let job = self.job;
        let set = usize::from(self.now.kind == Kind::Inter);
        let top = self.maker.top[0];
        let (corner, stride) = (self.first[0], self.step[0]);
        let (scan4, scan8) = self.scans();
        let mut averages = [0i32; 16];
        if let Some(mode) = whole {
            self.predict_whole(0, mode);
            let near = if self.arithmetic() {
                self.beside().map(|mb| mb.map(|mb| mb.averages & 1))
            } else {
                self.counts_near(0, 0, 0)
            };
            let places = Places::plain(scan4);
            if self.block(LUMA_AVERAGES, near, places, &mut averages)? > 0 {
                self.now.averages |= 1;
                hadamard(&mut averages);
                let by = job.factors.of4[0][step][0];
                averages = averages.map(|v| scale(v, by, up, 6));
            }
        }
        if self.now.eight {
            for i in 0..4 {
                let (bx, by) = (i % 2 * 2, i / 2 * 2);
                if let Some(modes) = modes {
                    self.predict_part(bx, by, 8, modes[i]);
                }
                if self.now.luma >> i & 1 == 0 {
                    continue;
                }
                let mut c = [0i32; 64];
                let mut some = 0;
                let mut places = Places {
                    scan: scan8,
                    first: 0,
                    apart: 1,
                    factors: &job.factors.of8[set][step],
                    up,
                    all: 6,
                };
                if self.arithmetic() {
                    some = self.block(LUMA_8X8, [None; 2], places, &mut c)?;
                    // The block is coded: its neighbours count it as having some.
                    for at in [0, 1, 4, 5] {
                        self.now.counts[by * 4 + bx + at] = 1;
                    }
                } else {
                    // Four blocks, each every fourth coefficient of it.
                    places.apart = 4;
                    for part in 0..4 {
                        places.first = part;
                        let (px, py) = (bx + part % 2, by + part / 2);
                        let near = self.counts_near(0, px, py);
                        let count = self.block(LUMA_4X4, near, places, &mut c)?;
                        self.now.counts[py * 4 + px] = count;
                        some |= count;
                    }
                }
                if some > 0 {
                    self.now.filled |= 0x33 << (by * 4 + bx);
                    let at = corner + by * 4 * stride + bx * 4;
                    add_8x8(&mut self.maker.band.planes[0][at..], stride, &c, top);
                }
            }
            return Ok(());
        }
        let places = Places {
            scan: scan4,
            first: usize::from(whole.is_some()),
            apart: 1,
            factors: &job.factors.of4[set * 3][step],
            up,
            all: 4,
        };
        let kind = if whole.is_some() { LUMA_REST } else { LUMA_4X4 };
        for (i, (bx, by)) in PLACES.into_iter().enumerate() {
            if let (None, Some(modes)) = (whole, modes) {
                self.predict_part(bx, by, 4, modes[i]);
            }
            let at = corner + by * 4 * stride + bx * 4;
            let average = averages[by * 4 + bx];
            if self.now.luma >> (i / 4) & 1 == 1 {
                let near = self.counts_near(0, bx, by);
                let mut c = [0i32; 16];
                let count = self.block(kind, near, places, &mut c)?;
                self.now.counts[by * 4 + bx] = count;
                if count > 0 {
                    self.now.filled |= 1 << (by * 4 + bx);
                    c[0] += average;
                    add_4x4(&mut self.maker.band.planes[0][at..], stride, &c, top);
                    continue;
                }
            }
            if average != 0 {
                add_average(
                    &mut self.maker.band.planes[0][at..],
                    stride,
                    4,
                    average,
                    top,
                );
            }
        }
        Ok(())
    }

    /// The chroma quantisers of a macroblock whose luma has `qp`, without what a deeper picture adds.
    pub fn chroma_qp(pps: &Pps, qp: i32, deeper: i32) -> [i32; 2] {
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

    fn chroma(&mut self) -> Done {
        if self.now.chroma == 0 {
            return Ok(());
        }
        let job = self.job;
        let set = if self.now.kind == Kind::Inter { 4 } else { 1 };
        let deeper = self.maker.deeper(1);
        let qp = Self::chroma_qp(&job.pps, self.qp, deeper).map(|qp| qp + deeper);
        let top = self.maker.top[1];
        let (scan, _) = self.scans();
        let mut averages = [[0i32; 4]; 2];
        for c in 0..2 {
            let near = self
                .beside()
                .map(|mb| mb.map(|mb| mb.averages >> (c + 1) & 1));
            let mut read = [0i32; 4];
            let places = Places::plain(&[0, 1, 2, 3]);
            if self.block(CHROMA_AVERAGES, near, places, &mut read)? > 0 {
                self.now.averages |= 2 << c;
                let [p, q, r, s] = read;
                let by = job.factors.of4[set + c][(qp[c] % 6) as usize][0];
                averages[c] = [p + q + r + s, p - q + r - s, p + q - r - s, p - q - r + s]
                    .map(|v| (v.wrapping_mul(by).wrapping_shl(qp[c] as u32 / 6)) >> 5);
            }
        }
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
            for (i, average) in averages[c].into_iter().enumerate() {
                let (bx, by) = (i % 2, i / 2);
                let at = corner + by * 4 * stride + bx * 4;
                if self.now.chroma == 2 {
                    let near = self.counts_near(c + 1, bx, by);
                    let mut block = [0i32; 16];
                    let count = self.block(CHROMA_REST, near, places, &mut block)?;
                    self.now.counts[16 + c * 4 + i] = count;
                    if count > 0 {
                        block[0] = average;
                        add_4x4(
                            &mut self.maker.band.planes[c + 1][at..],
                            stride,
                            &block,
                            top,
                        );
                        continue;
                    }
                }
                if average != 0 {
                    let plane = &mut self.maker.band.planes[c + 1][at..];
                    add_average(plane, stride, 4, average, top);
                }
            }
        }
        Ok(())
    }
}

/// Where the coefficients of a block belong, in the order they come, and what each is multiplied with
/// on its way there (8.5.12.1).
#[derive(Clone, Copy)]
struct Places<'t> {
    scan: &'t [usize],
    /// Of the scan it has every so many places, from so many on.
    first: usize,
    apart: usize,
    factors: &'t [i32],
    /// Times `2^(up - all)`.
    up: i32,
    all: i32,
}
impl<'t> Places<'t> {
    /// As they come: they are worked on before that.
    fn plain(scan: &'t [usize]) -> Self {
        Self {
            scan,
            first: 0,
            apart: 1,
            factors: &[1; 16],
            up: 0,
            all: 0,
        }
    }
    #[inline(always)]
    fn put(&self, out: &mut [i32], i: usize, v: i32) {
        let at = self.scan.get(self.first + i * self.apart);
        let Some(at) = at.copied() else {
            return;
        };
        if let (Some(out), Some(by)) = (out.get_mut(at), self.factors.get(at)) {
            *out = scale(v, *by, self.up, self.all);
        }
    }
}

/// The coefficients of a block that has some (9.3.3.1.3): first where they are, then how large. (Each
/// kind has a function of its own, and one for lines of a field: which contexts it uses is known
/// beforehand then.)
fn coefficients<const KIND: usize, const FIELD: bool>(
    cabac: &mut Cabac,
    states: &mut [u8; 460],
    places: Places,
    out: &mut [i32],
) -> Done<u8> {
    const OFFSET: [usize; 6] = [0, 15, 29, 44, 47, 0];
    const LEVEL: [usize; 6] = [227, 237, 247, 257, 266, 426];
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
    let most = [16, 15, 16, 4, 15, 64][KIND];
    // (Kept in registers meanwhile.)
    let mut c = *cabac;
    let mut at = [0u8; 64];
    let mut count = 0;
    let mut i = 0;
    while i + 1 < most {
        let (some, last) = match KIND {
            LUMA_8X8 => (
                some8 + usize::from(of8[i]),
                last8 + usize::from(LAST_COEFF_8X8[i]),
            ),
            CHROMA_AVERAGES => (some + 44 + i.min(2), last + 44 + i.min(2)),
            _ => (some + OFFSET[KIND] + i, last + OFFSET[KIND] + i),
        };
        if c.bin(&mut states[some]) {
            at[count & 63] = i as u8;
            count += 1;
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
            let most = 4 - usize::from(KIND == CHROMA_AVERAGES);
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
