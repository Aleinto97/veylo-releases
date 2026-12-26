//! The key pictures of an H.264 stream, in 4:2:0: whole frames of I slices, before the filter that
//! smooths block edges.

mod bits;
mod macroblock;
mod tables;

use std::collections::HashMap;
use std::sync::Arc;

use super::{Yuv, MOST, MOST_SIDE};
use crate::bitstream::h264::{
    ParsedNal, Pps, SliceHeader, SliceType, Sps, NAL_PPS, NAL_SLICE, NAL_SLICE_IDR, NAL_SPS,
};
use crate::bitstream::AvccConfig;
use crate::{PlayerError, Result};
use macroblock::{Factors, Picture, Slice};

fn refused(what: &str) -> PlayerError {
    PlayerError::UnsupportedCodec(format!("H.264 still: {what}"))
}

#[derive(Default)]
pub(super) struct H264 {
    sps: HashMap<u32, Arc<Sps>>,
    /// As they came: how one is read depends on its sequence.
    pps: HashMap<u32, Vec<u8>>,
}

impl H264 {
    /// `config`: the container's record (avcC), if there is one.
    pub fn new(config: &[u8]) -> Self {
        let mut it = Self::default();
        if let Ok(config) = AvccConfig::parse(config) {
            for nal in config.sps.iter().chain(&config.pps) {
                it.note(nal);
            }
        }
        it
    }

    /// Notes a parameter set.
    fn note(&mut self, nal: &[u8]) {
        let Ok(nal) = ParsedNal::new(nal) else { return };
        match nal.header.nal_unit_type {
            NAL_SPS => {
                if let Ok(sps) = Sps::parse(&nal.rbsp) {
                    self.sps.insert(sps.seq_parameter_set_id, Arc::new(sps));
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
        self.sps.values().all(|sps| makes_sense(sps).is_ok())
    }

    /// The picture in these units, which must need no other.
    pub fn decode(&mut self, nals: &[&[u8]]) -> Result<Yuv> {
        let kind = |nal: &&[u8]| nal.first().copied().unwrap_or(0) & 0x1f;
        for nal in nals.iter().filter(|n| matches!(kind(n), NAL_SPS | NAL_PPS)) {
            self.note(nal);
        }
        let slices = nals
            .iter()
            .filter(|n| matches!(kind(n), NAL_SLICE | NAL_SLICE_IDR));
        let units: Vec<ParsedNal> = slices.map(|n| ParsedNal::new(n)).collect::<Result<_>>()?;
        let first = units.first().ok_or_else(|| refused("no picture"))?;
        let (_, id) = SliceHeader::peek_pps_id(&first.rbsp)?;
        let raw = self.pps.get(&id).ok_or_else(|| refused("no PPS"))?;
        let sps = self.sps.get(&Pps::peek_ids(raw)?.1);
        let sps = sps.cloned().ok_or_else(|| refused("no SPS"))?;
        makes_sense(&sps)?;
        let mut pic = Picture::new(&sps);
        // Slices of one picture may follow different picture parameter sets.
        let mut sets: HashMap<u32, (Pps, Factors)> = HashMap::new();
        for unit in &units {
            let (_, id) = SliceHeader::peek_pps_id(&unit.rbsp)?;
            if let std::collections::hash_map::Entry::Vacant(free) = sets.entry(id) {
                let raw = self.pps.get(&id).ok_or_else(|| refused("no PPS"))?;
                let pps = Pps::parse(raw, &sps)?;
                if pps.num_slice_groups_minus1 > 0 {
                    return Err(refused("slice groups"));
                }
                let factors = Factors::new(&pps);
                free.insert((pps, factors));
            }
            let (pps, factors) = &sets[&id];
            let kind = (unit.header.nal_unit_type, unit.header.nal_ref_idc);
            let header = SliceHeader::parse(&unit.rbsp, kind.0, kind.1, &sps, pps)?;
            if header.redundant_pic_cnt > 0 {
                continue;
            }
            if header.slice_type != SliceType::I {
                return Err(refused("it needs other pictures"));
            }
            if header.field_pic_flag {
                return Err(refused("fields"));
            }
            let slice = Slice::new(pps, factors, &mut pic, &header, &unit.rbsp);
            slice
                .and_then(|mut s| s.run())
                .map_err(|_| PlayerError::Bitstream("H.264 still: damaged".into()))?;
        }
        if pic.made < pic.columns * pic.rows {
            return Err(PlayerError::Bitstream("H.264 still: not whole".into()));
        }
        Ok(Yuv {
            width: pic.columns * 16,
            height: pic.rows * 16,
            crop: [
                sps.crop_left(),
                sps.crop_top(),
                sps.cropped_width(),
                sps.cropped_height(),
            ]
            .map(|v| v as usize),
            depth: pic.depth[0],
            chroma_depth: pic.depth[1],
            stride: pic.stride,
            planes: pic.planes,
            color: sps.color_signal(),
        })
    }
}

/// Whether the pictures are ones this decoder makes.
fn makes_sense(sps: &Sps) -> Result<()> {
    let (w, h) = (sps.coded_width(), sps.coded_height());
    if sps.chroma_format_idc != 1 {
        return Err(refused("not 4:2:0"));
    }
    if w > MOST_SIDE || h > MOST_SIDE || w * h > MOST {
        return Err(refused("too large"));
    }
    if sps.bit_depth_luma_minus8 > 6 || sps.bit_depth_chroma_minus8 > 6 {
        return Err(refused("its depth"));
    }
    if sps.mb_adaptive_frame_field_flag {
        return Err(refused("fields among frames"));
    }
    if sps.qpprime_y_zero_transform_bypass_flag {
        return Err(refused("samples without a transform"));
    }
    Ok(())
}
