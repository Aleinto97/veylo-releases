//! Opus decoding through the system libopus (`libopus.so.0`,
//! `libopus.0.dylib`, `opus.dll`), opened at runtime with the codec
//! loader shared with `swdec` ([`crate::swdec::set_library_dir`] first).
//!
//! No build-time C library or headers: the handful of entry points are
//! resolved with `libloading` (the same pattern as `pulse.rs`), so a host
//! without libopus reports the codec as unsupported instead of failing to
//! link. Opus always decodes at 48 kHz.
//!
//! The `OpusHead` (Ogg/Matroska `CodecPrivate`, MP4 `dOps` converted by the
//! demuxer) selects the decoder: channel mapping family 0 (mono/stereo) uses
//! the plain decoder, family 1 (Vorbis surround order, 1..=8 channels) and
//! any other family the multistream decoder. Family 1 output is reordered to
//! the SMPTE/WAVE order [`super::mix::Remixer`] expects (FL FR FC LFE BL BR
//! SL SR) for free, by permuting the multistream mapping table. Pre-skip is
//! dropped after creation and every reset, and the header's output gain is
//! applied to the samples.

use std::ffi::{c_char, c_int, c_uchar, CStr};
use std::sync::OnceLock;

use crate::{AudioFrame, PlayerError, Result};

/// Opus decodes at this rate (every rate it supports divides it).
pub const OPUS_RATE: u32 = 48_000;
/// Longest Opus packet: 120 ms at 48 kHz, per channel.
const MAX_FRAME_SAMPLES: usize = 5_760;
/// `OPUS_OK`.
const OPUS_OK: c_int = 0;
/// `OPUS_RESET_STATE` (`<opus/opus_defines.h>`).
const OPUS_RESET_STATE: c_int = 4028;

/// Opaque `OpusDecoder` / `OpusMSDecoder`.
#[repr(C)]
struct OpaqueDecoder {
    _private: [u8; 0],
}

type CreateFn = unsafe extern "C" fn(i32, c_int, *mut c_int) -> *mut OpaqueDecoder;
type MsCreateFn = unsafe extern "C" fn(
    i32,
    c_int,
    c_int,
    c_int,
    *const c_uchar,
    *mut c_int,
) -> *mut OpaqueDecoder;
type DecodeFloatFn =
    unsafe extern "C" fn(*mut OpaqueDecoder, *const c_uchar, i32, *mut f32, c_int, c_int) -> c_int;
type CtlFn = unsafe extern "C" fn(*mut OpaqueDecoder, c_int, ...) -> c_int;
type DestroyFn = unsafe extern "C" fn(*mut OpaqueDecoder);
type StrErrorFn = unsafe extern "C" fn(c_int) -> *const c_char;

/// The resolved entry points; the library stays loaded for the process.
struct Api {
    create: CreateFn,
    decode_float: DecodeFloatFn,
    ctl: CtlFn,
    destroy: DestroyFn,
    ms_create: MsCreateFn,
    ms_decode_float: DecodeFloatFn,
    ms_ctl: CtlFn,
    ms_destroy: DestroyFn,
    strerror: StrErrorFn,
    _lib: libloading::Library,
}

/// Library file names to try, best first.
#[cfg(not(any(target_os = "macos", windows)))]
const LIBRARIES: &[&str] = &["libopus.so.0", "libopus.so"];
#[cfg(target_os = "macos")]
const LIBRARIES: &[&str] = &["libopus.0.dylib", "libopus.dylib"];
#[cfg(windows)]
const LIBRARIES: &[&str] = &["opus.dll", "libopus-0.dll"];

/// The name the "not found" error shows.
const LIBRARY_NAME: &str = LIBRARIES[0];

impl Api {
    fn load() -> std::result::Result<Self, String> {
        let lib = crate::swdec::load_shared_library(LIBRARIES)?;
        Self::resolve(lib).map_err(|e| e.to_string())
    }

    fn resolve(lib: libloading::Library) -> std::result::Result<Self, libloading::Error> {
        // SAFETY: every symbol is cast to its exact `<opus/opus.h>` /
        // `<opus/opus_multistream.h>` signature.
        unsafe {
            Ok(Self {
                create: *lib.get::<CreateFn>(b"opus_decoder_create\0")?,
                decode_float: *lib.get::<DecodeFloatFn>(b"opus_decode_float\0")?,
                ctl: *lib.get::<CtlFn>(b"opus_decoder_ctl\0")?,
                destroy: *lib.get::<DestroyFn>(b"opus_decoder_destroy\0")?,
                ms_create: *lib.get::<MsCreateFn>(b"opus_multistream_decoder_create\0")?,
                ms_decode_float: *lib.get::<DecodeFloatFn>(b"opus_multistream_decode_float\0")?,
                ms_ctl: *lib.get::<CtlFn>(b"opus_multistream_decoder_ctl\0")?,
                ms_destroy: *lib.get::<DestroyFn>(b"opus_multistream_decoder_destroy\0")?,
                strerror: *lib.get::<StrErrorFn>(b"opus_strerror\0")?,
                _lib: lib,
            })
        }
    }

    fn error_text(&self, code: c_int) -> String {
        // SAFETY: `opus_strerror` returns a static NUL-terminated string.
        let p = unsafe { (self.strerror)(code) };
        if p.is_null() {
            return format!("error {code}");
        }
        // SAFETY: non-null, static, NUL-terminated (see above).
        unsafe { CStr::from_ptr(p) }.to_string_lossy().into_owned()
    }
}

/// libopus, loaded on first use; `None` when the host has none.
fn api() -> Option<&'static Api> {
    static API: OnceLock<Option<Api>> = OnceLock::new();
    API.get_or_init(|| match Api::load() {
        Ok(api) => Some(api),
        Err(e) => {
            log::info!("audio: libopus unavailable: {e}");
            None
        }
    })
    .as_ref()
}

/// Whether libopus (`libopus.so.0` on Linux) could be loaded on this host.
pub fn available() -> bool {
    api().is_some()
}

fn unavailable() -> PlayerError {
    PlayerError::UnsupportedCodec(format!(
        "Opus decoder unavailable ({LIBRARY_NAME} not found)"
    ))
}

fn invalid(what: impl std::fmt::Display) -> PlayerError {
    PlayerError::UnsupportedCodec(format!("Opus: {what}"))
}

/// Parsed `OpusHead` identification header (RFC 7845 section 5.1).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpusHead {
    pub channels: u8,
    /// Samples at 48 kHz to discard from the decoder output at the start.
    pub pre_skip: u16,
    /// Original input rate (informational only).
    pub input_rate: u32,
    /// Output gain in Q7.8 dB.
    pub output_gain_q8: i16,
    pub mapping_family: u8,
    pub stream_count: u8,
    pub coupled_count: u8,
    /// Decoded channel `i` comes from (coupled) stream channel `mapping[i]`
    /// (255 = silence). For family 0 this is the implicit identity.
    pub mapping: Vec<u8>,
}

impl OpusHead {
    /// Parse and validate an `OpusHead`.
    pub fn parse(data: &[u8]) -> Result<Self> {
        if data.len() < 19 || &data[..8] != b"OpusHead" {
            return Err(invalid("missing OpusHead"));
        }
        // Only the major version (upper nibble) must be 0.
        if data[8] >> 4 != 0 {
            return Err(invalid(format!("unsupported OpusHead version {}", data[8])));
        }
        let channels = data[9];
        if channels == 0 {
            return Err(invalid("zero channels"));
        }
        let pre_skip = u16::from_le_bytes([data[10], data[11]]);
        let input_rate = u32::from_le_bytes([data[12], data[13], data[14], data[15]]);
        let output_gain_q8 = i16::from_le_bytes([data[16], data[17]]);
        let mapping_family = data[18];
        let (stream_count, coupled_count, mapping) = if mapping_family == 0 {
            if channels > 2 {
                return Err(invalid(format!("{channels} channels in mapping family 0")));
            }
            (1, channels - 1, (0..channels).collect())
        } else {
            let n = usize::from(channels);
            if data.len() < 21 + n {
                return Err(invalid("truncated channel mapping table"));
            }
            let (streams, coupled) = (data[19], data[20]);
            if streams == 0 || coupled > streams || u16::from(streams) + u16::from(coupled) > 255 {
                return Err(invalid(format!(
                    "bad stream counts ({streams} streams, {coupled} coupled)"
                )));
            }
            let mapping = data[21..21 + n].to_vec();
            let decoded = streams + coupled;
            if let Some(bad) = mapping.iter().find(|&&m| m != 255 && m >= decoded) {
                return Err(invalid(format!("mapping entry {bad} out of range")));
            }
            if mapping_family == 1 && channels > 8 {
                return Err(invalid(format!("{channels} channels in mapping family 1")));
            }
            (streams, coupled, mapping)
        };
        Ok(Self {
            channels,
            pre_skip,
            input_rate,
            output_gain_q8,
            mapping_family,
            stream_count,
            coupled_count,
            mapping,
        })
    }

    /// The implicit header of a headerless 1-2 channel stream.
    fn simple(channels: u16) -> Self {
        let channels: u8 = if channels == 1 { 1 } else { 2 };
        Self {
            channels,
            pre_skip: 0,
            input_rate: OPUS_RATE,
            output_gain_q8: 0,
            mapping_family: 0,
            stream_count: 1,
            coupled_count: channels - 1,
            mapping: (0..channels).collect(),
        }
    }

    /// Linear factor of the output gain (`1.0` for 0 dB).
    pub fn gain(&self) -> f32 {
        10f32.powf(f32::from(self.output_gain_q8) / (256.0 * 20.0))
    }
}

/// For each SMPTE/WAVE output channel, the Vorbis-order channel it takes
/// (RFC 7845 section 5.1.1.2 against the layouts `mix::layout` uses).
pub(crate) fn vorbis_to_wave(channels: usize) -> Option<&'static [usize]> {
    Some(match channels {
        1 => &[0],
        2 => &[0, 1],
        // L C R -> FL FR FC
        3 => &[0, 2, 1],
        // FL FR RL RR
        4 => &[0, 1, 2, 3],
        // FL C FR RL RR -> FL FR FC RL RR
        5 => &[0, 2, 1, 3, 4],
        // FL C FR RL RR LFE -> FL FR FC LFE RL RR
        6 => &[0, 2, 1, 5, 3, 4],
        // FL C FR SL SR RC LFE -> FL FR FC LFE RC SL SR
        7 => &[0, 2, 1, 6, 5, 3, 4],
        // FL C FR SL SR RL RR LFE -> FL FR FC LFE RL RR SL SR
        8 => &[0, 2, 1, 7, 5, 6, 3, 4],
        _ => return None,
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Single,
    Multistream,
}

/// One Opus stream decoded through libopus.
pub struct OpusDecoder {
    api: &'static Api,
    state: *mut OpaqueDecoder,
    kind: Kind,
    head: OpusHead,
    gain: f32,
    /// Samples (per channel) still to drop before output starts.
    skip: usize,
    pcm: Vec<f32>,
}

// SAFETY: the libopus decoder state is plain heap memory owned exclusively
// by this value; libopus has no thread affinity, and `&mut self` serialises
// every call into it.
unsafe impl Send for OpusDecoder {}
// SAFETY: every call into libopus takes `&mut self`; `&self` only reads
// plain Rust fields.
unsafe impl Sync for OpusDecoder {}

impl std::fmt::Debug for OpusDecoder {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OpusDecoder")
            .field("kind", &self.kind)
            .field("head", &self.head)
            .finish()
    }
}

impl OpusDecoder {
    /// Create a decoder from the track's `OpusHead` (`extra`); without one a
    /// plain mono (`channels == 1`) or stereo stream is assumed.
    pub fn new(extra: &[u8], channels: u16) -> Result<Self> {
        let api = api().ok_or_else(unavailable)?;
        let head = if extra.is_empty() {
            OpusHead::simple(channels)
        } else {
            OpusHead::parse(extra)?
        };
        let mut err: c_int = OPUS_OK;
        let (state, kind) = if head.mapping_family == 0 {
            // SAFETY: valid rate and channel count; `err` outlives the call.
            let st =
                unsafe { (api.create)(OPUS_RATE as i32, c_int::from(head.channels), &mut err) };
            (st, Kind::Single)
        } else {
            let mapping: Vec<u8> = match (head.mapping_family, vorbis_to_wave(head.mapping.len())) {
                (1, Some(order)) => order.iter().map(|&i| head.mapping[i]).collect(),
                _ => head.mapping.clone(),
            };
            // SAFETY: `mapping` holds `channels` entries validated against
            // the stream counts; `err` outlives the call.
            let st = unsafe {
                (api.ms_create)(
                    OPUS_RATE as i32,
                    c_int::from(head.channels),
                    c_int::from(head.stream_count),
                    c_int::from(head.coupled_count),
                    mapping.as_ptr(),
                    &mut err,
                )
            };
            (st, Kind::Multistream)
        };
        if state.is_null() || err != OPUS_OK {
            if !state.is_null() {
                let destroy = match kind {
                    Kind::Single => api.destroy,
                    Kind::Multistream => api.ms_destroy,
                };
                // SAFETY: a decoder libopus just created, destroyed once.
                unsafe { destroy(state) };
            }
            return Err(invalid(format!(
                "creating decoder: {}",
                api.error_text(err)
            )));
        }
        let channels = usize::from(head.channels);
        Ok(Self {
            api,
            state,
            kind,
            gain: head.gain(),
            skip: usize::from(head.pre_skip),
            pcm: vec![0.0; MAX_FRAME_SAMPLES * channels],
            head,
        })
    }

    pub fn head(&self) -> &OpusHead {
        &self.head
    }

    pub fn channels(&self) -> u16 {
        u16::from(self.head.channels)
    }

    /// Decode one packet into an interleaved 48 kHz frame (SMPTE/WAVE order).
    /// Undecodable packets are logged and skipped (empty result).
    pub fn decode(&mut self, data: &[u8], pts: f64) -> Result<Vec<AudioFrame>> {
        if data.is_empty() {
            return Ok(Vec::new());
        }
        let Ok(len) = i32::try_from(data.len()) else {
            log::warn!("audio: skipping oversized Opus packet at {pts:.3}s");
            return Ok(Vec::new());
        };
        let decode = match self.kind {
            Kind::Single => self.api.decode_float,
            Kind::Multistream => self.api.ms_decode_float,
        };
        // SAFETY: `pcm` holds MAX_FRAME_SAMPLES frames of `channels`
        // samples, the most libopus writes for `frame_size`.
        let n = unsafe {
            decode(
                self.state,
                data.as_ptr(),
                len,
                self.pcm.as_mut_ptr(),
                MAX_FRAME_SAMPLES as c_int,
                0,
            )
        };
        if n < 0 {
            log::warn!(
                "audio: skipping undecodable Opus packet at {pts:.3}s: {}",
                self.api.error_text(n)
            );
            return Ok(Vec::new());
        }
        let frames = (n as usize).min(MAX_FRAME_SAMPLES);
        let skip = self.skip.min(frames);
        self.skip -= skip;
        if skip == frames {
            return Ok(Vec::new());
        }
        let ch = usize::from(self.head.channels);
        let src = &self.pcm[skip * ch..frames * ch];
        // One pass: copy and apply the header gain together.
        let samples: Vec<f32> = if self.gain != 1.0 {
            let g = self.gain;
            src.iter().map(|&s| s * g).collect()
        } else {
            src.to_vec()
        };
        Ok(vec![AudioFrame {
            pts_secs: pts,
            sample_rate: OPUS_RATE,
            channels: u16::from(self.head.channels),
            samples,
        }])
    }

    /// Drop decoder history (seek); pre-skip applies again.
    pub fn reset(&mut self) {
        let ctl = match self.kind {
            Kind::Single => self.api.ctl,
            Kind::Multistream => self.api.ms_ctl,
        };
        // SAFETY: a live decoder; OPUS_RESET_STATE takes no argument.
        unsafe { ctl(self.state, OPUS_RESET_STATE) };
        self.skip = usize::from(self.head.pre_skip);
    }
}

impl Drop for OpusDecoder {
    fn drop(&mut self) {
        let destroy = match self.kind {
            Kind::Single => self.api.destroy,
            Kind::Multistream => self.api.ms_destroy,
        };
        // SAFETY: created by the matching constructor, destroyed once.
        unsafe { destroy(self.state) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn head(channels: u8, family: u8, extra: &[u8]) -> Vec<u8> {
        let mut v = b"OpusHead".to_vec();
        v.push(1);
        v.push(channels);
        v.extend(312u16.to_le_bytes());
        v.extend(44_100u32.to_le_bytes());
        v.extend((-256i16).to_le_bytes());
        v.push(family);
        v.extend_from_slice(extra);
        v
    }

    #[test]
    fn opus_head_parses_family_0_and_1() {
        let h = OpusHead::parse(&head(2, 0, &[])).unwrap();
        assert_eq!(
            (h.channels, h.pre_skip, h.input_rate, h.output_gain_q8),
            (2, 312, 44_100, -256)
        );
        assert_eq!(
            (h.stream_count, h.coupled_count, h.mapping.clone()),
            (1, 1, vec![0, 1])
        );
        // -1 dB.
        assert!((h.gain() - 0.891_25).abs() < 1e-4, "{}", h.gain());

        let h = OpusHead::parse(&head(6, 1, &[4, 2, 0, 4, 1, 2, 3, 5])).unwrap();
        assert_eq!(
            (h.mapping_family, h.stream_count, h.coupled_count),
            (1, 4, 2)
        );
        assert_eq!(h.mapping, vec![0, 4, 1, 2, 3, 5]);
    }

    #[test]
    fn opus_head_rejects_garbage() {
        assert!(OpusHead::parse(b"OpusHea").is_err());
        assert!(OpusHead::parse(&head(0, 0, &[])).is_err());
        assert!(OpusHead::parse(&head(3, 0, &[])).is_err());
        // Truncated mapping table.
        assert!(OpusHead::parse(&head(6, 1, &[4, 2, 0, 4])).is_err());
        // More coupled than total streams.
        assert!(OpusHead::parse(&head(2, 1, &[1, 2, 0, 1])).is_err());
        // Mapping entry past the decoded channel count.
        assert!(OpusHead::parse(&head(2, 1, &[1, 1, 0, 9])).is_err());
        let mut bad_version = head(2, 0, &[]);
        bad_version[8] = 0x10;
        assert!(OpusHead::parse(&bad_version).is_err());
    }

    #[test]
    fn vorbis_order_maps_onto_the_mix_layouts() {
        use super::super::mix::{layout, Pos};
        // Vorbis order per channel count (RFC 7845 5.1.1.2).
        let vorbis = |n: usize| -> Vec<Pos> {
            use Pos::*;
            match n {
                3 => vec![FrontLeft, FrontCentre, FrontRight],
                5 => vec![FrontLeft, FrontCentre, FrontRight, RearLeft, RearRight],
                6 => vec![FrontLeft, FrontCentre, FrontRight, RearLeft, RearRight, Lfe],
                7 => vec![
                    FrontLeft,
                    FrontCentre,
                    FrontRight,
                    SideLeft,
                    SideRight,
                    RearCentre,
                    Lfe,
                ],
                8 => vec![
                    FrontLeft,
                    FrontCentre,
                    FrontRight,
                    SideLeft,
                    SideRight,
                    RearLeft,
                    RearRight,
                    Lfe,
                ],
                n => layout(n).to_vec(),
            }
        };
        for n in 1..=8 {
            let order = vorbis_to_wave(n).unwrap();
            let src = vorbis(n);
            let mapped: Vec<Pos> = order.iter().map(|&i| src[i]).collect();
            assert_eq!(mapped, layout(n).to_vec(), "{n} channels");
        }
        assert!(vorbis_to_wave(9).is_none());
    }

    #[test]
    fn missing_library_or_header_is_unsupported() {
        if !available() {
            let err = OpusDecoder::new(&[], 2).unwrap_err();
            assert!(err.to_string().contains(LIBRARY_NAME), "{err}");
            #[cfg(target_os = "linux")]
            assert!(err.to_string().contains("libopus.so.0"), "{err}");
            return;
        }
        assert!(matches!(
            OpusDecoder::new(b"NotOpus.....", 2),
            Err(PlayerError::UnsupportedCodec(_))
        ));
        let mut dec = OpusDecoder::new(&[], 1).unwrap();
        assert_eq!(dec.channels(), 1);
        // Garbage is skipped, not fatal; reset works on a live decoder.
        assert!(dec.decode(&[0xff; 3], 0.0).is_ok());
        assert!(dec.decode(&[], 0.0).unwrap().is_empty());
        dec.reset();
    }
}
