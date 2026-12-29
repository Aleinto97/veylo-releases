//! The key pictures of a VP8 stream, by the decoder of whole films (`swdec::vp8`).

use super::Yuv;
use crate::bitstream::ColorSignal;
use crate::swdec::vp8::key::key_picture;
use crate::Result;

/// The picture in a packet, which must need no other. (It is refused where it would be too large,
/// before anything is made of it.)
pub(super) fn decode(packet: &[u8]) -> Result<Yuv> {
    let ([wide, high], planes) = key_picture(packet)?;
    // (Its last squares are whole ones.)
    let [width, height] = [wide, high].map(|n| n.next_multiple_of(16));
    Ok(Yuv {
        width,
        height,
        crop: [0, 0, wide, high],
        depth: 8,
        chroma_depth: 8,
        planes,
        stride: [width, width / 2, width / 2],
        color: ColorSignal::default(),
    })
}
