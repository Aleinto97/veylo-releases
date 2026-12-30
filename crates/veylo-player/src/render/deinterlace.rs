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
//! tiny dimensions, padded strides (a stride of 0 means tightly packed rows),
//! and short/empty planes are handled safely without panicking.
//! [`deinterlace_in_place`] filters a frame's own planes (no copy);
//! [`deinterlace_frame`] returns a filtered copy.
//!
//! Zero-copy (GPU) frames are deinterlaced by the renderer instead: the
//! engine marks them ([`crate::ZeroCopyFrame::deinterlace`]) and the GL
//! renderer rebuilds each field at field rate.
//!
//! [`DeinterlaceMode::Auto`] asks two questions. [`interlace_hint`]: may the
//! stream be interlaced at all (nothing is measured on one that may not)?
//! Then, as films are sent in interlaced streams too, [`CombMeter`]: does
//! this picture show the comb lines of two moments woven together?

use crate::bitstream::h264::{ParsedNal, Sps, NAL_SPS};
use crate::bitstream::TrackUnits;
use crate::swdec::{mpeg2, mpeg4, vc1};
use crate::{PixelFormat, VideoCodec, VideoFrame, VideoTrackInfo};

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
    /// [`Bob`](Self::Bob), only on pictures seen to be interlaced (see
    /// [`interlace_hint`] and [`CombMeter`]). Zero-copy pictures cannot be
    /// looked at and pass through.
    Auto,
}

/// Whether a stream of `codec` says that it may hold fields.
pub fn tells_fields(codec: &VideoCodec) -> bool {
    *codec == VideoCodec::H264 || older_headers(codec).is_some()
}
/// Reads it out of the headers in a piece of a stream, if they are there.
type HasFields = fn(&[u8]) -> Option<bool>;
/// The one for `codec`, where it is one of the older formats.
fn older_headers(codec: &VideoCodec) -> Option<HasFields> {
    if mpeg2::is_mpeg2(codec) {
        return Some(mpeg2::has_fields);
    }
    if vc1::is_vc1(codec) {
        return Some(vc1::has_fields);
    }
    mpeg4::is_mpeg4(codec).then_some(mpeg4::has_fields)
}

/// The field order of an interlaced `track`, when its codec configuration
/// says it is interlaced: H.264 with `frame_mbs_only_flag` = 0 (field or
/// MBAFF coding), MPEG-2 with `progressive_sequence` = 0, MPEG-4 and VC-1
/// with `interlaced` = 1. H.264 carries no field order outside picture timing SEI,
/// so top field first, the broadcast HD default, is assumed. `None` for
/// progressive streams and whatever cannot be told.
pub fn interlace_hint(track: &VideoTrackInfo) -> Option<FieldOrder> {
    if !tells_fields(&track.codec) || track.extra_data.is_empty() {
        return None;
    }
    if let Some(has_fields) = older_headers(&track.codec) {
        let fields = has_fields(&track.extra_data) == Some(true);
        return fields.then_some(FieldOrder::TopFieldFirst);
    }
    let units = TrackUnits::of(track).ok()?;
    let interlaced = units.nals.iter().any(|nal| codes_fields(nal) == Some(true));
    interlaced.then_some(FieldOrder::TopFieldFirst)
}

/// [`interlace_hint`] from an access unit of such a stream, for those without
/// a configuration record (MPEG-TS). `None`: it has no SPS, nor what MPEG-2
/// and MPEG-4 have for one.
pub fn interlace_hint_in_band(
    codec: &VideoCodec,
    access_unit: &[u8],
) -> Option<Option<FieldOrder>> {
    if let Some(has_fields) = older_headers(codec) {
        let fields = has_fields(access_unit)?;
        return Some(fields.then_some(FieldOrder::TopFieldFirst));
    }
    let mut hint = None;
    crate::bitstream::for_each_annexb_nal(access_unit, |nal| {
        if hint.is_none() && nal.first().is_some_and(|b| b & 0x1f == 7) {
            hint = codes_fields(nal).map(|fields| fields.then_some(FieldOrder::TopFieldFirst));
        }
    });
    hint
}

/// Whether an H.264 SPS lets pictures be coded as fields; `None` for other
/// units.
fn codes_fields(nal: &[u8]) -> Option<bool> {
    let nal = ParsedNal::new(nal).ok()?;
    let sps = (nal.header.nal_unit_type == NAL_SPS).then_some(&nal.rbsp)?;
    Some(!Sps::parse(sps).ok()?.frame_mbs_only_flag)
}

/// Tells pictures that weave two moments together (interlaced video) from
/// progressive ones, whatever the stream says: where something moved, rows
/// alternate between the two moments. Progressive pictures do not alternate
/// row by row over a whole block, not even noise or fine patterns, which
/// alternate as much at twice the distance.
#[derive(Debug, Default)]
pub struct CombMeter {
    /// Pictures still taken as interlaced since the last one that showed it:
    /// a moment without movement does not switch the filter off and on.
    hold: u32,
}

impl CombMeter {
    /// Side of a block: samples across, and rows looked at (one in three, so
    /// both fields take turns).
    const BLOCK: usize = 32;
    const ROWS: usize = 16;
    /// By how much a row must differ from both of its neighbours.
    const STEP: u8 = 24;
    /// Combed blocks that make an interlaced picture.
    const BLOCKS: usize = 5;
    const HOLD: u32 = 50;

    /// Whether `frame`, the next picture of the stream, is interlaced. 8-bit
    /// pictures only (interlaced video is).
    pub fn interlaced(&mut self, frame: &VideoFrame) -> bool {
        if frame.format == PixelFormat::Nv12 && Self::combed_blocks(frame) >= Self::BLOCKS {
            self.hold = Self::HOLD;
        } else {
            self.hold = self.hold.saturating_sub(1);
        }
        self.hold > 0
    }

    fn combed_blocks(frame: &VideoFrame) -> usize {
        let width = frame.width as usize;
        let stride = match frame.y_stride as usize {
            0 => width,
            stride => stride,
        };
        let rows = available_rows(frame.y_plane.len(), stride, frame.height as usize);
        let across = width / Self::BLOCK;
        if across == 0 || stride < width {
            return 0;
        }
        let row = |y: usize| frame.y_plane.get(y * stride..).unwrap_or_default();
        let mut woven = vec![0u32; across];
        let mut in_field = vec![0u32; across];
        let (mut combed, mut seen) = (0, 0);
        // The last rows may be cut short: the first missing one ends it.
        for y in (4..rows.saturating_sub(5)).step_by(3) {
            let near = [row(y - 2), row(y - 1), row(y), row(y + 1), row(y + 2)];
            let far = [row(y - 4), row(y - 2), row(y), row(y + 2), row(y + 4)];
            Self::count_alternating(near, &mut woven);
            Self::count_alternating(far, &mut in_field);
            seen += 1;
            if seen == Self::ROWS {
                let samples = (Self::ROWS * Self::BLOCK) as u32;
                combed += woven
                    .iter()
                    .zip(&in_field)
                    .filter(|&(&w, &f)| w * 5 >= samples && w > 4 * f)
                    .count();
                woven.fill(0);
                in_field.fill(0);
                seen = 0;
            }
        }
        combed
    }

    /// Adds, per block, the samples of the middle row where rows 1, 3 and 5
    /// all lie above or all below rows 2 and 4.
    fn count_alternating(rows: [&[u8]; 5], blocks: &mut [u32]) {
        let mut chunks = rows.map(|r| r.chunks_exact(Self::BLOCK));
        for count in blocks {
            let [Some(a), Some(b), Some(c), Some(d), Some(e)] =
                chunks.each_mut().map(Iterator::next)
            else {
                return;
            };
            let mut n = 0u8;
            for x in 0..Self::BLOCK {
                let (low, high) = (a[x].min(c[x]).min(e[x]), a[x].max(c[x]).max(e[x]));
                let (other_low, other_high) = (b[x].min(d[x]), b[x].max(d[x]));
                n += u8::from(
                    (low > other_high.saturating_add(Self::STEP))
                        | (other_low > high.saturating_add(Self::STEP)),
                );
            }
            *count += u32::from(n);
        }
    }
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

/// Deinterlace `frame` according to `mode` and `field_order`, returning a
/// filtered copy (see [`deinterlace_in_place`]).
///
/// Preserves `pts_secs`, colour space, transfer function, colour range, HDR
/// metadata, sample aspect ratio, display rotation, chroma location and
/// plane strides. `RGBA8` frames and [`DeinterlaceMode::Off`] are returned
/// cloned unchanged.
pub fn deinterlace_frame(
    frame: &VideoFrame,
    mode: DeinterlaceMode,
    field_order: FieldOrder,
) -> VideoFrame {
    let mut out = frame.clone();
    deinterlace_in_place(&mut out, mode, field_order);
    out
}

/// Deinterlace `frame`'s own planes according to `mode` and `field_order`:
/// one pass over the rows it changes, with a row or two of scratch, and no
/// plane copy. `RGBA8` frames and [`DeinterlaceMode::Off`] are left alone.
pub fn deinterlace_in_place(
    frame: &mut VideoFrame,
    mode: DeinterlaceMode,
    field_order: FieldOrder,
) {
    if mode == DeinterlaceMode::Off
        || frame.format == PixelFormat::Rgba8
        || frame.width == 0
        || frame.height <= 1
    {
        return;
    }
    let (wide, bps) = match frame.format {
        PixelFormat::P010 => (true, 2usize),
        _ => (false, 1usize),
    };
    let y_row_bytes = (frame.width as usize).saturating_mul(bps);
    let uv_row_bytes = (frame.width.div_ceil(2) as usize).saturating_mul(2 * bps);
    let (y_h, uv_h) = (frame.height as usize, frame.height.div_ceil(2) as usize);
    let (y_stride, uv_stride) = (frame.y_stride as usize, frame.uv_stride as usize);
    deinterlace_plane(
        &mut frame.y_plane,
        y_stride,
        y_row_bytes,
        y_h,
        mode,
        field_order,
        wide,
    );
    deinterlace_plane(
        &mut frame.uv_plane,
        uv_stride,
        uv_row_bytes,
        uv_h,
        mode,
        field_order,
        wide,
    );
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

/// Whether row `y` belongs to the kept field for `field_order`.
#[inline]
fn is_kept_field(y: usize, field_order: FieldOrder) -> bool {
    match field_order {
        FieldOrder::TopFieldFirst => y.is_multiple_of(2),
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

/// One P010 sample's 10-bit code (the value sits in the top 10 bits).
#[inline]
fn code10(s: &[u8], x: usize) -> u32 {
    u32::from(u16::from_le_bytes([s[x], s[x + 1]]) >> 6)
}

#[inline]
fn put10(out: &mut [u8], x: usize, v: u32) {
    let bytes = ((v.min(0x03ff) as u16) << 6).to_le_bytes();
    out[x] = bytes[0];
    out[x + 1] = bytes[1];
}

/// `out = [1, 2, 1] / 4` of rows `a`, `b`, `c` (8-bit, or P010 when `wide`).
fn blend_row(out: &mut [u8], a: &[u8], b: &[u8], c: &[u8], wide: bool) {
    let n = out.len().min(a.len()).min(b.len()).min(c.len());
    if wide {
        for x in (0..n & !1).step_by(2) {
            put10(
                out,
                x,
                (code10(a, x) + 2 * code10(b, x) + code10(c, x) + 2) >> 2,
            );
        }
    } else {
        for x in 0..n {
            out[x] = ((u32::from(a[x]) + 2 * u32::from(b[x]) + u32::from(c[x]) + 2) >> 2) as u8;
        }
    }
}

/// `out = (a + b) / 2`, rounded (8-bit, or P010 when `wide`).
fn average_row(out: &mut [u8], a: &[u8], b: &[u8], wide: bool) {
    let n = out.len().min(a.len()).min(b.len());
    if wide {
        for x in (0..n & !1).step_by(2) {
            put10(out, x, (code10(a, x) + code10(b, x) + 1) >> 1);
        }
    } else {
        for x in 0..n {
            out[x] = ((u32::from(a[x]) + u32::from(b[x]) + 1) >> 1) as u8;
        }
    }
}

/// Deinterlace one plane in place: NV12 / P010 luma or interleaved
/// chroma, `row_bytes` of samples per row every `stride` bytes (0: tightly
/// packed), P010 when `wide`. Rows the plane holds only part of are
/// filtered as far as they go; stride padding is never touched.
fn deinterlace_plane(
    buf: &mut [u8],
    stride: usize,
    row_bytes: usize,
    height: usize,
    mode: DeinterlaceMode,
    field_order: FieldOrder,
    wide: bool,
) {
    let row_bytes = if wide { row_bytes & !1 } else { row_bytes };
    // A zero stride means rows follow each other with no padding.
    let stride = if stride == 0 { row_bytes } else { stride };
    let rows = available_rows(buf.len(), stride, height);
    if rows <= 1 || row_bytes == 0 || stride < row_bytes {
        return;
    }
    let max_y = rows - 1;
    let span = |len: usize, y: usize| y * stride..(y * stride + row_bytes).min(len);
    match mode {
        DeinterlaceMode::Off => {}
        DeinterlaceMode::Blend => {
            // Each output row needs the original rows above and below: keep
            // the original of the row above (and of this one) aside, the
            // row below is still untouched.
            let mut above = buf[span(buf.len(), 0)].to_vec();
            let mut this = Vec::with_capacity(row_bytes);
            for y in 0..rows {
                this.clear();
                this.extend_from_slice(&buf[span(buf.len(), y)]);
                let below_y = (y + 1).min(max_y);
                let out = span(buf.len(), y);
                if below_y == y {
                    blend_row(&mut buf[out], &above, &this, &this, wide);
                } else {
                    let (head, tail) = buf.split_at_mut(below_y * stride);
                    let below = &tail[..row_bytes.min(tail.len())];
                    blend_row(&mut head[out], &above, &this, below, wide);
                }
                std::mem::swap(&mut above, &mut this);
            }
        }
        DeinterlaceMode::Bob | DeinterlaceMode::Auto => {
            // Missing rows come from kept rows only, which are never
            // written: a scratch row per output is all it takes.
            let mut scratch = vec![0u8; row_bytes];
            for y in 0..rows {
                if is_kept_field(y, field_order) {
                    continue;
                }
                let (prev, next) = bob_neighbours(y, max_y);
                let (prev, next) = (span(buf.len(), prev), span(buf.len(), next));
                let n = span(buf.len(), y).len().min(prev.len()).min(next.len());
                average_row(&mut scratch[..n], &buf[prev], &buf[next], wide);
                let start = y * stride;
                buf[start..start + n].copy_from_slice(&scratch[..n]);
            }
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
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
            chroma_location: crate::ChromaLocation::default(),
            dovi: None,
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
            chroma_location: crate::ChromaLocation::default(),
            dovi: None,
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
            chroma_location: crate::ChromaLocation::default(),
            dovi: None,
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
                chroma_location: crate::ChromaLocation::default(),
                dovi: None,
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

    /// A 640x480 picture of a textured backdrop moving right 12 samples a
    /// frame: its odd rows `woven` half a frame later, as a camera does, or
    /// all rows of the same moment.
    fn moving(frame: usize, woven: bool) -> VideoFrame {
        let (w, h) = (640usize, 480usize);
        let mut picture = make_nv12(w as u32, h as u32, w as u32, w as u32);
        for (y, row) in picture.y_plane.chunks_exact_mut(w).enumerate() {
            let moved = 12 * frame + if woven && y % 2 == 1 { 6 } else { 0 };
            for (x, p) in row.iter_mut().enumerate() {
                let (u, v) = ((x + 4096 - moved) / 9, y / 11);
                *p = 40 + ((u * 37 + v * 91) % 160) as u8;
            }
        }
        picture
    }

    #[test]
    fn comb_lines_tell_interlaced_pictures_from_progressive_ones() {
        let mut meter = CombMeter::default();
        for i in 0..5 {
            assert!(!meter.interlaced(&moving(i, false)), "progressive {i}");
        }
        assert!(meter.interlaced(&moving(5, true)), "two moments woven");
        // A still moment of the same programme stays with the filter for a while.
        assert!(meter.interlaced(&moving(6, false)));
        for i in 0..CombMeter::HOLD as usize {
            meter.interlaced(&moving(i, false));
        }
        assert!(!meter.interlaced(&moving(0, false)), "a film again");

        // Noise alternates too, but as much within a field.
        let mut noisy = moving(0, false);
        let mut seed = 1u32;
        for p in &mut noisy.y_plane {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            *p = p.saturating_add((seed >> 26) as u8);
        }
        assert!(!CombMeter::default().interlaced(&noisy), "noise");
        // Nothing to measure: no panic, no filter.
        for (w, h) in [(0, 0), (16, 480), (640, 4), (640, 480)] {
            let mut odd = moving(0, true);
            (odd.width, odd.height) = (w, h);
            odd.y_plane.truncate(640 * 8 + 3);
            assert!(!CombMeter::default().interlaced(&odd));
        }
    }

    /// An avcC record around one Baseline SPS (32x16, POC type 2) whose
    /// `frame_mbs_only_flag` is `progressive`.
    pub(crate) fn avcc(progressive: bool) -> Vec<u8> {
        let tail: &[u8] = if progressive {
            &[0xDA, 0x2E, 0x40]
        } else {
            // frame_mbs_only_flag 0, mb_adaptive_frame_field_flag 0.
            &[0xDA, 0x29, 0x20]
        };
        let mut sps = vec![0x67, 66, 0, 30];
        sps.extend_from_slice(tail);
        let mut out = vec![1, 66, 0, 30, 0xFF, 0xE1];
        out.extend_from_slice(&(sps.len() as u16).to_be_bytes());
        out.extend_from_slice(&sps);
        out.extend_from_slice(&[1, 0, 2, 0x68, 0xCE]);
        out
    }

    #[test]
    fn interlace_hint_reads_the_h264_sps() {
        let mut track = VideoTrackInfo {
            track_id: 1,
            codec: VideoCodec::H264,
            width: 32,
            height: 32,
            fps: 25.0,
            timescale: 90_000,
            duration_secs: 1.0,
            extra_data: avcc(false),
            nal_length_size: 4,
            color_space: None,
            color_range: None,
            transfer: None,
            hdr_metadata: HdrMetadata::default(),
            sar: (1, 1),
            rotation_deg: 0,
            dolby_vision_profile: None,
            dolby_vision_base: None,
        };
        assert_eq!(interlace_hint(&track), Some(FieldOrder::TopFieldFirst));
        track.extra_data = avcc(true);
        assert_eq!(interlace_hint(&track), None);
        track.extra_data.clear();
        assert_eq!(interlace_hint(&track), None);
        // MPEG-TS: the SPS is in the first access unit.
        for (progressive, want) in [(true, None), (false, Some(FieldOrder::TopFieldFirst))] {
            let record = avcc(progressive);
            let mut unit = vec![0, 0, 0, 1, 9, 0x10, 0, 0, 0, 1];
            unit.extend_from_slice(&record[8..15]);
            unit.extend_from_slice(&[0, 0, 1, 0x65, 0x88]);
            assert_eq!(interlace_hint_in_band(&track.codec, &unit), Some(want));
        }
        let none = interlace_hint_in_band(&track.codec, &[0, 0, 0, 1, 0x65, 0x88]);
        assert_eq!(none, None);
        // MPEG-2: a sequence header and its extension, whose 13th bit says it.
        let mpeg2 = VideoCodec::Unknown("mpeg2".into());
        for (bit, want) in [(8, None), (0, Some(FieldOrder::TopFieldFirst))] {
            let mut unit = vec![0, 0, 1, 0xB3, 45, 2, 0x40, 0x33, 0xFF, 0xFF, 0xE0, 0x18];
            unit.extend([0, 0, 1, 0xB5, 0x14, 0x82 | bit, 0, 1, 0, 0]);
            assert_eq!(interlace_hint_in_band(&mpeg2, &unit), Some(want));
            track.codec = mpeg2.clone();
            track.extra_data = unit;
            assert_eq!(interlace_hint(&track), want);
        }
        assert_eq!(
            interlace_hint_in_band(&mpeg2, &[0, 0, 1, 1, 0x0B, 0xFC]),
            None
        );
        // MPEG-4: its layer header, after how large its pictures are.
        track.codec = VideoCodec::Unknown("mpeg4".into());
        for (bit, want) in [(0, None), (0x40, Some(FieldOrder::TopFieldFirst))] {
            let unit = vec![
                0,
                0,
                1,
                0x20,
                0,
                4,
                0x40,
                0,
                0xA8,
                0x9C,
                0x21,
                0x50,
                0xA3 | bit,
                0,
            ];
            assert_eq!(interlace_hint_in_band(&track.codec, &unit), Some(want));
            track.extra_data = unit;
            assert_eq!(interlace_hint(&track), want);
        }
        track.codec = VideoCodec::Hevc;
        assert_eq!(interlace_hint(&track), None);
    }

    #[test]
    fn in_place_matches_the_copy_and_zero_stride_means_packed() {
        let mut frame = make_nv12(4, 6, 0, 0);
        // Tightly packed (stride 0): rows of 4 luma / 4 chroma bytes.
        frame.y_plane = (0..24u8)
            .map(|i| if (i / 4) % 2 == 0 { 20 } else { 220 })
            .collect();
        frame.uv_plane = vec![128; 12];
        let copy = deinterlace_frame(&frame, DeinterlaceMode::Bob, FieldOrder::TopFieldFirst);
        // The odd rows were rebuilt from the even ones (no longer 220).
        assert!(
            copy.y_plane[4..8].iter().all(|&v| v == 20),
            "{:?}",
            copy.y_plane
        );
        let mut in_place = frame.clone();
        deinterlace_in_place(
            &mut in_place,
            DeinterlaceMode::Bob,
            FieldOrder::TopFieldFirst,
        );
        assert_eq!(in_place, copy);
        // Blend in place equals the out-of-place filter on a padded frame.
        let mut padded = make_nv12(4, 6, 8, 8);
        for (i, v) in padded.y_plane.iter_mut().enumerate() {
            *v = ((i * 37) % 251) as u8;
        }
        let copy = deinterlace_frame(&padded, DeinterlaceMode::Blend, FieldOrder::TopFieldFirst);
        let mut in_place = padded.clone();
        deinterlace_in_place(
            &mut in_place,
            DeinterlaceMode::Blend,
            FieldOrder::TopFieldFirst,
        );
        assert_eq!(in_place, copy);
        // Stride padding is left alone.
        for y in 0..6 {
            assert_eq!(
                in_place.y_plane[y * 8 + 4..y * 8 + 8],
                padded.y_plane[y * 8 + 4..y * 8 + 8]
            );
        }
        // Row 1 is [1, 2, 1] / 4 of the original rows 0..=2.
        let orig = |y: usize, x: usize| u32::from(padded.y_plane[y * 8 + x]);
        let want = ((orig(0, 1) + 2 * orig(1, 1) + orig(2, 1) + 2) >> 2) as u8;
        assert_eq!(in_place.y_plane[8 + 1], want);
    }
}
