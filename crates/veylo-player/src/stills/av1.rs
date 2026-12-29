//! The key pictures of an AV1 stream, by the decoder of whole films (`swdec::av1`).

use super::{Yuv, MOST};
use crate::swdec::av1::key::key_picture;
use crate::Result;

/// The picture in a packet, which must need no other. `config`: what the container says of the stream.
pub(super) fn decode(config: &[u8], packet: &[u8]) -> Result<Yuv> {
    let (header, sequence, planes) = key_picture(config, packet, u64::from(MOST))?;
    let (width, height) = (header.upscaled_width as usize, header.frame_height as usize);
    let half = width.div_ceil(2);
    let depth = u32::from(sequence.color.bit_depth);
    Ok(Yuv {
        width,
        height,
        crop: [0, 0, width, height],
        depth,
        chroma_depth: depth,
        planes,
        stride: [width, half, half],
        color: sequence.color.color_signal(),
    })
}
