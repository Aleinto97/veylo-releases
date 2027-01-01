//! A key picture alone, for the frames to seek by (`stills`): made of itself at once, before the
//! filter that smooths the edges of its blocks, which nobody would see in a small one.

use std::sync::atomic::AtomicBool;
use std::sync::Arc;

use super::filter::Samples;
use super::frame::{Frame, Rows};
use super::picture::{Maker, Picture, Room};
use super::residual::Factors;
use super::slice::{lists_of_pairs, Job, Lists};
use super::{apart, depth_of, makes, size_of, unsupported};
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

/// The samples of its three planes, chroma at half the size of luma whatever the stream has. Of one in two fields
/// the first is enough: its lines do for the other, which may be made from it.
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
        own.push(slice);
    }
    if depth_of(sps) == [8; 2] {
        make::<u8>(sps, part, own)
    } else {
        make::<u16>(sps, part, own)
    }
}

fn make<S: Samples>(sps: &Sps, part: Part, slices: Vec<KeySlice>) -> Result<[Vec<u16>; 3]> {
    // (Planes that are made apart are three pictures.)
    let mut planes: Vec<Vec<Job<S>>> = (0..apart(sps)).map(|_| Vec::new()).collect();
    for (header, pps, data) in slices {
        let none: Lists<S> = Default::default();
        let plane = (header.colour_plane_id as usize).min(planes.len() - 1);
        planes[plane].push(Job {
            header,
            factors: Arc::new(Factors::new(&pps)),
            pps,
            data,
            apart: None,
            lists: lists_of_pairs(none),
        });
    }
    let mut frames = Vec::with_capacity(planes.len());
    for jobs in &mut planes {
        jobs.sort_by_key(|job| job.header.first_mb_in_slice);
        // (Only the first picture of a film says who wrote it. Where it matters, one that is read the wrong way
        // does not come to its end.)
        let ways = [false, true];
        let ways = &ways[..1 + usize::from(size_of(sps).full())];
        let frame = ways.iter().find_map(|own| whole(sps, part, jobs, *own));
        frames.push(
            frame.ok_or_else(|| PlayerError::Bitstream("H.264: not a whole picture".into()))?,
        );
    }

    let size = size_of(sps);
    let (wide, high) = (size.stride(0), size.lines(0));
    let (planes, halved) = match frames.len() {
        1 => (size.planes, size.halved),
        all => (all, [0; 2]),
    };
    let line = |c: usize, y: usize| match &frames[..] {
        [one] => one.line(c, y),
        all => all[c].line(0, y),
    };
    let luma = (0..high).flat_map(|y| line(0, y)).map(|v| v.get() as u16);
    let luma = luma.collect();
    // Where chroma has more samples than half as many, the first of two counts, or of four.
    let [across, down] = halved.map(|halved| 1usize << (1 - halved));
    let chroma = [1, 2].map(|c| {
        if c >= planes {
            return vec![1 << (depth_of(sps)[1] - 1); wide / 2 * (high / 2)];
        }
        let lines = (0..high / 2).flat_map(|y| line(c, y * down).iter().step_by(across));
        lines.map(|v| v.get() as u16).collect()
    });
    let [u, v] = chroma;
    Ok([luma, u, v])
}
/// The picture of these slices, if they are all of it.
fn whole<S: Samples>(sps: &Sps, part: Part, jobs: &[Job<S>], own_way: bool) -> Option<Frame<S>> {
    let frame = Frame::<S>::new(size_of(sps), 1, Rows::of(part, sps), &Arc::default());
    frame.leave_alone(part);
    let picture = Picture {
        part,
        orders: [0; 2],
        smooth: false,
        own_way,
    };
    let (mut room, stop) = (Room::default(), AtomicBool::new(false));
    let made = Maker::new(&frame, picture, sps, &mut room, None, &stop).make(jobs);
    made.then_some(frame)
}
