//! The key pictures of an MPEG-2 or MPEG-1 stream, by the decoder of whole films (`swdec::mpeg2`).

use super::Yuv;
use crate::swdec::mpeg2::key::key_picture;
use crate::Result;

/// The picture in a packet, which must need no other. `config`: what the container has of the stream. (It
/// is refused where it would be too large, before anything is made of it.)
pub(super) fn decode(config: &[u8], packet: &[u8]) -> Result<Yuv> {
    let ([wide, high], planes, color) = key_picture(config, packet)?;
    // (Its last macroblocks are whole ones, and there may be a row of them more.)
    let width = wide.next_multiple_of(16);
    let height = planes[0].len() / width.max(1);
    Ok(Yuv {
        width,
        height,
        crop: [0, 0, wide, high],
        depth: 8,
        chroma_depth: 8,
        planes,
        stride: [width, width / 2, width / 2],
        color,
    })
}
