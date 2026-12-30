//! Pictures as the renderer takes them: a plane of luma, and one of chroma in pairs.

use crate::bitstream::PictureColor;
use crate::{ColorRange, ColorSpace, PixelFormat, VideoFrame};

/// A picture packed into one of [`VideoFrame`]'s layouts. Planes that are
/// dropped without becoming a [`VideoFrame`] go back to [`crate::pool`].
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Packed {
    pub format: PixelFormat,
    pub y_plane: Vec<u8>,
    pub y_stride: u32,
    pub uv_plane: Vec<u8>,
    pub uv_stride: u32,
}

impl Packed {
    /// Move the planes out (the struct is left with empty planes).
    pub(crate) fn take_planes(&mut self) -> (Vec<u8>, Vec<u8>) {
        (
            std::mem::take(&mut self.y_plane),
            std::mem::take(&mut self.uv_plane),
        )
    }
}

impl Drop for Packed {
    fn drop(&mut self) {
        crate::pool::recycle_plane(std::mem::take(&mut self.y_plane));
        crate::pool::recycle_plane(std::mem::take(&mut self.uv_plane));
    }
}

/// Assemble a [`VideoFrame`] from a packed picture.
pub(super) fn make_frame(
    mut packed: Packed,
    width: u32,
    height: u32,
    pts_secs: f64,
    color: PictureColor,
) -> VideoFrame {
    let (y_plane, uv_plane) = packed.take_planes();
    VideoFrame {
        width,
        height,
        pts_secs,
        format: packed.format,
        color_space: color.color_space,
        transfer: color.transfer,
        color_range: color.color_range,
        hdr_metadata: color.hdr_metadata,
        sar: color.sar,
        rotation_deg: color.rotation_deg,
        y_plane,
        y_stride: packed.y_stride,
        uv_plane,
        uv_stride: packed.uv_stride,
        chroma_location: color.chroma_location,
        dovi: None,
    }
}

/// Luma and chroma of what a stream has as green, blue and red: by the matrix the screen turns them back with.
/// (In 14 bits after the point, which leaves room for samples of 16.)
pub(crate) struct FromRgb {
    /// How much of luma is red, and how much blue.
    red: i32,
    blue: i32,
    /// What the difference of blue and of red to luma is multiplied by.
    far: [i32; 2],
    middle: i32,
    top: i32,
}
impl FromRgb {
    pub fn new(color: &PictureColor, depth: u32) -> Self {
        let (red, blue) = match color.color_space {
            ColorSpace::Bt601 => (0.299, 0.114),
            ColorSpace::Bt2020 => (0.2627, 0.0593),
            _ => (0.2126, 0.0722),
        };
        // (Of the smaller range, chroma has 224 steps where luma has 219.)
        let more = match color.color_range {
            ColorRange::Limited => 224.0 / 219.0,
            ColorRange::Full => 1.0,
        };
        let whole = |v: f64| (v * 16384.0).round() as i32;
        Self {
            red: whole(red),
            blue: whole(blue),
            far: [blue, red].map(|own| whole(more / (2.0 * (1.0 - own)))),
            middle: 1 << (depth - 1),
            top: (1 << depth) - 1,
        }
    }
    #[inline(always)]
    pub fn turn(&self, green: i32, blue: i32, red: i32) -> [i32; 3] {
        const HALF: i32 = 1 << 13;
        let own = 16384 - self.red - self.blue;
        let luma = (self.red * red + own * green + self.blue * blue + HALF) >> 14;
        let far = |v: i32, by: i32| {
            (((v - luma) * by + HALF) >> 14)
                .saturating_add(self.middle)
                .clamp(0, self.top)
        };
        [luma, far(blue, self.far[0]), far(red, self.far[1])]
    }
}

/// A picture of 8 bits in three planes, each with how far its lines are apart, in two without room between
/// their lines.
// (Only Android's decoders hand out such lines; the tests use it everywhere.)
#[cfg_attr(not(target_os = "android"), allow(dead_code))]
pub(crate) fn i420_to_nv12(
    width: usize,
    height: usize,
    y: (&[u8], usize),
    u: (&[u8], usize),
    v: (&[u8], usize),
) -> (Vec<u8>, Vec<u8>) {
    let pairs = width.div_ceil(2);
    let mut luma = crate::pool::take_plane_empty(width * height);
    for line in 0..height {
        luma.extend_from_slice(&y.0[line * y.1..][..width]);
    }
    let mut chroma = crate::pool::take_plane_writable(pairs * 2 * height.div_ceil(2));
    for (line, out) in chroma.chunks_exact_mut((pairs * 2).max(1)).enumerate() {
        interleave_row_8(
            out,
            &u.0[line * u.1..][..pairs],
            &v.0[line * v.1..][..pairs],
        );
    }
    (luma, chroma)
}

/// Interleave one row of 8-bit U and V into NV12 `UVUV...` (as many pairs
/// as the shortest of `out / 2`, `u` and `v` holds).
#[inline]
pub(crate) fn interleave_row_8(out: &mut [u8], u: &[u8], v: &[u8]) {
    let n = (out.len() / 2).min(u.len()).min(v.len());
    let done = simd::interleave_8(&mut out[..2 * n], &u[..n], &v[..n]);
    for ((o, &u), &v) in out[2 * done..2 * n]
        .chunks_exact_mut(2)
        .zip(&u[done..n])
        .zip(&v[done..n])
    {
        o[0] = u;
        o[1] = v;
    }
}

/// Shift one row of 16-bit LE samples into the upper bits.
// (Only Android's decoders hand out such lines; the tests use it everywhere.)
#[cfg_attr(not(target_os = "android"), allow(dead_code))]
#[inline]
pub(crate) fn shift_row_16(out: &mut [u8], src: &[u8], shift: u32) {
    let n = (out.len() / 2).min(src.len() / 2);
    let done = if shift < 16 {
        simd::shift_16(&mut out[..2 * n], &src[..2 * n], shift)
    } else {
        0
    };
    for (o, s) in out[2 * done..2 * n]
        .chunks_exact_mut(2)
        .zip(src[2 * done..2 * n].chunks_exact(2))
    {
        let v = u16::from_le_bytes([s[0], s[1]]) << shift;
        o.copy_from_slice(&v.to_le_bytes());
    }
}

/// Interleave one row of 16-bit LE U and V into P010 pairs, shifted up.
// (Only Android's decoders hand out such lines; the tests use it everywhere.)
#[cfg_attr(not(target_os = "android"), allow(dead_code))]
#[inline]
pub(crate) fn interleave_row_16(out: &mut [u8], u: &[u8], v: &[u8], shift: u32) {
    let n = (out.len() / 4).min(u.len() / 2).min(v.len() / 2);
    let done = if shift < 16 {
        simd::interleave_16(&mut out[..4 * n], &u[..2 * n], &v[..2 * n], shift)
    } else {
        0
    };
    for ((o, u), v) in out[4 * done..4 * n]
        .chunks_exact_mut(4)
        .zip(u[2 * done..2 * n].chunks_exact(2))
        .zip(v[2 * done..2 * n].chunks_exact(2))
    {
        let u = u16::from_le_bytes([u[0], u[1]]) << shift;
        let v = u16::from_le_bytes([v[0], v[1]]) << shift;
        o[..2].copy_from_slice(&u.to_le_bytes());
        o[2..].copy_from_slice(&v.to_le_bytes());
    }
}

/// Swap the two bytes of every pair: an 8-bit NV21 (`VUVU...`) chroma row
/// to NV12 (`UVUV...`), for as many whole pairs as both slices hold.
// (Only Android's decoders hand out such lines; the tests use it everywhere.)
#[cfg_attr(not(target_os = "android"), allow(dead_code))]
#[inline]
pub(crate) fn swap_pairs_row_8(out: &mut [u8], src: &[u8]) {
    let n = out.len().min(src.len()) / 2;
    let done = simd::swap_pairs_8(&mut out[..2 * n], &src[..2 * n]);
    for (o, s) in out[2 * done..2 * n]
        .chunks_exact_mut(2)
        .zip(src[2 * done..2 * n].chunks_exact(2))
    {
        let w = u16::from_ne_bytes([s[0], s[1]]).swap_bytes();
        o.copy_from_slice(&w.to_ne_bytes());
    }
}

/// Vector bodies of the row packers. Each takes exactly-sized slices,
/// handles whole 16-byte blocks and returns how many samples (pairs for
/// the interleavers) it wrote; the caller finishes the tail in scalar
/// code. Unaligned loads and stores only, so any slice offset is fine.
#[cfg(all(target_arch = "aarch64", target_endian = "little"))]
mod simd {
    use std::arch::aarch64::*;

    /// `out.len() == 2 * u.len() == 2 * v.len()`.
    #[inline]
    pub(super) fn interleave_8(out: &mut [u8], u: &[u8], v: &[u8]) -> usize {
        let blocks = u.len() / 16;
        let (o, u, v) = (out.as_mut_ptr(), u.as_ptr(), v.as_ptr());
        for i in 0..blocks {
            // SAFETY: NEON is part of the aarch64 baseline. Block `i`
            // reads u/v[16i..16i + 16] and writes out[32i..32i + 32], all
            // inside the slices (`i < len / 16`).
            unsafe {
                let a = vld1q_u8(u.add(16 * i));
                let b = vld1q_u8(v.add(16 * i));
                vst2q_u8(o.add(32 * i), uint8x16x2_t(a, b));
            }
        }
        blocks * 16
    }

    /// `out.len() == src.len()`, even; `shift < 16`.
    #[inline]
    #[cfg_attr(not(target_os = "android"), allow(dead_code))]
    pub(super) fn shift_16(out: &mut [u8], src: &[u8], shift: u32) -> usize {
        let blocks = src.len() / 16;
        let (o, s) = (out.as_mut_ptr(), src.as_ptr());
        // SAFETY: NEON is baseline; register-only.
        let by = unsafe { vdupq_n_s16(shift as i16) };
        for i in 0..blocks {
            // SAFETY: block `i` covers bytes 16i..16i + 16 of both slices.
            // Byte loads/stores keep it alignment-free; lanes are LE u16.
            unsafe {
                let x = vreinterpretq_u16_u8(vld1q_u8(s.add(16 * i)));
                vst1q_u8(o.add(16 * i), vreinterpretq_u8_u16(vshlq_u16(x, by)));
            }
        }
        blocks * 8
    }

    /// `out.len() == 2 * u.len() == 2 * v.len()`, `u` even; `shift < 16`.
    #[inline]
    #[cfg_attr(not(target_os = "android"), allow(dead_code))]
    pub(super) fn interleave_16(out: &mut [u8], u: &[u8], v: &[u8], shift: u32) -> usize {
        let blocks = u.len() / 16;
        let (o, u, v) = (out.as_mut_ptr(), u.as_ptr(), v.as_ptr());
        // SAFETY: NEON is baseline; register-only.
        let by = unsafe { vdupq_n_s16(shift as i16) };
        for i in 0..blocks {
            // SAFETY: block `i` reads u/v[16i..16i + 16] (8 samples) and
            // writes out[32i..32i + 32] (8 pairs), all in bounds.
            unsafe {
                let a = vshlq_u16(vreinterpretq_u16_u8(vld1q_u8(u.add(16 * i))), by);
                let b = vshlq_u16(vreinterpretq_u16_u8(vld1q_u8(v.add(16 * i))), by);
                vst1q_u8(o.add(32 * i), vreinterpretq_u8_u16(vzip1q_u16(a, b)));
                vst1q_u8(o.add(32 * i + 16), vreinterpretq_u8_u16(vzip2q_u16(a, b)));
            }
        }
        blocks * 8
    }

    /// `out.len() == src.len()`, even. Returns the pairs swapped.
    #[inline]
    #[cfg_attr(not(target_os = "android"), allow(dead_code))]
    pub(super) fn swap_pairs_8(out: &mut [u8], src: &[u8]) -> usize {
        let blocks = src.len() / 16;
        let (o, s) = (out.as_mut_ptr(), src.as_ptr());
        for i in 0..blocks {
            // SAFETY: NEON is baseline; block `i` covers bytes
            // 16i..16i + 16 of both slices.
            unsafe { vst1q_u8(o.add(16 * i), vrev16q_u8(vld1q_u8(s.add(16 * i)))) };
        }
        blocks * 8
    }
}

#[cfg(target_arch = "x86_64")]
mod simd {
    use std::arch::x86_64::*;

    /// AVX2 is detected at run time (std caches the answer).
    #[inline]
    fn has_avx2() -> bool {
        std::arch::is_x86_feature_detected!("avx2")
    }

    /// `out.len() == 2 * u.len() == 2 * v.len()`.
    #[inline]
    pub(super) fn interleave_8(out: &mut [u8], u: &[u8], v: &[u8]) -> usize {
        let done = if has_avx2() {
            // SAFETY: AVX2 is available; same slice contract.
            unsafe { avx2::interleave_8(out, u, v) }
        } else {
            0
        };
        done + sse2_interleave_8(&mut out[2 * done..], &u[done..], &v[done..])
    }

    /// `out.len() == src.len()`, even; `shift < 16`.
    #[inline]
    #[cfg_attr(not(target_os = "android"), allow(dead_code))]
    pub(super) fn shift_16(out: &mut [u8], src: &[u8], shift: u32) -> usize {
        let done = if has_avx2() {
            // SAFETY: AVX2 is available; same slice contract.
            unsafe { avx2::shift_16(out, src, shift) }
        } else {
            0
        };
        done + sse2_shift_16(&mut out[2 * done..], &src[2 * done..], shift)
    }

    /// `out.len() == 2 * u.len() == 2 * v.len()`, `u` even; `shift < 16`.
    #[inline]
    #[cfg_attr(not(target_os = "android"), allow(dead_code))]
    pub(super) fn interleave_16(out: &mut [u8], u: &[u8], v: &[u8], shift: u32) -> usize {
        let done = if has_avx2() {
            // SAFETY: AVX2 is available; same slice contract.
            unsafe { avx2::interleave_16(out, u, v, shift) }
        } else {
            0
        };
        done + sse2_interleave_16(&mut out[4 * done..], &u[2 * done..], &v[2 * done..], shift)
    }

    /// `out.len() == src.len()`, even. Returns the pairs swapped.
    #[inline]
    #[cfg_attr(not(target_os = "android"), allow(dead_code))]
    pub(super) fn swap_pairs_8(out: &mut [u8], src: &[u8]) -> usize {
        let blocks = src.len() / 16;
        let (o, s) = (out.as_mut_ptr(), src.as_ptr());
        for i in 0..blocks {
            // SAFETY: SSE2 is baseline; block `i` covers bytes
            // 16i..16i + 16 of both slices, unaligned.
            unsafe {
                let x = _mm_loadu_si128(s.add(16 * i).cast());
                let y = _mm_or_si128(_mm_slli_epi16::<8>(x), _mm_srli_epi16::<8>(x));
                _mm_storeu_si128(o.add(16 * i).cast(), y);
            }
        }
        blocks * 8
    }

    /// 256-bit bodies; `unpack*` work per 128-bit lane, so the two halves
    /// are put back in order with `permute2x128`.
    pub(super) mod avx2 {
        use std::arch::x86_64::*;

        /// See [`super::interleave_8`]. Returns whole 32-pair blocks.
        #[target_feature(enable = "avx2")]
        pub(in crate::swdec) unsafe fn interleave_8(out: &mut [u8], u: &[u8], v: &[u8]) -> usize {
            let blocks = u.len() / 32;
            let (o, u, v) = (out.as_mut_ptr(), u.as_ptr(), v.as_ptr());
            for i in 0..blocks {
                // SAFETY: block `i` reads u/v[32i..32i + 32] and writes
                // out[64i..64i + 64], in bounds; unaligned accesses.
                unsafe {
                    let a = _mm256_loadu_si256(u.add(32 * i).cast());
                    let b = _mm256_loadu_si256(v.add(32 * i).cast());
                    let lo = _mm256_unpacklo_epi8(a, b);
                    let hi = _mm256_unpackhi_epi8(a, b);
                    _mm256_storeu_si256(
                        o.add(64 * i).cast(),
                        _mm256_permute2x128_si256::<0x20>(lo, hi),
                    );
                    _mm256_storeu_si256(
                        o.add(64 * i + 32).cast(),
                        _mm256_permute2x128_si256::<0x31>(lo, hi),
                    );
                }
            }
            blocks * 32
        }

        /// See [`super::shift_16`]. Returns whole 16-sample blocks.
        #[target_feature(enable = "avx2")]
        pub(in crate::swdec) unsafe fn shift_16(out: &mut [u8], src: &[u8], shift: u32) -> usize {
            let blocks = src.len() / 32;
            let (o, s) = (out.as_mut_ptr(), src.as_ptr());
            let by = _mm_cvtsi32_si128(shift as i32);
            for i in 0..blocks {
                // SAFETY: block `i` covers bytes 32i..32i + 32 of both.
                unsafe {
                    let x = _mm256_loadu_si256(s.add(32 * i).cast());
                    _mm256_storeu_si256(o.add(32 * i).cast(), _mm256_sll_epi16(x, by));
                }
            }
            blocks * 16
        }

        /// See [`super::interleave_16`]. Returns whole 16-pair blocks.
        #[target_feature(enable = "avx2")]
        pub(in crate::swdec) unsafe fn interleave_16(
            out: &mut [u8],
            u: &[u8],
            v: &[u8],
            shift: u32,
        ) -> usize {
            let blocks = u.len() / 32;
            let (o, u, v) = (out.as_mut_ptr(), u.as_ptr(), v.as_ptr());
            let by = _mm_cvtsi32_si128(shift as i32);
            for i in 0..blocks {
                // SAFETY: block `i` reads u/v[32i..32i + 32] (16 samples)
                // and writes 16 pairs to out[64i..64i + 64], in bounds.
                unsafe {
                    let a = _mm256_sll_epi16(_mm256_loadu_si256(u.add(32 * i).cast()), by);
                    let b = _mm256_sll_epi16(_mm256_loadu_si256(v.add(32 * i).cast()), by);
                    let lo = _mm256_unpacklo_epi16(a, b);
                    let hi = _mm256_unpackhi_epi16(a, b);
                    _mm256_storeu_si256(
                        o.add(64 * i).cast(),
                        _mm256_permute2x128_si256::<0x20>(lo, hi),
                    );
                    _mm256_storeu_si256(
                        o.add(64 * i + 32).cast(),
                        _mm256_permute2x128_si256::<0x31>(lo, hi),
                    );
                }
            }
            blocks * 16
        }
    }

    /// `out.len() == 2 * u.len() == 2 * v.len()`.
    #[inline]
    pub(super) fn sse2_interleave_8(out: &mut [u8], u: &[u8], v: &[u8]) -> usize {
        let blocks = u.len() / 16;
        let (o, u, v) = (out.as_mut_ptr(), u.as_ptr(), v.as_ptr());
        for i in 0..blocks {
            // SAFETY: SSE2 is part of the x86_64 baseline. Block `i` reads
            // u/v[16i..16i + 16] and writes out[32i..32i + 32], in bounds;
            // loads and stores are unaligned.
            unsafe {
                let a = _mm_loadu_si128(u.add(16 * i).cast());
                let b = _mm_loadu_si128(v.add(16 * i).cast());
                _mm_storeu_si128(o.add(32 * i).cast(), _mm_unpacklo_epi8(a, b));
                _mm_storeu_si128(o.add(32 * i + 16).cast(), _mm_unpackhi_epi8(a, b));
            }
        }
        blocks * 16
    }

    /// `out.len() == src.len()`, even; `shift < 16`.
    #[inline]
    pub(super) fn sse2_shift_16(out: &mut [u8], src: &[u8], shift: u32) -> usize {
        let blocks = src.len() / 16;
        let (o, s) = (out.as_mut_ptr(), src.as_ptr());
        // SAFETY: SSE2 is baseline; register-only.
        let by = unsafe { _mm_cvtsi32_si128(shift as i32) };
        for i in 0..blocks {
            // SAFETY: block `i` covers bytes 16i..16i + 16 of both slices.
            unsafe {
                let x = _mm_loadu_si128(s.add(16 * i).cast());
                _mm_storeu_si128(o.add(16 * i).cast(), _mm_sll_epi16(x, by));
            }
        }
        blocks * 8
    }

    /// `out.len() == 2 * u.len() == 2 * v.len()`, `u` even; `shift < 16`.
    #[inline]
    pub(super) fn sse2_interleave_16(out: &mut [u8], u: &[u8], v: &[u8], shift: u32) -> usize {
        let blocks = u.len() / 16;
        let (o, u, v) = (out.as_mut_ptr(), u.as_ptr(), v.as_ptr());
        // SAFETY: SSE2 is baseline; register-only.
        let by = unsafe { _mm_cvtsi32_si128(shift as i32) };
        for i in 0..blocks {
            // SAFETY: block `i` reads u/v[16i..16i + 16] (8 samples) and
            // writes out[32i..32i + 32] (8 pairs), all in bounds.
            unsafe {
                let a = _mm_sll_epi16(_mm_loadu_si128(u.add(16 * i).cast()), by);
                let b = _mm_sll_epi16(_mm_loadu_si128(v.add(16 * i).cast()), by);
                _mm_storeu_si128(o.add(32 * i).cast(), _mm_unpacklo_epi16(a, b));
                _mm_storeu_si128(o.add(32 * i + 16).cast(), _mm_unpackhi_epi16(a, b));
            }
        }
        blocks * 8
    }
}

/// Other targets (32-bit ARM, ...): everything goes through the scalar
/// loops, which the compiler auto-vectorises where it can.
#[cfg(not(any(
    all(target_arch = "aarch64", target_endian = "little"),
    target_arch = "x86_64"
)))]
mod simd {
    #[inline]
    pub(super) fn interleave_8(_: &mut [u8], _: &[u8], _: &[u8]) -> usize {
        0
    }

    #[inline]
    #[cfg_attr(not(target_os = "android"), allow(dead_code))]
    pub(super) fn shift_16(_: &mut [u8], _: &[u8], _: u32) -> usize {
        0
    }

    #[inline]
    #[cfg_attr(not(target_os = "android"), allow(dead_code))]
    pub(super) fn interleave_16(_: &mut [u8], _: &[u8], _: &[u8], _: u32) -> usize {
        0
    }

    #[inline]
    #[cfg_attr(not(target_os = "android"), allow(dead_code))]
    pub(super) fn swap_pairs_8(_: &mut [u8], _: &[u8]) -> usize {
        0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn i420_to_nv12_interleaves_and_drops_stride_padding() {
        // 5x3 picture, strides padded to 8 (luma) and 4 (chroma).
        let (w, h) = (5usize, 3usize);
        let y: Vec<u8> = (0..8 * h as u8).collect();
        let u: Vec<u8> = (100..108).collect();
        let v: Vec<u8> = (200..208).collect();
        let (yp, uv) = i420_to_nv12(w, h, (&y, 8), (&u, 4), (&v, 4));
        assert_eq!(
            yp,
            vec![0, 1, 2, 3, 4, 8, 9, 10, 11, 12, 16, 17, 18, 19, 20]
        );
        // ceil(5/2) = 3 chroma columns, ceil(3/2) = 2 rows.
        assert_eq!(
            uv,
            vec![100, 200, 101, 201, 102, 202, 104, 204, 105, 205, 106, 206]
        );
    }

    /// The vector row packers match the plain scalar definitions bit for
    /// bit, at every length (whole blocks plus tails), unaligned offsets,
    /// every P010 shift and with uneven input lengths.
    #[test]
    fn vector_rows_match_scalar_reference() {
        fn ref_8(out: &mut [u8], u: &[u8], v: &[u8]) {
            for ((o, &u), &v) in out.chunks_exact_mut(2).zip(u).zip(v) {
                o[0] = u;
                o[1] = v;
            }
        }
        fn ref_shift(out: &mut [u8], src: &[u8], shift: u32) {
            for (o, s) in out.chunks_exact_mut(2).zip(src.chunks_exact(2)) {
                let v = u16::from_le_bytes([s[0], s[1]]) << shift;
                o.copy_from_slice(&v.to_le_bytes());
            }
        }
        fn ref_16(out: &mut [u8], u: &[u8], v: &[u8], shift: u32) {
            for ((o, u), v) in out
                .chunks_exact_mut(4)
                .zip(u.chunks_exact(2))
                .zip(v.chunks_exact(2))
            {
                let u = u16::from_le_bytes([u[0], u[1]]) << shift;
                let v = u16::from_le_bytes([v[0], v[1]]) << shift;
                o[..2].copy_from_slice(&u.to_le_bytes());
                o[2..].copy_from_slice(&v.to_le_bytes());
            }
        }
        let mut seed = 0x1234_5678u32;
        let src: Vec<u8> = (0..8192)
            .map(|_| {
                seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                (seed >> 24) as u8
            })
            .collect();
        for n in (0..80).chain([127, 128, 129, 255, 256, 257, 960, 1921]) {
            for off in [0usize, 1, 3] {
                let u = &src[off..off + n];
                let v = &src[off + 500..off + 500 + n];
                let (mut a, mut b) = (vec![0xaa; 2 * n + off], vec![0xaa; 2 * n + off]);
                interleave_row_8(&mut a[off..], u, v);
                ref_8(&mut b[off..], u, v);
                assert_eq!(a, b, "interleave_row_8 n={n} off={off}");
                // A short V row bounds the output like the zip did.
                let (mut a, mut b) = (vec![0xaa; 2 * n], vec![0xaa; 2 * n]);
                interleave_row_8(&mut a, u, &v[..n / 2]);
                ref_8(&mut b, u, &v[..n / 2]);
                assert_eq!(a, b, "interleave_row_8 short n={n}");
                for shift in [0u32, 4, 6, 7, 15] {
                    let s16 = &src[off..off + 2 * n];
                    let (mut a, mut b) = (vec![0x55; 2 * n + 1], vec![0x55; 2 * n + 1]);
                    shift_row_16(&mut a[1..], s16, shift);
                    ref_shift(&mut b[1..], s16, shift);
                    assert_eq!(a, b, "shift_row_16 n={n} off={off} shift={shift}");
                    let u16s = &src[off..off + 2 * n];
                    let v16s = &src[off + 1000..off + 1000 + 2 * n];
                    let (mut a, mut b) = (vec![0x55; 4 * n + 3], vec![0x55; 4 * n + 3]);
                    interleave_row_16(&mut a[3..], u16s, v16s, shift);
                    ref_16(&mut b[3..], u16s, v16s, shift);
                    assert_eq!(a, b, "interleave_row_16 n={n} off={off} shift={shift}");
                }
            }
        }
    }

    #[test]
    fn nv21_pair_swap_matches_scalar() {
        let src: Vec<u8> = (0..5000u32)
            .map(|i| (i.wrapping_mul(2_246_822_519) >> 11) as u8)
            .collect();
        for n in (0..70).chain([127, 128, 129, 1919, 1920, 3840, 4097]) {
            for off in [0usize, 1, 7] {
                let s = &src[off..off + n];
                let (mut a, mut b) = (vec![0xcc; n + 2], vec![0xcc; n + 2]);
                swap_pairs_row_8(&mut a[1..n + 1], s);
                for (o, p) in b[1..n + 1].chunks_exact_mut(2).zip(s.chunks_exact(2)) {
                    o[0] = p[1];
                    o[1] = p[0];
                }
                assert_eq!(a, b, "n={n} off={off}");
            }
        }
    }

    /// On x86_64 the AVX2 bodies (when the CPU has AVX2) must equal the
    /// SSE2 ones they replace, block for block.
    #[cfg(target_arch = "x86_64")]
    #[test]
    fn avx2_rows_match_sse2() {
        if !std::arch::is_x86_feature_detected!("avx2") {
            eprintln!("skipping: no AVX2");
            return;
        }
        let src: Vec<u8> = (0..16384u32)
            .map(|i| (i.wrapping_mul(2_654_435_761) >> 13) as u8)
            .collect();
        for n in [0usize, 15, 16, 31, 32, 33, 64, 100, 960, 1920, 4096] {
            let (u, v) = (&src[..n], &src[5000..5000 + n]);
            let (mut a, mut b) = (vec![0u8; 2 * n], vec![0u8; 2 * n]);
            let done = unsafe { simd::avx2::interleave_8(&mut a, u, v) };
            simd::sse2_interleave_8(&mut b, u, v);
            assert_eq!(&a[..2 * done], &b[..2 * done], "interleave_8 n={n}");
            for shift in [0u32, 6, 15] {
                let (u, v) = (&src[..2 * n], &src[8000..8000 + 2 * n]);
                let (mut a, mut b) = (vec![0u8; 2 * n], vec![0u8; 2 * n]);
                let done = unsafe { simd::avx2::shift_16(&mut a, u, shift) };
                simd::sse2_shift_16(&mut b, u, shift);
                assert_eq!(&a[..2 * done], &b[..2 * done], "shift_16 n={n}");
                let (mut a, mut b) = (vec![0u8; 4 * n], vec![0u8; 4 * n]);
                let done = unsafe { simd::avx2::interleave_16(&mut a, u, v, shift) };
                simd::sse2_interleave_16(&mut b, u, v, shift);
                assert_eq!(&a[..4 * done], &b[..4 * done], "interleave_16 n={n}");
            }
        }
    }
}
