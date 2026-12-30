//! HEVC decoded picture buffer: picture order count (8.3.1), reference
//! picture set derivation and marking (8.3.2), reference picture list
//! construction (8.3.4) and the "bumping" output process (C.5.2), which
//! returns pictures in presentation (POC) order.

use super::hevc::{
    is_bla, is_cra, is_idr, is_irap, is_radl, is_rasl, is_sub_layer_non_ref, SliceSegmentHeader,
    Sps,
};
use crate::{PlayerError, Result};
use veylo_base::log;

fn err(msg: impl Into<String>) -> PlayerError {
    PlayerError::Bitstream(msg.into())
}

/// Reference marking of a decoded picture.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Reference {
    #[default]
    None,
    ShortTerm,
    LongTerm,
}

/// A decoded picture held in the DPB.
#[derive(Debug, Clone, PartialEq)]
pub struct HevcPicture {
    /// Caller-assigned picture id (the VA surface).
    pub id: u32,
    /// `PicOrderCntVal`.
    pub poc: i32,
    pub reference: Reference,
    pub needed_for_output: bool,
    pub pic_latency_count: u32,
    pub pts_secs: f64,
}

impl HevcPicture {
    pub fn is_reference(&self) -> bool {
        self.reference != Reference::None
    }
}

/// One RPS entry: the POC the slice header asks for and the DPB picture
/// that matched it, or stands in for it where the slice needs one (`None` =
/// "no reference picture").
#[derive(Debug, Clone, PartialEq)]
pub struct RpsEntry {
    pub poc: i32,
    pub pic: Option<HevcPicture>,
}

/// The five reference picture set lists of the current picture (8.3.2).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct RefPicSet {
    pub st_curr_before: Vec<RpsEntry>,
    pub st_curr_after: Vec<RpsEntry>,
    pub st_foll: Vec<RpsEntry>,
    pub lt_curr: Vec<RpsEntry>,
    pub lt_foll: Vec<RpsEntry>,
}

/// Which current-picture subset a DPB picture belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RpsCurr {
    StCurrBefore,
    StCurrAfter,
    LtCurr,
}

impl RefPicSet {
    /// `NumPicTotalCurr` (without `pps_curr_pic_ref_enabled_flag`).
    pub fn num_pic_total_curr(&self) -> usize {
        self.st_curr_before.len() + self.st_curr_after.len() + self.lt_curr.len()
    }

    /// The current-picture subset that holds the picture with `id`.
    pub fn curr_kind(&self, id: u32) -> Option<RpsCurr> {
        let has = |v: &[RpsEntry]| v.iter().any(|e| e.pic.as_ref().is_some_and(|p| p.id == id));
        if has(&self.st_curr_before) {
            Some(RpsCurr::StCurrBefore)
        } else if has(&self.st_curr_after) {
            Some(RpsCurr::StCurrAfter)
        } else if has(&self.lt_curr) {
            Some(RpsCurr::LtCurr)
        } else {
            None
        }
    }

    /// True when a picture the current picture predicts from is missing, and
    /// nothing is there to stand in for it.
    pub fn missing_curr(&self) -> bool {
        self.st_curr_before
            .iter()
            .chain(&self.st_curr_after)
            .chain(&self.lt_curr)
            .any(|e| e.pic.is_none())
    }
}

/// The picture being decoded.
#[derive(Debug, Clone, PartialEq)]
pub struct CurrentPicture {
    pub poc: i32,
    pub nal_unit_type: u8,
    pub temporal_id: u8,
    /// `NoRaslOutputFlag` (IRAP pictures only).
    pub no_rasl_output_flag: bool,
    pub pic_output_flag: bool,
    pub rps: RefPicSet,
}

/// HEVC DPB with output ("bumping") in POC order.
#[derive(Debug, Clone)]
pub struct HevcDpb {
    pictures: Vec<HevcPicture>,
    max_dec_pic_buffering: usize,
    max_num_reorder: usize,
    max_latency: Option<u32>,
    /// `PicOrderCntVal` of `prevTid0Pic`.
    prev_tid0_poc: i32,
    /// Next picture starts a coded video sequence (start, reset, EOS).
    first_picture: bool,
    /// The associated IRAP picture had `NoRaslOutputFlag == 1`: RASL
    /// pictures cannot be decoded and are skipped.
    skip_rasl: bool,
}

impl Default for HevcDpb {
    fn default() -> Self {
        Self::new()
    }
}

impl HevcDpb {
    pub fn new() -> Self {
        Self {
            pictures: Vec::new(),
            max_dec_pic_buffering: 16,
            max_num_reorder: 16,
            max_latency: None,
            prev_tid0_poc: 0,
            first_picture: true,
            skip_rasl: false,
        }
    }

    /// Apply the active SPS's DPB limits (for `HighestTid`).
    pub fn configure(&mut self, sps: &Sps) {
        self.max_dec_pic_buffering = sps.max_dec_pic_buffering();
        self.max_num_reorder = sps.max_num_reorder_pics();
        self.max_latency = sps.max_latency_pictures();
    }

    pub fn pictures(&self) -> &[HevcPicture] {
        &self.pictures
    }

    /// Pictures marked as used for (short- or long-term) reference.
    pub fn references(&self) -> impl Iterator<Item = &HevcPicture> {
        self.pictures.iter().filter(|p| p.is_reference())
    }

    /// Ids still held (referenced or waiting for output).
    pub fn ids_in_use(&self) -> impl Iterator<Item = u32> + '_ {
        self.pictures.iter().map(|p| p.id)
    }

    /// Forget everything (seek); the next picture starts a new sequence.
    pub fn clear(&mut self) {
        self.pictures.clear();
        self.prev_tid0_poc = 0;
        self.first_picture = true;
        self.skip_rasl = false;
    }

    /// End of sequence: the next picture has `NoRaslOutputFlag == 1` and
    /// restarts POC numbering.
    pub fn end_of_sequence(&mut self) {
        self.first_picture = true;
    }

    /// Output every picture waiting for output in POC order and empty the
    /// DPB (end of stream / end of sequence).
    pub fn flush(&mut self) -> Vec<HevcPicture> {
        let mut out: Vec<HevcPicture> = self
            .pictures
            .drain(..)
            .filter(|p| p.needed_for_output)
            .collect();
        out.sort_by_key(|p| p.poc);
        for p in out.iter_mut() {
            p.needed_for_output = false;
        }
        self.first_picture = true;
        out
    }

    /// Output the needed-for-output picture with the smallest POC (C.5.2.4),
    /// dropping it from the DPB if it is no longer a reference.
    fn bump(&mut self) -> Option<HevcPicture> {
        let i = self
            .pictures
            .iter()
            .enumerate()
            .filter(|(_, p)| p.needed_for_output)
            .min_by_key(|(_, p)| p.poc)
            .map(|(i, _)| i)?;
        self.pictures[i].needed_for_output = false;
        let out = self.pictures[i].clone();
        if !self.pictures[i].is_reference() {
            self.pictures.remove(i);
        }
        Some(out)
    }

    fn needed_for_output(&self) -> usize {
        self.pictures.iter().filter(|p| p.needed_for_output).count()
    }

    fn latency_exceeded(&self) -> bool {
        self.max_latency.is_some_and(|max| {
            self.pictures
                .iter()
                .any(|p| p.needed_for_output && p.pic_latency_count >= max)
        })
    }

    /// Whether the next picture (with this NAL type) gets `NoRaslOutputFlag`.
    pub fn starts_sequence(&self, nal_unit_type: u8) -> bool {
        is_irap(nal_unit_type)
            && (is_idr(nal_unit_type) || is_bla(nal_unit_type) || self.first_picture)
    }

    /// Start decoding the picture whose first slice segment header is `sh`:
    /// derive its POC and RPS, mark references and bump pictures out
    /// (C.5.2.2). Returns `None` for a RASL picture that cannot be decoded
    /// (its IRAP started the sequence), plus the pictures output.
    pub fn begin_picture(
        &mut self,
        sps: &Sps,
        sh: &SliceSegmentHeader,
    ) -> Result<(Option<CurrentPicture>, Vec<HevcPicture>)> {
        let t = sh.nal_unit_type;
        let irap = is_irap(t);
        let no_rasl_output_flag = self.starts_sequence(t);
        if irap {
            self.skip_rasl = no_rasl_output_flag;
        }
        if is_rasl(t) && (self.skip_rasl || self.first_picture) {
            return Ok((None, Vec::new()));
        }
        let first = self.first_picture;
        self.configure(sps);

        // 8.3.1 picture order count.
        let max_lsb = sps.max_pic_order_cnt_lsb() as i32;
        let lsb = sh.slice_pic_order_cnt_lsb as i32;
        let msb = if irap && no_rasl_output_flag {
            0
        } else {
            let prev_lsb = self.prev_tid0_poc & (max_lsb - 1);
            let prev_msb = i64::from(self.prev_tid0_poc - prev_lsb);
            let (lsb, prev_lsb, max_lsb) =
                (i64::from(lsb), i64::from(prev_lsb), i64::from(max_lsb));
            if lsb < prev_lsb && prev_lsb - lsb >= max_lsb / 2 {
                prev_msb + max_lsb
            } else if lsb > prev_lsb && lsb - prev_lsb > max_lsb / 2 {
                prev_msb - max_lsb
            } else {
                prev_msb
            }
        };
        let poc = i32::try_from(msb + i64::from(lsb)).map_err(|_| err("POC overflow"))?;
        if sh.temporal_id == 0 && !is_rasl(t) && !is_radl(t) && !is_sub_layer_non_ref(t) {
            self.prev_tid0_poc = poc;
        }
        self.first_picture = false;

        // 8.3.2 reference picture set.
        if irap && no_rasl_output_flag {
            for p in self.pictures.iter_mut() {
                p.reference = Reference::None;
            }
        }
        let rps = self.derive_rps(sps, sh, poc)?;

        // C.5.2.2 output and removal of pictures.
        let mut out = Vec::new();
        // After an end of sequence `first` is set but the pictures of the
        // old sequence are still waiting: they come out before the new
        // POC numbering starts (a CRA never discards them, as decoders in
        // practice do not; only an explicit flag on an IDR / BLA does).
        if irap && no_rasl_output_flag && (!first || !self.pictures.is_empty()) {
            let no_output_of_prior_pics = !is_cra(t) && sh.no_output_of_prior_pics_flag;
            if no_output_of_prior_pics {
                self.pictures.clear();
            } else {
                let mut all: Vec<HevcPicture> = self
                    .pictures
                    .drain(..)
                    .filter(|p| p.needed_for_output)
                    .collect();
                all.sort_by_key(|p| p.poc);
                for mut p in all {
                    p.needed_for_output = false;
                    out.push(p);
                }
            }
        } else {
            self.pictures
                .retain(|p| p.needed_for_output || p.is_reference());
            while self.needed_for_output() > self.max_num_reorder
                || self.latency_exceeded()
                || self.pictures.len() >= self.max_dec_pic_buffering
            {
                match self.bump() {
                    Some(p) => out.push(p),
                    None => break,
                }
            }
        }
        Ok((
            Some(CurrentPicture {
                poc,
                nal_unit_type: t,
                temporal_id: sh.temporal_id,
                no_rasl_output_flag,
                pic_output_flag: sh.pic_output_flag,
                rps,
            }),
            out,
        ))
    }

    /// Derive the five RPS lists and update the reference marking (8.3.2).
    fn derive_rps(&mut self, sps: &Sps, sh: &SliceSegmentHeader, poc: i32) -> Result<RefPicSet> {
        let mut rps = RefPicSet::default();
        if is_idr(sh.nal_unit_type) {
            for p in self.pictures.iter_mut() {
                p.reference = Reference::None;
            }
            return Ok(rps);
        }
        // POC arithmetic in 64 bits: hostile deltas must not overflow.
        let at = |d: i32| -> Result<i32> {
            i32::try_from(i64::from(poc) + i64::from(d)).map_err(|_| err("POC overflow"))
        };
        let max_lsb = sps.max_pic_order_cnt_lsb() as i32;
        let st = &sh.st_rps;
        let mut before = Vec::new();
        let mut after = Vec::new();
        let mut st_foll = Vec::new();
        for (d, &used) in st.delta_poc_s0.iter().zip(&st.used_by_curr_pic_s0) {
            if used {
                before.push(at(*d)?);
            } else {
                st_foll.push(at(*d)?);
            }
        }
        for (d, &used) in st.delta_poc_s1.iter().zip(&st.used_by_curr_pic_s1) {
            if used {
                after.push(at(*d)?);
            } else {
                st_foll.push(at(*d)?);
            }
        }
        // Long-term pictures first: they are looked up among all references.
        let mut lt_curr = Vec::new();
        let mut lt_foll = Vec::new();
        for lt in &sh.long_term_refs {
            let mut poc_lt = i64::from(lt.poc_lsb_lt);
            if lt.delta_poc_msb_present_flag {
                poc_lt += i64::from(poc)
                    - i64::from(lt.delta_poc_msb_cycle_lt) * i64::from(max_lsb)
                    - i64::from(poc & (max_lsb - 1));
            }
            let poc_lt = i32::try_from(poc_lt).map_err(|_| err("POC overflow"))?;
            let entry = (poc_lt, lt.delta_poc_msb_present_flag);
            if lt.used_by_curr_pic_lt {
                lt_curr.push(entry);
            } else {
                lt_foll.push(entry);
            }
        }
        let mut keep: Vec<u32> = Vec::new();
        let find_lt = |pictures: &[HevcPicture], (p, full): (i32, bool)| -> Option<usize> {
            pictures.iter().position(|x| {
                x.is_reference()
                    && if full {
                        x.poc == p
                    } else {
                        x.poc & (max_lsb - 1) == p
                    }
            })
        };
        let mut lt_lists = [Vec::new(), Vec::new()];
        for (k, src) in [lt_curr, lt_foll].into_iter().enumerate() {
            for e in src {
                let pic = find_lt(&self.pictures, e).map(|i| {
                    self.pictures[i].reference = Reference::LongTerm;
                    keep.push(self.pictures[i].id);
                    self.pictures[i].clone()
                });
                lt_lists[k].push(RpsEntry { poc: e.0, pic });
            }
        }
        let [lt_curr, lt_foll] = lt_lists;
        let mut find_st = |target: i32| -> RpsEntry {
            let pic = self
                .pictures
                .iter()
                .find(|x| x.reference == Reference::ShortTerm && x.poc == target)
                .cloned();
            if let Some(p) = &pic {
                keep.push(p.id);
            }
            RpsEntry { poc: target, pic }
        };
        rps.st_curr_before = before.into_iter().map(&mut find_st).collect();
        rps.st_curr_after = after.into_iter().map(&mut find_st).collect();
        rps.st_foll = st_foll.into_iter().map(&mut find_st).collect();
        rps.lt_curr = lt_curr;
        rps.lt_foll = lt_foll;
        // Everything outside the RPS is no longer a reference.
        for p in self.pictures.iter_mut() {
            if !keep.contains(&p.id) {
                p.reference = Reference::None;
            }
        }
        let curr = [
            &mut rps.st_curr_before,
            &mut rps.st_curr_after,
            &mut rps.lt_curr,
        ];
        for entry in curr.into_iter().flatten().filter(|e| e.pic.is_none()) {
            entry.pic = self.stand_in(entry.poc);
        }
        Ok(rps)
    }

    /// The picture nearest to `poc` that is still here, for one that was
    /// lost (a damaged packet, a call the driver refused): what is made from
    /// it is off by what moved in between, while leaving out every picture
    /// that needs the lost one would stop the film until the next IRAP. It
    /// is a reference from now on. `None` when nothing is here.
    fn stand_in(&mut self, poc: i32) -> Option<HevcPicture> {
        let nearest = self
            .pictures
            .iter_mut()
            .min_by_key(|p| p.poc.abs_diff(poc))?;
        if !nearest.is_reference() {
            nearest.reference = Reference::ShortTerm;
        }
        log::debug!("POC {} stands in for the missing POC {poc}", nearest.poc);
        Some(nearest.clone())
    }

    /// `RefPicList0` / `RefPicList1` for one slice (8.3.4). Entries are
    /// `None` where the RPS names a missing picture.
    pub fn ref_pic_lists(
        &self,
        cur: &CurrentPicture,
        sh: &SliceSegmentHeader,
    ) -> Result<[Vec<Option<HevcPicture>>; 2]> {
        if sh.slice_type.is_intra() {
            return Ok([Vec::new(), Vec::new()]);
        }
        let rps = &cur.rps;
        let total = rps.num_pic_total_curr();
        if total == 0 {
            return Err(err("inter slice with no current reference pictures"));
        }
        let build = |l: usize,
                     order: [&[RpsEntry]; 3],
                     active: usize|
         -> Result<Vec<Option<HevcPicture>>> {
            let n = active.max(total);
            let mut temp: Vec<Option<HevcPicture>> = Vec::with_capacity(n);
            while temp.len() < n {
                for set in order {
                    for e in set {
                        if temp.len() < n {
                            temp.push(e.pic.clone());
                        }
                    }
                }
            }
            (0..active)
                .map(|i| {
                    let idx = if sh.ref_pic_list_modification_flag[l] {
                        *sh.list_entry[l]
                            .get(i)
                            .ok_or_else(|| err("missing list_entry"))?
                            as usize
                    } else {
                        i
                    };
                    temp.get(idx)
                        .cloned()
                        .ok_or_else(|| err("list_entry beyond the reference list"))
                })
                .collect()
        };
        let l0 = build(
            0,
            [&rps.st_curr_before, &rps.st_curr_after, &rps.lt_curr],
            sh.num_ref_idx_l0_active_minus1 as usize + 1,
        )?;
        let l1 = if sh.slice_type.is_b() {
            build(
                1,
                [&rps.st_curr_after, &rps.st_curr_before, &rps.lt_curr],
                sh.num_ref_idx_l1_active_minus1 as usize + 1,
            )?
        } else {
            Vec::new()
        };
        Ok([l0, l1])
    }

    /// Store the decoded current picture as `id` and run the "additional
    /// bumping" (C.5.2.3). Returns pictures now due for output.
    pub fn end_picture(&mut self, cur: CurrentPicture, id: u32, pts_secs: f64) -> Vec<HevcPicture> {
        if cur.pic_output_flag {
            for p in self.pictures.iter_mut() {
                if p.needed_for_output && p.poc > cur.poc {
                    p.pic_latency_count += 1;
                }
            }
        }
        self.pictures.push(HevcPicture {
            id,
            poc: cur.poc,
            reference: Reference::ShortTerm,
            needed_for_output: cur.pic_output_flag,
            pic_latency_count: 0,
            pts_secs,
        });
        let mut out = Vec::new();
        while self.needed_for_output() > self.max_num_reorder || self.latency_exceeded() {
            match self.bump() {
                Some(p) => out.push(p),
                None => break,
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::super::hevc::{
        LongTermRef, SliceType, StRefPicSet, NAL_CRA_NUT, NAL_IDR_W_RADL, NAL_RASL_N, NAL_TRAIL_N,
        NAL_TRAIL_R,
    };
    use super::*;

    fn sps(reorder: u32, dpb: u32) -> Sps {
        let mut s = super::super::hevc::tests::sample_sps_8bit();
        s.sps_max_num_reorder_pics = vec![reorder];
        s.sps_max_dec_pic_buffering_minus1 = vec![dpb - 1];
        s.sps_max_latency_increase_plus1 = vec![0];
        s
    }

    fn rps(neg: &[i32], pos: &[i32]) -> StRefPicSet {
        StRefPicSet {
            delta_poc_s0: neg.to_vec(),
            used_by_curr_pic_s0: vec![true; neg.len()],
            delta_poc_s1: pos.to_vec(),
            used_by_curr_pic_s1: vec![true; pos.len()],
            ..Default::default()
        }
    }

    fn slice(t: u8, lsb: u32, ty: SliceType, st: StRefPicSet) -> SliceSegmentHeader {
        SliceSegmentHeader {
            nal_unit_type: t,
            first_slice_segment_in_pic_flag: true,
            slice_type: ty,
            pic_output_flag: true,
            slice_pic_order_cnt_lsb: lsb,
            st_rps: st,
            num_ref_idx_l0_active_minus1: 0,
            num_ref_idx_l1_active_minus1: 0,
            ..Default::default()
        }
    }

    /// Decode `pics` (nal type, poc lsb, type, rps) and return output POCs.
    fn run(dpb: &mut HevcDpb, s: &Sps, pics: &[SliceSegmentHeader], next_id: &mut u32) -> Vec<i32> {
        let mut out = Vec::new();
        for sh in pics {
            let (cur, o) = dpb.begin_picture(s, sh).unwrap();
            out.extend(o.iter().map(|p| p.poc));
            let Some(cur) = cur else { continue };
            assert!(
                !cur.rps.missing_curr(),
                "POC {} misses a reference",
                cur.poc
            );
            dpb.ref_pic_lists(&cur, sh).unwrap();
            *next_id += 1;
            out.extend(dpb.end_picture(cur, *next_id, 0.0).iter().map(|p| p.poc));
        }
        out
    }

    #[test]
    fn bumps_hierarchical_b_in_poc_order() {
        let s = sps(2, 5);
        let mut dpb = HevcDpb::new();
        let mut id = 0;
        let pics = [
            slice(NAL_IDR_W_RADL, 0, SliceType::I, StRefPicSet::default()),
            slice(NAL_TRAIL_R, 4, SliceType::P, rps(&[-4], &[])),
            slice(NAL_TRAIL_R, 2, SliceType::B, rps(&[-2], &[2])),
            slice(NAL_TRAIL_N, 1, SliceType::B, rps(&[-1], &[1, 3])),
            slice(NAL_TRAIL_N, 3, SliceType::B, rps(&[-1, -3], &[1])),
            slice(NAL_TRAIL_R, 8, SliceType::P, rps(&[-4], &[])),
            slice(NAL_TRAIL_R, 6, SliceType::B, rps(&[-2], &[2])),
            slice(NAL_TRAIL_N, 5, SliceType::B, rps(&[-1], &[1, 3])),
            slice(NAL_TRAIL_N, 7, SliceType::B, rps(&[-1, -3], &[1])),
        ];
        let mut out = run(&mut dpb, &s, &pics, &mut id);
        out.extend(dpb.flush().iter().map(|p| p.poc));
        assert_eq!(out, (0..=8).collect::<Vec<_>>());
    }

    #[test]
    fn ref_lists_follow_rps_order_and_modification() {
        let s = sps(2, 6);
        let mut dpb = HevcDpb::new();
        let mut id = 0;
        let pics = [
            slice(NAL_IDR_W_RADL, 0, SliceType::I, StRefPicSet::default()),
            slice(NAL_TRAIL_R, 8, SliceType::P, rps(&[-8], &[])),
            slice(NAL_TRAIL_R, 4, SliceType::B, rps(&[-4], &[4])),
        ];
        run(&mut dpb, &s, &pics, &mut id);
        let mut sh = slice(NAL_TRAIL_N, 2, SliceType::B, rps(&[-2], &[2, 6]));
        sh.num_ref_idx_l0_active_minus1 = 3;
        sh.num_ref_idx_l1_active_minus1 = 2;
        let (cur, _) = dpb.begin_picture(&s, &sh).unwrap();
        let cur = cur.unwrap();
        let [l0, l1] = dpb.ref_pic_lists(&cur, &sh).unwrap();
        let pocs = |l: &[Option<HevcPicture>]| {
            l.iter()
                .map(|p| p.as_ref().unwrap().poc)
                .collect::<Vec<_>>()
        };
        assert_eq!(pocs(&l0), [0, 4, 8, 0]);
        assert_eq!(pocs(&l1), [4, 8, 0]);
        sh.ref_pic_list_modification_flag = [true, false];
        sh.list_entry[0] = vec![2, 2, 1, 0];
        let [l0, _] = dpb.ref_pic_lists(&cur, &sh).unwrap();
        assert_eq!(pocs(&l0), [8, 8, 4, 0]);
    }

    #[test]
    fn poc_msb_wraps_and_unreferenced_pictures_leave() {
        let mut s = sps(0, 2);
        s.log2_max_pic_order_cnt_lsb_minus4 = 0; // MaxPicOrderCntLsb = 16
        let mut dpb = HevcDpb::new();
        let mut id = 0;
        let mut pics = vec![slice(
            NAL_IDR_W_RADL,
            0,
            SliceType::I,
            StRefPicSet::default(),
        )];
        for poc in 1..40u32 {
            pics.push(slice(NAL_TRAIL_R, poc % 16, SliceType::P, rps(&[-1], &[])));
        }
        let mut out = run(&mut dpb, &s, &pics, &mut id);
        out.extend(dpb.flush().iter().map(|p| p.poc));
        assert_eq!(out, (0..40).collect::<Vec<_>>());
        assert!(dpb.pictures().is_empty());
    }

    #[test]
    fn rasl_after_starting_cra_is_skipped_but_kept_otherwise() {
        let s = sps(2, 5);
        let mut dpb = HevcDpb::new();
        let mut id = 0;
        // Stream starts (e.g. after a seek) at a CRA with leading pictures.
        let pics = [
            slice(NAL_CRA_NUT, 8, SliceType::I, StRefPicSet::default()),
            slice(NAL_RASL_N, 6, SliceType::B, rps(&[-2], &[2])),
            slice(NAL_TRAIL_R, 12, SliceType::P, rps(&[-4], &[])),
        ];
        let mut out = run(&mut dpb, &s, &pics, &mut id);
        out.extend(dpb.flush().iter().map(|p| p.poc));
        assert_eq!(out, [8, 12]);

        // A CRA in the middle of a sequence keeps its RASL pictures.
        let mut dpb = HevcDpb::new();
        let pics = [
            slice(NAL_IDR_W_RADL, 0, SliceType::I, StRefPicSet::default()),
            slice(NAL_TRAIL_R, 4, SliceType::P, rps(&[-4], &[])),
            slice(NAL_CRA_NUT, 8, SliceType::I, StRefPicSet::default()),
            slice(NAL_RASL_N, 6, SliceType::B, rps(&[-2], &[2])),
        ];
        // The CRA's RPS keeps POC 4 for its leading picture.
        let mut pics = pics.to_vec();
        pics[2].st_rps = StRefPicSet {
            delta_poc_s0: vec![-4],
            used_by_curr_pic_s0: vec![false],
            ..Default::default()
        };
        let mut out = run(&mut dpb, &s, &pics, &mut id);
        out.extend(dpb.flush().iter().map(|p| p.poc));
        assert_eq!(out, [0, 4, 6, 8]);
    }

    #[test]
    fn cra_after_end_of_sequence_outputs_the_old_sequence_first() {
        let s = sps(2, 5);
        let mut dpb = HevcDpb::new();
        let mut id = 0;
        let pics = [
            slice(NAL_IDR_W_RADL, 0, SliceType::I, StRefPicSet::default()),
            slice(NAL_TRAIL_R, 8, SliceType::P, rps(&[-8], &[])),
            slice(NAL_TRAIL_R, 4, SliceType::B, rps(&[-4], &[4])),
        ];
        let mut out = run(&mut dpb, &s, &pics, &mut id);
        dpb.end_of_sequence();
        // The new sequence restarts POC numbering below the old pictures.
        let pics = [
            slice(NAL_CRA_NUT, 0, SliceType::I, StRefPicSet::default()),
            slice(NAL_TRAIL_R, 4, SliceType::P, rps(&[-4], &[])),
        ];
        out.extend(run(&mut dpb, &s, &pics, &mut id));
        out.extend(dpb.flush().iter().map(|p| p.poc));
        // Old pictures 0, 4, 8 come out before the new 0, 4.
        assert_eq!(out, [0, 4, 8, 0, 4]);
    }

    #[test]
    fn long_term_reference_by_lsb_and_msb() {
        let mut s = sps(0, 4);
        s.log2_max_pic_order_cnt_lsb_minus4 = 0; // 16
        let mut dpb = HevcDpb::new();
        let mut id = 0;
        let mut pics = vec![slice(
            NAL_IDR_W_RADL,
            0,
            SliceType::I,
            StRefPicSet::default(),
        )];
        // POC 1..=20 refer to the previous picture and keep POC 0 as long-term.
        for poc in 1..=20u32 {
            let mut sh = slice(NAL_TRAIL_R, poc % 16, SliceType::P, rps(&[-1], &[]));
            sh.long_term_refs = vec![LongTermRef {
                poc_lsb_lt: 0,
                used_by_curr_pic_lt: true,
                delta_poc_msb_present_flag: poc >= 16,
                delta_poc_msb_cycle_lt: if poc >= 16 { 1 } else { 0 },
            }];
            if poc == 1 {
                // POC 0 is the short-term picture at delta -1 as well.
                sh.long_term_refs.clear();
            }
            pics.push(sh);
        }
        run(&mut dpb, &s, &pics[..2], &mut id);
        for sh in &pics[2..] {
            let (cur, _) = dpb.begin_picture(&s, sh).unwrap();
            let cur = cur.unwrap();
            assert!(!cur.rps.missing_curr(), "POC {}", cur.poc);
            assert_eq!(cur.rps.lt_curr[0].pic.as_ref().unwrap().poc, 0);
            assert_eq!(
                dpb.pictures()
                    .iter()
                    .find(|p| p.poc == 0)
                    .unwrap()
                    .reference,
                Reference::LongTerm
            );
            id += 1;
            dpb.end_picture(cur, id, 0.0);
        }
    }

    #[test]
    fn dpb_fullness_forces_output() {
        // No reorder limit given, but only 2 buffers: output is forced.
        let s = sps(2, 2);
        let mut dpb = HevcDpb::new();
        let mut id = 0;
        let pics = [
            slice(NAL_IDR_W_RADL, 0, SliceType::I, StRefPicSet::default()),
            slice(NAL_TRAIL_N, 1, SliceType::P, rps(&[-1], &[])),
            slice(NAL_TRAIL_N, 2, SliceType::P, rps(&[-2], &[])),
        ];
        let out = run(&mut dpb, &s, &pics, &mut id);
        assert_eq!(out, [0, 1]);
        assert!(dpb.pictures().len() <= 2);
    }
    /// Random, often nonsensical, picture sequences: every NAL type, huge
    /// POC fields, RPS deltas and long-term entries at the edges.
    #[test]
    fn random_picture_sequences_never_panic_or_grow() {
        use crate::bitstream::hevc::{
            LongTermRef, NAL_BLA_N_LP, NAL_BLA_W_LP, NAL_IDR_N_LP, NAL_RADL_R, NAL_RASL_R,
            NAL_TRAIL_N, NAL_TSA_R,
        };
        use crate::robust::Rng;
        const NALS: [u8; 14] = [
            NAL_TRAIL_N,
            NAL_TRAIL_R,
            NAL_TSA_R,
            NAL_RADL_R,
            NAL_RASL_N,
            NAL_RASL_R,
            NAL_BLA_W_LP,
            NAL_BLA_N_LP,
            NAL_IDR_W_RADL,
            NAL_IDR_N_LP,
            NAL_CRA_NUT,
            NAL_CRA_NUT,
            NAL_TRAIL_R,
            NAL_TRAIL_R,
        ];
        for seed in 1..=60u64 {
            let mut rng = Rng(seed * 0x51ED + 3);
            let s = sps(rng.below(5) as u32, 1 + rng.below(6) as u32);
            let mut dpb = HevcDpb::new();
            let mut id = 0u32;
            for _ in 0..120 {
                let ty = [SliceType::I, SliceType::P, SliceType::B][rng.below(3)];
                let nal = NALS[rng.below(NALS.len())];
                let mut sh = slice(nal, rng.edge(), ty, StRefPicSet::default());
                sh.st_rps = StRefPicSet {
                    delta_poc_s0: (0..rng.below(4))
                        .map(|_| -(rng.edge() as i32 >> 1))
                        .collect(),
                    used_by_curr_pic_s0: (0..4).map(|_| rng.below(2) == 0).collect(),
                    delta_poc_s1: (0..rng.below(4)).map(|_| rng.edge() as i32 >> 1).collect(),
                    used_by_curr_pic_s1: (0..4).map(|_| rng.below(2) == 0).collect(),
                    ..Default::default()
                };
                sh.long_term_refs = (0..rng.below(3))
                    .map(|_| LongTermRef {
                        poc_lsb_lt: rng.edge(),
                        used_by_curr_pic_lt: rng.below(2) == 0,
                        delta_poc_msb_present_flag: rng.below(2) == 0,
                        delta_poc_msb_cycle_lt: rng.edge(),
                    })
                    .collect();
                sh.no_output_of_prior_pics_flag = rng.below(2) == 0;
                sh.pic_output_flag = rng.below(5) != 0;
                sh.num_ref_idx_l0_active_minus1 = rng.below(16) as u32;
                sh.num_ref_idx_l1_active_minus1 = rng.below(16) as u32;
                if rng.below(4) == 0 {
                    sh.ref_pic_list_modification_flag = [true; 2];
                    sh.list_entry = [
                        (0..rng.below(5)).map(|_| rng.edge()).collect(),
                        (0..rng.below(5)).map(|_| rng.edge()).collect(),
                    ];
                }
                if let Ok((Some(cur), _)) = dpb.begin_picture(&s, &sh) {
                    let _ = dpb.ref_pic_lists(&cur, &sh);
                    id += 1;
                    let _ = dpb.end_picture(cur, id, 0.0);
                }
                assert!(
                    dpb.pictures().len() <= 64,
                    "seed {seed}: {} pictures",
                    dpb.pictures().len()
                );
            }
            let _ = dpb.flush();
        }
    }

    /// One picture never came (a damaged packet, a call that failed): what
    /// needs it is made from the nearest one, and the film goes on.
    #[test]
    fn a_lost_picture_is_stood_in_for_by_the_nearest() {
        let s = sps(0, 5);
        let mut dpb = HevcDpb::new();
        let mut id = 0;
        let mut pics = vec![slice(
            NAL_IDR_W_RADL,
            0,
            SliceType::I,
            StRefPicSet::default(),
        )];
        // (POC 5 is left out.)
        for poc in (1..12u32).filter(|&p| p != 5) {
            pics.push(slice(NAL_TRAIL_R, poc, SliceType::P, rps(&[-1], &[])));
        }
        let mut out = run(&mut dpb, &s, &pics, &mut id);
        out.extend(dpb.flush().iter().map(|p| p.poc));
        assert_eq!(out, [0, 1, 2, 3, 4, 6, 7, 8, 9, 10, 11]);

        // Which one: by POC, a picture that is no reference any more too.
        let mut dpb = HevcDpb::new();
        let pics = [
            slice(NAL_IDR_W_RADL, 0, SliceType::I, StRefPicSet::default()),
            slice(NAL_TRAIL_R, 8, SliceType::P, rps(&[-8], &[])),
            slice(NAL_TRAIL_R, 4, SliceType::B, rps(&[-4], &[4])),
        ];
        run(&mut dpb, &sps(4, 6), &pics, &mut 0);
        // POC 7 wants 6 (lost) and 8; 4 and 8 are nearest alike.
        let sh = slice(NAL_TRAIL_N, 7, SliceType::B, rps(&[-1], &[1]));
        let (cur, _) = dpb.begin_picture(&sps(4, 6), &sh).unwrap();
        let cur = cur.unwrap();
        let entry = &cur.rps.st_curr_before[0];
        assert_eq!(entry.poc, 6);
        let id = entry.pic.as_ref().unwrap().id;
        assert!(
            dpb.references().any(|p| p.id == id),
            "it stays while it is needed"
        );
        let [l0, l1] = dpb.ref_pic_lists(&cur, &sh).unwrap();
        assert!(l0.iter().chain(&l1).all(Option::is_some));

        // Nothing is here at all: nothing can be made of it.
        let mut dpb = HevcDpb::new();
        dpb.first_picture = false;
        let sh = slice(NAL_TRAIL_R, 3, SliceType::P, rps(&[-1], &[]));
        let (cur, _) = dpb.begin_picture(&s, &sh).unwrap();
        assert!(cur.unwrap().rps.missing_curr());
    }
}
