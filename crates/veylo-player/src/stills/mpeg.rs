//! The key pictures of the older formats, by the decoders of whole films (`swdec::mpeg2`, `swdec::mpeg4`,
//! `swdec::vc1`).

use super::Yuv;
use crate::bitstream::ColorSignal;
use crate::Result;

/// What such a decoder makes of one: its size, its planes, and what the stream says of its colours. (It is
/// refused where it would be too large, before anything is made of it.)
type Made = ([usize; 2], [Vec<u16>; 3], ColorSignal);

pub(super) fn yuv(made: Result<Made>) -> Result<Yuv> {
    let ([wide, high], planes, color) = made?;
    // (Its last macroblocks are whole ones, and there may be a row of them more; or it ends where it is.)
    let width = match planes[0].len() == wide * high {
        true => wide,
        false => wide.next_multiple_of(16),
    };
    let height = planes[0].len() / width.max(1);
    Ok(Yuv {
        width,
        height,
        crop: [0, 0, wide, high],
        depth: 8,
        chroma_depth: 8,
        planes,
        stride: [width, width.div_ceil(2), width.div_ceil(2)],
        color,
    })
}
