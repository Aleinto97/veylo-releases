//! A key picture alone, for the frames to seek by (`stills`): made of itself at once, before the
//! filter that smooths the edges of its blocks, which nobody would see in a small one.

use std::sync::atomic::AtomicBool;
use std::sync::Arc;

use super::super::bands::Sample;
use super::frame::{Frame, Rows};
use super::picture::{Maker, Picture, Room};
use super::residual::Factors;
use super::slice::{lists_of_pairs, Job, Lists};
use super::{depth_of, makes, size_of, unsupported};
use crate::bitstream::h264::{Pps, SliceHeader, SliceType, Sps};
use crate::bitstream::h264_dpb::Part;
use crate::{PlayerError, Result};

/// A slice of it: its header, its parameter set, and its bytes without those that keep start codes
/// out of them.
pub(crate) type KeySlice = (SliceHeader, Arc<Pps>, Vec<u8>);

/// Whether the pictures of a sequence are ones we make.
pub(crate) fn possible(sps: &Sps) -> Result<()> {
    makes(sps)
}
/// The bits of their samples, of luma and of chroma.
pub(crate) fn depths(sps: &Sps) -> [u32; 2] {
    depth_of(sps)
}

/// The samples of its three planes, chroma at half the size of luma. Of one in two fields the first
/// is enough: its lines do for the other, which may be made from it.
pub(crate) fn key_picture(sps: &Sps, slices: Vec<KeySlice>) -> Result<[Vec<u16>; 3]> {
    makes(sps)?;
    let first = slices.first();
    let first = first.ok_or_else(|| PlayerError::Bitstream("H.264: no picture".into()))?;
    let part = Part::of(&first.0);
    let mut own = Vec::with_capacity(slices.len());
    for slice in slices {
        if Part::of(&slice.0) != part || slice.0.redundant_pic_cnt > 0 {
            continue;
        }
        if slice.0.slice_type != SliceType::I {
            return Err(unsupported("that needs other pictures"));
        }
        if slice.1.num_slice_groups_minus1 > 0 {
            return Err(unsupported("in slice groups"));
        }
        own.push(slice);
    }
    if depth_of(sps) == [8; 2] {
        make::<u8>(sps, part, own)
    } else {
        make::<u16>(sps, part, own)
    }
}

fn make<S: Sample>(sps: &Sps, part: Part, slices: Vec<KeySlice>) -> Result<[Vec<u16>; 3]> {
    let (size, rows) = (size_of(sps), Rows::of(part, sps));
    let jobs = slices.into_iter().map(|(header, pps, data)| {
        let none: Lists<S> = Default::default();
        Job {
            header,
            factors: Arc::new(Factors::new(&pps)),
            pps,
            data,
            lists: lists_of_pairs(none),
        }
    });
    let mut jobs: Vec<Job<S>> = jobs.collect();
    jobs.sort_by_key(|job| job.header.first_mb_in_slice);
    let frame = Frame::<S>::new(size, 1, rows);
    frame.leave_alone(part);
    let picture = Picture {
        part,
        orders: [0; 2],
        smooth: false,
    };
    let (mut room, stop) = (Room::default(), AtomicBool::new(false));
    if !Maker::new(&frame, picture, sps, &mut room, None, &stop).make(&jobs) {
        return Err(PlayerError::Bitstream("H.264: not a whole picture".into()));
    }
    Ok([0, 1, 2].map(|c| {
        let (stride, lines) = (size.stride(c), size.lines(c));
        let mut plane = vec![0; stride * lines];
        if c >= size.planes {
            plane.fill(1 << (depth_of(sps)[1] - 1));
            return plane;
        }
        for (y, out) in plane.chunks_exact_mut(stride).enumerate() {
            for (out, v) in out.iter_mut().zip(frame.line(c, y)) {
                *out = v.get() as u16;
            }
        }
        plane
    }))
}
