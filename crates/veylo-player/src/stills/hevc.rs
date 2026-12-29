//! The key pictures of an HEVC stream, by the decoder of whole films (`swdec::hevc`).

use std::collections::HashMap;
use std::sync::Arc;

use super::{Yuv, MOST, MOST_SIDE};
use crate::bitstream::hevc::{
    is_slice, sei_hdr_metadata, ParsedNal, Pps, SliceSegmentHeader, Sps, NAL_PPS, NAL_SPS,
};
use crate::swdec::hevc::key::{depths, key_picture, possible};
use crate::{PlayerError, Result};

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
        self.sps.values().all(|sps| makes_sense(sps).is_ok())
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
        makes_sense(&sps)?;
        let planes = key_picture(&sps, raw, units)?;
        let mut color = sps.color_signal();
        if let Some(hdr) = nals.iter().find_map(|n| sei_hdr_metadata(n)) {
            color.hdr_metadata = hdr;
        }
        let (width, height) = (
            sps.pic_width_in_luma_samples as usize,
            sps.pic_height_in_luma_samples as usize,
        );
        let [depth, chroma_depth] = depths(&sps);
        let half = width.div_ceil(2);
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
            stride: [width, half, half],
            planes,
            color,
        })
    }
}

/// Whether the pictures are ones this decoder makes, and not too large to be made beside the film.
fn makes_sense(sps: &Sps) -> Result<()> {
    let (w, h) = (
        sps.pic_width_in_luma_samples,
        sps.pic_height_in_luma_samples,
    );
    if w > MOST_SIDE || h > MOST_SIDE || u64::from(w) * u64::from(h) > u64::from(MOST) {
        return Err(refused("too large"));
    }
    possible(sps)
}
