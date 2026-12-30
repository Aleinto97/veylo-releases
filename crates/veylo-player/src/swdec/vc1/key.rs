//! A key picture alone, for the frames to seek by (`stills`).

use std::sync::atomic::AtomicBool;
use std::sync::Arc;

use super::header::{Kind, Lines};
use super::moves::Light;
use super::picture::{make, shape_of, Own, Plan};
use super::{unsupported, Coming, MOST};
use crate::bitstream::ColorSignal;
use crate::swdec::bands::Frame;
use crate::swdec::decode_error;
use crate::{Result, VideoCodec};

/// The key picture in a packet: its size, the samples of its three planes, and what the stream says of its
/// colours. `config`: what the container has of the stream, and `size`: how large it says that pictures are.
pub(crate) fn key_picture(
    codec: &VideoCodec,
    config: &[u8],
    size: [usize; 2],
    packet: &[u8],
) -> Result<([usize; 2], [Vec<u16>; 3], ColorSignal)> {
    let mut coming = Coming::new(codec, size, config)?;
    let Some(mut pending) = coming.frames(packet).into_iter().next() else {
        return Err(decode_error("VC-1: no picture"));
    };
    if pending.front.kinds[0] != Kind::Own {
        return Err(decode_error("VC-1: a picture made from others"));
    }
    let size = pending.parts[0].picture.size;
    let shape = shape_of(size, pending.sequence.advanced);
    if shape.wide == 0 || shape.high == 0 || shape.wide * shape.high > MOST {
        return Err(unsupported("of that size"));
    }
    // (The second field may be made from the first one, or from others; without these the first one does.)
    let fields = pending.front.lines == Lines::Fields;
    let alone = |pending: &super::Pending| {
        let second = pending.parts.get(1).map(|part| &part.picture);
        second.is_some_and(|it| it.kind == Kind::Own || !it.both && !it.older)
    };
    if fields && !alone(&pending) {
        pending.parts.truncate(1);
    }
    let one = fields && pending.parts.len() == 1;
    let shelf = Arc::default();
    let frame = Frame::new(shape, 0, shape.high.div_ceil(32) * 2, &shelf);
    let first = pending.front.first;
    let mut light = Default::default();
    for part in &pending.parts {
        super::change(None, &part.picture, &mut light);
    }
    let plan = Plan {
        advanced: pending.sequence.advanced,
        entry: pending.entry,
        marked: pending.sequence.marked,
        references: pending.parts.iter().map(|_| [None, None]).collect(),
        parts: pending.parts,
        first_light: light[first].clone(),
    };
    let stop = AtomicBool::new(false);
    let sound = make(&frame, &plan, &mut Own::default(), &shelf, &stop);
    if !frame.whole() || !(sound || one) {
        return Err(decode_error("VC-1: not a whole picture"));
    }
    let mut planes = frame.planes(128);
    if let Some(light) = Light::of_shown(&plan.entry, pending.front.reduced) {
        for (c, plane) in planes.iter_mut().enumerate() {
            let light = light.of(c);
            plane
                .iter_mut()
                .for_each(|v| *v = light[usize::from(*v & 255)].into());
        }
    }
    Ok((size, planes, coming.headers.signal()))
}
