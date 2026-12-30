//! A key picture made small, as a frame like the film's own.

use std::sync::Arc;

use super::Yuv;
use crate::bitstream::PictureColor;
use crate::{ChromaLocation, DoviReshape, PixelFormat, VideoFrame};

/// The shown part of `yuv` at about `width` columns, each sample the average of a square. `None` where
/// not even two of these lie beside each other, or below.
pub(super) fn small(
    yuv: &Yuv,
    width: usize,
    color: PictureColor,
    dovi: Option<Arc<DoviReshape>>,
) -> Option<VideoFrame> {
    let [left, top, w, h] = yuv.crop;
    let step = ((w + width / 2) / width.max(1)).max(1);
    if w.min(h) < step * 2 {
        return None;
    }
    // Whole pairs, for the chroma.
    let (cols, rows) = (w / step / 2, h / step / 2);
    let deep = yuv.depth > 8 || yuv.chroma_depth > 8;
    let (format, bytes) = if deep {
        (PixelFormat::P010, 2)
    } else {
        (PixelFormat::Nv12, 1)
    };
    let stride = cols * 2 * bytes;
    let mut y_plane = vec![0; stride * rows * 2];
    let mut uv_plane = vec![0; stride * rows];
    let put = |out: &mut [u8], at: usize, v: u32| {
        if deep {
            out[at * 2..at * 2 + 2].copy_from_slice(&((v as u16) << 6).to_le_bytes());
        } else {
            out[at] = v as u8;
        }
    };
    let bits = if deep { 10 } else { 8 };
    let part = |c: usize, depth: u32| Part {
        plane: &yuv.planes[c],
        stride: yuv.stride[c],
        left: left >> usize::from(c > 0),
        top: top >> usize::from(c > 0),
        step,
        depth,
        bits,
    };
    let across = cols * 2;
    let luma = part(0, yuv.depth);
    luma.average(across, rows * 2, |x, y, v| {
        put(&mut y_plane, y * across + x, v);
    });
    for c in 0..2 {
        let chroma = part(c + 1, yuv.chroma_depth);
        chroma.average(cols, rows, |x, y, v| {
            put(&mut uv_plane, y * across + x * 2 + c, v);
        });
    }
    Some(VideoFrame {
        width: across as u32,
        height: rows as u32 * 2,
        pts_secs: 0.0,
        format,
        color_space: color.color_space,
        transfer: color.transfer,
        color_range: color.color_range,
        hdr_metadata: color.hdr_metadata,
        sar: color.sar,
        rotation_deg: color.rotation_deg,
        y_plane,
        y_stride: stride as u32,
        uv_plane,
        uv_stride: stride as u32,
        chroma_location: ChromaLocation::Center,
        dovi,
    })
}

/// A part of one plane, to be averaged in squares.
struct Part<'a> {
    plane: &'a [u16],
    stride: usize,
    left: usize,
    top: usize,
    step: usize,
    depth: u32,
    /// Of what comes out.
    bits: u32,
}
impl Part<'_> {
    fn average(&self, cols: usize, rows: usize, mut put: impl FnMut(usize, usize, u32)) {
        let step = self.step;
        // The sum of a square, brought to the wanted depth and divided in one go.
        let (up, down) = (1u32 << self.bits, 1u32 << self.depth);
        let by = f64::from(up) / f64::from(down) / (step * step) as f64;
        let top = up - 1;
        let mut sums = vec![0u32; cols];
        for y in 0..rows {
            sums.fill(0);
            for r in 0..step {
                let at = (self.top + y * step + r) * self.stride + self.left;
                let row = &self.plane[at..at + cols * step];
                for (sum, cell) in sums.iter_mut().zip(row.chunks_exact(step)) {
                    *sum += cell.iter().map(|v| u32::from(*v)).sum::<u32>();
                }
            }
            for (x, sum) in sums.iter().enumerate() {
                put(x, y, ((f64::from(*sum) * by + 0.5) as u32).min(top));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bitstream::ColorSignal;

    #[test]
    fn a_picture_is_averaged_and_cut_to_what_is_shown() {
        // 12 x 8 shown of 16 x 16, from (2, 4) on; one tone for each square of 2 x 2.
        let mut luma = vec![999u16; 16 * 16];
        for y in 0..8 {
            for x in 0..12 {
                luma[(y + 4) * 16 + x + 2] = (400 + x / 2 * 4 + (x & 1) * 2) as u16;
            }
        }
        let mut yuv = Yuv {
            width: 16,
            height: 16,
            crop: [2, 4, 12, 8],
            depth: 10,
            chroma_depth: 10,
            planes: [luma, vec![512; 64], vec![600; 64]],
            stride: [16, 8, 8],
            color: ColorSignal::default(),
        };
        let f = small(&yuv, 6, PictureColor::default(), None).unwrap();
        assert_eq!((f.width, f.height, f.format), (6, 4, PixelFormat::P010));
        let at = |p: &[u8], i: usize| u16::from_le_bytes([p[i * 2], p[i * 2 + 1]]) >> 6;
        let row: Vec<u16> = (0..6).map(|x| at(&f.y_plane, 6 + x)).collect();
        assert_eq!(row, [401, 405, 409, 413, 417, 421]);
        assert_eq!((at(&f.uv_plane, 0), at(&f.uv_plane, 1)), (512, 600));
        // Larger than asked for by less than half: as it is.
        let f = small(&yuv, 10, PictureColor::default(), None).unwrap();
        assert_eq!((f.width, f.height), (12, 8));
        // Down to the smallest there is.
        for (w, h, there) in [(2, 2, true), (3, 5, true), (1, 8, false), (12, 1, false)] {
            yuv.crop = [2, 4, w, h];
            let f = small(&yuv, 10, PictureColor::default(), None);
            assert_eq!(f.is_some(), there, "{w} x {h}");
        }
        // One that is wide and next to nothing high has none of the size asked for.
        yuv.crop = [2, 4, 12, 2];
        assert!(small(&yuv, 12, PictureColor::default(), None).is_some());
        assert!(small(&yuv, 3, PictureColor::default(), None).is_none());
    }
}
