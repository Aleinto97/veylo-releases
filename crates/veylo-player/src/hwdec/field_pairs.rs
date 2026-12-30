//! The two fields of a frame in one packet. Some files have each in a packet of its own, as the standard counts
//! pictures (ffmpeg writes them so from a transport stream); Apple's decoder then makes two pictures of every
//! frame, each with half of its lines made up.

#![cfg_attr(not(target_os = "macos"), allow(dead_code))]

use std::borrow::Cow;
use std::collections::HashMap;

use crate::bitstream::h264::{
    ParsedNal, Pps, SliceHeader, Sps, NAL_PPS, NAL_SLICE, NAL_SLICE_IDR, NAL_SPS,
};
use crate::bitstream::h264_dpb::Part;
use crate::bitstream::packet_nals;
use crate::Packet;

/// Of a packet that holds one field and no more: which one, and of which frame.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Field {
    part: Part,
    frame_num: u32,
    reference: bool,
    idr: bool,
}
impl Field {
    /// Whether the two are a frame, this one its first (3.36 and 3.37 of the standard).
    fn and(&self, second: &Self) -> bool {
        second.part == self.part.other()
            && second.frame_num == self.frame_num
            && second.reference == self.reference
            && (self.idr || !second.idr)
    }
}

/// Puts the fields of an H.264 stream together.
#[derive(Default)]
pub(super) struct FieldPairs {
    sps: HashMap<u32, Sps>,
    /// As they came: how one is read depends on its sequence.
    pps: HashMap<u32, Vec<u8>>,
    /// A first field, which waits for the other one.
    first: Option<(Packet, Field)>,
}
impl FieldPairs {
    /// Notes a parameter set.
    pub fn note(&mut self, unit: &[u8]) {
        let kind = unit.first().map_or(0, |b| b & 31);
        if !matches!(kind, NAL_SPS | NAL_PPS) {
            return;
        }
        let Ok(unit) = ParsedNal::new(unit) else {
            return;
        };
        if kind == NAL_SPS {
            if let Ok(sps) = Sps::parse(&unit.rbsp) {
                self.sps.insert(sps.seq_parameter_set_id, sps);
            }
        } else if let Ok((id, _)) = Pps::peek_ids(&unit.rbsp) {
            self.pps.insert(id, unit.rbsp);
        }
    }

    /// The packets to decode now that this one came: itself, the field that waited alone before it, or the two as
    /// one. None where it has to wait for its other half.
    pub fn take<'a>(&mut self, packet: &'a Packet, nal_length_size: u8) -> Vec<Cow<'a, Packet>> {
        let units = packet_nals(&packet.data, nal_length_size).unwrap_or_default();
        if units.is_empty() {
            return vec![Cow::Borrowed(packet)];
        }
        units.iter().for_each(|unit| self.note(unit));
        let field = self.field(&units);
        match (self.first.take(), field) {
            (None, None) => vec![Cow::Borrowed(packet)],
            (None, Some(field)) => {
                self.first = Some((packet.clone(), field));
                Vec::new()
            }
            (Some((mut both, first)), Some(field)) if first.and(&field) => {
                both.data.extend_from_slice(&packet.data);
                both.duration_secs += packet.duration_secs;
                vec![Cow::Owned(both)]
            }
            (Some((alone, _)), Some(field)) => {
                self.first = Some((packet.clone(), field));
                vec![Cow::Owned(alone)]
            }
            (Some((alone, _)), None) => vec![Cow::Owned(alone), Cow::Borrowed(packet)],
        }
    }
    /// The film is over, or goes on elsewhere: a field that still waits stays alone.
    pub fn rest(&mut self) -> Option<Packet> {
        self.first.take().map(|(packet, _)| packet)
    }

    /// The field these units are, if they are one alone.
    fn field(&self, units: &[&[u8]]) -> Option<Field> {
        if self.sps.values().all(|sps| sps.frame_mbs_only_flag) {
            return None;
        }
        let mut field = None;
        for unit in units {
            let kind = unit.first().map_or(0, |b| b & 31);
            if !matches!(kind, NAL_SLICE | NAL_SLICE_IDR) {
                continue;
            }
            let own = self.slice(unit)?;
            if field.is_some_and(|field| field != own) {
                return None;
            }
            field = Some(own);
        }
        field
    }
    /// The field a slice is of; `None` where it is of a frame, or cannot be read.
    fn slice(&self, unit: &[u8]) -> Option<Field> {
        // (The longest header, with weights for every reference, has far less.)
        let unit = ParsedNal::new_prefix(unit, 1024).ok()?;
        let (_, id) = SliceHeader::peek_pps_id(&unit.rbsp).ok()?;
        let raw = self.pps.get(&id)?;
        let sps = self.sps.get(&Pps::peek_ids(raw).ok()?.1)?;
        let pps = Pps::parse(raw, sps).ok()?;
        let kind = (unit.header.nal_unit_type, unit.header.nal_ref_idc);
        let header = SliceHeader::parse(&unit.rbsp, kind.0, kind.1, sps, &pps).ok()?;
        header.field_pic_flag.then(|| Field {
            part: Part::of(&header),
            frame_num: header.frame_num,
            reference: kind.1 != 0,
            idr: header.is_idr(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bitstream::TrackUnits;
    use crate::swdec::H264Decoder;
    use crate::{demux, TrackKind, VideoDecoder, VideoFrame, VideoTrackInfo};

    /// Pictures of two fields, each in a packet of its own, among whole ones.
    fn fields() -> (VideoTrackInfo, Vec<Packet>) {
        let clip = include_bytes!("../swdec/h264/clips/fields.mkv");
        let mut film = demux::open_reader(Box::new(std::io::Cursor::new(&clip[..]))).unwrap();
        let track = film.info().video.clone().unwrap();
        let next = || film.next_packet().unwrap();
        let packets = std::iter::from_fn(next).filter(|p| p.kind == TrackKind::Video);
        (track, packets.collect())
    }
    fn pairs(track: &VideoTrackInfo) -> FieldPairs {
        let mut pairs = FieldPairs::default();
        for unit in &TrackUnits::of(track).unwrap().nals {
            pairs.note(unit);
        }
        pairs
    }
    fn play(track: &VideoTrackInfo, packets: &[Packet]) -> Vec<VideoFrame> {
        let mut decoder = H264Decoder::new(track).unwrap();
        let mut frames = Vec::new();
        for packet in packets {
            frames.extend(decoder.decode(packet).unwrap());
        }
        frames.extend(decoder.flush().unwrap());
        frames
    }

    #[test]
    fn two_fields_are_one_packet() {
        let (track, packets) = fields();
        let size = TrackUnits::of(&track).unwrap().nal_length_size;
        let mut all = pairs(&track);
        let mut joined: Vec<Packet> = Vec::new();
        for packet in &packets {
            let ready = all.take(packet, size);
            joined.extend(ready.into_iter().map(Cow::into_owned));
        }
        assert!(all.rest().is_none());
        let frames = play(&track, &packets);
        assert!(joined.len() < packets.len());
        assert_eq!(joined.len(), frames.len(), "a packet for every frame");
        // And they are the same pictures. (A frame has the time of its first field either way.)
        let again = play(&track, &joined);
        assert!(frames == again);
        // What is together already stays as it is.
        let mut all = pairs(&track);
        for packet in &joined {
            assert_eq!(all.take(packet, size), [Cow::Borrowed(packet)]);
        }
    }

    /// A field whose other half never came is a packet by itself, and so is what comes after it.
    #[test]
    fn a_field_alone_goes_alone() {
        let (track, packets) = fields();
        let size = TrackUnits::of(&track).unwrap().nal_length_size;
        // The second one is missing.
        let mut all = pairs(&track);
        assert!(all.take(&packets[0], size).is_empty());
        let ready = all.take(&packets[2], size);
        assert_eq!(ready, [Cow::Borrowed(&packets[0])]);
        let ready = all.take(&packets[3], size);
        let both = [&packets[2].data[..], &packets[3].data[..]].concat();
        assert!(ready.len() == 1 && ready[0].data == both);
        assert_eq!(ready[0].pts_secs, packets[2].pts_secs);
        // At the end it is given back.
        assert!(all.take(&packets[0], size).is_empty());
        assert_eq!(all.rest().as_ref(), Some(&packets[0]));
        // Nonsense passes through.
        let nonsense = Packet {
            data: vec![0, 0, 0, 9, 1],
            ..packets[0].clone()
        };
        assert_eq!(all.take(&nonsense, 4).len(), 1);
    }
}
