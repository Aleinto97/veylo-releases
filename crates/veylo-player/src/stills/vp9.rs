//! The key pictures of a VP9 stream, by the decoder of whole films (`swdec::vp9`).

use super::{Yuv, MOST, MOST_SIDE};
use crate::bitstream::vp9::{split_vp9_superframe, Vp9FrameHeader};
use crate::swdec::vp9::key::key_picture;
use crate::{PlayerError, Result};

/// The picture in a packet, which must need no other.
pub(super) fn decode(packet: &[u8]) -> Result<Yuv> {
    // (Its size is asked for before anything is made of it.)
    if let Some(data) = split_vp9_superframe(packet).first() {
        let header = Vp9FrameHeader::parse(data)?;
        let (w, h) = (header.width, header.height);
        if w > MOST_SIDE || h > MOST_SIDE || u64::from(w) * u64::from(h) > u64::from(MOST) {
            return Err(PlayerError::UnsupportedCodec("VP9 still: too large".into()));
        }
    }
    let (header, planes) = key_picture(packet)?;
    let (width, height) = (header.width as usize, header.height as usize);
    let half = width.div_ceil(2);
    let depth = u32::from(header.color.bit_depth);
    Ok(Yuv {
        width,
        height,
        crop: [0, 0, width, height],
        depth,
        chroma_depth: depth,
        planes,
        stride: [width, half, half],
        color: header.color.color_signal(),
    })
}
