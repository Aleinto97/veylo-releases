//! A key picture alone, for the frames to seek by (`stills`).

use std::sync::atomic::AtomicBool;
use std::sync::Arc;

use super::header::{Headers, Kind, Lines, Sequence, SLICES};
use super::picture::{make, shape_of, Own, Part, Plan};
use super::{unsupported, MOST};
use crate::bitstream::{split_annexb_nals, ColorSignal};
use crate::swdec::bands::Frame;
use crate::swdec::decode_error;
use crate::Result;

/// The key picture in a packet: its size, the samples of its three planes, with those of its last
/// macroblocks that lie beyond its edges, and what the stream says of its colours. `config`: what the
/// container has of the stream.
pub(crate) fn key_picture(
    config: &[u8],
    packet: &[u8],
) -> Result<([usize; 2], [Vec<u16>; 3], ColorSignal)> {
    let mut headers = Headers::default();
    for unit in split_annexb_nals(config) {
        let _ = headers.read(unit);
    }
    headers.picture = None;
    let mut parts: Vec<Part> = Vec::new();
    let mut sequence: Option<Sequence> = None;
    for unit in split_annexb_nals(packet) {
        if !SLICES.contains(&unit[0]) {
            let _ = headers.read(unit);
            continue;
        }
        if let Some((now, picture)) = headers.ready() {
            headers.picture = None;
            // (A frame, or its two fields.)
            let first = parts.first().map(|part| part.picture.lines);
            let whole = first == Some(Lines::All) || first == Some(picture.lines);
            if whole || parts.len() == 2 || !sequence.get_or_insert(now).is_like(&now) {
                break;
            }
            parts.push(Part {
                picture,
                weights: now.weights,
                data: Vec::new(),
                slices: Vec::new(),
            });
        }
        if let Some(part) = parts.last_mut() {
            let from = part.data.len();
            part.data.extend_from_slice(&unit[1..]);
            part.slices
                .push((usize::from(unit[0]) - 1, from..part.data.len()));
        }
    }
    let sequence = sequence.ok_or_else(|| decode_error("MPEG-2: no picture"))?;
    if !matches!(parts[0].picture.kind, Kind::Own | Kind::Rough) {
        return Err(decode_error("MPEG-2: a picture made from others"));
    }
    let shape = shape_of(&sequence);
    if shape.wide == 0 || shape.high == 0 || shape.wide * shape.high > MOST {
        return Err(unsupported("of that size"));
    }
    let shelf = Arc::default();
    let frame = Frame::new(shape, 0, 0, &shelf);
    let plan = Plan {
        sequence,
        parts,
        references: [None, None],
    };
    if !make(
        &frame,
        &plan,
        &mut Own::default(),
        &shelf,
        &AtomicBool::new(false),
    ) {
        return Err(decode_error("MPEG-2: not a whole picture"));
    }
    Ok((sequence.size, frame.planes(128), sequence.signal()))
}
