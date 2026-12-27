//! How the NAL units of an H.264 or HEVC track are put together, in what the container says of it
//! and in its packets: one rule for every decoder.
//!
//! Units come behind their length (MP4, Matroska) or behind a start code (MPEG-TS, Annex B). A
//! 4-byte length of 256 to 511 reads `00 00 01 xx`, like a start code: where a track has lengths they
//! are asked first, and start codes only when the lengths do not add up.

use std::borrow::Cow;

use super::{
    avcc4_to_annexb_in_place, avcc_to_annexb_from, for_each_annexb_nal, hevc, looks_like_annexb,
    split_annexb_nals, split_avcc_nals, walk_avcc4, AvccConfig,
};
use crate::{Result, VideoCodec, VideoTrackInfo};

/// The bytes of a length, 1, 2 or 4; 0 (start codes) for anything else.
fn length_size(n: u8) -> u8 {
    if matches!(n, 1 | 2 | 4) {
        n
    } else {
        0
    }
}

/// What the container says of an H.264 or HEVC track before its first packet.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TrackUnits {
    /// Its parameter sets and SEI units, each with its header (EBSP).
    pub nals: Vec<Vec<u8>>,
    /// The bytes of a unit's length in the packets; 0 where they have start codes.
    pub nal_length_size: u8,
    /// Its record says that the pictures have more than 8 bits.
    pub ten_bit: bool,
}

impl TrackUnits {
    /// Of `track`: its `avcC` or `hvcC` record, or the Annex B parameter sets some Matroska files
    /// have in its place.
    pub fn of(track: &VideoTrackInfo) -> Result<Self> {
        if track.extra_data.is_empty() {
            return Ok(Self {
                nal_length_size: length_size(track.nal_length_size),
                ..Self::default()
            });
        }
        Self::parse(&track.codec, &track.extra_data)
    }

    /// Of a track's `extra_data`, which is not empty.
    pub fn parse(codec: &VideoCodec, extra_data: &[u8]) -> Result<Self> {
        if looks_like_annexb(extra_data) {
            let nals = split_annexb_nals(extra_data);
            return Ok(Self {
                nals: nals.into_iter().map(<[u8]>::to_vec).collect(),
                ..Self::default()
            });
        }
        if *codec == VideoCodec::Hevc {
            let record = hevc::HvccConfig::parse(extra_data)?;
            let mut nals = record.parameter_sets();
            let sei = |kind: u8| matches!(kind, hevc::NAL_PREFIX_SEI | hevc::NAL_SUFFIX_SEI);
            let arrays = record.arrays.iter().filter(|a| sei(a.nal_unit_type));
            nals.extend(arrays.flat_map(|a| a.nalus.iter().cloned()));
            return Ok(Self {
                nals,
                nal_length_size: record.nal_length_size,
                ten_bit: record.bit_depth_luma_minus8 > 0 || record.general_profile_idc == 2,
            });
        }
        let record = AvccConfig::parse(extra_data)?;
        Ok(Self {
            nal_length_size: record.nal_length_size,
            // High 10, High 4:2:2 and High 4:4:4 Predictive.
            ten_bit: matches!(record.profile_indication, 110 | 122 | 244),
            nals: record.sps.into_iter().chain(record.pps).collect(),
        })
    }

    /// The units, borrowed.
    pub fn units(&self) -> Vec<&[u8]> {
        self.nals.iter().map(Vec::as_slice).collect()
    }

    /// Those of `kinds` (`nal_unit_type`), behind start codes.
    pub fn annexb(&self, kind: impl Fn(&[u8]) -> bool) -> Vec<u8> {
        let nals: Vec<&[u8]> = self
            .nals
            .iter()
            .map(Vec::as_slice)
            .filter(|n| kind(n))
            .collect();
        avcc_to_annexb_from(&nals)
    }
}

/// The NAL units of one packet of a track whose lengths have `nal_length_size` bytes
/// ([`TrackUnits::nal_length_size`]).
pub fn packet_nals(packet: &[u8], nal_length_size: u8) -> Result<Vec<&[u8]>> {
    match length_size(nal_length_size) {
        // Nothing said that there are lengths: they are of 4 bytes then.
        0 if !looks_like_annexb(packet) && walk_avcc4(packet, |_| {}) => split_avcc_nals(packet, 4),
        0 => Ok(split_annexb_nals(packet)),
        size => match split_avcc_nals(packet, size) {
            Err(_) if looks_like_annexb(packet) => Ok(split_annexb_nals(packet)),
            nals => nals,
        },
    }
}

/// One packet for a decoder that wants a start code before every unit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AnnexB<'a> {
    /// These bytes: the packet itself, or its units put together anew.
    Bytes(Cow<'a, [u8]>),
    /// Units behind 4-byte lengths that add up ([`walk_avcc4`]): the packet is copied once, and
    /// start codes take the place of the lengths where it goes.
    Len4(&'a [u8]),
}

impl<'a> AnnexB<'a> {
    pub fn of(packet: &'a [u8], nal_length_size: u8) -> Result<Self> {
        let size = length_size(nal_length_size);
        let lengths = size == 4 || size == 0 && !looks_like_annexb(packet);
        if lengths && walk_avcc4(packet, |_| {}) {
            return Ok(Self::Len4(packet));
        }
        if size == 0 {
            return Ok(Self::Bytes(Cow::Borrowed(packet)));
        }
        match split_avcc_nals(packet, size) {
            Ok(nals) => Ok(Self::Bytes(Cow::Owned(avcc_to_annexb_from(&nals)))),
            Err(_) if looks_like_annexb(packet) => Ok(Self::Bytes(Cow::Borrowed(packet))),
            Err(e) => Err(e),
        }
    }

    /// The bytes [`Self::write`] fills.
    pub fn len(&self) -> usize {
        match self {
            Self::Bytes(b) => b.len(),
            Self::Len4(b) => b.len(),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Calls `f` with every unit, in order.
    pub fn for_each(&self, f: impl FnMut(&[u8])) {
        match self {
            Self::Bytes(b) => for_each_annexb_nal(b, f),
            Self::Len4(b) => {
                walk_avcc4(b, f);
            }
        }
    }

    /// Writes it to `out`, which has [`Self::len`] bytes.
    pub fn write(&self, out: &mut [u8]) {
        match self {
            Self::Bytes(b) => out.copy_from_slice(b),
            Self::Len4(b) => {
                out.copy_from_slice(b);
                let rewritten = avcc4_to_annexb_in_place(out);
                debug_assert!(rewritten, "walk_avcc4 took the packet");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SPS: [u8; 5] = [0x67, 0x64, 0, 0x1f, 0xac];
    const PPS: [u8; 4] = [0x68, 0xee, 0x3c, 0x80];

    fn written(packet: &AnnexB<'_>) -> Vec<u8> {
        let mut out = vec![0xaa; packet.len()];
        packet.write(&mut out);
        out
    }

    /// A unit of 256 to 511 bytes: its length reads like a start code.
    fn like_a_start_code() -> Vec<u8> {
        let mut packet = vec![0, 0, 1, 0x2f, 0x01];
        packet.extend((1..0x12f).map(|i| (i * 7 % 251) as u8 | 4));
        assert_eq!(packet.len(), 4 + 0x12f);
        packet
    }

    #[test]
    fn a_length_that_reads_like_a_start_code_is_a_length() {
        let packet = like_a_start_code();
        assert!(looks_like_annexb(&packet));
        let annexb = AnnexB::of(&packet, 4).unwrap();
        assert_eq!(annexb, AnnexB::Len4(&packet));
        let out = written(&annexb);
        assert_eq!((&out[..5], &out[5..]), (&[0, 0, 0, 1, 1][..], &packet[5..]));
        let mut seen = Vec::new();
        annexb.for_each(|nal| seen.push(nal.to_vec()));
        assert_eq!(seen, [&packet[4..]]);
        assert_eq!(packet_nals(&packet, 4).unwrap(), [&packet[4..]]);
        // Two of them, one behind the other.
        let twice = [&packet[..], &packet[..]].concat();
        assert_eq!(packet_nals(&twice, 4).unwrap().len(), 2);
        assert!(matches!(AnnexB::of(&twice, 4), Ok(AnnexB::Len4(_))));
    }

    #[test]
    fn start_codes_where_there_are_any() {
        let annexb = [&[0, 0, 0, 1][..], &SPS, &[0, 0, 1], &PPS].concat();
        for size in [0, 3, 4] {
            // (Whatever the track says: lengths that do not add up are none.)
            assert_eq!(packet_nals(&annexb, size).unwrap(), [&SPS[..], &PPS]);
            let packet = AnnexB::of(&annexb, size).unwrap();
            assert_eq!(packet, AnnexB::Bytes(Cow::Borrowed(&annexb)));
            assert_eq!(written(&packet), annexb);
        }
        // Lengths in a track that says nothing of them.
        let lengths = [&[0, 0, 0, 5][..], &SPS, &[0, 0, 0, 4], &PPS].concat();
        assert_eq!(packet_nals(&lengths, 0).unwrap(), [&SPS[..], &PPS]);
        assert_eq!(AnnexB::of(&lengths, 0).unwrap(), AnnexB::Len4(&lengths));
        assert!(AnnexB::of(&[], 0).unwrap().is_empty());
        assert!(AnnexB::of(&[], 4).unwrap().is_empty());
    }

    #[test]
    fn lengths_of_other_sizes_and_damaged_ones() {
        let two = [&[0, 5][..], &SPS, &[0, 4], &PPS].concat();
        assert_eq!(packet_nals(&two, 2).unwrap(), [&SPS[..], &PPS]);
        let packet = AnnexB::of(&two, 2).unwrap();
        let want = [&[0, 0, 0, 1][..], &SPS, &[0, 0, 0, 1], &PPS].concat();
        assert_eq!(written(&packet), want);
        // An empty unit: the lengths add up, but cannot be overwritten in place.
        let empty = [&[0, 0, 0, 0][..], &[0, 0, 0, 5], &SPS].concat();
        assert_eq!(packet_nals(&empty, 4).unwrap(), [&SPS[..]]);
        assert_eq!(
            written(&AnnexB::of(&empty, 4).unwrap()),
            [&[0, 0, 0, 1][..], &SPS].concat()
        );
        for size in [1, 2, 4] {
            assert!(packet_nals(&[9, 9, 9, 9, 9], size).is_err());
            assert!(AnnexB::of(&[9, 9, 9, 9, 9], size).is_err());
        }
    }

    #[test]
    fn a_record_and_annex_b_parameter_sets_say_the_same() {
        let record = AvccConfig {
            profile_indication: 110,
            nal_length_size: 2,
            sps: vec![SPS.to_vec()],
            pps: vec![PPS.to_vec()],
            ..AvccConfig::default()
        };
        let units = TrackUnits::parse(&VideoCodec::H264, &record.to_bytes()).unwrap();
        assert_eq!((units.nal_length_size, units.ten_bit), (2, true));
        assert_eq!(units.units(), [&SPS[..], &PPS]);
        let annexb = [&[0, 0, 0, 1][..], &SPS, &[0, 0, 0, 1], &PPS].concat();
        assert_eq!(units.annexb(|_| true), annexb);
        let same = TrackUnits::parse(&VideoCodec::H264, &annexb).unwrap();
        assert_eq!((same.nals, same.nal_length_size), (units.nals, 0));

        let (vps, sps, pps) = ([0x40, 1, 9], [0x42, 1, 8], [0x44, 1, 7]);
        let mut record = hevc::HvccConfig::from_parameter_sets(4, &[&vps, &sps, &pps]);
        record.arrays.push(hevc::HvccArray {
            array_completeness: false,
            nal_unit_type: hevc::NAL_PREFIX_SEI,
            nalus: vec![vec![0x4e, 1, 5]],
        });
        let units = TrackUnits::parse(&VideoCodec::Hevc, &record.to_bytes()).unwrap();
        assert_eq!(units.units(), [&vps[..], &sps, &pps, &[0x4e, 1, 5]]);
        assert_eq!(units.nal_length_size, 4);
        assert!(TrackUnits::parse(&VideoCodec::Hevc, &[9; 40]).is_err());
        assert!(TrackUnits::parse(&VideoCodec::H264, &[9; 40]).is_err());
    }
}
