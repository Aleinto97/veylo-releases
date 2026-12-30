//! Pure-Rust PCM decoding: every [`PcmFormat`] to interleaved f32.

use crate::{AudioFrame, PcmFormat};
use veylo_base::log;

/// Packets are emitted in slices of at most this many frames, so one huge
/// PCM packet never becomes one huge queue push.
pub const PCM_MAX_FRAMES: usize = 16_384;

impl PcmFormat {
    /// Bytes per sample (one channel).
    pub fn bytes_per_sample(self) -> usize {
        match self {
            Self::U8 | Self::S8 => 1,
            Self::S16Le | Self::S16Be => 2,
            Self::S24Le | Self::S24Be => 3,
            Self::S32Le | Self::S32Be | Self::F32Le | Self::F32Be => 4,
            Self::F64Le | Self::F64Be => 8,
        }
    }

    /// Convert whole samples of `bytes` (a trailing partial sample is
    /// ignored) to f32 in `-1.0..=1.0`. Integers map full scale onto
    /// `[-1, 1)`; floats are clamped and NaN becomes silence. The format is
    /// matched once, outside the loop, so each arm is a tight monomorphic
    /// loop the compiler can vectorise.
    fn convert(self, bytes: &[u8]) -> Vec<f32> {
        fn float(x: f64) -> f32 {
            if x.is_nan() {
                0.0
            } else {
                x.clamp(-1.0, 1.0) as f32
            }
        }
        fn s24(v: u32) -> f32 {
            // Sign-extend the 24-bit value from bit 23.
            (((v << 8) as i32) >> 8) as f32 / 8_388_608.0
        }
        macro_rules! each {
            ($n:literal, |$b:ident| $e:expr) => {
                bytes
                    .chunks_exact($n)
                    .map(|c| {
                        let $b: &[u8; $n] = c.try_into().expect("chunk of N bytes");
                        $e
                    })
                    .collect()
            };
        }
        match self {
            Self::U8 => each!(1, |b| (f32::from(b[0]) - 128.0) / 128.0),
            Self::S8 => each!(1, |b| f32::from(b[0] as i8) / 128.0),
            Self::S16Le => each!(2, |b| f32::from(i16::from_le_bytes(*b)) / 32_768.0),
            Self::S16Be => each!(2, |b| f32::from(i16::from_be_bytes(*b)) / 32_768.0),
            Self::S24Le => {
                each!(3, |b| s24(u32::from(b[0])
                    | u32::from(b[1]) << 8
                    | u32::from(b[2]) << 16))
            }
            Self::S24Be => {
                each!(3, |b| s24(u32::from(b[2])
                    | u32::from(b[1]) << 8
                    | u32::from(b[0]) << 16))
            }
            Self::S32Le => {
                each!(4, |b| s32(i32::from_le_bytes(*b)))
            }
            Self::S32Be => {
                each!(4, |b| s32(i32::from_be_bytes(*b)))
            }
            Self::F32Le => each!(4, |b| float(f64::from(f32::from_le_bytes(*b)))),
            Self::F32Be => each!(4, |b| float(f64::from(f32::from_be_bytes(*b)))),
            Self::F64Le => each!(8, |b| float(f64::from_le_bytes(*b))),
            Self::F64Be => each!(8, |b| float(f64::from_be_bytes(*b))),
        }
    }
}

/// Full-scale-normalised 32-bit sample. `i as f32` rounds to nearest even
/// at 24 bits and the power-of-two scale is exact, so this equals the
/// `f64` divide it replaces bit for bit, without the double conversion.
#[inline(always)]
fn s32(i: i32) -> f32 {
    (i as f32) * (1.0 / 2_147_483_648.0)
}

/// Raw PCM track decoder.
#[derive(Debug, Clone)]
pub struct PcmDecoder {
    format: PcmFormat,
    channels: u16,
    sample_rate: u32,
}

impl PcmDecoder {
    /// `channels` and `sample_rate` of 0 are treated as 1 (mono) and as
    /// "unknown" (the frames carry 0, which the output rejects).
    pub fn new(format: PcmFormat, channels: u16, sample_rate: u32) -> Self {
        Self {
            format,
            channels: channels.max(1),
            sample_rate,
        }
    }

    pub fn format(&self) -> PcmFormat {
        self.format
    }

    /// Bytes per interleaved frame (all channels).
    pub fn frame_bytes(&self) -> usize {
        self.format.bytes_per_sample() * usize::from(self.channels)
    }

    /// Convert `data` to interleaved f32 frames of at most
    /// [`PCM_MAX_FRAMES`]; a trailing partial frame is dropped.
    pub fn decode(&self, data: &[u8], pts: f64) -> Vec<AudioFrame> {
        let frame_bytes = self.frame_bytes();
        let whole = data.len() / frame_bytes * frame_bytes;
        if whole != data.len() {
            log::debug!(
                "audio: dropping {} trailing PCM bytes at {pts:.3}s",
                data.len() - whole
            );
        }
        let rate = f64::from(self.sample_rate.max(1));
        data[..whole]
            .chunks(PCM_MAX_FRAMES * frame_bytes)
            .enumerate()
            .map(|(i, chunk)| AudioFrame {
                pts_secs: pts + (i * PCM_MAX_FRAMES) as f64 / rate,
                sample_rate: self.sample_rate,
                channels: self.channels,
                samples: self.format.convert(chunk),
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Decode `bytes` as one mono sample stream.
    fn mono(format: PcmFormat, bytes: &[u8]) -> Vec<f32> {
        let frames = PcmDecoder::new(format, 1, 48_000).decode(bytes, 0.0);
        frames.into_iter().flat_map(|f| f.samples).collect()
    }

    fn assert_close(got: &[f32], want: &[f32]) {
        assert_eq!(got.len(), want.len(), "{got:?} vs {want:?}");
        for (g, w) in got.iter().zip(want) {
            assert!((g - w).abs() < 1e-6, "{got:?} vs {want:?}");
        }
    }

    #[test]
    fn pcm_8_bit_unsigned_and_signed() {
        assert_close(
            &mono(PcmFormat::U8, &[0, 64, 128, 192, 255]),
            &[-1.0, -0.5, 0.0, 0.5, 127.0 / 128.0],
        );
        assert_close(
            &mono(PcmFormat::S8, &[0x80, 0xc0, 0, 0x40, 0x7f]),
            &[-1.0, -0.5, 0.0, 0.5, 127.0 / 128.0],
        );
    }

    #[test]
    fn pcm_16_bit_both_endians() {
        let v: [i16; 4] = [i16::MIN, -16_384, 0, 16_384];
        let want = [-1.0, -0.5, 0.0, 0.5];
        let le: Vec<u8> = v.iter().flat_map(|s| s.to_le_bytes()).collect();
        let be: Vec<u8> = v.iter().flat_map(|s| s.to_be_bytes()).collect();
        assert_close(&mono(PcmFormat::S16Le, &le), &want);
        assert_close(&mono(PcmFormat::S16Be, &be), &want);
        assert!((mono(PcmFormat::S16Le, &i16::MAX.to_le_bytes())[0] - 1.0).abs() < 1e-4);
    }

    #[test]
    fn pcm_24_bit_both_endians_sign_extend() {
        // -2^23, -2^22, 0, 2^22, 2^23-1
        let v: [i32; 5] = [-8_388_608, -4_194_304, 0, 4_194_304, 8_388_607];
        let want = [-1.0, -0.5, 0.0, 0.5, 8_388_607.0 / 8_388_608.0];
        let le: Vec<u8> = v
            .iter()
            .flat_map(|s| s.to_le_bytes()[..3].to_vec())
            .collect();
        let be: Vec<u8> = v
            .iter()
            .flat_map(|s| s.to_be_bytes()[1..].to_vec())
            .collect();
        assert_close(&mono(PcmFormat::S24Le, &le), &want);
        assert_close(&mono(PcmFormat::S24Be, &be), &want);
        // A small negative value keeps its sign.
        assert!(mono(PcmFormat::S24Le, &[0xff, 0xff, 0xff])[0] < 0.0);
    }

    #[test]
    fn pcm_32_bit_integer_both_endians() {
        let v: [i32; 4] = [i32::MIN, -1 << 30, 0, 1 << 30];
        let want = [-1.0, -0.5, 0.0, 0.5];
        let le: Vec<u8> = v.iter().flat_map(|s| s.to_le_bytes()).collect();
        let be: Vec<u8> = v.iter().flat_map(|s| s.to_be_bytes()).collect();
        assert_close(&mono(PcmFormat::S32Le, &le), &want);
        assert_close(&mono(PcmFormat::S32Be, &be), &want);
        assert!(mono(PcmFormat::S32Le, &i32::MAX.to_le_bytes())[0] <= 1.0);
    }

    #[test]
    fn s32_scaling_matches_the_f64_divide_bit_for_bit() {
        let mut vals = vec![
            i32::MIN,
            i32::MAX,
            0,
            1,
            -1,
            255,
            -255,
            1 << 7,
            (1 << 24) + 1,
        ];
        let mut x = 0x2545_f491_4f6c_dd1du64;
        for _ in 0..200_000 {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            vals.push(x as i32);
            vals.push((x as i32) >> (x >> 59) as u32);
        }
        for v in vals {
            let old = (f64::from(v) / 2_147_483_648.0) as f32;
            assert_eq!(s32(v).to_bits(), old.to_bits(), "{v}");
        }
    }

    #[test]
    fn pcm_float_both_widths_and_endians_clamp() {
        let v = [-1.0f64, -0.25, 0.0, 0.75, 3.0, f64::NAN, f64::NEG_INFINITY];
        let want = [-1.0, -0.25, 0.0, 0.75, 1.0, 0.0, -1.0];
        let f32le: Vec<u8> = v.iter().flat_map(|s| (*s as f32).to_le_bytes()).collect();
        let f32be: Vec<u8> = v.iter().flat_map(|s| (*s as f32).to_be_bytes()).collect();
        let f64le: Vec<u8> = v.iter().flat_map(|s| s.to_le_bytes()).collect();
        let f64be: Vec<u8> = v.iter().flat_map(|s| s.to_be_bytes()).collect();
        assert_close(&mono(PcmFormat::F32Le, &f32le), &want);
        assert_close(&mono(PcmFormat::F32Be, &f32be), &want);
        assert_close(&mono(PcmFormat::F64Le, &f64le), &want);
        assert_close(&mono(PcmFormat::F64Be, &f64be), &want);
    }

    #[test]
    fn pcm_every_format_has_its_width() {
        use PcmFormat::*;
        let all = [
            U8, S8, S16Le, S16Be, S24Le, S24Be, S32Le, S32Be, F32Le, F32Be, F64Le, F64Be,
        ];
        let widths = [1, 1, 2, 2, 3, 3, 4, 4, 4, 4, 8, 8];
        for (f, w) in all.into_iter().zip(widths) {
            assert_eq!(f.bytes_per_sample(), w, "{f:?}");
            // Three stereo frames of zero bytes decode to six silent samples
            // (unsigned 8-bit zero bytes are full-scale negative).
            let dec = PcmDecoder::new(f, 2, 44_100);
            let out = dec.decode(&vec![0u8; w * 6], 2.0);
            assert_eq!(out.len(), 1);
            assert_eq!(
                (out[0].channels, out[0].sample_rate, out[0].pts_secs),
                (2, 44_100, 2.0)
            );
            let silent = if f == U8 { -1.0 } else { 0.0 };
            assert_eq!(out[0].samples, vec![silent; 6], "{f:?}");
        }
        assert_eq!(PcmFormat::default(), S16Le);
    }

    #[test]
    fn pcm_multichannel_partial_trailing_bytes_never_panic() {
        // 3 channels of S24: 9 bytes per frame; 2 frames + 5 stray bytes.
        let dec = PcmDecoder::new(PcmFormat::S24Le, 3, 48_000);
        let out = dec.decode(&[0u8; 23], 0.0);
        assert_eq!(out[0].samples.len(), 6);
        // Less than one frame: nothing, no panic.
        assert!(dec.decode(&[1, 2, 3], 0.0).is_empty());
        assert!(dec.decode(&[], 0.0).is_empty());
        // Channel interleave is preserved.
        let frame: Vec<u8> = [0x40_0000i32, 0, -0x40_0000]
            .iter()
            .flat_map(|s| s.to_le_bytes()[..3].to_vec())
            .collect();
        assert_close(&dec.decode(&frame, 0.0)[0].samples, &[0.5, 0.0, -0.5]);
        // Zero channels behaves as mono.
        assert_eq!(PcmDecoder::new(PcmFormat::U8, 0, 8_000).frame_bytes(), 1);
    }

    #[test]
    fn pcm_large_packets_are_sliced_with_pts() {
        let dec = PcmDecoder::new(PcmFormat::F32Le, 2, 48_000);
        let n = PCM_MAX_FRAMES * 2 + 10;
        let out = dec.decode(&vec![0u8; n * 8], 1.0);
        assert_eq!(out.len(), 3);
        assert_eq!(out.iter().map(|f| f.samples.len()).sum::<usize>(), n * 2);
        assert!((out[2].pts_secs - (1.0 + 2.0 * PCM_MAX_FRAMES as f64 / 48_000.0)).abs() < 1e-9);
    }
}
