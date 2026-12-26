//! The key pictures of an HEVC stream, in 4:2:0: each is made of itself alone, so the parts of a
//! decoder that look at other pictures are not here, nor the filters that smooth block edges
//! (nobody sees them in a picture shown this small).

mod contexts;
mod tables;
mod transform;
mod tree;

use std::collections::HashMap;
use std::sync::Arc;

use super::{Yuv, MOST, MOST_SIDE};
use crate::bitstream::hevc::{
    is_slice, sei_hdr_metadata, HvccConfig, ParsedNal, Pps, SliceSegmentHeader, SliceType, Sps,
    NAL_PPS, NAL_SPS,
};
use crate::{PlayerError, Result};
use tree::{Factors, Layout, Picture, Tree};

fn refused(what: &str) -> PlayerError {
    PlayerError::UnsupportedCodec(format!("HEVC still: {what}"))
}

#[derive(Default)]
pub(super) struct Hevc {
    sps: HashMap<u32, Arc<Sps>>,
    /// As they came: how one is read depends on its sequence.
    pps: HashMap<u32, Vec<u8>>,
}

impl Hevc {
    /// `config`: the container's record (hvcC), if there is one.
    pub fn new(config: &[u8]) -> Self {
        let mut it = Self::default();
        if let Ok(config) = HvccConfig::parse(config) {
            for nal in config.parameter_sets() {
                it.note(&nal);
            }
        }
        it
    }

    /// Notes a parameter set.
    fn note(&mut self, nal: &[u8]) {
        let Ok(nal) = ParsedNal::new(nal) else { return };
        if nal.header.nuh_layer_id != 0 {
            return;
        }
        match nal.header.nal_unit_type {
            NAL_SPS => {
                if let Ok(sps) = Sps::parse(&nal.rbsp) {
                    self.sps.insert(sps.sps_seq_parameter_set_id, Arc::new(sps));
                }
            }
            NAL_PPS => {
                if let Ok((id, _)) = Pps::peek_ids(&nal.rbsp) {
                    self.pps.insert(id, nal.rbsp);
                }
            }
            _ => {}
        }
    }

    /// Whether the sequences known so far are ones this decoder makes.
    pub fn possible(&self) -> bool {
        self.sps.values().all(|sps| sizes_fit(sps).is_ok())
    }

    /// The picture in these units, which must need no other.
    pub fn decode(&mut self, nals: &[&[u8]]) -> Result<Yuv> {
        let kind = |nal: &&[u8]| (nal.first().copied().unwrap_or(0) >> 1) & 0x3f;
        for nal in nals.iter().filter(|n| matches!(kind(n), NAL_SPS | NAL_PPS)) {
            self.note(nal);
        }
        let slices = nals.iter().filter(|n| is_slice(kind(n)));
        let units: Vec<ParsedNal> = slices
            .map(|n| ParsedNal::new(n))
            .filter(|n| !n.as_ref().is_ok_and(|n| n.header.nuh_layer_id != 0))
            .collect::<Result<_>>()?;
        let first = units.first().ok_or_else(|| refused("no picture"))?;
        let (_, id) = SliceSegmentHeader::peek_pps_id(&first.rbsp, first.header.nal_unit_type)?;
        let raw = self.pps.get(&id).ok_or_else(|| refused("no PPS"))?;
        let sps = self.sps.get(&Pps::peek_ids(raw)?.1);
        let sps = sps.cloned().ok_or_else(|| refused("no SPS"))?;
        let pps = Pps::parse(raw, &sps)?;
        makes_sense(&sps, &pps)?;
        let lay = Layout::new(&sps, &pps).ok_or_else(|| refused("tiles"))?;
        let factors = sps
            .scaling_list_enabled_flag
            .then(|| Factors::new(&pps.scaling_list));
        let blocks = lay.blocks();
        let mut pic = Picture::new(&sps, blocks);
        let mut before: Option<SliceSegmentHeader> = None;
        let mut carried = None;
        for unit in &units {
            let header =
                SliceSegmentHeader::parse(&unit.rbsp, &unit.header, &sps, &pps, before.as_ref())?;
            if header.first_slice_segment_in_pic_flag && pic.made > 0 {
                break;
            }
            if header.slice_type != SliceType::I {
                return Err(refused("it needs other pictures"));
            }
            let start = header.header_bit_size / 8;
            let mut tree = Tree::new(&sps, &pps, &lay, factors.as_ref(), &mut pic, &header);
            carried = Some(
                tree.run(&unit.rbsp, start, carried.take())
                    .map_err(|_| PlayerError::Bitstream("HEVC still: damaged".into()))?,
            );
            before = Some(header);
        }
        if pic.made < blocks {
            return Err(PlayerError::Bitstream("HEVC still: not whole".into()));
        }
        let mut color = sps.color_signal();
        if let Some(hdr) = nals.iter().find_map(|n| sei_hdr_metadata(n)) {
            color.hdr_metadata = hdr;
        }
        Ok(Yuv {
            width: pic.width,
            height: pic.height,
            crop: crop(&sps),
            depth: pic.depth[0],
            chroma_depth: pic.depth[1],
            stride: pic.stride,
            planes: pic.planes,
            color,
        })
    }
}

/// Whether the pictures of a sequence are ones this decoder makes, and its numbers fit each other.
fn sizes_fit(sps: &Sps) -> Result<()> {
    let (w, h) = (
        sps.pic_width_in_luma_samples,
        sps.pic_height_in_luma_samples,
    );
    let min_cb = sps.log2_min_luma_coding_block_size_minus3 + 3;
    let ctb = min_cb + sps.log2_diff_max_min_luma_coding_block_size;
    let min_tb = sps.log2_min_luma_transform_block_size_minus2 + 2;
    let max_tb = min_tb + sps.log2_diff_max_min_luma_transform_block_size;
    let whole = |v: u32| v.is_multiple_of(1 << min_cb);
    if sps.chroma_format_idc != 1 {
        return Err(refused("not 4:2:0"));
    }
    if w > MOST_SIDE
        || h > MOST_SIDE
        || w * h > MOST
        || !(4..=6).contains(&ctb)
        || min_tb >= min_cb
        || max_tb > ctb.min(5)
        || !whole(w)
        || !whole(h)
        || sps.bit_depth_luma_minus8 > 4
        || sps.bit_depth_chroma_minus8 > 4
    {
        return Err(refused("its sizes do not fit"));
    }
    // What only the professional profiles have.
    if sps.transform_skip_rotation_enabled_flag
        || sps.transform_skip_context_enabled_flag
        || sps.implicit_rdpcm_enabled_flag
        || sps.explicit_rdpcm_enabled_flag
        || sps.extended_precision_processing_flag
        || sps.intra_smoothing_disabled_flag
        || sps.persistent_rice_adaptation_enabled_flag
        || sps.cabac_bypass_alignment_enabled_flag
    {
        return Err(refused("a profile of its own"));
    }
    Ok(())
}

/// The same with the picture's own parameters.
fn makes_sense(sps: &Sps, pps: &Pps) -> Result<()> {
    sizes_fit(sps)?;
    if pps.diff_cu_qp_delta_depth > sps.log2_diff_max_min_luma_coding_block_size {
        return Err(refused("its sizes do not fit"));
    }
    if pps.cross_component_prediction_enabled_flag || pps.chroma_qp_offset_list_enabled_flag {
        return Err(refused("a profile of its own"));
    }
    Ok(())
}

/// The part of the picture that is shown: left, top, width, height.
fn crop(sps: &Sps) -> [usize; 4] {
    let (w, h) = (
        sps.pic_width_in_luma_samples as usize,
        sps.pic_height_in_luma_samples as usize,
    );
    let window = [
        sps.conf_win_left_offset,
        sps.conf_win_right_offset,
        sps.conf_win_top_offset,
        sps.conf_win_bottom_offset,
    ];
    let [left, right, top, bottom] = window.map(|v| v as usize * 2);
    if left + right >= w || top + bottom >= h {
        return [0, 0, w, h];
    }
    [left, top, w - left - right, h - top - bottom]
}
