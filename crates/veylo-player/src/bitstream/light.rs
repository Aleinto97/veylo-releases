//! What a stream tells of its light and colours as it goes on, in messages between its pictures.

use super::{
    av1, sei_dynamic_hdr_metadata_from_ebsp, sei_hdr_metadata_from_ebsp, DynamicHdrMetadata,
};
use crate::{HdrMetadata, Result};

/// The metadata in force: every message replaces what it says anew. The brightest point of an
/// HDR10+ scene stands in for a MaxCLL the stream never gave.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct StreamLight {
    pub metadata: HdrMetadata,
    /// `metadata.max_cll` is the film's, not a scene's.
    has_max_cll: bool,
}

impl StreamLight {
    /// Of an H.264 or HEVC SEI unit, without its header (EBSP).
    pub fn take_sei(&mut self, ebsp: &[u8]) {
        self.note(&sei_hdr_metadata_from_ebsp(ebsp));
        if !self.has_max_cll {
            self.note_scene(sei_dynamic_hdr_metadata_from_ebsp(ebsp));
        }
    }

    /// Of an AV1 metadata OBU.
    pub fn take_av1(&mut self, payload: &[u8]) -> Result<()> {
        if let Some(hdr) = av1::parse_metadata_hdr(payload)? {
            self.note(&hdr);
        }
        self.note_scene(av1::parse_metadata_dynamic_hdr(payload));
        Ok(())
    }

    /// Metadata that holds from here on.
    pub fn note(&mut self, hdr: &HdrMetadata) {
        self.has_max_cll |= hdr.max_cll.is_some();
        self.metadata = hdr.merge_fallback(&self.metadata);
    }

    /// What one scene says of itself.
    pub fn note_scene(&mut self, scene: Option<DynamicHdrMetadata>) {
        if self.has_max_cll {
            return;
        }
        if let Some(DynamicHdrMetadata::Hdr10Plus(scene)) = scene {
            if let Some(peak) = scene.peak_nits() {
                self.metadata.max_cll = Some(peak.round().clamp(1.0, 10_000.0) as u32);
            }
        }
    }

    /// A sequence parameter set came by: the message that puts another transfer in the place of its
    /// own ([`HdrMetadata::preferred_transfer`]) is said again behind it, or no longer holds.
    pub fn new_sequence(&mut self) {
        self.metadata.preferred_transfer = None;
    }
}

#[cfg(test)]
mod tests {
    use super::super::{ebsp_from_rbsp, tests::sei_message, ColorSignal};
    use super::*;
    use crate::{ColorSpace, TransferFunction};

    fn sei(messages: &[(u32, &[u8])]) -> Vec<u8> {
        let mut rbsp: Vec<u8> = messages
            .iter()
            .flat_map(|(t, p)| sei_message(*t, p))
            .collect();
        rbsp.push(0x80);
        let mut ebsp = Vec::new();
        ebsp_from_rbsp(&rbsp, &mut ebsp);
        ebsp
    }

    /// HDR10+ of one window whose brightest colour has `peak` tenths of a nit.
    fn scene(peak: u32) -> Vec<u8> {
        let mut bits = String::from("0000010000000000"); // identifier 4, version 0
        bits += "01"; // one window
        bits += &format!("{:027b}0", 400);
        bits += &format!("{peak:017b}{:017b}{:017b}{:017b}", 1, 2, 3);
        bits += "00000000000000"; // no distribution, no bright pixels
        bits += "000";
        while !bits.len().is_multiple_of(8) {
            bits.push('0');
        }
        let mut out = vec![0xb5, 0, 0x3c, 0, 1];
        out.extend(
            (0..bits.len() / 8).map(|i| u8::from_str_radix(&bits[i * 8..][..8], 2).unwrap()),
        );
        out
    }

    #[test]
    fn a_scene_stands_in_for_an_unknown_max_cll() {
        let mut light = StreamLight::default();
        // x265 writes the message with zeros when it was given none: "unknown".
        light.take_sei(&sei(&[(144, &[0; 4])]));
        assert_eq!(light.metadata.max_cll, None);
        light.take_sei(&sei(&[(4, &scene(5000)), (144, &[0; 4])]));
        assert_eq!(light.metadata.max_cll, Some(500));
        light.take_sei(&sei(&[(144, &[0; 4]), (4, &scene(12_000))]));
        assert_eq!(light.metadata.max_cll, Some(1200));
        // The film's own MaxCLL wins, for good.
        light.take_sei(&sei(&[(144, &[3, 0x20, 0, 100])]));
        light.take_sei(&sei(&[(4, &scene(5000))]));
        assert_eq!(light.metadata.max_cll, Some(800));
        assert_eq!(light.metadata.max_fall, Some(100));

        // The same in AV1, whose metadata has a type before it.
        let mut light = StreamLight::default();
        light.take_av1(&[1, 0, 0, 0, 0]).unwrap();
        light
            .take_av1(&[&[4][..], &scene(11_000)].concat())
            .unwrap();
        assert_eq!(light.metadata.max_cll, Some(1100));
        light.take_av1(&[1, 3, 0x20, 0, 100]).unwrap();
        light
            .take_av1(&[&[4][..], &scene(11_000)].concat())
            .unwrap();
        assert_eq!(light.metadata.max_cll, Some(800));
        assert!(light.take_av1(&[1, 3]).is_err());
    }

    /// A DVB broadcast in HLG: its parameter sets name a transfer that old sets know.
    #[test]
    fn the_preferred_transfer_of_a_broadcast_wins_over_its_parameter_sets() {
        let signal = |light: &StreamLight| ColorSignal {
            transfer: Some(TransferFunction::Sdr),
            hdr_metadata: light.metadata,
            ..ColorSignal::default()
        };
        let shown = |light: &StreamLight| signal(light).resolve(ColorSpace::Bt2020).transfer;
        let mut light = StreamLight::default();
        assert_eq!(shown(&light), TransferFunction::Sdr);
        light.take_sei(&sei(&[(147, &[18])]));
        assert_eq!(shown(&light), TransferFunction::Hlg);
        // Other messages leave it alone, and the container's word does not count against it.
        light.take_sei(&sei(&[(144, &[3, 0x20, 0, 100])]));
        let container = ColorSignal {
            transfer: Some(TransferFunction::Sdr),
            ..ColorSignal::default()
        };
        let merged = signal(&light).or(&container).resolve(ColorSpace::Bt2020);
        assert_eq!(merged.transfer, TransferFunction::Hlg);
        light.new_sequence();
        assert_eq!(shown(&light), TransferFunction::Sdr);
        light.take_sei(&sei(&[(147, &[16])]));
        assert_eq!(shown(&light), TransferFunction::Pq);
        // "Unspecified" and a message without its byte say nothing.
        light.new_sequence();
        light.take_sei(&sei(&[(147, &[2]), (147, &[])]));
        assert_eq!(shown(&light), TransferFunction::Sdr);
    }
}
