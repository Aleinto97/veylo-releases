//! A key picture alone, for the frames to seek by (`stills`): without the filter over the edges of its
//! blocks, which nobody would see in a small one.

use std::sync::atomic::AtomicBool;
use std::sync::Arc;

use super::picture::{make, shape_of, Own, Plan};
use super::read::Reader;
use super::{unsupported, Kind, MOST};
use crate::bitstream::vp9::{split_vp9_superframe, Vp9FrameHeader};
use crate::swdec::bands::{Frame, Shelf};
use crate::swdec::threads::Relay;
use crate::{PlayerError, Result};

/// The key picture in a packet: its header, and the samples of its three planes, chroma at half the
/// size of luma whatever it has.
pub(crate) fn key_picture(packet: &[u8]) -> Result<(Vp9FrameHeader, [Vec<u16>; 3])> {
    // (It is the first one there: others in the same packet are made from it.)
    let frames = split_vp9_superframe(packet);
    let data = *frames.first().ok_or_else(|| unsupported("of nothing"))?;
    let mut header = Vp9FrameHeader::parse(data)?;
    if !header.is_keyframe() {
        return Err(unsupported("that needs other pictures"));
    }
    if u64::from(header.width) * u64::from(header.height) > MOST {
        return Err(unsupported("of that size"));
    }
    header.loop_filter.level = 0;
    let planes = match header.color.bit_depth {
        8 => planes::<u8>(&header, data)?,
        _ => planes::<u16>(&header, data)?,
    };
    Ok((header, planes))
}

fn planes<S: Kind>(header: &Vp9FrameHeader, data: &[u8]) -> Result<[Vec<u16>; 3]> {
    let (shelf, stop) = (Arc::<Shelf<S>>::default(), AtomicBool::new(false));
    let frame = Frame::<S, ()>::new(shape_of(header), 1, 0, &shelf);
    let plan = Plan {
        header: header.clone(),
        data: Arc::new(data.to_vec()),
        references: [None, None, None],
        spare: None,
    };
    let turn = Arc::<Relay<Box<Reader>>>::default().turn(0);
    if !make::<S>(&frame, &plan, turn, &mut Own::default(), &shelf, &stop) {
        return Err(PlayerError::Bitstream("VP9: not a whole picture".into()));
    }
    Ok(frame.planes(1 << (header.color.bit_depth - 1)))
}
