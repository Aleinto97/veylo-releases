//! A key picture alone, for the frames to seek by (`stills`).

use std::sync::atomic::AtomicBool;
use std::sync::Arc;

use super::header::{Habits, Headers, Kind, PICTURE};
use super::picture::{make, shape_of, Own, Plan};
use super::{unsupported, MOST};
use crate::bitstream::{split_annexb_nals, ColorSignal};
use crate::swdec::bands::Frame;
use crate::swdec::decode_error;
use crate::Result;

/// The key picture in a packet: its size, the samples of its three planes, with those of its last
/// macroblocks that lie beyond its edges, and what the stream says of its colours. `config`: what the
/// container has of the stream, and `size`: how large it says that pictures are.
pub(crate) fn key_picture(
    config: &[u8],
    size: [usize; 2],
    packet: &[u8],
) -> Result<([usize; 2], [Vec<u16>; 3], ColorSignal)> {
    let mut headers = Headers::new(size);
    for unit in split_annexb_nals(config) {
        let _ = headers.read(unit);
    }
    for unit in split_annexb_nals(packet) {
        if unit[0] != PICTURE {
            let _ = headers.read(unit);
            continue;
        }
        let picture = headers
            .picture(&unit[1..])
            .map_err(|_| decode_error("MPEG-4: a damaged picture"))?;
        if picture.kind != Kind::Own || picture.empty {
            return Err(decode_error("MPEG-4: a picture made from others"));
        }
        let Some(layer) = headers.layer else {
            break;
        };
        let habits = Habits {
            // (Only for pictures made from it.)
            bare: false,
            ..headers.writer.habits()
        };
        let shape = shape_of(&layer, habits);
        if shape.wide == 0 || shape.high == 0 || shape.wide * shape.high > MOST {
            return Err(unsupported("of that size"));
        }
        let shelf = Arc::default();
        let frame = Frame::new(shape, 0, layer.blocks()[1], &shelf);
        let plan = Plan {
            layer,
            picture,
            habits,
            data: unit[1..].to_vec(),
            references: [None, None],
            apart: [[1, 2], [2, 4]],
            same: false,
        };
        let stop = AtomicBool::new(false);
        if !make(&frame, &plan, &mut Own::default(), &shelf, &stop) {
            return Err(decode_error("MPEG-4: not a whole picture"));
        }
        return Ok((layer.size, frame.planes(128), headers.signal()));
    }
    Err(decode_error("MPEG-4: no picture"))
}
