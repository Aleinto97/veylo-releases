//! H.264 decoded picture buffer: picture order count (8.2.1, types 0/1/2),
//! frame_num gap handling (8.2.5.2), reference picture list initialisation
//! and modification (8.2.4), reference marking with sliding window and MMCOs
//! (8.2.5) and the C.4.5.3 "bumping" output process that yields pictures in
//! presentation order, of frames and of single fields. It is
//! hardware-agnostic: pictures carry an opaque `id` (e.g. a VA surface)
//! chosen by the caller, the same for both fields of a frame.

use super::h264::{DecRefPicMarking, RefPicListModification, SliceHeader, Sps};
use crate::{PlayerError, Result};

/// `id` of frames inferred for gaps in `frame_num` (no decoded samples).
pub const NON_EXISTING: u32 = u32::MAX;

/// A frame, or one of its two fields: every other line of it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Part {
    #[default]
    Whole,
    Top,
    Bottom,
}

impl Part {
    /// What a slice is a slice of.
    pub fn of(sh: &SliceHeader) -> Self {
        match (sh.field_pic_flag, sh.bottom_field_flag) {
            (false, _) => Self::Whole,
            (true, false) => Self::Top,
            (true, true) => Self::Bottom,
        }
    }

    /// The other field.
    pub fn other(self) -> Self {
        match self {
            Self::Whole => Self::Whole,
            Self::Top => Self::Bottom,
            Self::Bottom => Self::Top,
        }
    }

    /// Whether the top field (0) or the bottom one (1) is in it.
    pub fn has(self, field: usize) -> bool {
        match self {
            Self::Whole => true,
            Self::Top => field == 0,
            Self::Bottom => field == 1,
        }
    }

    /// PicOrderCnt of it, by those of both fields.
    pub fn order(self, top: i32, bottom: i32) -> i32 {
        match self {
            Self::Whole => top.min(bottom),
            Self::Top => top,
            Self::Bottom => bottom,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Reference {
    None,
    ShortTerm,
    LongTerm,
}

#[derive(Debug, Clone, PartialEq)]
pub struct DpbPicture {
    pub id: u32,
    pub pts_secs: f64,
    pub frame_num: u32,
    pub long_term_frame_idx: u32,
    pub top_field_order_cnt: i32,
    pub bottom_field_order_cnt: i32,
    /// How its top and its bottom field are marked.
    pub fields: [Reference; 2],
    /// What of it was decoded: a field may have come alone.
    pub there: Part,
    /// What an entry of a reference list means: a field picture's lists name
    /// single fields.
    pub part: Part,
    pub needed_for_output: bool,
    pub non_existing: bool,
}

impl DpbPicture {
    pub fn poc(&self) -> i32 {
        let part = match self.part {
            Part::Whole => self.there,
            field => field,
        };
        part.order(self.top_field_order_cnt, self.bottom_field_order_cnt)
    }

    /// How the picture (or the field that is meant) is marked: a frame is
    /// marked when both of its fields are, and alike.
    pub fn reference(&self) -> Reference {
        let [top, bottom] = self.fields;
        match self.part {
            Part::Top => top,
            Part::Bottom => bottom,
            Part::Whole if top == bottom => top,
            Part::Whole => Reference::None,
        }
    }

    /// Whether any of it is marked.
    pub fn is_reference(&self) -> bool {
        self.fields != [Reference::None; 2]
    }

    /// Whether any of it is marked so.
    fn has(&self, how: Reference) -> bool {
        self.fields.contains(&how)
    }

    fn mark(&mut self, part: Part, how: Reference) {
        for (i, field) in self.fields.iter_mut().enumerate() {
            if part.has(i) {
                *field = how;
            }
        }
    }

    /// Takes the mark from the fields that have this one.
    fn unmark(&mut self, how: Reference) {
        for field in self.fields.iter_mut().filter(|field| **field == how) {
            *field = Reference::None;
        }
    }

    /// FrameNumWrap relative to the current frame_num.
    fn frame_num_wrap(&self, curr_frame_num: u32, max_frame_num: u32) -> i64 {
        if self.frame_num > curr_frame_num {
            i64::from(self.frame_num) - i64::from(max_frame_num)
        } else {
            i64::from(self.frame_num)
        }
    }

    /// The same picture, or one of its fields.
    fn part(&self, part: Part) -> Self {
        Self {
            part,
            ..self.clone()
        }
    }

    fn same_ref(&self, other: &DpbPicture) -> bool {
        self.fields == other.fields
            && self.frame_num == other.frame_num
            && self.long_term_frame_idx == other.long_term_frame_idx
            && self.id == other.id
            && self.part == other.part
    }
}

/// POC and marking state of the picture being decoded.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct CurrentPicture {
    /// A frame or a field.
    pub part: Part,
    /// The field that makes a frame with this one came before it: the `id`
    /// of that frame, which this field goes to as well.
    pub first: Option<u32>,
    pub frame_num: u32,
    pub is_idr: bool,
    pub nal_ref_idc: u8,
    /// (Of a field only its own count means anything.)
    pub top_field_order_cnt: i32,
    pub bottom_field_order_cnt: i32,
    pub pic_order_cnt_msb: i32,
    pub pic_order_cnt_lsb: i32,
    pub frame_num_offset: i32,
    pub marking: DecRefPicMarking,
}

impl CurrentPicture {
    pub fn poc(&self) -> i32 {
        self.part
            .order(self.top_field_order_cnt, self.bottom_field_order_cnt)
    }

    pub fn is_reference(&self) -> bool {
        self.nal_ref_idc != 0
    }

    pub fn has_mmco5(&self) -> bool {
        self.marking.mmcos.iter().any(|m| m.op == 5)
    }

    /// CurrPicNum: fields are counted by twos.
    fn pic_num(&self) -> i64 {
        match self.part {
            Part::Whole => i64::from(self.frame_num),
            _ => 2 * i64::from(self.frame_num) + 1,
        }
    }
}

/// MaxLongTermFrameIdx: which indices a long-term reference may have.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LongTermLimit {
    /// Said before the place decoding began at (a seek to an intra picture
    /// that is no IDR): as many as the stream may have references.
    Unknown,
    /// "No long-term frame indices".
    None,
    UpTo(u32),
}

/// A field that waits for the other one of its frame.
#[derive(Debug, Clone, Copy)]
struct FirstField {
    id: u32,
    part: Part,
    is_reference: bool,
    is_idr: bool,
}

#[derive(Debug, Clone)]
pub struct Dpb {
    pictures: Vec<DpbPicture>,
    max_frames: usize,
    max_num_ref_frames: usize,
    max_reorder: usize,
    max_frame_num: u32,
    /// Frames inferred for gaps have a picture order count.
    gaps_have_poc: bool,
    long_term: LongTermLimit,
    first_field: Option<FirstField>,
    has_prev: bool,
    prev_poc_msb: i32,
    prev_poc_lsb: i32,
    prev_frame_num_offset: i32,
    prev_frame_num: u32,
    prev_ref_frame_num: u32,
    prev_has_mmco5: bool,
}

impl Default for Dpb {
    fn default() -> Self {
        Self::new()
    }
}

/// A POC computed in 64 bits, back in 32 or an error.
fn to_i32(v: i64) -> Result<i32> {
    i32::try_from(v).map_err(|_| err("pic order count overflow"))
}

fn err(msg: impl Into<String>) -> PlayerError {
    PlayerError::Bitstream(msg.into())
}

impl Dpb {
    pub fn new() -> Self {
        Self {
            pictures: Vec::new(),
            max_frames: 16,
            max_num_ref_frames: 16,
            max_reorder: 16,
            max_frame_num: 16,
            gaps_have_poc: false,
            long_term: LongTermLimit::Unknown,
            first_field: None,
            has_prev: false,
            prev_poc_msb: 0,
            prev_poc_lsb: 0,
            prev_frame_num_offset: 0,
            prev_frame_num: 0,
            prev_ref_frame_num: 0,
            prev_has_mmco5: false,
        }
    }

    /// Size the buffer for `sps` (call before each picture).
    pub fn configure(&mut self, sps: &Sps) {
        self.max_frames = sps.dpb_frames();
        self.max_num_ref_frames = (sps.max_num_ref_frames as usize).max(1);
        self.max_reorder = sps.max_reorder_frames();
        self.max_frame_num = sps.max_frame_num();
        self.gaps_have_poc = sps.pic_order_cnt_type != 0;
    }

    pub fn max_frames(&self) -> usize {
        self.max_frames
    }

    pub fn pictures(&self) -> &[DpbPicture] {
        &self.pictures
    }

    /// Pictures of which anything is marked as a reference (short- or
    /// long-term).
    pub fn references(&self) -> impl Iterator<Item = &DpbPicture> {
        self.pictures.iter().filter(|p| p.is_reference())
    }

    /// Ids of decoded pictures still held (as reference or for output).
    pub fn ids_in_use(&self) -> impl Iterator<Item = u32> + '_ {
        self.pictures
            .iter()
            .filter(|p| !p.non_existing)
            .map(|p| p.id)
    }

    /// Whether any picture has been decoded since the last reset/flush.
    pub fn has_previous(&self) -> bool {
        self.has_prev
    }

    /// Drop all pictures and history without output (seek).
    pub fn clear(&mut self) {
        self.pictures.clear();
        self.long_term = LongTermLimit::Unknown;
        self.first_field = None;
        self.has_prev = false;
        self.prev_poc_msb = 0;
        self.prev_poc_lsb = 0;
        self.prev_frame_num_offset = 0;
        self.prev_frame_num = 0;
        self.prev_ref_frame_num = 0;
        self.prev_has_mmco5 = false;
    }

    /// Output every picture still waiting, in POC order, then clear.
    pub fn flush(&mut self) -> Vec<DpbPicture> {
        let out = self.drain_output();
        self.clear();
        out
    }

    fn drain_output(&mut self) -> Vec<DpbPicture> {
        let mut out: Vec<DpbPicture> = self
            .pictures
            .iter()
            .filter(|p| p.needed_for_output)
            .cloned()
            .collect();
        out.sort_by_key(|p| p.poc());
        for p in &mut self.pictures {
            p.needed_for_output = false;
        }
        out
    }

    /// Start decoding the picture whose first slice is `sh`: handles gaps
    /// in frame_num and derives the picture order count. Returns the
    /// current-picture state plus any pictures output while inferring
    /// missing frames.
    pub fn begin_picture(
        &mut self,
        sps: &Sps,
        sh: &SliceHeader,
    ) -> Result<(CurrentPicture, Vec<DpbPicture>)> {
        self.configure(sps);
        let mut output = Vec::new();
        let max_frame_num = sps.max_frame_num();
        if sh.frame_num >= max_frame_num {
            return Err(err(format!(
                "frame_num {} is outside 0..{max_frame_num}",
                sh.frame_num
            )));
        }
        let waited = self.first_field.take();
        let first = waited.filter(|first| self.is_completed_by(first, sh));
        if waited.is_some() && first.is_none() {
            // That field stays alone.
            output.extend(self.bump());
        }
        if sh.is_idr() {
            self.has_prev = true;
        } else if first.is_none()
            && self.has_prev
            && sh.frame_num != self.prev_ref_frame_num
            && sh.frame_num != (self.prev_ref_frame_num + 1) % max_frame_num
        {
            output.extend(self.fill_frame_num_gap(sps, sh)?);
        }
        let mut cur = self.compute_poc(sps, sh)?;
        cur.first = first.map(|first| first.id);
        self.has_prev = true;
        Ok((cur, output))
    }

    /// Whether the picture that begins makes a frame with the field before
    /// it (a complementary field pair, 3.36 and 3.37).
    fn is_completed_by(&self, first: &FirstField, sh: &SliceHeader) -> bool {
        let part = Part::of(sh);
        let frame = self.pictures.iter().rfind(|p| p.id == first.id);
        part != Part::Whole
            && part == first.part.other()
            && first.is_reference == (sh.nal_ref_idc != 0)
            && (first.is_idr || !sh.is_idr())
            && !sh.has_mmco5()
            && frame.is_some_and(|p| p.frame_num == sh.frame_num)
    }

    /// Decoding begins at a picture that needs others (an SEI recovery point
    /// on a P picture): `id`, a surface with anything on it, stands in for
    /// all of them. Call after [`Self::begin_picture`]; it is never shown.
    pub fn stand_in(&mut self, id: u32, cur: &CurrentPicture) {
        let before = cur.poc().saturating_sub(2);
        self.pictures.push(DpbPicture {
            id,
            pts_secs: f64::NAN,
            frame_num: cur
                .frame_num
                .checked_sub(1)
                .unwrap_or(self.max_frame_num - 1),
            long_term_frame_idx: 0,
            top_field_order_cnt: before,
            bottom_field_order_cnt: before,
            fields: [Reference::ShortTerm; 2],
            there: Part::Whole,
            part: Part::Whole,
            needed_for_output: false,
            non_existing: false,
        });
    }

    /// 8.2.5.2: infer "non-existing" short-term frames for skipped frame_num values.
    fn fill_frame_num_gap(&mut self, sps: &Sps, sh: &SliceHeader) -> Result<Vec<DpbPicture>> {
        let max_frame_num = sps.max_frame_num();
        let mut output = Vec::new();
        let mut unused = (self.prev_ref_frame_num + 1) % max_frame_num;
        let mut guard = 0;
        while unused != sh.frame_num && guard < max_frame_num {
            guard += 1;
            // (With type 0 nobody knows when they would have been shown.)
            let inferred = match sps.pic_order_cnt_type {
                0 => CurrentPicture {
                    frame_num_offset: self.prev_frame_num_offset,
                    ..Default::default()
                },
                _ => self.compute_poc(
                    sps,
                    &SliceHeader {
                        nal_unit_type: super::h264::NAL_SLICE,
                        nal_ref_idc: 1,
                        frame_num: unused,
                        field_pic_flag: false,
                        bottom_field_flag: false,
                        delta_pic_order_cnt: [0; 2],
                        dec_ref_pic_marking: Default::default(),
                        ..sh.clone()
                    },
                )?,
            };
            self.sliding_window(unused);
            self.pictures
                .retain(|p| p.is_reference() || p.needed_for_output);
            self.pictures.push(DpbPicture {
                id: NON_EXISTING,
                pts_secs: 0.0,
                frame_num: unused,
                long_term_frame_idx: 0,
                top_field_order_cnt: inferred.top_field_order_cnt,
                bottom_field_order_cnt: inferred.bottom_field_order_cnt,
                fields: [Reference::ShortTerm; 2],
                there: Part::Whole,
                part: Part::Whole,
                needed_for_output: false,
                non_existing: true,
            });
            output.extend(self.bump());
            self.prev_frame_num_offset = inferred.frame_num_offset;
            self.prev_frame_num = unused;
            self.prev_ref_frame_num = unused;
            self.prev_has_mmco5 = false;
            unused = (unused + 1) % max_frame_num;
        }
        Ok(output)
    }

    /// 8.2.1: TopFieldOrderCnt / BottomFieldOrderCnt of the current picture.
    fn compute_poc(&self, sps: &Sps, sh: &SliceHeader) -> Result<CurrentPicture> {
        let idr = sh.is_idr();
        let part = Part::of(sh);
        let max_frame_num = sps.max_frame_num() as i32;
        let mut cur = CurrentPicture {
            part,
            first: None,
            frame_num: sh.frame_num,
            is_idr: idr,
            nal_ref_idc: sh.nal_ref_idc,
            top_field_order_cnt: 0,
            bottom_field_order_cnt: 0,
            pic_order_cnt_msb: 0,
            pic_order_cnt_lsb: sh.pic_order_cnt_lsb as i32,
            frame_num_offset: 0,
            marking: sh.dec_ref_pic_marking.clone(),
        };
        // Hostile streams can push every sum past 32 bits: the arithmetic
        // is done in 64 bits and a result that does not fit is an error.
        let frame_num_offset = || -> Result<i32> {
            if idr {
                Ok(0)
            } else {
                let prev_offset = if self.prev_has_mmco5 {
                    0
                } else {
                    self.prev_frame_num_offset
                };
                if self.prev_frame_num > sh.frame_num {
                    to_i32(i64::from(prev_offset) + i64::from(max_frame_num))
                } else {
                    Ok(prev_offset)
                }
            }
        };
        match sps.pic_order_cnt_type {
            0 => {
                let (prev_msb, prev_lsb) = if idr {
                    (0, 0)
                } else {
                    (self.prev_poc_msb, self.prev_poc_lsb)
                };
                let (prev_msb, prev_lsb) = (i64::from(prev_msb), i64::from(prev_lsb));
                let max_lsb = i64::from(sps.max_pic_order_cnt_lsb());
                let lsb = i64::from(sh.pic_order_cnt_lsb);
                let msb = if lsb < prev_lsb && prev_lsb - lsb >= max_lsb / 2 {
                    prev_msb + max_lsb
                } else if lsb > prev_lsb && lsb - prev_lsb > max_lsb / 2 {
                    prev_msb - max_lsb
                } else {
                    prev_msb
                };
                cur.pic_order_cnt_msb = to_i32(msb)?;
                cur.top_field_order_cnt = to_i32(msb + lsb)?;
                // (Said for frames only.)
                cur.bottom_field_order_cnt = to_i32(
                    i64::from(cur.top_field_order_cnt) + i64::from(sh.delta_pic_order_cnt_bottom),
                )?;
            }
            1 => {
                let offset = frame_num_offset()?;
                cur.frame_num_offset = offset;
                let n = sps.offset_for_ref_frame.len() as i64;
                let mut abs_frame_num = if n != 0 {
                    i64::from(offset) + i64::from(sh.frame_num)
                } else {
                    0
                };
                if sh.nal_ref_idc == 0 && abs_frame_num > 0 {
                    abs_frame_num -= 1;
                }
                let mut expected = 0i64;
                if abs_frame_num > 0 {
                    let cycle_cnt = (abs_frame_num - 1) / n;
                    let in_cycle = (abs_frame_num - 1) % n;
                    let delta_per_cycle: i64 =
                        sps.offset_for_ref_frame.iter().map(|&d| i64::from(d)).sum();
                    expected = cycle_cnt
                        .checked_mul(delta_per_cycle)
                        .ok_or_else(|| err("pic order count overflow"))?;
                    expected += sps.offset_for_ref_frame[..=in_cycle as usize]
                        .iter()
                        .map(|&d| i64::from(d))
                        .sum::<i64>();
                }
                if sh.nal_ref_idc == 0 {
                    expected += i64::from(sps.offset_for_non_ref_pic);
                }
                let top = expected + i64::from(sh.delta_pic_order_cnt[0]);
                cur.top_field_order_cnt = to_i32(top)?;
                // (The second difference is said for frames only.)
                cur.bottom_field_order_cnt = to_i32(
                    top + i64::from(sps.offset_for_top_to_bottom_field)
                        + i64::from(sh.delta_pic_order_cnt[1]),
                )?;
            }
            _ => {
                let offset = frame_num_offset()?;
                cur.frame_num_offset = offset;
                let n = i64::from(offset) + i64::from(sh.frame_num);
                let temp = if idr {
                    0
                } else if sh.nal_ref_idc == 0 {
                    2 * n - 1
                } else {
                    2 * n
                };
                cur.top_field_order_cnt = to_i32(temp)?;
                cur.bottom_field_order_cnt = cur.top_field_order_cnt;
            }
        }
        Ok(cur)
    }

    /// The frames a list of the current picture is made of: for a frame those
    /// marked so as a whole, for a field those with any field marked so.
    fn marked(&self, cur: &CurrentPicture, how: Reference) -> Vec<DpbPicture> {
        self.pictures
            .iter()
            .filter(|p| match cur.part {
                Part::Whole => p.reference() == how,
                _ => p.has(how),
            })
            .cloned()
            .collect()
    }

    /// Initial RefPicList0/1 (8.2.4.2), before truncation.
    pub fn initial_ref_lists(
        &self,
        cur: &CurrentPicture,
        sh: &SliceHeader,
    ) -> [Vec<DpbPicture>; 2] {
        let mut long = self.marked(cur, Reference::LongTerm);
        long.sort_by_key(|p| p.long_term_frame_idx);
        let mut short = self.marked(cur, Reference::ShortTerm);
        // In a field picture the fields of these frames take turns.
        let list = |short: Vec<DpbPicture>| -> Vec<DpbPicture> {
            if cur.part == Part::Whole {
                return short.into_iter().chain(long.iter().cloned()).collect();
            }
            let mut fields = by_turns(&short, Reference::ShortTerm, cur.part);
            fields.extend(by_turns(&long, Reference::LongTerm, cur.part));
            fields
        };
        if sh.slice_type.is_p() {
            short.sort_by_key(|p| {
                std::cmp::Reverse(p.frame_num_wrap(cur.frame_num, self.max_frame_num))
            });
            [list(short), Vec::new()]
        } else if sh.slice_type.is_b() {
            // (With type 0 nobody knows when those that do not exist would
            // have been shown.)
            short.retain(|p| !p.non_existing || self.gaps_have_poc);
            let now = i64::from(cur.poc());
            // A field may have the count of the one before it in its frame.
            let field = i64::from(cur.part != Part::Whole);
            short.sort_by_key(|p| {
                let poc = i64::from(p.poc());
                let before = poc < now + field;
                (!before, if before { -poc } else { poc })
            });
            let l0 = list(short.clone());
            short.sort_by_key(|p| {
                let poc = i64::from(p.poc());
                (poc <= now, if poc <= now { -poc } else { poc })
            });
            let mut l1 = list(short);
            if l1.len() > 1
                && l0.len() == l1.len()
                && l0.iter().zip(&l1).all(|(a, b)| a.same_ref(b))
            {
                l1.swap(0, 1);
            }
            [l0, l1]
        } else {
            [Vec::new(), Vec::new()]
        }
    }

    /// Final RefPicList0/1 for one slice: initial lists truncated to
    /// num_ref_idx_lX_active and modified (8.2.4.3). `None` entries mean
    /// "no reference picture" (missing in the stream).
    pub fn ref_pic_lists(
        &self,
        cur: &CurrentPicture,
        sh: &SliceHeader,
    ) -> Result<[Vec<Option<DpbPicture>>; 2]> {
        let init = self.initial_ref_lists(cur, sh);
        let actives = [
            if sh.slice_type.is_intra() {
                0
            } else {
                sh.num_ref_idx_l0_active_minus1 as usize + 1
            },
            if sh.slice_type.is_b() {
                sh.num_ref_idx_l1_active_minus1 as usize + 1
            } else {
                0
            },
        ];
        let mut out: [Vec<Option<DpbPicture>>; 2] = Default::default();
        for list in 0..2 {
            let n = actives[list];
            let mut l: Vec<Option<DpbPicture>> =
                init[list].iter().take(n).cloned().map(Some).collect();
            l.resize(n, None);
            if sh.ref_pic_list_modification_flag[list] {
                self.modify_list(&mut l, n, cur, &sh.ref_pic_list_modifications[list])?;
            }
            out[list] = l;
        }
        Ok(out)
    }

    /// PicNum or LongTermPicNum (8.2.4.1) of a picture, or of the field that
    /// is meant, if it is marked so.
    fn number(&self, cur: &CurrentPicture, p: &DpbPicture, how: Reference) -> Option<i64> {
        if how == Reference::None || p.reference() != how {
            return None;
        }
        let frame = match how {
            Reference::LongTerm => i64::from(p.long_term_frame_idx),
            _ => p.frame_num_wrap(cur.frame_num, self.max_frame_num),
        };
        Some(match cur.part {
            Part::Whole => frame,
            _ => 2 * frame + i64::from(p.part == cur.part),
        })
    }

    /// Where the reference with that number is, and which part of it that is.
    fn find(&self, cur: &CurrentPicture, how: Reference, number: i64) -> Option<(usize, Part)> {
        let parts: &[Part] = match cur.part {
            Part::Whole => &[Part::Whole],
            _ => &[Part::Top, Part::Bottom],
        };
        self.pictures.iter().enumerate().find_map(|(i, p)| {
            let part = parts
                .iter()
                .find(|part| self.number(cur, &p.part(**part), how) == Some(number))?;
            Some((i, *part))
        })
    }

    fn modify_list(
        &self,
        list: &mut Vec<Option<DpbPicture>>,
        n: usize,
        cur: &CurrentPicture,
        mods: &[RefPicListModification],
    ) -> Result<()> {
        let max_pic_num = match cur.part {
            Part::Whole => i64::from(self.max_frame_num),
            _ => 2 * i64::from(self.max_frame_num),
        };
        let mut pred = cur.pic_num();
        for (ref_idx, m) in mods.iter().enumerate() {
            if ref_idx >= n {
                return Err(err(
                    "more ref_pic_list_modification operations than active references",
                ));
            }
            let (how, number) = match m.idc {
                0 | 1 => {
                    let abs_diff = i64::from(m.value) + 1;
                    if abs_diff > max_pic_num {
                        return Err(err("abs_diff_pic_num out of range"));
                    }
                    pred += if m.idc == 0 { -abs_diff } else { abs_diff };
                    if pred < 0 {
                        pred += max_pic_num;
                    } else if pred >= max_pic_num {
                        pred -= max_pic_num;
                    }
                    let wrapped = pred > cur.pic_num();
                    let number = pred - if wrapped { max_pic_num } else { 0 };
                    (Reference::ShortTerm, number)
                }
                _ => (Reference::LongTerm, i64::from(m.value)),
            };
            let found = self.find(cur, how, number);
            let target = found.map(|(i, part)| self.pictures[i].part(part));
            list.insert(ref_idx, target);
            let mut kept: Vec<Option<DpbPicture>> = list[..=ref_idx].to_vec();
            for e in &list[ref_idx + 1..] {
                let again = e.as_ref().and_then(|p| self.number(cur, p, how)) == Some(number);
                if !again {
                    kept.push(e.clone());
                }
            }
            kept.resize(n, None);
            *list = kept;
        }
        Ok(())
    }

    /// 8.2.5.3: drop the short-term frame with the smallest FrameNumWrap
    /// while the reference count is at the limit. (A frame with a field of
    /// either kind counts for both.)
    fn sliding_window(&mut self, curr_frame_num: u32) {
        loop {
            let count = |how| self.pictures.iter().filter(|p| p.has(how)).count();
            let refs = count(Reference::ShortTerm) + count(Reference::LongTerm);
            if refs < self.max_num_ref_frames || !self.drop_oldest(curr_frame_num) {
                return;
            }
        }
    }

    /// The oldest reference is one no longer; false if there is none.
    fn drop_oldest(&mut self, curr_frame_num: u32) -> bool {
        let mf = self.max_frame_num;
        let oldest = self
            .pictures
            .iter_mut()
            .filter(|p| p.has(Reference::ShortTerm))
            .min_by_key(|p| p.frame_num_wrap(curr_frame_num, mf));
        if let Some(p) = oldest {
            p.mark(Part::Whole, Reference::None);
            return true;
        }
        // Only long-term frames are left (a stream whose MMCOs overfill the
        // DPB): drop the lowest index so the reference set stays within
        // max_num_ref_frames.
        let lowest = self
            .pictures
            .iter_mut()
            .filter(|p| p.has(Reference::LongTerm))
            .min_by_key(|p| p.long_term_frame_idx);
        match lowest {
            Some(p) => p.mark(Part::Whole, Reference::None),
            None => return false,
        }
        true
    }

    /// Whether `idx` is a long-term frame index the DPB currently allows
    /// (at most MaxLongTermFrameIdx, which is "none" from an IDR on until
    /// MMCO 4 or a long-term IDR sets it).
    fn long_term_idx_allowed(&self, idx: u32) -> bool {
        match self.long_term {
            LongTermLimit::Unknown => (idx as usize) < self.max_num_ref_frames,
            LongTermLimit::None => false,
            LongTermLimit::UpTo(max) => idx <= max,
        }
    }

    /// A long-term index goes to a new picture: nothing keeps it but the
    /// frame that picture is a field of.
    fn free_long_term_idx(&mut self, idx: u32, but: Option<usize>) {
        for (i, p) in self.pictures.iter_mut().enumerate() {
            if Some(i) != but && p.long_term_frame_idx == idx {
                p.unmark(Reference::LongTerm);
            }
        }
    }

    /// 8.2.5.4: adaptive memory control. Returns the long-term index of the
    /// current picture (mmco 6). `first`: where the other field of its frame
    /// is.
    fn apply_mmcos(&mut self, cur: &CurrentPicture, first: Option<usize>) -> Option<u32> {
        let field = cur.part != Part::Whole;
        let mut current_long_term = None;
        for m in &cur.marking.mmcos {
            let short = cur.pic_num() - (i64::from(m.difference_of_pic_nums_minus1) + 1);
            match m.op {
                1 => {
                    if let Some((i, part)) = self.find(cur, Reference::ShortTerm, short) {
                        self.pictures[i].mark(part, Reference::None);
                    }
                }
                2 => {
                    let number = i64::from(m.long_term_pic_num);
                    if let Some((i, part)) = self.find(cur, Reference::LongTerm, number) {
                        self.pictures[i].mark(part, Reference::None);
                    }
                }
                3 => {
                    let idx = m.long_term_frame_idx;
                    if !self.long_term_idx_allowed(idx) {
                        continue;
                    }
                    let found = self.find(cur, Reference::ShortTerm, short);
                    self.free_long_term_idx(idx, found.map(|(i, _)| i).filter(|_| field));
                    if let Some((i, part)) = found {
                        self.pictures[i].mark(part, Reference::LongTerm);
                        self.pictures[i].long_term_frame_idx = idx;
                    }
                }
                4 => {
                    let max = m.max_long_term_frame_idx_plus1.checked_sub(1);
                    self.long_term = max.map_or(LongTermLimit::None, LongTermLimit::UpTo);
                    for p in &mut self.pictures {
                        if max.is_none_or(|max| p.long_term_frame_idx > max) {
                            p.unmark(Reference::LongTerm);
                        }
                    }
                }
                5 => {
                    for p in &mut self.pictures {
                        p.mark(Part::Whole, Reference::None);
                    }
                    self.long_term = LongTermLimit::None;
                    current_long_term = None;
                }
                6 => {
                    if !self.long_term_idx_allowed(m.long_term_frame_idx) {
                        continue;
                    }
                    self.free_long_term_idx(m.long_term_frame_idx, first);
                    current_long_term = Some(m.long_term_frame_idx);
                }
                _ => {}
            }
        }
        current_long_term
    }

    /// Finish the current picture: reference marking, storage in the DPB
    /// under `id` (that of the first field, for a second one), and the
    /// bumping output process. Returns the pictures to display now, in
    /// presentation order; a frame whose second field may still come waits
    /// for the next picture.
    pub fn end_picture(
        &mut self,
        mut cur: CurrentPicture,
        id: u32,
        pts_secs: f64,
    ) -> Vec<DpbPicture> {
        let mut output = Vec::new();
        let mmco5 = cur.has_mmco5();
        let mut reference = Reference::None;
        let mut long_term_frame_idx = 0;
        // Where the first field of its frame is.
        let first = cur
            .first
            .and_then(|id| self.pictures.iter().rposition(|p| p.id == id));

        if (cur.is_idr || mmco5) && first.is_none() {
            // C.4.4: prior pictures are output (no_output_of_prior_pics_flag
            // is ignored so nothing decoded is lost) and the DPB emptied.
            output.extend(self.drain_output());
            self.pictures.clear();
        }
        if cur.is_reference() {
            if cur.is_idr {
                if cur.marking.long_term_reference_flag {
                    reference = Reference::LongTerm;
                    self.long_term = LongTermLimit::UpTo(0);
                } else {
                    reference = Reference::ShortTerm;
                    self.long_term = LongTermLimit::None;
                }
            } else if cur.marking.adaptive_ref_pic_marking_mode_flag {
                match self.apply_mmcos(&cur, first) {
                    Some(idx) => {
                        reference = Reference::LongTerm;
                        long_term_frame_idx = idx;
                    }
                    None => reference = Reference::ShortTerm,
                }
                // Keep the stream within max_num_ref_frames even if its MMCOs
                // do not. (A second field has a place where the first has one.)
                let placed = first.is_some_and(|i| self.pictures[i].is_reference());
                while self.references().count() + usize::from(!placed) > self.max_num_ref_frames
                    && self.drop_oldest(cur.frame_num)
                {}
            } else {
                let placed = first.is_some_and(|i| self.pictures[i].has(Reference::ShortTerm));
                if !placed {
                    self.sliding_window(cur.frame_num);
                }
                reference = Reference::ShortTerm;
            }
        }

        if mmco5 {
            let temp = cur.poc();
            cur.top_field_order_cnt = cur.top_field_order_cnt.saturating_sub(temp);
            cur.bottom_field_order_cnt = cur.bottom_field_order_cnt.saturating_sub(temp);
        }

        // Update the POC / frame_num history.
        if cur.is_reference() {
            if mmco5 {
                self.prev_poc_msb = 0;
                self.prev_poc_lsb = match cur.part {
                    Part::Bottom => 0,
                    _ => cur.top_field_order_cnt,
                };
                self.prev_ref_frame_num = 0;
            } else {
                self.prev_poc_msb = cur.pic_order_cnt_msb;
                self.prev_poc_lsb = cur.pic_order_cnt_lsb;
                self.prev_ref_frame_num = cur.frame_num;
            }
        }
        self.prev_frame_num_offset = if mmco5 { 0 } else { cur.frame_num_offset };
        self.prev_frame_num = if mmco5 { 0 } else { cur.frame_num };
        self.prev_has_mmco5 = mmco5;
        self.has_prev = true;

        if let Some(frame) = first.map(|i| &mut self.pictures[i]) {
            frame.there = Part::Whole;
            frame.mark(cur.part, reference);
            if reference == Reference::LongTerm {
                frame.long_term_frame_idx = long_term_frame_idx;
            }
            match cur.part {
                Part::Bottom => frame.bottom_field_order_cnt = cur.bottom_field_order_cnt,
                _ => frame.top_field_order_cnt = cur.top_field_order_cnt,
            }
            self.pictures
                .retain(|p| p.is_reference() || p.needed_for_output);
            output.extend(self.bump());
            return output;
        }
        self.pictures
            .retain(|p| p.is_reference() || p.needed_for_output);
        let mut picture = DpbPicture {
            id,
            pts_secs,
            frame_num: if mmco5 { 0 } else { cur.frame_num },
            long_term_frame_idx,
            top_field_order_cnt: cur.top_field_order_cnt,
            bottom_field_order_cnt: cur.bottom_field_order_cnt,
            fields: [Reference::None; 2],
            there: cur.part,
            part: Part::Whole,
            needed_for_output: true,
            non_existing: false,
        };
        picture.mark(cur.part, reference);
        self.pictures.push(picture);
        if cur.part == Part::Whole {
            output.extend(self.bump());
        } else {
            self.first_field = Some(FirstField {
                id,
                part: cur.part,
                is_reference: cur.is_reference(),
                is_idr: cur.is_idr,
            });
        }
        output
    }

    /// C.4.5.3 bumping: output the smallest-POC picture while the DPB is
    /// over capacity or more pictures wait than may be reordered.
    fn bump(&mut self) -> Vec<DpbPicture> {
        let mut output = Vec::new();
        loop {
            let waiting = self.pictures.iter().filter(|p| p.needed_for_output).count();
            if waiting == 0
                || (self.pictures.len() <= self.max_frames && waiting <= self.max_reorder)
            {
                break;
            }
            let idx = self
                .pictures
                .iter()
                .enumerate()
                .filter(|(_, p)| p.needed_for_output)
                .min_by_key(|(_, p)| p.poc())
                .map(|(i, _)| i)
                .expect("waiting > 0");
            self.pictures[idx].needed_for_output = false;
            output.push(self.pictures[idx].clone());
            if !self.pictures[idx].is_reference() {
                self.pictures.remove(idx);
            }
        }
        output
    }
}

/// 8.2.4.2.5: the fields of `frames` that are marked `how`, one of the parity
/// of the current field and one of the other by turns, each in the order of
/// its frames; what is left of one parity at the end.
fn by_turns(frames: &[DpbPicture], how: Reference, current: Part) -> Vec<DpbPicture> {
    let of = |part: Part| {
        frames
            .iter()
            .map(move |p| p.part(part))
            .filter(move |p| p.reference() == how)
    };
    let (mut same, mut other) = (of(current), of(current.other()));
    let mut out = Vec::new();
    loop {
        let (a, b) = (same.next(), other.next());
        if a.is_none() && b.is_none() {
            return out;
        }
        out.extend(a);
        out.extend(b);
    }
}

#[cfg(test)]
mod tests {
    use super::super::h264::{Mmco, RefPicListModification, SliceType};
    use super::*;

    fn sps(poc_type: u32, max_refs: u32, reorder: Option<u32>) -> Sps {
        Sps {
            profile_idc: 100,
            constraint_flags: 0,
            level_idc: 30,
            seq_parameter_set_id: 0,
            chroma_format_idc: 1,
            separate_colour_plane_flag: false,
            bit_depth_luma_minus8: 0,
            bit_depth_chroma_minus8: 0,
            qpprime_y_zero_transform_bypass_flag: false,
            seq_scaling_matrix_present_flag: false,
            scaling_lists: Default::default(),
            log2_max_frame_num_minus4: 0,
            pic_order_cnt_type: poc_type,
            log2_max_pic_order_cnt_lsb_minus4: 2, // MaxPicOrderCntLsb = 64
            delta_pic_order_always_zero_flag: false,
            offset_for_non_ref_pic: 0,
            offset_for_top_to_bottom_field: 0,
            offset_for_ref_frame: vec![],
            max_num_ref_frames: max_refs,
            gaps_in_frame_num_value_allowed_flag: true,
            pic_width_in_mbs_minus1: 19,
            pic_height_in_map_units_minus1: 14,
            frame_mbs_only_flag: true,
            mb_adaptive_frame_field_flag: false,
            direct_8x8_inference_flag: true,
            frame_cropping_flag: false,
            frame_crop_left_offset: 0,
            frame_crop_right_offset: 0,
            frame_crop_top_offset: 0,
            frame_crop_bottom_offset: 0,
            vui_parameters_present_flag: reorder.is_some(),
            vui: reorder.map(|r| super::super::h264::Vui {
                bitstream_restriction_flag: true,
                max_num_reorder_frames: r,
                max_dec_frame_buffering: max_refs.max(r + 1),
                ..Default::default()
            }),
        }
    }

    fn slice(ty: SliceType, idr: bool, ref_idc: u8, frame_num: u32, poc_lsb: u32) -> SliceHeader {
        SliceHeader {
            nal_unit_type: if idr { 5 } else { 1 },
            nal_ref_idc: ref_idc,
            first_mb_in_slice: 0,
            slice_type_raw: ty.raw() as u32,
            slice_type: ty,
            pic_parameter_set_id: 0,
            colour_plane_id: 0,
            frame_num,
            field_pic_flag: false,
            bottom_field_flag: false,
            idr_pic_id: 0,
            pic_order_cnt_lsb: poc_lsb,
            delta_pic_order_cnt_bottom: 0,
            delta_pic_order_cnt: [0; 2],
            redundant_pic_cnt: 0,
            direct_spatial_mv_pred_flag: true,
            num_ref_idx_active_override_flag: false,
            num_ref_idx_l0_active_minus1: 3,
            num_ref_idx_l1_active_minus1: 1,
            ref_pic_list_modification_flag: [false; 2],
            ref_pic_list_modifications: Default::default(),
            pred_weight_table: None,
            dec_ref_pic_marking: Default::default(),
            cabac_init_idc: 0,
            slice_qp_delta: 0,
            sp_for_switch_flag: false,
            slice_qs_delta: 0,
            disable_deblocking_filter_idc: 0,
            slice_alpha_c0_offset_div2: 0,
            slice_beta_offset_div2: 0,
            slice_group_change_cycle: 0,
            header_bit_size: 0,
        }
    }

    fn decode(dpb: &mut Dpb, sps: &Sps, sh: &SliceHeader, id: u32) -> (CurrentPicture, Vec<u32>) {
        let (cur, mut out) = dpb.begin_picture(sps, sh).unwrap();
        out.extend(dpb.end_picture(cur.clone(), id, id as f64));
        (cur, out.into_iter().map(|p| p.id).collect())
    }

    #[test]
    fn ibbp_reorders_into_presentation_order() {
        // Decode order: I0 P3 B1 B2 P6 B4 B5 (POC lsb = 2 * display index).
        let s = sps(0, 4, Some(2));
        let mut dpb = Dpb::new();
        let seq = [
            (SliceType::I, true, 3, 0, 0),
            (SliceType::P, false, 2, 1, 6),
            (SliceType::B, false, 0, 2, 2),
            (SliceType::B, false, 0, 2, 4),
            (SliceType::P, false, 2, 2, 12),
            (SliceType::B, false, 0, 3, 8),
            (SliceType::B, false, 0, 3, 10),
        ];
        let mut shown = Vec::new();
        for (i, &(ty, idr, r, fnum, lsb)) in seq.iter().enumerate() {
            let sh = slice(ty, idr, r, fnum, lsb);
            let (cur, out) = decode(&mut dpb, &s, &sh, i as u32);
            assert_eq!(cur.poc(), lsb as i32);
            shown.extend(out);
        }
        shown.extend(dpb.flush().into_iter().map(|p| p.id));
        // ids in decode order -> display order I0 B1(2) B2(3) P3(1) B4(5) B5(6) P6(4)
        assert_eq!(shown, vec![0, 2, 3, 1, 5, 6, 4]);
    }

    #[test]
    fn b_slice_lists_are_ordered_by_poc() {
        let s = sps(0, 4, Some(2));
        let mut dpb = Dpb::new();
        decode(&mut dpb, &s, &slice(SliceType::I, true, 3, 0, 0), 10);
        decode(&mut dpb, &s, &slice(SliceType::P, false, 2, 1, 16), 11);
        decode(&mut dpb, &s, &slice(SliceType::B, false, 2, 2, 8), 12); // reference B
        let sh = slice(SliceType::B, false, 0, 3, 4);
        let (cur, _) = dpb.begin_picture(&s, &sh).unwrap();
        let [l0, l1] = dpb.ref_pic_lists(&cur, &sh).unwrap();
        let ids = |l: &Vec<Option<DpbPicture>>| {
            l.iter()
                .map(|p| p.as_ref().map(|p| p.id))
                .collect::<Vec<_>>()
        };
        assert_eq!(ids(&l0), vec![Some(10), Some(12), Some(11), None]);
        assert_eq!(ids(&l1), vec![Some(12), Some(11)]);

        // When both lists would be equal, L1's first two entries swap.
        let sh = slice(SliceType::B, false, 0, 3, 20);
        let (cur, _) = dpb.begin_picture(&s, &sh).unwrap();
        let init = dpb.initial_ref_lists(&cur, &sh);
        assert_eq!(
            init[0].iter().map(|p| p.id).collect::<Vec<_>>(),
            vec![11, 12, 10]
        );
        assert_eq!(
            init[1].iter().map(|p| p.id).collect::<Vec<_>>(),
            vec![12, 11, 10]
        );
    }

    #[test]
    fn p_list_sliding_window_and_modification() {
        let s = sps(2, 2, None);
        let mut dpb = Dpb::new();
        decode(&mut dpb, &s, &slice(SliceType::I, true, 3, 0, 0), 0);
        decode(&mut dpb, &s, &slice(SliceType::P, false, 2, 1, 0), 1);
        decode(&mut dpb, &s, &slice(SliceType::P, false, 2, 2, 0), 2); // slides frame 0 out
        let refs: Vec<u32> = dpb.references().map(|p| p.id).collect();
        assert_eq!(refs, vec![1, 2]);

        let mut sh = slice(SliceType::P, false, 2, 3, 0);
        sh.num_ref_idx_l0_active_minus1 = 1;
        let (cur, _) = dpb.begin_picture(&s, &sh).unwrap();
        let [l0, _] = dpb.ref_pic_lists(&cur, &sh).unwrap();
        assert_eq!(
            l0.iter()
                .map(|p| p.as_ref().unwrap().id)
                .collect::<Vec<_>>(),
            vec![2, 1]
        );
        // Move picNum 1 (CurrPicNum 3 - 2) to the front.
        sh.ref_pic_list_modification_flag[0] = true;
        sh.ref_pic_list_modifications[0] = vec![RefPicListModification { idc: 0, value: 1 }];
        let [l0, _] = dpb.ref_pic_lists(&cur, &sh).unwrap();
        assert_eq!(
            l0.iter()
                .map(|p| p.as_ref().unwrap().id)
                .collect::<Vec<_>>(),
            vec![1, 2]
        );

        // POC type 2 output order equals decode order without delay.
        let out = dpb.end_picture(cur, 3, 0.0);
        assert_eq!(out.iter().map(|p| p.id).collect::<Vec<_>>(), vec![3]);
    }

    #[test]
    fn mmco_long_term_index_must_be_allowed() {
        let s = sps(2, 3, None);
        let mut dpb = Dpb::new();
        decode(&mut dpb, &s, &slice(SliceType::I, true, 3, 0, 0), 0);
        // MMCO 6 without a MaxLongTermFrameIdx is ignored: the picture
        // stays short-term and the DPB does not grow past max_num_ref_frames.
        for i in 1..30u32 {
            let mut sh = slice(SliceType::P, false, 2, i % 16, 0);
            sh.dec_ref_pic_marking.adaptive_ref_pic_marking_mode_flag = true;
            sh.dec_ref_pic_marking.mmcos = vec![Mmco {
                op: 6,
                long_term_frame_idx: i,
                ..Default::default()
            }];
            decode(&mut dpb, &s, &sh, i);
            assert!(dpb.references().count() <= 3, "picture {i}");
            assert!(dpb
                .references()
                .all(|p| p.reference() == Reference::ShortTerm));
        }
    }

    #[test]
    fn poc_overflow_is_an_error() {
        let mut s = sps(1, 3, None);
        s.offset_for_ref_frame = vec![i32::MAX, i32::MAX];
        let mut dpb = Dpb::new();
        decode(&mut dpb, &s, &slice(SliceType::I, true, 3, 0, 0), 0);
        let mut hit = false;
        for i in 1..20u32 {
            let sh = slice(SliceType::P, false, 2, i % 16, 0);
            if dpb.begin_picture(&s, &sh).is_err() {
                hit = true;
                break;
            }
        }
        assert!(hit, "an offset sum past 32 bits is refused");
        let mut s0 = sps(0, 3, None);
        s0.log2_max_pic_order_cnt_lsb_minus4 = 12;
        let mut sh = slice(SliceType::I, true, 3, 0, 0);
        sh.delta_pic_order_cnt_bottom = i32::MAX;
        sh.pic_order_cnt_lsb = 100;
        let mut dpb = Dpb::new();
        assert!(dpb.begin_picture(&s0, &sh).is_err());
    }

    #[test]
    fn mmco_long_term_and_reset() {
        let s = sps(2, 3, None);
        let mut dpb = Dpb::new();
        decode(&mut dpb, &s, &slice(SliceType::I, true, 3, 0, 0), 0);
        let mut sh = slice(SliceType::P, false, 2, 1, 0);
        sh.dec_ref_pic_marking.adaptive_ref_pic_marking_mode_flag = true;
        sh.dec_ref_pic_marking.mmcos = vec![
            Mmco {
                op: 4,
                max_long_term_frame_idx_plus1: 2,
                ..Default::default()
            },
            Mmco {
                op: 3,
                difference_of_pic_nums_minus1: 0,
                long_term_frame_idx: 1,
                ..Default::default()
            },
            Mmco {
                op: 6,
                long_term_frame_idx: 0,
                ..Default::default()
            },
        ];
        decode(&mut dpb, &s, &sh, 1);
        let mut refs: Vec<(u32, Reference, u32)> = dpb
            .references()
            .map(|p| (p.id, p.reference(), p.long_term_frame_idx))
            .collect();
        refs.sort();
        assert_eq!(
            refs,
            vec![(0, Reference::LongTerm, 1), (1, Reference::LongTerm, 0)]
        );
        // Long-term refs sort by LongTermPicNum in P lists.
        let sh = slice(SliceType::P, false, 2, 2, 0);
        let (cur, _) = dpb.begin_picture(&s, &sh).unwrap();
        let init = dpb.initial_ref_lists(&cur, &sh);
        assert_eq!(init[0].iter().map(|p| p.id).collect::<Vec<_>>(), vec![1, 0]);

        // mmco 5 clears everything and restarts POC / frame_num.
        let mut sh = slice(SliceType::P, false, 2, 2, 0);
        sh.dec_ref_pic_marking.adaptive_ref_pic_marking_mode_flag = true;
        sh.dec_ref_pic_marking.mmcos = vec![Mmco {
            op: 5,
            ..Default::default()
        }];
        let (cur, out) = decode(&mut dpb, &s, &sh, 2);
        assert!(cur.poc() > 0);
        assert_eq!(out, vec![2]);
        let refs: Vec<_> = dpb
            .references()
            .map(|p| (p.id, p.frame_num, p.poc()))
            .collect();
        assert_eq!(refs, vec![(2, 0, 0)]);
        let (cur, _) = decode(&mut dpb, &s, &slice(SliceType::P, false, 2, 1, 0), 3);
        assert_eq!(cur.poc(), 2);
    }

    #[test]
    fn poc_type0_msb_wraps() {
        let s = sps(0, 1, Some(0));
        let mut dpb = Dpb::new();
        decode(&mut dpb, &s, &slice(SliceType::I, true, 3, 0, 0), 0);
        let mut last = 0;
        for i in 1..40u32 {
            let lsb = (i * 4) % 64;
            let (cur, out) = decode(&mut dpb, &s, &slice(SliceType::P, false, 2, i % 16, lsb), i);
            assert_eq!(cur.poc(), (i * 4) as i32);
            assert!(cur.poc() > last);
            last = cur.poc();
            assert_eq!(out, vec![i]);
        }
    }

    /// The fields of an interlaced stream, the top one first unless said.
    fn field(ty: SliceType, idr: bool, ref_idc: u8, frame_num: u32, poc_lsb: u32) -> SliceHeader {
        SliceHeader {
            field_pic_flag: true,
            bottom_field_flag: poc_lsb % 2 == 1,
            num_ref_idx_l0_active_minus1: 7,
            num_ref_idx_l1_active_minus1: 7,
            ..slice(ty, idr, ref_idc, frame_num, poc_lsb)
        }
    }

    fn interlaced(max_refs: u32, reorder: u32) -> Sps {
        Sps {
            frame_mbs_only_flag: false,
            ..sps(0, max_refs, Some(reorder))
        }
    }

    /// What the entries of a list are: ids, and "T" or "B" for a field.
    fn told(list: &[Option<DpbPicture>]) -> String {
        let one = |p: &DpbPicture| match p.part {
            Part::Whole => format!("{}", p.id),
            Part::Top => format!("{}T", p.id),
            Part::Bottom => format!("{}B", p.id),
        };
        let list: Vec<String> = list.iter().flatten().map(one).collect();
        list.join(" ")
    }

    #[test]
    fn two_fields_are_one_picture() {
        let s = interlaced(2, 0);
        let mut dpb = Dpb::new();
        let (cur, out) = decode(&mut dpb, &s, &field(SliceType::I, true, 3, 0, 0), 10);
        assert_eq!((cur.part, cur.first), (Part::Top, None));
        assert!(out.is_empty(), "its other field is still to come");
        // That one is made from the first.
        let sh = field(SliceType::P, false, 3, 0, 1);
        let (cur, out) = dpb.begin_picture(&s, &sh).unwrap();
        assert_eq!((cur.part, cur.first), (Part::Bottom, Some(10)));
        assert!(out.is_empty());
        assert_eq!(told(&dpb.ref_pic_lists(&cur, &sh).unwrap()[0]), "10T");
        let out = dpb.end_picture(cur, 10, 0.5);
        let [frame] = &out[..] else {
            panic!("{out:?}");
        };
        assert_eq!(
            (frame.id, frame.there, frame.pts_secs),
            (10, Part::Whole, 10.0)
        );
        assert_eq!((frame.poc(), frame.bottom_field_order_cnt), (0, 1));
        assert_eq!(frame.reference(), Reference::ShortTerm);
        // Both together are a reference of the next frame.
        let sh = slice(SliceType::P, false, 3, 1, 2);
        let (cur, _) = dpb.begin_picture(&s, &sh).unwrap();
        assert_eq!(told(&dpb.ref_pic_lists(&cur, &sh).unwrap()[0]), "10");
    }

    /// The last picture of a list is the oldest; the field of its own frame
    /// comes among the others as its frame does.
    #[test]
    fn fields_take_turns_in_the_lists() {
        let s = interlaced(3, 2);
        let mut dpb = Dpb::new();
        for n in 0..3 {
            let kind = if n == 0 { SliceType::I } else { SliceType::P };
            decode(&mut dpb, &s, &field(kind, n == 0, 3, n, 4 * n), n);
            decode(
                &mut dpb,
                &s,
                &field(SliceType::P, false, 3, n, 4 * n + 1),
                n,
            );
        }
        let sh = field(SliceType::P, false, 3, 3, 12);
        let (cur, _) = dpb.begin_picture(&s, &sh).unwrap();
        let [list, _] = dpb.ref_pic_lists(&cur, &sh).unwrap();
        assert_eq!(told(&list), "2T 2B 1T 1B 0T 0B");
        dpb.end_picture(cur, 3, 3.0);
        // (The oldest of them made room.)
        let mut sh = field(SliceType::P, false, 3, 3, 13);
        let (cur, _) = dpb.begin_picture(&s, &sh).unwrap();
        let [list, _] = dpb.ref_pic_lists(&cur, &sh).unwrap();
        assert_eq!(told(&list), "2B 3T 1B 2T 1T");
        // By number: CurrPicNum is 7, 7 - 3 the other parity of frame 2.
        sh.ref_pic_list_modification_flag[0] = true;
        sh.ref_pic_list_modifications[0] = vec![RefPicListModification { idc: 0, value: 2 }];
        let [list, _] = dpb.ref_pic_lists(&cur, &sh).unwrap();
        assert_eq!(told(&list), "2T 2B 3T 1B 1T");
        dpb.end_picture(cur, 3, 3.0);
        // Between two others, as they are shown: what comes before it first.
        let sh = field(SliceType::B, false, 0, 4, 10);
        let (cur, _) = dpb.begin_picture(&s, &sh).unwrap();
        let lists = dpb.ref_pic_lists(&cur, &sh).unwrap();
        assert_eq!(told(&lists[0]), "2T 2B 1T 1B 3T 3B");
        assert_eq!(told(&lists[1]), "3T 3B 2T 2B 1T 1B");
    }

    #[test]
    fn a_field_whose_other_one_never_comes_stays_alone() {
        let s = interlaced(4, 0);
        let mut dpb = Dpb::new();
        decode(&mut dpb, &s, &field(SliceType::I, true, 3, 0, 0), 0);
        decode(&mut dpb, &s, &field(SliceType::P, false, 3, 0, 1), 0);
        decode(&mut dpb, &s, &field(SliceType::P, false, 3, 1, 4), 1);
        // The next one is a top field again.
        let sh = field(SliceType::P, false, 3, 2, 8);
        let (cur, out) = dpb.begin_picture(&s, &sh).unwrap();
        assert_eq!(cur.first, None);
        let [alone] = &out[..] else {
            panic!("{out:?}");
        };
        assert_eq!((alone.id, alone.there, alone.poc()), (1, Part::Top, 4));
        assert_eq!(told(&dpb.ref_pic_lists(&cur, &sh).unwrap()[0]), "1T 0B 0T");
        dpb.end_picture(cur, 2, 2.0);
        // One that nobody needs is no second field of one that is kept.
        let sh = field(SliceType::P, false, 0, 2, 9);
        assert_eq!(dpb.begin_picture(&s, &sh).unwrap().0.first, None);
        // Whole frames are made from whole frames.
        let sh = slice(SliceType::P, false, 3, 3, 12);
        let (cur, _) = dpb.begin_picture(&s, &sh).unwrap();
        assert_eq!(told(&dpb.ref_pic_lists(&cur, &sh).unwrap()[0]), "0");
    }

    /// Marks for one field leave the other one as it is.
    #[test]
    fn a_mark_is_for_one_field() {
        let s = interlaced(3, 0);
        let mut dpb = Dpb::new();
        decode(&mut dpb, &s, &field(SliceType::I, true, 3, 0, 0), 0);
        decode(&mut dpb, &s, &field(SliceType::P, false, 3, 0, 1), 0);
        let marks = |sh: SliceHeader, mmcos: Vec<Mmco>| SliceHeader {
            dec_ref_pic_marking: DecRefPicMarking {
                adaptive_ref_pic_marking_mode_flag: true,
                mmcos,
                ..Default::default()
            },
            ..sh
        };
        let op = |op: u32| Mmco {
            op,
            ..Default::default()
        };
        // CurrPicNum is 3: the top field of frame 0 (its own parity) is 1.
        let sh = marks(
            field(SliceType::P, false, 3, 1, 4),
            vec![Mmco {
                difference_of_pic_nums_minus1: 1,
                ..op(1)
            }],
        );
        decode(&mut dpb, &s, &sh, 1);
        let fields = |dpb: &Dpb| dpb.pictures().iter().map(|p| p.fields).collect::<Vec<_>>();
        use Reference::{LongTerm, None, ShortTerm};
        assert_eq!(fields(&dpb), [[None, ShortTerm], [ShortTerm, None]]);
        // The second field: that other one, and itself, are kept for long.
        let sh = marks(
            field(SliceType::P, false, 3, 1, 5),
            vec![
                Mmco {
                    max_long_term_frame_idx_plus1: 2,
                    ..op(4)
                },
                Mmco {
                    difference_of_pic_nums_minus1: 1,
                    long_term_frame_idx: 1,
                    ..op(3)
                },
                Mmco {
                    long_term_frame_idx: 0,
                    ..op(6)
                },
            ],
        );
        decode(&mut dpb, &s, &sh, 1);
        assert_eq!(fields(&dpb), [[None, LongTerm], [ShortTerm, LongTerm]]);
        // Those kept for long come last, by their index.
        let sh = field(SliceType::P, false, 3, 2, 9);
        let (cur, _) = dpb.begin_picture(&s, &sh).unwrap();
        assert_eq!(told(&dpb.ref_pic_lists(&cur, &sh).unwrap()[0]), "1T 1B 0B");
    }

    #[test]
    fn frame_num_gap_inserts_non_existing_frames() {
        let s = sps(2, 3, None);
        let mut dpb = Dpb::new();
        decode(&mut dpb, &s, &slice(SliceType::I, true, 3, 0, 0), 0);
        decode(&mut dpb, &s, &slice(SliceType::P, false, 2, 4, 0), 4);
        let refs: Vec<(u32, u32, bool)> = dpb
            .references()
            .map(|p| (p.id, p.frame_num, p.non_existing))
            .collect();
        assert_eq!(
            refs,
            vec![
                (NON_EXISTING, 2, true),
                (NON_EXISTING, 3, true),
                (4, 4, false)
            ]
        );
        assert_eq!(dpb.ids_in_use().collect::<Vec<_>>(), vec![4]);
    }
    /// Random, often nonsensical, slice sequences: frame_num gaps, huge POC
    /// fields, every MMCO with edge values, list modifications. Errors are
    /// fine; panics, overflow and a DPB that outgrows its limits are not.
    #[test]
    fn random_slice_sequences_never_panic_or_grow() {
        use crate::bitstream::h264::{Mmco, RefPicListModification};
        use crate::robust::Rng;
        for poc_type in 0..3u32 {
            for seed in 1..=30u64 {
                let mut rng = Rng(seed * 0x9E37 + u64::from(poc_type) * 77 + 1);
                let mut s = sps(poc_type, 1 + rng.below(6) as u32, Some(rng.below(4) as u32));
                if poc_type == 1 {
                    s.offset_for_ref_frame = (0..rng.below(4)).map(|_| rng.edge() as i32).collect();
                    s.offset_for_non_ref_pic = rng.edge() as i32;
                    s.offset_for_top_to_bottom_field = rng.edge() as i32;
                }
                let mut dpb = Dpb::new();
                for i in 0..120u32 {
                    let ty = [SliceType::I, SliceType::P, SliceType::B][rng.below(3)];
                    let idr = rng.below(12) == 0;
                    let ty = if idr { SliceType::I } else { ty };
                    let frame_num = if rng.below(10) == 0 {
                        rng.edge()
                    } else {
                        rng.below(16) as u32
                    };
                    let mut sh = slice(ty, idr, rng.below(4) as u8, frame_num, rng.edge());
                    sh.field_pic_flag = rng.below(2) == 0;
                    sh.bottom_field_flag = rng.below(2) == 0;
                    sh.delta_pic_order_cnt = [rng.edge() as i32, rng.edge() as i32];
                    sh.delta_pic_order_cnt_bottom = rng.edge() as i32;
                    sh.num_ref_idx_l0_active_minus1 = rng.below(32) as u32;
                    sh.num_ref_idx_l1_active_minus1 = rng.below(32) as u32;
                    if rng.below(3) == 0 {
                        let marking = &mut sh.dec_ref_pic_marking;
                        marking.adaptive_ref_pic_marking_mode_flag = true;
                        marking.long_term_reference_flag = rng.below(2) == 0;
                        marking.no_output_of_prior_pics_flag = rng.below(2) == 0;
                        marking.mmcos = (0..rng.below(5))
                            .map(|_| Mmco {
                                op: 1 + rng.below(6) as u32,
                                difference_of_pic_nums_minus1: rng.edge(),
                                long_term_pic_num: rng.edge(),
                                long_term_frame_idx: rng.edge(),
                                max_long_term_frame_idx_plus1: rng.edge(),
                            })
                            .collect();
                    }
                    if rng.below(4) == 0 {
                        sh.ref_pic_list_modification_flag = [true; 2];
                        for list in &mut sh.ref_pic_list_modifications {
                            *list = (0..rng.below(6))
                                .map(|_| RefPicListModification {
                                    idc: rng.below(4) as u32,
                                    value: rng.edge(),
                                })
                                .collect();
                        }
                    }
                    if let Ok((cur, _)) = dpb.begin_picture(&s, &sh) {
                        let _ = dpb.ref_pic_lists(&cur, &sh);
                        let id = cur.first.unwrap_or(i);
                        let _ = dpb.end_picture(cur, id, f64::from(i));
                    }
                    assert!(
                        dpb.pictures().len() <= 40,
                        "poc type {poc_type} seed {seed} picture {i}: {} pictures",
                        dpb.pictures().len()
                    );
                }
                let _ = dpb.flush();
            }
        }
    }

    /// Decoding began at an intra picture that is no IDR: which long-term
    /// indices are allowed was said before it.
    #[test]
    fn long_term_references_after_a_start_in_mid_stream() {
        let s = sps(2, 3, None);
        let mut dpb = Dpb::new();
        decode(&mut dpb, &s, &slice(SliceType::I, false, 3, 5, 0), 0);
        let long_term = |index: u32, frame_num: u32| {
            let mut sh = slice(SliceType::P, false, 2, frame_num, 0);
            sh.dec_ref_pic_marking.adaptive_ref_pic_marking_mode_flag = true;
            sh.dec_ref_pic_marking.mmcos = vec![Mmco {
                op: 6,
                long_term_frame_idx: index,
                ..Default::default()
            }];
            sh
        };
        decode(&mut dpb, &s, &long_term(0, 6), 1);
        let kept: Vec<_> = dpb.references().map(|p| (p.id, p.reference())).collect();
        assert_eq!(kept, [(0, Reference::ShortTerm), (1, Reference::LongTerm)]);
        // No more of them than the stream has references for.
        decode(&mut dpb, &s, &long_term(3, 7), 2);
        let long = |dpb: &Dpb| {
            dpb.references()
                .filter(|p| p.reference() == Reference::LongTerm)
                .count()
        };
        assert_eq!(long(&dpb), 1);
        for i in 0..20 {
            decode(&mut dpb, &s, &long_term(i % 3, 8 + i % 8), 3 + i);
            assert!(dpb.references().count() <= 3);
        }
        // From an IDR on it is known that there are none.
        decode(&mut dpb, &s, &slice(SliceType::I, true, 3, 0, 0), 40);
        decode(&mut dpb, &s, &long_term(0, 1), 41);
        assert_eq!(long(&dpb), 0);
    }

    /// A start at a recovery point on a P picture: something stands in for
    /// everything it names.
    #[test]
    fn a_stand_in_is_named_by_the_first_picture() {
        let s = sps(0, 3, None);
        let mut dpb = Dpb::new();
        let sh = slice(SliceType::P, false, 2, 0, 10);
        let (cur, out) = dpb.begin_picture(&s, &sh).unwrap();
        assert!(out.is_empty() && dpb.references().next().is_none());
        dpb.stand_in(77, &cur);
        let lists = dpb.ref_pic_lists(&cur, &sh).unwrap();
        assert_eq!(lists[0][0].as_ref().map(|p| p.id), Some(77));
        let mut shown: Vec<u32> = dpb.end_picture(cur, 1, 0.0).iter().map(|p| p.id).collect();
        for i in 1..6 {
            let sh = slice(SliceType::P, false, 2, i, 10 + 2 * i);
            shown.extend(decode(&mut dpb, &s, &sh, 1 + i).1);
        }
        assert!(
            dpb.references().all(|p| p.id != 77),
            "it slides out like any other"
        );
        shown.extend(dpb.flush().iter().map(|p| p.id));
        assert_eq!(shown, [1, 2, 3, 4, 5, 6], "and is never shown");
    }
}
