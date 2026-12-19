//! Pure-Rust CPU deinterlacing for NV12 and P010 [`VideoFrame`]s.
//!
//! Provides two fast, allocation-pool-friendly spatial filters:
//! - [`DeinterlaceMode::Blend`]: 3-tap vertical `[1, 2, 1] / 4` filter with
//!   clamped boundaries that suppresses combing while preserving flat-field
//!   brightness exactly.
//! - [`DeinterlaceMode::Bob`]: keeps one field selected by [`FieldOrder`] and
//!   linearly interpolates every missing line solely from the kept field.
//!
//! `RGBA8` frames and [`DeinterlaceMode::Off`] pass through unchanged. Odd or
//! tiny dimensions, padded strides, and short/empty planes are handled safely
//! without panicking.

use crate::pool;
use crate::{PixelFormat, VideoFrame};

/// Spatial deinterlacing mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum DeinterlaceMode {
    /// No deinterlacing; frames pass through unchanged.
    #[default]
    Off,
    /// 3-tap vertical `[1, 2, 1] / 4` blend filter with clamped boundaries.
    Blend,
    /// Extract one field (top or bottom) and linearly interpolate missing lines.
    Bob,
}

/// Which field is kept by [`DeinterlaceMode::Bob`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum FieldOrder {
    /// Keep even rows (`y % 2 == 0`) and interpolate odd rows.
    #[default]
    TopFieldFirst,
    /// Keep odd rows (`y % 2 == 1`) and interpolate even rows.
    BottomFieldFirst,
}

/// Deinterlace `frame` according to `mode` and `field_order`.
///
/// Preserves `pts_secs`, colour space, transfer function, colour range, HDR
/// metadata, sample aspect ratio, display rotation, and plane strides.
/// `RGBA8` frames and [`DeinterlaceMode::Off`] are returned cloned unchanged.
pub fn deinterlace_frame(
    frame: &VideoFrame,
    mode: DeinterlaceMode,
    field_order: FieldOrder,
) -> VideoFrame {
    if mode == DeinterlaceMode::Off
        || frame.format == PixelFormat::Rgba8
        || frame.width == 0
        || frame.height <= 1
    {
        return frame.clone();
    }

    let (y_plane, uv_plane) = match frame.format {
        PixelFormat::Nv12 => {
            let y_row_bytes = frame.width as usize;
            let uv_row_bytes = (frame.width.div_ceil(2) as usize).saturating_mul(2);
            let y_h = frame.height as usize;
            let uv_h = frame.height.div_ceil(2) as usize;
            let y = deinterlace_plane_u8(
                &frame.y_plane,
                frame.y_stride as usize,
                y_row_bytes,
                y_h,
                mode,
                field_order,
            );
            let uv = deinterlace_plane_u8(
                &frame.uv_plane,
                frame.uv_stride as usize,
                uv_row_bytes,
                uv_h,
                mode,
                field_order,
            );
            (y, uv)
        }
        PixelFormat::P010 => {
            let y_row_bytes = (frame.width as usize).saturating_mul(2);
            let uv_row_bytes = (frame.width.div_ceil(2) as usize).saturating_mul(4);
            let y_h = frame.height as usize;
            let uv_h = frame.height.div_ceil(2) as usize;
            let y = deinterlace_plane_p010(
                &frame.y_plane,
                frame.y_stride as usize,
                y_row_bytes,
                y_h,
                mode,
                field_order,
            );
            let uv = deinterlace_plane_p010(
                &frame.uv_plane,
                frame.uv_stride as usize,
                uv_row_bytes,
                uv_h,
                mode,
                field_order,
            );
            (y, uv)
        }
        PixelFormat::Rgba8 => unreachable!("handled above"),
    };

    VideoFrame {
        width: frame.width,
        height: frame.height,
        pts_secs: frame.pts_secs,
        format: frame.format,
        color_space: frame.color_space,
        transfer: frame.transfer,
        color_range: frame.color_range,
        hdr_metadata: frame.hdr_metadata,
        sar: frame.sar,
        rotation_deg: frame.rotation_deg,
        y_plane,
        y_stride: frame.y_stride,
        uv_plane,
        uv_stride: frame.uv_stride,
    }
}

/// Number of rows with at least one byte present in `src`, capped at `height`.
#[inline]
fn available_rows(src_len: usize, stride: usize, height: usize) -> usize {
    if src_len == 0 || stride == 0 || height == 0 {
        return 0;
    }
    let rows = (src_len - 1) / stride + 1;
    rows.min(height)
}

/// Slice for row `y` (at most `row_bytes` long), safely clamped to `src.len()`.
#[inline]
fn row_slice(src: &[u8], stride: usize, y: usize, row_bytes: usize) -> &[u8] {
    let start = match y.checked_mul(stride) {
        Some(s) if s < src.len() => s,
        _ => return &[],
    };
    let end = start.saturating_add(row_bytes).min(src.len());
    &src[start..end]
}

/// Whether row `y` belongs to the kept field for `field_order`.
#[inline]
fn is_kept_field(y: usize, field_order: FieldOrder) -> bool {
    match field_order {
        FieldOrder::TopFieldFirst => y % 2 == 0,
        FieldOrder::BottomFieldFirst => y % 2 == 1,
    }
}

/// Neighbour row indices `(prev, next)` from the kept field for a missing row `y`.
#[inline]
fn bob_neighbours(y: usize, max_y: usize) -> (usize, usize) {
    let prev = if y > 0 { y - 1 } else { (y + 1).min(max_y) };
    let next = if y < max_y {
        y + 1
    } else {
        y.saturating_sub(1)
    };
    (prev, next)
}

/// Deinterlace an 8-bit plane (NV12 luma or interleaved UV chroma).
fn deinterlace_plane_u8(
    src: &[u8],
    stride: usize,
    row_bytes: usize,
    height: usize,
    mode: DeinterlaceMode,
    field_order: FieldOrder,
) -> Vec<u8> {
    let rows = available_rows(src.len(), stride, height);
    if rows <= 1 || row_bytes == 0 || stride == 0 {
        return src.to_vec();
    }

    let mut dst = pool::take_plane_writable(src.len());
    // Copy once so stride padding and any trailing bytes past `rows * stride`
    // are preserved deterministically without leaking stale pooled bytes.
    dst.copy_from_slice(src);

    let max_y = rows - 1;
    match mode {
        DeinterlaceMode::Off => {}
        DeinterlaceMode::Blend => {
            for y in 0..rows {
                let top = row_slice(src, stride, y.saturating_sub(1), row_bytes);
                let mid = row_slice(src, stride, y, row_bytes);
                let bot = row_slice(src, stride, (y + 1).min(max_y), row_bytes);
                let start = y * stride;
                let n = top.len().min(mid.len()).min(bot.len());
                let out = &mut dst[start..start + n];
                for x in 0..n {
                    let v =
                        (u32::from(top[x]) + 2 * u32::from(mid[x]) + u32::from(bot[x]) + 2) >> 2;
                    out[x] = v as u8;
                }
            }
        }
        DeinterlaceMode::Bob => {
            for y in 0..rows {
                if is_kept_field(y, field_order) {
                    continue;
                }
                let (prev_y, next_y) = bob_neighbours(y, max_y);
                let top = row_slice(src, stride, prev_y, row_bytes);
                let bot = row_slice(src, stride, next_y, row_bytes);
                let start = y * stride;
                let dst_len = dst.len().saturating_sub(start).min(row_bytes);
                let n = top.len().min(bot.len()).min(dst_len);
                let out = &mut dst[start..start + n];
                for x in 0..n {
                    out[x] = ((u32::from(top[x]) + u32::from(bot[x]) + 1) >> 1) as u8;
                }
            }
        }
    }

    dst
}

/// Deinterlace a 16-bit little-endian P010 plane (10-bit sample in upper 10 bits).
fn deinterlace_plane_p010(
    src: &[u8],
    stride: usize,
    row_bytes: usize,
    height: usize,
    mode: DeinterlaceMode,
    field_order: FieldOrder,
) -> Vec<u8> {
    let rows = available_rows(src.len(), stride, height);
    if rows <= 1 || row_bytes < 2 || stride == 0 {
        return src.to_vec();
    }

    let mut dst = pool::take_plane_writable(src.len());
    dst.copy_from_slice(src);

    let max_y = rows - 1;
    let aligned_row_bytes = row_bytes & !1;
    match mode {
        DeinterlaceMode::Off => {}
        DeinterlaceMode::Blend => {
            for y in 0..rows {
                let top = row_slice(src, stride, y.saturating_sub(1), aligned_row_bytes);
                let mid = row_slice(src, stride, y, aligned_row_bytes);
                let bot = row_slice(src, stride, (y + 1).min(max_y), aligned_row_bytes);
                let start = y * stride;
                let n = top.len().min(mid.len()).min(bot.len()) & !1;
                let out = &mut dst[start..start + n];
                let mut x = 0;
                while x < n {
                    let a = u16::from_le_bytes([top[x], top[x + 1]]) >> 6;
                    let b = u16::from_le_bytes([mid[x], mid[x + 1]]) >> 6;
                    let c = u16::from_le_bytes([bot[x], bot[x + 1]]) >> 6;
                    let v = ((u32::from(a) + 2 * u32::from(b) + u32::from(c) + 2) >> 2).min(0x03ff)
                        as u16;
                    let bytes = (v << 6).to_le_bytes();
                    out[x] = bytes[0];
                    out[x + 1] = bytes[1];
                    x += 2;
                }
            }
        }
        DeinterlaceMode::Bob => {
            for y in 0..rows {
                if is_kept_field(y, field_order) {
                    continue;
                }
                let (prev_y, next_y) = bob_neighbours(y, max_y);
                let top = row_slice(src, stride, prev_y, aligned_row_bytes);
                let bot = row_slice(src, stride, next_y, aligned_row_bytes);
                let start = y * stride;
                let dst_len = dst.len().saturating_sub(start).min(aligned_row_bytes);
                let n = top.len().min(bot.len()).min(dst_len) & !1;
                let out = &mut dst[start..start + n];
                let mut x = 0;
                while x < n {
                    let a = u16::from_le_bytes([top[x], top[x + 1]]) >> 6;
                    let b = u16::from_le_bytes([bot[x], bot[x + 1]]) >> 6;
                    let v = ((u32::from(a) + u32::from(b) + 1) >> 1).min(0x03ff) as u16;
                    let bytes = (v << 6).to_le_bytes();
                    out[x] = bytes[0];
                    out[x + 1] = bytes[1];
                    x += 2;
                }
            }
        }
    }

    dst
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ColorRange, ColorSpace, HdrMetadata, TransferFunction};

    fn make_nv12(width: u32, height: u32, y_stride: u32, uv_stride: u32) -> VideoFrame {
        let uv_h = height.div_ceil(2);
        VideoFrame {
            width,
            height,
            pts_secs: 12.5,
            format: PixelFormat::Nv12,
            color_space: ColorSpace::Bt709,
            transfer: TransferFunction::Sdr,
            color_range: ColorRange::Limited,
            hdr_metadata: HdrMetadata {
                max_cll: Some(400),
                max_fall: Some(150),
                mastering_max_luminance: Some(1000.0),
                mastering_min_luminance: Some(0.005),
                ..Default::default()
            },
            sar: (4, 3),
            rotation_deg: 90,
            y_plane: vec![0u8; y_stride as usize * height as usize],
            y_stride,
            uv_plane: vec![128u8; uv_stride as usize * uv_h as usize],
            uv_stride,
        }
    }

    fn make_p010(width: u32, height: u32, y_stride: u32, uv_stride: u32) -> VideoFrame {
        let uv_h = height.div_ceil(2);
        VideoFrame {
            width,
            height,
            pts_secs: 42.25,
            format: PixelFormat::P010,
            color_space: ColorSpace::Bt2020,
            transfer: TransferFunction::Pq,
            color_range: ColorRange::Limited,
            hdr_metadata: HdrMetadata {
                max_cll: Some(1000),
                max_fall: Some(300),
                mastering_max_luminance: Some(4000.0),
                mastering_min_luminance: Some(0.001),
                ..Default::default()
            },
            sar: (1, 1),
            rotation_deg: 180,
            y_plane: vec![0u8; y_stride as usize * height as usize],
            y_stride,
            uv_plane: vec![0u8; uv_stride as usize * uv_h as usize],
            uv_stride,
        }
    }

    fn write_p010_sample(plane: &mut [u8], stride: usize, x: usize, y: usize, val10: u16) {
        let idx = y * stride + x * 2;
        let bytes = (val10 << 6).to_le_bytes();
        plane[idx] = bytes[0];
        plane[idx + 1] = bytes[1];
    }

    fn read_p010_sample(plane: &[u8], stride: usize, x: usize, y: usize) -> u16 {
        let idx = y * stride + x * 2;
        u16::from_le_bytes([plane[idx], plane[idx + 1]])
    }

    #[test]
    fn off_mode_and_rgba8_pass_through_unchanged() {
        let mut nv12 = make_nv12(4, 4, 4, 4);
        nv12.y_plane.fill(200);
        let out_off = deinterlace_frame(&nv12, DeinterlaceMode::Off, FieldOrder::TopFieldFirst);
        assert_eq!(out_off, nv12);

        let rgba = VideoFrame {
            width: 2,
            height: 2,
            pts_secs: 3.0,
            format: PixelFormat::Rgba8,
            color_space: ColorSpace::Bt709,
            transfer: TransferFunction::Sdr,
            color_range: ColorRange::Full,
            hdr_metadata: HdrMetadata::default(),
            sar: (1, 1),
            rotation_deg: 0,
            y_plane: vec![
                10, 20, 30, 255, 200, 100, 50, 255, 0, 0, 0, 255, 255, 255, 255, 255,
            ],
            y_stride: 8,
            uv_plane: Vec::new(),
            uv_stride: 0,
        };
        let out_rgba = deinterlace_frame(&rgba, DeinterlaceMode::Blend, FieldOrder::TopFieldFirst);
        assert_eq!(out_rgba, rgba);
        let out_rgba_bob =
            deinterlace_frame(&rgba, DeinterlaceMode::Bob, FieldOrder::BottomFieldFirst);
        assert_eq!(out_rgba_bob, rgba);
    }

    #[test]
    fn blend_suppresses_combing_and_preserves_metadata() {
        let mut frame = make_nv12(4, 6, 8, 8);
        for y in 0..6 {
            let val = if y % 2 == 0 { 20u8 } else { 220u8 };
            for x in 0..4 {
                frame.y_plane[y * 8 + x] = val;
            }
            // Sentinel padding bytes must stay intact.
            for x in 4..8 {
                frame.y_plane[y * 8 + x] = 0xAB;
            }
        }

        let out = deinterlace_frame(&frame, DeinterlaceMode::Blend, FieldOrder::TopFieldFirst);
        assert_eq!(out.pts_secs, frame.pts_secs);
        assert_eq!(out.color_space, frame.color_space);
        assert_eq!(out.transfer, frame.transfer);
        assert_eq!(out.color_range, frame.color_range);
        assert_eq!(out.hdr_metadata, frame.hdr_metadata);
        assert_eq!(out.sar, frame.sar);
        assert_eq!(out.rotation_deg, frame.rotation_deg);
        assert_eq!(out.y_stride, 8);
        assert_eq!(out.uv_stride, 8);

        // Interior rows: (20 + 2*220 + 20 + 2)/4 == 120 and (220 + 2*20 + 220 + 2)/4 == 120.
        for y in 1..5 {
            for x in 0..4 {
                assert_eq!(out.y_plane[y * 8 + x], 120, "row {y} col {x}");
            }
        }
        // Clamped boundary rows: row 0 = (20 + 40 + 220 + 2)/4 = 70, row 5 = (20 + 440 + 220 + 2)/4 = 170.
        assert_eq!(out.y_plane[0], 70);
        assert_eq!(out.y_plane[5 * 8], 170);
        // Padding preserved.
        for y in 0..6 {
            assert_eq!(&out.y_plane[y * 8 + 4..y * 8 + 8], &[0xAB; 4]);
        }
    }

    #[test]
    fn progressive_flat_field_has_no_brightness_shift() {
        for val in [0u8, 16, 127, 128, 235, 255] {
            let mut frame = make_nv12(6, 6, 6, 6);
            frame.y_plane.fill(val);
            frame.uv_plane.fill(val);

            let blended =
                deinterlace_frame(&frame, DeinterlaceMode::Blend, FieldOrder::TopFieldFirst);
            assert!(blended.y_plane.iter().all(|&p| p == val));
            assert!(blended.uv_plane.iter().all(|&p| p == val));

            let bob_tff =
                deinterlace_frame(&frame, DeinterlaceMode::Bob, FieldOrder::TopFieldFirst);
            assert!(bob_tff.y_plane.iter().all(|&p| p == val));
            assert!(bob_tff.uv_plane.iter().all(|&p| p == val));

            let bob_bff =
                deinterlace_frame(&frame, DeinterlaceMode::Bob, FieldOrder::BottomFieldFirst);
            assert!(bob_bff.y_plane.iter().all(|&p| p == val));
            assert!(bob_bff.uv_plane.iter().all(|&p| p == val));
        }
    }

    #[test]
    fn bob_respects_top_and_bottom_field_order() {
        let mut frame = make_nv12(4, 5, 4, 4);
        let row_vals = [10u8, 200, 50, 240, 90];
        for (y, &v) in row_vals.iter().enumerate() {
            for x in 0..4 {
                frame.y_plane[y * 4 + x] = v;
            }
        }

        let tff = deinterlace_frame(&frame, DeinterlaceMode::Bob, FieldOrder::TopFieldFirst);
        // Kept even rows: 10, 50, 90. Interpolated odd rows: avg(10,50)=30, avg(50,90)=70.
        assert_eq!(tff.y_plane[0], 10);
        assert_eq!(tff.y_plane[4], 30);
        assert_eq!(tff.y_plane[8], 50);
        assert_eq!(tff.y_plane[12], 70);
        assert_eq!(tff.y_plane[16], 90);

        let bff = deinterlace_frame(&frame, DeinterlaceMode::Bob, FieldOrder::BottomFieldFirst);
        // Kept odd rows: 200, 240. Even rows: row0=200, row2=avg(200,240)=220, row4=240.
        assert_eq!(bff.y_plane[0], 200);
        assert_eq!(bff.y_plane[4], 200);
        assert_eq!(bff.y_plane[8], 220);
        assert_eq!(bff.y_plane[12], 240);
        assert_eq!(bff.y_plane[16], 240);
    }

    #[test]
    fn p010_ten_bit_blend_bob_and_flat_field() {
        let mut frame = make_p010(4, 6, 12, 12);
        for y in 0..6 {
            let luma10 = if y % 2 == 0 { 64u16 } else { 960u16 };
            for x in 0..4 {
                write_p010_sample(&mut frame.y_plane, 12, x, y, luma10);
            }
            // Padding byte sentinel.
            frame.y_plane[y * 12 + 8] = 0x5A;
        }
        // Alternating chroma rows (3 chroma rows for height 6): U=200/800, V=400/600.
        for cy in 0..3 {
            let (u10, v10) = if cy % 2 == 0 {
                (200u16, 400u16)
            } else {
                (800u16, 600u16)
            };
            for cx in 0..2 {
                write_p010_sample(&mut frame.uv_plane, 12, cx * 2, cy, u10);
                write_p010_sample(&mut frame.uv_plane, 12, cx * 2 + 1, cy, v10);
            }
        }

        let blended = deinterlace_frame(&frame, DeinterlaceMode::Blend, FieldOrder::TopFieldFirst);
        for y in 1..5 {
            for x in 0..4 {
                let raw = read_p010_sample(&blended.y_plane, 12, x, y);
                assert_eq!(raw & 0x003f, 0, "lower 6 bits must stay zero");
                assert_eq!(raw >> 6, 512, "row {y} col {x}");
            }
            assert_eq!(blended.y_plane[y * 12 + 8], 0x5A);
        }
        // Middle chroma row: (200 + 2*800 + 200 + 2)/4 = 500, (400 + 2*600 + 400 + 2)/4 = 500.
        assert_eq!(read_p010_sample(&blended.uv_plane, 12, 0, 1) >> 6, 500);
        assert_eq!(read_p010_sample(&blended.uv_plane, 12, 1, 1) >> 6, 500);

        let bob_tff = deinterlace_frame(&frame, DeinterlaceMode::Bob, FieldOrder::TopFieldFirst);
        assert_eq!(read_p010_sample(&bob_tff.y_plane, 12, 0, 0) >> 6, 64);
        assert_eq!(read_p010_sample(&bob_tff.y_plane, 12, 0, 1) >> 6, 64);
        assert_eq!(read_p010_sample(&bob_tff.y_plane, 12, 0, 2) >> 6, 64);

        let bob_bff = deinterlace_frame(&frame, DeinterlaceMode::Bob, FieldOrder::BottomFieldFirst);
        assert_eq!(read_p010_sample(&bob_bff.y_plane, 12, 0, 0) >> 6, 960);
        assert_eq!(read_p010_sample(&bob_bff.y_plane, 12, 0, 1) >> 6, 960);
        assert_eq!(read_p010_sample(&bob_bff.y_plane, 12, 0, 2) >> 6, 960);

        // Flat 10-bit field preserves every value without brightness shift.
        let mut flat = make_p010(3, 4, 8, 8);
        for val10 in [0u16, 64, 512, 940, 1023] {
            for y in 0..4 {
                for x in 0..3 {
                    write_p010_sample(&mut flat.y_plane, 8, x, y, val10);
                }
            }
            let out = deinterlace_frame(&flat, DeinterlaceMode::Blend, FieldOrder::TopFieldFirst);
            for y in 0..4 {
                for x in 0..3 {
                    assert_eq!(read_p010_sample(&out.y_plane, 8, x, y) >> 6, val10);
                }
            }
        }
    }

    #[test]
    fn degenerate_odd_and_tiny_frames_never_panic() {
        let cases = [
            // Zero dimensions and zero-length planes.
            (PixelFormat::Nv12, 0, 0, 0, 0, 0, 0),
            (PixelFormat::Nv12, 4, 0, 4, 4, 0, 0),
            (PixelFormat::Nv12, 0, 4, 0, 0, 0, 0),
            (PixelFormat::Nv12, 4, 4, 4, 4, 0, 0),
            // 1x1 and 1x3 odd dimensions.
            (PixelFormat::Nv12, 1, 1, 1, 2, 1, 2),
            (PixelFormat::Nv12, 1, 3, 1, 2, 3, 4),
            // Odd width & height with short truncated planes and zero strides.
            (PixelFormat::Nv12, 5, 5, 0, 0, 7, 3),
            (PixelFormat::P010, 0, 0, 0, 0, 0, 0),
            (PixelFormat::P010, 1, 1, 2, 4, 2, 4),
            (PixelFormat::P010, 3, 3, 6, 8, 9, 5), // odd byte lengths!
            (PixelFormat::P010, 5, 4, 0, 0, 11, 0),
        ];

        for (fmt, w, h, ys, uvs, y_len, uv_len) in cases {
            let frame = VideoFrame {
                width: w,
                height: h,
                pts_secs: 0.0,
                format: fmt,
                color_space: ColorSpace::Bt709,
                transfer: TransferFunction::Sdr,
                color_range: ColorRange::Limited,
                hdr_metadata: HdrMetadata::default(),
                sar: (1, 1),
                rotation_deg: 0,
                y_plane: vec![128u8; y_len],
                y_stride: ys,
                uv_plane: vec![128u8; uv_len],
                uv_stride: uvs,
            };
            for mode in [
                DeinterlaceMode::Off,
                DeinterlaceMode::Blend,
                DeinterlaceMode::Bob,
            ] {
                for order in [FieldOrder::TopFieldFirst, FieldOrder::BottomFieldFirst] {
                    let out = deinterlace_frame(&frame, mode, order);
                    assert_eq!(out.width, w);
                    assert_eq!(out.height, h);
                    assert_eq!(out.y_plane.len(), y_len);
                    assert_eq!(out.uv_plane.len(), uv_len);
                }
            }
        }
    }
}
