//! A key picture alone, for the frames to seek by (`stills`): made of itself at once, before the
//! filters that smooth the edges of its blocks, which nobody would see in a small one.

use std::sync::atomic::AtomicBool;
use std::sync::Arc;

use super::picture::{Deep, Deepest, Eight, Kind, Maker, Own, Plan, Segment, Slice};
use super::{depth_of, kind_of, makes, parts_of, unsupported, Set, Size};
use crate::bitstream::hevc::{ParsedNal, SliceSegmentHeader, SliceType, Sps};
use crate::swdec::bands::{Frame, Sample, Shelf};
use crate::{PlayerError, Result};

/// Whether the pictures of a sequence are ones we make.
pub(crate) fn possible(sps: &Sps) -> Result<()> {
    makes(sps)
}
/// The bits of their samples, of luma and of chroma.
pub(crate) fn depths(sps: &Sps) -> [u32; 2] {
    depth_of(sps)
}

/// The samples of its three planes, chroma at half the size of luma whatever it has. `pps`: the
/// picture parameter set as it came; `units`: the slices.
pub(crate) fn key_picture(
    sps: &Arc<Sps>,
    pps: &[u8],
    units: Vec<ParsedNal>,
) -> Result<[Vec<u16>; 3]> {
    let set = Set::new(pps, sps)?;
    match kind_of(sps) {
        Size::Eight => make::<Eight>(set, units),
        Size::Deep => make::<Deep>(set, units),
        Size::Deepest => make::<Deepest>(set, units),
    }
}

fn make<K: Kind>(set: Set, units: Vec<ParsedNal>) -> Result<[Vec<u16>; 3]> {
    let (sps, pps) = (&*set.sps, &*set.pps);
    let (mut slices, mut segments): (Vec<Slice<K>>, Vec<Segment>) = Default::default();
    let mut before: Option<SliceSegmentHeader> = None;
    for unit in units {
        let header =
            SliceSegmentHeader::parse(&unit.rbsp, &unit.header, sps, pps, before.as_ref())?;
        if header.first_slice_segment_in_pic_flag && !segments.is_empty() {
            break;
        }
        if header.slice_type != SliceType::I {
            return Err(unsupported("that needs other pictures"));
        }
        let dependent = header.dependent_slice_segment_flag;
        let address = header.slice_segment_address as usize;
        let parts = parts_of(&unit, &header);
        if !dependent {
            slices.push(Slice::new(header.clone(), Default::default(), 0, sps, pps));
            before = Some(header);
        }
        let Some(slice) = slices.len().checked_sub(1) else {
            continue;
        };
        segments.push(Segment {
            slice,
            first: set.layout.order[address] as usize,
            dependent,
            data: unit.rbsp,
            parts,
        });
    }
    segments.sort_by_key(|segment| segment.first);
    segments.dedup_by_key(|segment| segment.first);
    let (shelf, stop) = (Arc::<Shelf<K::S>>::default(), AtomicBool::new(false));
    let frame = Frame::new(super::shape_of(sps), 1, set.layout.rows, &shelf);
    let depth = depth_of(sps);
    let plan = Plan {
        sps: set.sps,
        pps: set.pps,
        layout: set.layout,
        factors: set.factors,
        slices,
        segments,
        order: 0,
        smooth: false,
        spare: None,
    };
    if !Maker::<K>::new(&frame, &plan, &mut Own::default(), &shelf, &stop).make() {
        return Err(PlayerError::Bitstream("HEVC: not a whole picture".into()));
    }
    let shape = frame.shape;
    let half = [shape.wide.div_ceil(2), shape.high.div_ceil(2)];
    Ok([0, 1, 2].map(|c| {
        if c == 0 {
            let mut plane = Vec::with_capacity(shape.wide * shape.high);
            for y in 0..shape.high {
                plane.extend(frame.line(0, y).iter().map(|v| v.get() as u16));
            }
            return plane;
        }
        let mut plane = vec![1 << (depth[1] - 1); half[0] * half[1]];
        if shape.planes == 1 {
            return plane;
        }
        // Where chroma has more samples than that, the first of two does, or of four.
        let [across, down] = shape.halved.map(|halved| 1usize << (1 - halved));
        for (y, out) in plane.chunks_exact_mut(half[0]).enumerate() {
            let line = frame.line(c, y * down);
            for (out, v) in out.iter_mut().zip(line.iter().step_by(across)) {
                *out = v.get() as u16;
            }
        }
        plane
    }))
}
