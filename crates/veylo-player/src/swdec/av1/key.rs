//! A key picture alone, for the frames to seek by (`stills`): without what smooths it in the end, which
//! nobody would see in a small one.

use std::sync::Arc;

use super::making::Set;
use super::picture::{shape_of, Own, Plan, Room, Row, Said};
use super::read::Parts;
use super::told::Told;
use super::{unsupported, Kind};
use crate::bitstream::av1::*;
use crate::swdec::bands::{Frame, Shelf};
use crate::swdec::decode_error;
use crate::Result;

/// The key picture in a packet: its header and that of its sequence, and the samples of its three
/// planes, chroma at half the size of luma whatever it has. `config`: what the container says of the
/// stream (a record of four bytes, and headers); `most`: samples it may have.
pub(crate) fn key_picture(
    config: &[u8],
    packet: &[u8],
    most: u64,
) -> Result<(Av1FrameHeader, Av1SequenceHeader, [Vec<u16>; 3])> {
    let mut parser = Av1Parser::new();
    if let [m, _, _, _, obus @ ..] = config {
        if m & 0x80 != 0 {
            // (Should they be of no use: the packet brings its own.)
            for obu in split_obus(obus).unwrap_or_default() {
                if obu.obu_type == OBU_SEQUENCE_HEADER {
                    let _ = parser.set_sequence_header(obu.payload);
                }
            }
        }
    }
    let mut pending: Option<(Av1FrameHeader, Vec<u8>, Vec<std::ops::Range<usize>>)> = None;
    for obu in split_obus(packet)? {
        let wanted =
            |seq: &Av1SequenceHeader| seq.in_operating_point(obu.temporal_id, obu.spatial_id);
        if obu.has_extension && !parser.seq.as_ref().is_none_or(wanted) {
            continue;
        }
        let mut data = obu.payload;
        match obu.obu_type {
            OBU_SEQUENCE_HEADER => {
                parser.set_sequence_header(data)?;
            }
            OBU_FRAME | OBU_FRAME_HEADER if pending.is_none() => {
                let header = parser.parse_frame_header(data, obu.temporal_id, obu.spatial_id)?;
                if header.show_existing_frame || !header.is_keyframe() {
                    return Err(unsupported("that needs other pictures"));
                }
                if u64::from(header.upscaled_width) * u64::from(header.frame_height) > most {
                    return Err(unsupported("of that size"));
                }
                data = &data[header.header_bytes.min(data.len())..];
                pending = Some((header, Vec::new(), Vec::new()));
            }
            _ => {}
        }
        if !matches!(obu.obu_type, OBU_FRAME | OBU_TILE_GROUP) {
            continue;
        }
        let Some((header, all, tiles)) = &mut pending else {
            continue;
        };
        let group = Av1TileGroup::parse(data, header)?;
        let first = all.len();
        all.extend_from_slice(data);
        tiles.resize(group.tg_start as usize, 0..0);
        for tile in &group.tiles {
            tiles.push(first + tile.offset..first + tile.offset + tile.size);
        }
        if !group.is_last(header) {
            continue;
        }
        let sequence = parser
            .seq
            .clone()
            .ok_or_else(|| decode_error("AV1: no sequence"))?;
        let (header, all, tiles) = pending.take().expect("there is one");
        let planes = match sequence.color.bit_depth {
            8 => planes::<u8>(&header, &sequence, all, tiles)?,
            _ => planes::<u16>(&header, &sequence, all, tiles)?,
        };
        return Ok((header, sequence, planes));
    }
    Err(unsupported("of nothing"))
}

fn planes<S: Kind>(
    header: &Av1FrameHeader,
    sequence: &Av1SequenceHeader,
    data: Vec<u8>,
    tiles: Vec<std::ops::Range<usize>>,
) -> Result<[Vec<u16>; 3]> {
    let shelf = Arc::<Shelf<S>>::default();
    let shape = shape_of(header, sequence);
    let frame = Frame::<S, ()>::new(shape, 1, 0, &shelf);
    let plan = Plan {
        header: header.clone(),
        sequence: Arc::new(sequence.clone()),
        data,
        tiles,
        references: Default::default(),
        others: Default::default(),
        sizes: [[0; 2]; 7],
        told: Arc::new(Told::new(header)),
        plain: true,
    };
    let Set {
        mut reader,
        mut own,
        mut ending,
    } = Set::<S>::default();
    let rules = reader.begin(&plan);
    own.begin(&mut ending, shape, &plan, &rules);
    let data = plan.tiles.iter().map(|range| &plan.data[range.clone()]);
    let (data, spare) = (data.chain(std::iter::repeat(&[][..])), Parts::default());
    let mut said = Said::default();
    said.begin(&rules);
    for (i, (tile, data)) in reader.columns.iter_mut().zip(data).enumerate() {
        tile.read(&rules, data, &spare, &mut |part| {
            said.add(i, part);
            true
        });
    }
    if !reader.whole() {
        return Err(decode_error("AV1: not a whole picture"));
    }
    let (mut now, mut before) = (Row::default(), None);
    let mut room = Box::<Room<S>>::default();
    for number in 0..Own::<S>::rows(&rules) {
        now.parts = said.take(&rules, number);
        own.row(&frame, &plan, &rules, &mut room, &mut now, number);
        let last = before.as_ref();
        ending.row(&frame, (&plan, &rules), &shelf, &mut now, last, number);
        now.parts.clear();
        now = before.replace(now).unwrap_or_default();
    }
    if !own.sound {
        return Err(decode_error("AV1: not a whole picture"));
    }
    drop((reader, own, ending, now, before, room, said, spare));
    Ok(frame.planes(1 << (sequence.color.bit_depth - 1)))
}
