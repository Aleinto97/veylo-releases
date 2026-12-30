//! A key picture alone, for the frames to seek by (`stills`): without the filter over the edges of its
//! blocks, which nobody would see in a small one.

use std::sync::atomic::AtomicBool;
use std::sync::Arc;

use super::header::State;
use super::picture::{make, Own};
use super::plan;
use crate::swdec::decode_error;
use crate::Result;

/// The key picture in a packet: its size, and the samples of its three planes, with those of its last
/// squares that lie beyond its edges.
pub(crate) fn key_picture(packet: &[u8]) -> Result<([usize; 2], [Vec<u16>; 3])> {
    let (mut state, mut map, shelf) = (State::default(), Vec::new(), Arc::default());
    let none = [None, None, None];
    let (frame, plan) = plan(packet, &mut state, &mut map, &none, &shelf, &mut 0)?;
    let stop = AtomicBool::new(false);
    if !make(&frame, &plan, &mut Own::default(), &shelf, &stop, false) {
        return Err(decode_error("VP8: not a whole picture"));
    }
    let frame = Arc::into_inner(frame).ok_or_else(|| decode_error("VP8: a picture in use"))?;
    Ok((state.size, frame.planes(128)))
}
