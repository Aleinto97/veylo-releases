//! A key picture made small, as a frame like the film's own.

use std::sync::Arc;

use super::Yuv;
use crate::bitstream::PictureColor;
use crate::swdec::pack::FromRgb;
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
    let mut luma = vec![0; across * rows * 2];
    part(0, yuv.depth).average(across, rows * 2, |x, y, v| luma[y * across + x] = v);
    let mut chroma = [1, 2].map(|c| {
        let mut plane = vec![0; cols * rows];
        part(c, yuv.chroma_depth).average(cols, rows, |x, y, v| plane[y * cols + x] = v);
        plane
    });
    if color.rgb {
        // They are green, blue and red: four samples of the first to one of the others.
        let (way, [blues, reds]) = (FromRgb::new(&color, bits), &mut chroma);
        for (i, (blue, red)) in blues.iter_mut().zip(reds).enumerate() {
            let at = i / cols * 2 * across + i % cols * 2;
            let (b, r, mut green) = (*blue as i32, *red as i32, 0);
            for at in [at, at + 1, at + across, at + across + 1] {
                green += luma[at] as i32;
                luma[at] = way.turn(luma[at] as i32, b, r)[0] as u32;
            }
            let [_, u, v] = way.turn((green + 2) / 4, b, r);
            (*blue, *red) = (u as u32, v as u32);
        }
    }
    for (at, v) in luma.into_iter().enumerate() {
        put(&mut y_plane, at, v);
    }
    for (c, plane) in chroma.into_iter().enumerate() {
        for (i, v) in plane.into_iter().enumerate() {
            put(&mut uv_plane, i * 2 + c, v);
        }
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

    /// Of a screen that was recorded as green, blue and red: red is red.
    #[test]
    fn three_colours_are_shown_as_they_are() {
        let yuv = Yuv {
            width: 16,
            height: 16,
            crop: [0, 0, 16, 16],
            depth: 8,
            chroma_depth: 8,
            planes: [vec![0; 256], vec![0; 64], vec![255; 64]],
            stride: [16, 8, 8],
            color: ColorSignal::default(),
        };
        let color = PictureColor {
            rgb: true,
            color_range: crate::ColorRange::Full,
            ..PictureColor::default()
        };
        let f = small(&yuv, 8, color, None).unwrap();
        assert!(f.y_plane.iter().all(|v| *v == 54), "{:?}", f.y_plane);
        let pairs = f.uv_plane.as_chunks::<2>().0;
        assert!(pairs.iter().all(|pair| *pair == [99, 255]), "{pairs:?}");
    }
}
