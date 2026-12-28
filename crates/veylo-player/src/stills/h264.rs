//! The key pictures of an H.264 stream, in 4:2:0, by the decoder of whole films (`swdec::h264`).

use std::collections::HashMap;
use std::sync::Arc;

use super::{Yuv, MOST, MOST_SIDE};
use crate::bitstream::h264::{
    ParsedNal, Pps, SliceHeader, Sps, NAL_PPS, NAL_SLICE, NAL_SLICE_IDR, NAL_SPS,
};
use crate::swdec::h264::key::{depths, key_picture, possible, KeySlice};
use crate::{PlayerError, Result};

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
    /// `units`: the ones the container says, if any.
    pub fn new(units: &[&[u8]]) -> Self {
        let mut it = Self::default();
        for nal in units {
            it.note(nal);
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
        let mut sps: Option<Arc<Sps>> = None;
        // Slices of one picture may follow different picture parameter sets.
        let mut sets: HashMap<u32, Arc<Pps>> = HashMap::new();
        let mut slices: Vec<KeySlice> = Vec::new();
        for nal in nals {
            if !matches!(kind(nal), NAL_SLICE | NAL_SLICE_IDR) {
                continue;
            }
            let unit = ParsedNal::new(nal)?;
            let (_, id) = SliceHeader::peek_pps_id(&unit.rbsp)?;
            let raw = self.pps.get(&id).ok_or_else(|| refused("no PPS"))?;
            let sps = match &sps {
                Some(sps) => sps,
                None => {
                    let own = self.sps.get(&Pps::peek_ids(raw)?.1);
                    let own = own.ok_or_else(|| refused("no SPS"))?;
                    makes_sense(own)?;
                    sps.insert(Arc::clone(own))
                }
            };
            let pps = match sets.get(&id) {
                Some(pps) => Arc::clone(pps),
                None => {
                    let pps = Arc::new(Pps::parse(raw, sps)?);
                    sets.insert(id, Arc::clone(&pps));
                    pps
                }
            };
            let kind = (unit.header.nal_unit_type, unit.header.nal_ref_idc);
            let header = SliceHeader::parse(&unit.rbsp, kind.0, kind.1, sps, &pps)?;
            slices.push((header, pps, unit.rbsp));
        }
        let sps = sps.ok_or_else(|| refused("no picture"))?;
        let planes = key_picture(&sps, slices)?;
        let (width, height) = (sps.coded_width() as usize, sps.coded_height() as usize);
        let [depth, chroma_depth] = depths(&sps);
        Ok(Yuv {
            width,
            height,
            crop: [
                sps.crop_left(),
                sps.crop_top(),
                sps.cropped_width(),
                sps.cropped_height(),
            ]
            .map(|v| v as usize),
            depth,
            chroma_depth,
            stride: [width, width / 2, width / 2],
            planes,
            color: sps.color_signal(),
        })
    }
}

/// Whether the pictures are ones this decoder makes, and not too large to be made beside the film.
fn makes_sense(sps: &Sps) -> Result<()> {
    let (w, h) = (sps.coded_width(), sps.coded_height());
    if w > MOST_SIDE || h > MOST_SIDE || w * h > MOST {
        return Err(refused("too large"));
    }
    possible(sps)
}
