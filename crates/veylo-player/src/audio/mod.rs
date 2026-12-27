//! `audio` stage: pure-Rust decoding of compressed audio packets to
//! interleaved f32, and an output that remixes and resamples to the device
//! and drives the [`MasterClock`]: PulseAudio / PipeWire, else cpal (ALSA)
//! on Linux; cpal (CoreAudio, WASAPI) on macOS and Windows; AAudio, else
//! OpenSL ES on Android; the media pipeline that shows the picture, else
//! PulseAudio, on LG televisions.

pub mod aac;
#[cfg(target_os = "android")]
mod aaudio;
pub mod ac3;
pub mod dsp;
pub mod dts;
pub mod mix;
pub mod mlp;
#[cfg(target_os = "android")]
mod opensles;
pub mod opus;
pub mod pcm;
/// Smoothed device playhead and output latency (AAudio; tested everywhere).
#[cfg_attr(not(target_os = "android"), allow(dead_code))]
pub(crate) mod playhead;
#[cfg(target_os = "linux")]
mod pulse;
mod resample;
mod ring;
#[cfg(feature = "webos")]
mod starfish;
pub mod stretch;

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{mpsc, Arc, Mutex, MutexGuard};
#[cfg(not(any(target_os = "android", feature = "webos")))]
use std::thread::JoinHandle;
#[cfg(not(any(target_os = "android", feature = "webos")))]
use std::time::Duration;
use std::time::Instant;

#[cfg(not(any(target_os = "android", feature = "webos")))]
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use symphonia::core::audio::{Channels, Position};
use symphonia::core::codecs::audio::well_known::{
    CODEC_ID_FLAC, CODEC_ID_MP2, CODEC_ID_MP3, CODEC_ID_VORBIS,
};
use symphonia::core::codecs::audio::{
    AudioCodecId, AudioCodecParameters, AudioDecoder as SymDecoder, AudioDecoderOptions,
};
use symphonia::core::errors::Error as SymError;
use symphonia::core::packet::PacketRef;

use crate::diag::{Ring, WindowStats};
use crate::sync::MasterClock;
use crate::{AudioCodec, AudioFrame, AudioTrackInfo, Packet, PlayerError, Result};
use dsp::{NightMode, SourceDsp};
use mix::Remixer;
use resample::{RateConverter, Resampler};
use ring::SampleRing;
use stretch::TimeStretch;

pub use dsp::AudioDspSettings;

fn audio_err(context: &str, e: impl std::fmt::Display) -> PlayerError {
    PlayerError::Audio(format!("{context}: {e}"))
}

/// Channel mask for an interleaved channel count, in the order symphonia and
/// the WAV/SMPTE convention use (FL FR FC LFE BL BR SL SR ...).
fn channels_for_count(count: u16) -> Option<Channels> {
    use Position as C;
    let mask = match count {
        0 => return None,
        1 => C::FRONT_LEFT,
        2 => C::FRONT_LEFT | C::FRONT_RIGHT,
        3 => C::FRONT_LEFT | C::FRONT_RIGHT | C::FRONT_CENTER,
        4 => C::FRONT_LEFT | C::FRONT_RIGHT | C::REAR_LEFT | C::REAR_RIGHT,
        5 => C::FRONT_LEFT | C::FRONT_RIGHT | C::FRONT_CENTER | C::REAR_LEFT | C::REAR_RIGHT,
        6 => {
            C::FRONT_LEFT
                | C::FRONT_RIGHT
                | C::FRONT_CENTER
                | C::LFE1
                | C::REAR_LEFT
                | C::REAR_RIGHT
        }
        7 => {
            C::FRONT_LEFT
                | C::FRONT_RIGHT
                | C::FRONT_CENTER
                | C::LFE1
                | C::REAR_CENTER
                | C::SIDE_LEFT
                | C::SIDE_RIGHT
        }
        8 => {
            C::FRONT_LEFT
                | C::FRONT_RIGHT
                | C::FRONT_CENTER
                | C::LFE1
                | C::REAR_LEFT
                | C::REAR_RIGHT
                | C::SIDE_LEFT
                | C::SIDE_RIGHT
        }
        n if n <= 26 => C::from_bits_truncate((1u64 << n) - 1),
        _ => return None,
    };
    Some(Channels::Positioned(mask))
}

/// The bits of a sample, as a FLAC STREAMINFO block says.
fn flac_bits(info: &[u8]) -> Option<u32> {
    let (high, low) = (*info.get(12)?, *info.get(13)?);
    Some((u32::from(high & 1) << 4 | u32::from(low) >> 4) + 1)
}

/// FLAC decoders want the bare 34-byte STREAMINFO body. Accept that, a
/// Matroska `CodecPrivate` (`fLaC` + metadata blocks) or an MP4 `dfLa` body
/// (version/flags + metadata blocks).
fn flac_streaminfo(extra: &[u8]) -> Vec<u8> {
    const LEN: usize = 34;
    let mut body = extra;
    let mkv_marker = body.starts_with(b"fLaC");
    let mp4_full_box =
        body.len() >= 4 + 4 + LEN && body[..4] == [0, 0, 0, 0] && body[4] & 0x7f == 0;
    if mkv_marker || mp4_full_box {
        body = &body[4..];
    }
    // Walk metadata blocks: 1 byte (last flag + type), 3 bytes length.
    let mut rest = body;
    while rest.len() >= 4 && rest.len() != LEN {
        let kind = rest[0] & 0x7f;
        let len = usize::from(rest[1]) << 16 | usize::from(rest[2]) << 8 | usize::from(rest[3]);
        if kind == 0 && len == LEN && rest.len() >= 4 + LEN {
            return rest[4..4 + LEN].to_vec();
        }
        if rest.len() < 4 + len || rest[0] & 0x80 != 0 {
            break;
        }
        rest = &rest[4 + len..];
    }
    extra.to_vec()
}

/// Vorbis decoders want the identification header followed by the setup
/// header. Accept that, Xiph-laced Matroska `CodecPrivate`, or all three
/// headers concatenated.
fn vorbis_headers(extra: &[u8]) -> Vec<u8> {
    let is_header = |p: &[u8], kind: u8| p.len() > 7 && p[0] == kind && &p[1..7] == b"vorbis";
    // Xiph lacing: count-1, lacing sizes, packets.
    if extra.len() > 3 && !is_header(extra, 1) {
        let count = usize::from(extra[0]) + 1;
        let mut pos = 1;
        let mut sizes = Vec::with_capacity(count);
        while sizes.len() + 1 < count && pos < extra.len() {
            let mut size = 0usize;
            while pos < extra.len() {
                let b = extra[pos];
                pos += 1;
                size += usize::from(b);
                if b != 255 {
                    break;
                }
            }
            sizes.push(size);
        }
        let mut packets = Vec::new();
        for size in sizes {
            if pos + size > extra.len() {
                return extra.to_vec();
            }
            packets.push(&extra[pos..pos + size]);
            pos += size;
        }
        packets.push(&extra[pos..]);
        let ident = packets.iter().find(|p| is_header(p, 1));
        let setup = packets.iter().find(|p| is_header(p, 5));
        if let (Some(i), Some(s)) = (ident, setup) {
            return [*i, *s].concat();
        }
        return extra.to_vec();
    }
    // Plain concatenation: the identification header is a fixed 30 bytes.
    if is_header(extra, 1) && extra.len() > 30 && is_header(&extra[30..], 3) {
        if let Some(at) = extra[30..].windows(7).position(|w| w == b"\x05vorbis") {
            return [&extra[..30], &extra[30 + at..]].concat();
        }
    }
    extra.to_vec()
}

fn codec_type(codec: &AudioCodec) -> Result<AudioCodecId> {
    Ok(match codec {
        AudioCodec::Mp3 => CODEC_ID_MP3,
        AudioCodec::Flac => CODEC_ID_FLAC,
        AudioCodec::Vorbis => CODEC_ID_VORBIS,
        other => return Err(PlayerError::UnsupportedCodec(format!("audio {other:?}"))),
    })
}

/// Symphonia decoder state.
struct SymphoniaBackend {
    decoder: Box<dyn SymDecoder>,
    params: AudioCodecParameters,
    /// MPEG audio: layer, rate and channels of the frames `decoder` is for
    /// (`None` before the first).
    mpeg: Option<(AudioCodecId, u32, u16)>,
}

impl SymphoniaBackend {
    fn recreate(&mut self) -> std::result::Result<(), SymError> {
        self.decoder = symphonia::default::get_codecs()
            .make_audio_decoder(&self.params, &symphonia_options())?;
        Ok(())
    }

    /// The containers do not tell MPEG Layer II from III reliably, and a
    /// joined stream may change rate or channels; one symphonia decoder
    /// takes one format only. So the frame's own header decides: another
    /// format gets a new decoder. Returns the rate and channels.
    fn follow_mpeg(&mut self, data: &[u8]) -> std::result::Result<Option<(u32, u16)>, SymError> {
        let Some(h) = crate::demux::ts::parse_mpeg_audio_header(data) else {
            return Ok(None); // the decoder says what is wrong
        };
        let layer = match data[1] >> 1 & 3 {
            2 => CODEC_ID_MP2,
            _ => CODEC_ID_MP3,
        };
        let format = (layer, h.sample_rate, h.channels);
        if self.mpeg != Some(format) {
            if self.mpeg.is_some() || layer != CODEC_ID_MP3 {
                self.params.for_codec(layer).with_sample_rate(h.sample_rate);
                if let Some(ch) = channels_for_count(h.channels) {
                    self.params.with_channels(ch);
                }
                self.recreate()?;
            }
            self.mpeg = Some(format);
        }
        Ok(Some((h.sample_rate, h.channels)))
    }
}

/// Decoder options: no gapless trimming, since packet timestamps come from our
/// own demuxers and already place every decoded frame on the media timeline.
fn symphonia_options() -> AudioDecoderOptions {
    AudioDecoderOptions::default().gapless(false)
}

/// The pure-Rust decoder behind an [`AudioDecoder`].
enum AudioBackend {
    /// MPEG audio Layer II and III, FLAC, Vorbis.
    Symphonia(SymphoniaBackend),
    /// Raw PCM in any [`crate::PcmFormat`].
    Pcm(pcm::PcmDecoder),
    /// Opus through the system libopus.
    Opus(Box<opus::OpusDecoder>),
    /// AAC-LC and HE-AAC.
    Aac(Box<aac::AacDecoder>),
    /// AC-3 and E-AC-3.
    Ac3(Box<ac3::Ac3Decoder>),
    /// Dolby TrueHD and MLP.
    Mlp(Box<mlp::MlpDecoder>),
    /// DTS Coherent Acoustics core (the core of DTS-HD streams too).
    Dts(dts::DtsDecoder),
}

/// Which of the Dolby / DTS decoders handles `codec`, if any. Matroska and
/// MP4 hand these over as [`AudioCodec::Unknown`] with their codec id or
/// sample-entry fourcc.
fn native_backend(codec: &AudioCodec) -> Option<fn() -> AudioBackend> {
    fn ac3() -> AudioBackend {
        AudioBackend::Ac3(Box::default())
    }
    fn mlp() -> AudioBackend {
        AudioBackend::Mlp(Box::default())
    }
    fn dts() -> AudioBackend {
        AudioBackend::Dts(dts::DtsDecoder::new())
    }
    match codec {
        AudioCodec::Ac3 | AudioCodec::Eac3 => Some(ac3),
        AudioCodec::Unknown(id) => {
            let id = id.trim().to_ascii_lowercase();
            match id.as_str() {
                "a_ac3" | "a_eac3" | "ac-3" | "ec-3" => Some(ac3),
                "a_truehd" | "a_mlp" | "mlpa" | "truehd" | "mlp" => Some(mlp),
                "dtsc" | "dtsh" | "dtse" | "dtsl" | "dts+" | "dts" => Some(dts),
                _ if id.starts_with("a_dts") => Some(dts),
                _ => None,
            }
        }
        _ => None,
    }
}

/// Whether `codec` is one of the Dolby / DTS formats decoded natively
/// (including container ids that arrive as [`AudioCodec::Unknown`]).
pub(crate) fn has_native_decoder(codec: &AudioCodec) -> bool {
    native_backend(codec).is_some()
}

/// Sample rate and channel count of the first frame `codec` decodes from
/// `data`, for containers that do not state them (MPEG-TS DTS / TrueHD).
pub(crate) fn probe_format(codec: &AudioCodec, data: &[u8]) -> Option<(u32, u16)> {
    let mut backend = native_backend(codec)?();
    let frames = match &mut backend {
        AudioBackend::Ac3(d) => d.decode(data, 0.0),
        AudioBackend::Mlp(d) => d.decode(data, 0.0),
        AudioBackend::Dts(d) => d.decode(data, 0.0),
        AudioBackend::Symphonia(_)
        | AudioBackend::Pcm(_)
        | AudioBackend::Opus(_)
        | AudioBackend::Aac(_) => return None,
    };
    let f = frames
        .ok()?
        .into_iter()
        .find(|f| f.sample_rate > 0 && f.channels > 0)?;
    Some((f.sample_rate, f.channels))
}

/// Software audio decoder for one track, producing interleaved f32 frames.
pub struct AudioDecoder {
    backend: AudioBackend,
    codec: AudioCodec,
    track_id: u32,
    sample_rate: u32,
    channels: u16,
    /// The last packet gave nothing but silence in place of its sound.
    muted: bool,
    /// Start of the first and of the last packet in a run of such packets.
    failing: Option<(f64, f64)>,
    /// To make the backend anew after a panic, and how many it had in a row.
    track: AudioTrackInfo,
    panics: u32,
    /// Where the last one was.
    gave_up: f64,
}

/// Panics in a row after which a decoder is left alone for a while.
const MAX_DECODER_PANICS: u32 = 3;
/// How long, in media seconds: the passage may be over then.
const DECODER_REST_SECS: f64 = 3.0;

impl std::fmt::Debug for AudioDecoder {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AudioDecoder")
            .field("codec", &self.codec)
            .field("track_id", &self.track_id)
            .field("sample_rate", &self.sample_rate)
            .field("channels", &self.channels)
            .field(
                "backend",
                &match &self.backend {
                    AudioBackend::Symphonia(_) => "symphonia",
                    AudioBackend::Pcm(_) => "pcm",
                    AudioBackend::Opus(_) => "opus",
                    AudioBackend::Aac(_) => "aac",
                    AudioBackend::Ac3(_) => "ac3",
                    AudioBackend::Mlp(_) => "mlp",
                    AudioBackend::Dts(_) => "dts",
                },
            )
            .finish()
    }
}

impl AudioDecoder {
    pub fn new(track: &AudioTrackInfo) -> Result<Self> {
        let backend = Self::make_backend(track)?;
        let (sample_rate, channels) = match &backend {
            AudioBackend::Opus(d) => (opus::OPUS_RATE, d.channels()),
            _ => (track.sample_rate, track.channels),
        };
        Ok(Self {
            backend,
            codec: track.codec.clone(),
            track_id: track.track_id,
            sample_rate,
            channels,
            muted: false,
            failing: None,
            track: track.clone(),
            panics: 0,
            gave_up: 0.0,
        })
    }

    fn make_backend(track: &AudioTrackInfo) -> Result<AudioBackend> {
        if let Some(make) = native_backend(&track.codec) {
            return Ok(make());
        }
        match track.codec {
            AudioCodec::Pcm => Ok(AudioBackend::Pcm(pcm::PcmDecoder::new(
                track.pcm_format.unwrap_or_default(),
                track.channels,
                track.sample_rate,
            ))),
            AudioCodec::Aac => {
                aac::AacDecoder::new(&track.extra_data, track.sample_rate, track.channels)
                    .map(|d| AudioBackend::Aac(Box::new(d)))
            }
            AudioCodec::Opus => opus::OpusDecoder::new(&track.extra_data, track.channels)
                .map(|d| AudioBackend::Opus(Box::new(d))),
            _ => Self::make_symphonia(track).map(AudioBackend::Symphonia),
        }
    }

    fn make_symphonia(track: &AudioTrackInfo) -> Result<SymphoniaBackend> {
        let codec = codec_type(&track.codec)?;
        let mut params = AudioCodecParameters::new();
        params.for_codec(codec);
        if track.sample_rate > 0 {
            params.with_sample_rate(track.sample_rate);
        }
        if let Some(ch) = channels_for_count(track.channels) {
            params.with_channels(ch);
        }
        let extra = match track.codec {
            AudioCodec::Flac if !track.extra_data.is_empty() => flac_streaminfo(&track.extra_data),
            AudioCodec::Vorbis if !track.extra_data.is_empty() => vorbis_headers(&track.extra_data),
            _ => track.extra_data.clone(),
        };
        // The difference of two channels of 32 bits takes 33: more than the
        // decoder reads at once, and it panics.
        if track.codec == AudioCodec::Flac && flac_bits(&extra).is_some_and(|bits| bits >= 32) {
            return Err(PlayerError::UnsupportedCodec("FLAC of 32 bits".into()));
        }
        if !extra.is_empty() {
            params.with_extra_data(extra.into_boxed_slice());
        }
        // (Damaged Vorbis headers make it panic, which would end the film.)
        let make = std::panic::AssertUnwindSafe(|| {
            symphonia::default::get_codecs().make_audio_decoder(&params, &symphonia_options())
        });
        let decoder = std::panic::catch_unwind(make)
            .unwrap_or(Err(SymError::DecodeError("its headers are damaged")))
            .map_err(|e| match e {
                SymError::Unsupported(what) => {
                    PlayerError::UnsupportedCodec(format!("{:?}: {what}", track.codec))
                }
                other => audio_err("creating decoder", other),
            })?;

        Ok(SymphoniaBackend {
            decoder,
            params,
            mpeg: None,
        })
    }

    pub fn codec(&self) -> &AudioCodec {
        &self.codec
    }

    /// Decode one packet. Corrupt packets are logged and skipped (empty
    /// result) so a damaged stream keeps playing.
    pub fn decode(&mut self, packet: &Packet) -> Result<Vec<AudioFrame>> {
        if packet.data.is_empty() {
            return Ok(Vec::new());
        }
        self.muted = false;
        let frames = self.decode_guarded(packet)?;
        self.failing = if frames.is_empty() || self.muted {
            let first = self.failing.map_or(packet.pts_secs, |(first, _)| first);
            Some((first, packet.pts_secs))
        } else {
            None
        };
        Ok(frames)
    }

    /// How long no packet has decoded, in media seconds (0 while they do):
    /// damaged packets play as silence without an error, but a track of
    /// nothing else deserves a word.
    pub fn failing_secs(&self) -> f64 {
        self.failing.map_or(0.0, |(first, last)| last - first)
    }

    /// [`Self::decode_packet`], a panic of the decoder being one more packet
    /// that cannot be decoded: on the engine's thread it would end the film.
    fn decode_guarded(&mut self, packet: &Packet) -> Result<Vec<AudioFrame>> {
        if self.panics >= MAX_DECODER_PANICS {
            if (packet.pts_secs - self.gave_up).abs() < DECODER_REST_SECS {
                self.muted = true;
                return Ok(Vec::new());
            }
            self.panics = MAX_DECODER_PANICS - 1;
        }
        let decode = std::panic::AssertUnwindSafe(|| self.decode_packet(packet));
        if let Ok(decoded) = std::panic::catch_unwind(decode) {
            self.panics = 0;
            return decoded;
        }
        self.panics += 1;
        self.gave_up = packet.pts_secs;
        self.muted = true;
        log::error!(
            "audio: the {:?} decoder panicked at {:.3}s; starting it anew",
            self.codec,
            packet.pts_secs
        );
        // What it left behind is not to be trusted.
        self.backend = Self::make_backend(&self.track)?;
        Ok(Vec::new())
    }

    fn decode_packet(&mut self, packet: &Packet) -> Result<Vec<AudioFrame>> {
        match &mut self.backend {
            AudioBackend::Aac(d) => {
                let frames = d.decode(&packet.data, packet.pts_secs)?;
                self.muted = d.concealed();
                return Ok(frames);
            }
            AudioBackend::Ac3(d) => {
                let frames = d.decode(&packet.data, packet.pts_secs)?;
                self.muted = d.concealed();
                return Ok(frames);
            }
            AudioBackend::Mlp(d) => return d.decode(&packet.data, packet.pts_secs),
            AudioBackend::Dts(d) => {
                let frames = d.decode(&packet.data, packet.pts_secs)?;
                self.muted = d.concealed();
                return Ok(frames);
            }
            AudioBackend::Pcm(d) => return Ok(d.decode(&packet.data, packet.pts_secs)),
            AudioBackend::Opus(d) => return d.decode(&packet.data, packet.pts_secs),
            AudioBackend::Symphonia(_) => {}
        }
        Ok(self
            .decode_slice(&packet.data, packet.pts_secs, packet.duration_secs)?
            .into_iter()
            .collect())
    }

    fn decode_slice(&mut self, data: &[u8], pts: f64, dur: f64) -> Result<Option<AudioFrame>> {
        if let (AudioCodec::Mp3, AudioBackend::Symphonia(sym)) = (&self.codec, &mut self.backend) {
            let format = sym
                .follow_mpeg(data)
                .map_err(|e| audio_err("recreating decoder", e))?;
            if let Some((rate, channels)) = format {
                (self.sample_rate, self.channels) = (rate, channels);
            }
        }
        let rate = f64::from(self.sample_rate.max(1));
        let ts = if pts.is_finite() && pts > 0.0 {
            (pts * rate).round() as i64
        } else {
            0
        };
        let dur_ts = if dur.is_finite() && dur > 0.0 {
            (dur * rate).round() as u64
        } else {
            0
        };
        // Borrowed: the packet bytes are decoded in place, never copied.
        let pkt = PacketRef::new(self.track_id, ts.into(), dur_ts.into(), data);
        let AudioBackend::Symphonia(sym) = &mut self.backend else {
            return Ok(None);
        };

        // A packet that cannot be decoded plays as silence for its
        // duration (when the container says it), so everything after it
        // stays on the timeline instead of arriving early.
        let channels = self.channels;
        let muted = &mut self.muted;
        let mut silence = |what: &str, e: &dyn std::fmt::Display| {
            *muted = true;
            log::warn!("audio: {what} packet at {pts:.3}s muted: {e}");
            let frames = (dur_ts as usize).min(rate as usize);
            (frames > 0 && channels > 0).then(|| AudioFrame {
                pts_secs: pts,
                sample_rate: rate as u32,
                channels,
                samples: vec![0.0; frames * usize::from(channels)],
            })
        };
        let decoded = match sym.decoder.decode_ref(&pkt) {
            Ok(buf) => buf,
            Err(SymError::DecodeError(e)) => return Ok(silence("undecodable", &e)),
            Err(SymError::IoError(e)) => return Ok(silence("truncated", &e)),
            Err(SymError::ResetRequired) => {
                log::warn!("audio: decoder reset required at {pts:.3}s; recreating");
                sym.recreate()
                    .map_err(|e| audio_err("recreating decoder", e))?;
                return Ok(None);
            }
            Err(e) => return Err(audio_err("decoding", e)),
        };

        let frames = decoded.frames();
        let channels = decoded.spec().channels().count();
        if frames == 0 || channels == 0 {
            return Ok(None);
        }
        // Straight into the frame's own buffer: one conversion, no
        // intermediate sample buffer.
        let mut samples = Vec::with_capacity(frames * channels);
        decoded.copy_to_vec_interleaved::<f32>(&mut samples);
        // A damaged Vorbis packet can come out as no numbers at all, which
        // whatever filters it afterwards would keep hearing.
        for s in &mut samples {
            if !s.is_finite() {
                *s = 0.0;
            }
        }

        Ok(Some(AudioFrame {
            pts_secs: pts,
            sample_rate: decoded.spec().rate(),
            channels: channels as u16,
            samples,
        }))
    }

    /// Drop decoder history (call after a seek).
    pub fn reset(&mut self) {
        self.failing = None;
        self.panics = 0;
        match &mut self.backend {
            AudioBackend::Symphonia(sym) => sym.decoder.reset(),
            AudioBackend::Pcm(_) => {}
            AudioBackend::Opus(d) => d.reset(),
            AudioBackend::Aac(d) => d.reset(),
            AudioBackend::Ac3(d) => d.reset(),
            AudioBackend::Mlp(d) => d.reset(),
            AudioBackend::Dts(d) => d.reset(),
        }
    }
}

/// Timestamp drift of the pushed audio against the samples queued is left
/// alone below this (container timestamps jitter by a millisecond or so);
/// once it adds up to this much, a gap is filled with silence and an
/// overlap trimmed, so the audio stays on the media timeline.
const DRIFT_FIX_SECS: f64 = 0.02;
/// Gaps from this size on are logged (smaller ones are routine: a dropped
/// packet, an encoder's rounding).
const GAP_FILL_MIN_SECS: f64 = 0.1;
/// Overlaps up to this long are trimmed; a bigger step backwards is a
/// discontinuity (left alone, like a gap above [`HOLE_FILL_MAX_SECS`]).
const OVERLAP_TRIM_MAX_SECS: f64 = 0.5;

/// Loudest output volume: 150% (linear gain 1.5). `1.0` is unity gain.
pub const MAX_VOLUME: f64 = 1.5;

/// `volume` clamped to `0.0..=MAX_VOLUME`; `None` for NaN / infinities.
pub fn clamp_volume(volume: f64) -> Option<f64> {
    volume.is_finite().then(|| volume.clamp(0.0, MAX_VOLUME))
}

/// The most a codec puts before the start of the sound it encodes.
const CODEC_START_SECS: f64 = 0.15;
/// Gaps up to this long are filled with silence at once.
const GAP_FILL_MAX_SECS: f64 = 5.0;
/// A longer gap may be one bad timestamp: it is filled only after this much
/// audio in a row says the same ...
const HOLE_CONFIRM_SECS: f64 = 0.15;
/// ... and up to this length in stereo; beyond it is a discontinuity to
/// ignore. The silence is queued as samples (23 MB), so more channels fill
/// proportionally less: a 32-bit television has little memory to spare.
const HOLE_FILL_MAX_SECS: f64 = 60.0;

fn hole_fill_max_secs(channels: usize) -> f64 {
    (HOLE_FILL_MAX_SECS * 2.0 / channels.max(2) as f64).max(GAP_FILL_MAX_SECS)
}

/// Largest audio delay either way, in seconds (see [`AudioOutput::set_delay`]).
pub const MAX_AUDIO_DELAY_SECS: f64 = 5.0;

/// `delay` clamped to `-MAX_AUDIO_DELAY_SECS..=MAX_AUDIO_DELAY_SECS`; `None`
/// for NaN / infinities.
pub fn clamp_audio_delay(delay: f64) -> Option<f64> {
    delay
        .is_finite()
        .then(|| delay.clamp(-MAX_AUDIO_DELAY_SECS, MAX_AUDIO_DELAY_SECS))
}

/// The clock's audio position may drift this far from the queue head before
/// the output re-anchors it.
const RESYNC_TOLERANCE_SECS: f64 = 0.005;

/// No callback for this long: the output device was gone.
const OUTAGE_MIN: std::time::Duration = std::time::Duration::from_millis(500);
/// Without a callback for this long there is no device.
const NO_DEVICE_MS: u64 = 1000;
/// Paused for this long, the device is let go to rest.
#[cfg(not(target_os = "android"))]
const REST_AFTER_MS: u64 = 5000;
/// Audio overdue by less than this after an outage plays anyway.
const CATCH_UP_MIN_SECS: f64 = 0.04;

/// Rates a stream can have; a header that says another is damaged.
const STREAM_RATES: std::ops::RangeInclusive<u32> = 1_000..=768_000;

/// Seconds of queue capacity kept when a seek clears it (see `Inner::clear`).
const QUEUE_KEEP_SECS: usize = 4;

/// Samples up to this magnitude pass the limiter untouched.
const LIMITER_KNEE: f32 = 0.90;
/// And up to this one where nothing was done to the sound that could take it
/// past full scale (a downmix, an effect, a volume above 100%): as it is in the
/// file is how it was meant.
const FULL_SCALE: f32 = 1.0;

#[cfg(not(any(target_os = "android", feature = "webos")))]
/// Device buffer requested from cpal, in frames (~21 ms at 48 kHz). The
/// backend default can be a tiny period that makes the ALSA callback thread
/// (PipeWire's ALSA plugin) spin at a full core.
const DEVICE_BUFFER_FRAMES: u32 = 1024;
/// On Windows, seconds: the device asks every 10 ms, and whenever the answer is
/// later than what is left the sound clicks. As much as on Linux.
#[cfg(not(any(target_os = "android", feature = "webos")))]
const WINDOWS_BUFFER_SECS: f64 = 0.06;

/// Soft-knee limiter: linear (bit-identical) up to [`LIMITER_KNEE`], then a
/// `tanh` curve that approaches but never passes full scale, so loud peaks
/// and volume above 100% round off instead of clipping hard.
fn soft_limit(s: f32) -> f32 {
    let a = s.abs();
    if a <= LIMITER_KNEE {
        return s;
    }
    if !a.is_finite() {
        return if s.is_nan() { 0.0 } else { s.signum() };
    }
    let room = 1.0 - LIMITER_KNEE;
    s.signum() * (LIMITER_KNEE + room * ((a - LIMITER_KNEE) / room).tanh())
}

/// Soft-limit a block if anything in it is louder than `limit`. A NaN or
/// infinite sample fails the `<=` test, so it is still caught. The peak test
/// folds the whole block without an early exit, which lets the compiler
/// vectorise it; the common all-quiet block costs one pass.
fn limit_block(block: &mut [f32], limit: f32) {
    if block.iter().fold(true, |ok, s| ok & (s.abs() <= limit)) {
        return;
    }
    block.iter_mut().for_each(|s| *s = soft_limit(*s));
}

/// `gain` then the soft limiter in one pass over `block`. Samples below the
/// knee come out as `s * gain` exactly, as with two passes.
///
/// Works a cache-sized chunk at a time: scale it (branch-free, vectorised)
/// while folding the peak test, and run the soft limiter over the chunk only
/// if something passed `limit`. `soft_limit` returns an in-range sample
/// unchanged, so with the knee for a limit the result equals
/// `soft_limit(s * gain)` per sample.
fn scale_and_limit(block: &mut [f32], gain: f32, limit: f32) {
    for chunk in block.chunks_mut(256) {
        let mut ok = true;
        for s in chunk.iter_mut() {
            let v = *s * gain;
            ok &= v.abs() <= limit;
            *s = v;
        }
        if !ok {
            chunk.iter_mut().for_each(|s| *s = soft_limit(*s));
        }
    }
}

/// A fixed device buffer of [`DEVICE_BUFFER_FRAMES`] when the device reports
/// a range, the backend default otherwise. `windows`: the range is only how
/// often the device asks; any buffer is taken.
#[cfg(not(any(target_os = "android", feature = "webos")))]
fn device_buffer_size(
    supported: &cpal::SupportedBufferSize,
    rate: u32,
    windows: bool,
) -> cpal::BufferSize {
    if windows {
        return cpal::BufferSize::Fixed((f64::from(rate) * WINDOWS_BUFFER_SECS) as u32);
    }
    match supported {
        cpal::SupportedBufferSize::Range { min, max } if min <= max => {
            cpal::BufferSize::Fixed(DEVICE_BUFFER_FRAMES.clamp(*min, *max))
        }
        _ => cpal::BufferSize::Default,
    }
}

/// How [`AudioOutput::new_with_config`] opens the default output device.
///
/// The default is the classic behaviour: stereo (every source downmixed,
/// Spatial Audio available).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AudioOutputConfig {
    /// Play a source with more than two channels as discrete 5.1 (3 to 6
    /// source channels) or 7.1 (7 or more) PCM instead of downmixing it.
    /// Falls back to the stereo downmix when the output cannot open that
    /// many channels.
    pub prefer_multichannel: bool,
}

/// Output channel count to request for a source of `source_channels`:
/// stereo unless multichannel is preferred and the source has more than two
/// channels, then 5.1 (6) or, for 7 and more source channels, 7.1 (8).
fn wanted_output_channels(source_channels: u16, config: &AudioOutputConfig) -> u16 {
    match source_channels {
        c if !config.prefer_multichannel || c <= 2 => 2,
        3..=6 => 6,
        _ => 8,
    }
}

/// Minimum spacing of cpal stream reopen attempts.
const REOPEN_INTERVAL_MS: u64 = 500;
/// Reopen attempts after a stream error at that pace (~1 min); then one
/// every [`SLOW_REOPEN_INTERVAL_MS`] for as long as it takes: a TV that was
/// off comes back as the only output.
const FAST_REOPEN_ATTEMPTS: u32 = 120;
const SLOW_REOPEN_INTERVAL_MS: u64 = 5_000;
/// `last_attempt_ms` before the first attempt.
const NEVER: u64 = u64::MAX;

/// Milliseconds on a process-wide monotonic clock.
fn now_ms() -> u64 {
    static BASE: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
    BASE.get_or_init(Instant::now).elapsed().as_millis() as u64
}

/// Stream-error recovery bookkeeping for the cpal backend: the error
/// callback raises `needs_reopen`; [`try_begin`](Self::try_begin) lets one
/// caller at a time rebuild the stream, at most every
/// [`REOPEN_INTERVAL_MS`], and less often once it has long failed.
#[derive(Debug)]
struct ReopenState {
    needs_reopen: AtomicBool,
    last_attempt_ms: AtomicU64,
    attempts: AtomicU32,
}

impl Default for ReopenState {
    fn default() -> Self {
        Self {
            needs_reopen: AtomicBool::new(false),
            last_attempt_ms: AtomicU64::new(NEVER),
            attempts: AtomicU32::new(0),
        }
    }
}

impl ReopenState {
    /// The stream reported an error (device gone, server restarted).
    #[cfg_attr(any(target_os = "android", feature = "webos"), allow(dead_code))]
    fn signal(&self) {
        self.needs_reopen.store(true, Ordering::Release);
    }

    fn needs_reopen(&self) -> bool {
        self.needs_reopen.load(Ordering::Acquire)
    }

    /// `true` when the caller should rebuild the stream now: a reopen is
    /// pending and the last attempt is old enough. Claims the attempt
    /// atomically.
    fn try_begin(&self, now_ms: u64) -> bool {
        if !self.needs_reopen() {
            return false;
        }
        let interval = if self.attempts.load(Ordering::Acquire) < FAST_REOPEN_ATTEMPTS {
            REOPEN_INTERVAL_MS
        } else {
            SLOW_REOPEN_INTERVAL_MS
        };
        let last = self.last_attempt_ms.load(Ordering::Acquire);
        if last != NEVER && now_ms.saturating_sub(last) < interval {
            return false;
        }
        if self
            .last_attempt_ms
            .compare_exchange(last, now_ms, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return false;
        }
        // Saturating: the count only picks the pace.
        let attempts = self.attempts.load(Ordering::Acquire);
        self.attempts
            .store(attempts.saturating_add(1), Ordering::Release);
        true
    }

    /// The stream is about to be rebuilt: another error is news.
    #[cfg_attr(any(target_os = "android", feature = "webos"), allow(dead_code))]
    fn begins(&self) {
        self.needs_reopen.store(false, Ordering::Release);
    }

    /// The stream asks for sound: the next failure is a first one.
    #[cfg_attr(any(target_os = "android", feature = "webos"), allow(dead_code))]
    fn works(&self) {
        self.attempts.store(0, Ordering::Release);
    }

    /// Attempts since the stream broke.
    #[cfg_attr(any(target_os = "android", feature = "webos"), allow(dead_code))]
    fn attempts(&self) -> u32 {
        self.attempts.load(Ordering::Acquire)
    }
}

/// Requests to the thread owning a cpal stream.
#[cfg_attr(any(target_os = "android", feature = "webos"), allow(dead_code))]
enum CpalCmd {
    /// Rebuild the stream (a stream error was reported).
    Reopen,
    /// It is to be heard again: a device that rested goes on.
    Wake,
    /// Drop the stream and exit.
    Stop,
}

/// State only the device callback touches. It sits behind a mutex the
/// callback takes with `try_lock` (silence if it ever has to wait): in
/// steady playback nothing else takes it. Producers reach the callback
/// through the lock-free [`SampleRing`] and atomics instead.
struct RenderState {
    /// Interleaved samples in the queue layout at the stream rate, moved
    /// out of the ring; fixed capacity (one second), never grown here.
    queue: VecDeque<f32>,
    resampler: Resampler,
    /// Pitch-preserving speed (WSOLA) between `queue` and the resampler;
    /// bypassed at 1x.
    stretch: TimeStretch,
    /// Time-stretched frames (queue layout, stream rate) not resampled
    /// yet; fixed capacity, kept across speed changes.
    stretched: VecDeque<f32>,
    /// Media frames `stretched` stands for (its frames were produced at
    /// whatever speed was current then, or 1x when drained).
    stretched_media: f64,
    stream_rate: u32,
    /// Media time of the first frame pushed since the last clear.
    base_pts: f64,
    /// Frames taken from `queue` since `base_pts`.
    consumed: u64,
    /// No frame of the current timeline seen yet.
    empty_timeline: bool,
    /// Clock must be re-anchored before the next audible sample.
    needs_sync: bool,
    /// The clear generation this state belongs to (see [`Inner::clear`]).
    gen: u64,
    /// Gain applied at the end of the last callback; the next one ramps
    /// from here to the target so volume changes never click. `None` before
    /// anything was heard: there is nothing to ramp from.
    applied_gain: Option<f32>,
    /// The last blocks handed to the device: how long each takes, and how much
    /// of the film it holds. What still waits in there was made at the speed
    /// of its time.
    sent: VecDeque<(f64, f64)>,
    /// Frames to leave out of what comes next (see [`Inner::splice`]).
    behind: u64,
    /// The sound is coming up from silence: seconds heard of it, and how long it takes.
    fade: Option<(f64, f64)>,
    /// Smart Night Mode, at the device rate in the callback, and whether
    /// it was last told to be on.
    night: NightMode,
    night_on: bool,
    /// When the last unpaused device callback ran (diagnostics).
    last_callback: Option<Instant>,
}

impl RenderState {
    /// Media time of the queue head.
    fn head_pts(&self) -> f64 {
        self.base_pts + self.consumed as f64 / f64::from(self.stream_rate)
    }

    /// Append to `stretched`: run the stretcher for `want` more frames at
    /// `speed`, or drain it unstretched. Returns the queue frames taken.
    fn stretch_more(&mut self, ch: usize, speed: f64, want: Option<usize>) -> usize {
        let before = self.stretched.len() / ch;
        // Never grow `stretched` on the real-time thread: ask for no more
        // than it has room for (a drain needs room for all the stretcher
        // holds, which its working size bounds).
        let room = (self.stretched.capacity() - self.stretched.len()) / ch;
        let (taken, media_per_frame) = match want {
            Some(want) => {
                let want = want.min(room.saturating_sub(self.stretch.hop()));
                if want == 0 {
                    return 0;
                }
                (
                    self.stretch
                        .process(&mut self.queue, &mut self.stretched, speed, want),
                    speed,
                )
            }
            None => {
                self.stretch.drain(&mut self.stretched);
                (0, 1.0)
            }
        };
        let added = self.stretched.len() / ch - before;
        self.stretched_media += added as f64 * media_per_frame;
        taken
    }

    /// Resample from `stretched` into `out`; returns the frames written.
    fn play_stretched(&mut self, ch: usize, out: &mut [f32], step: f64) -> usize {
        let before = self.stretched.len() / ch;
        let r = self.resampler.fill(&mut self.stretched, out, step);
        if self.stretched.len() < ch {
            self.stretched_media = 0.0;
        } else if before > 0 {
            self.stretched_media *= 1.0 - r.consumed as f64 / before as f64;
        }
        r.written
    }

    /// Media seconds this state holds and has not handed to the device:
    /// the local queue, what the stretcher holds and its unplayed output.
    fn held_secs(&self, ch: usize) -> f64 {
        let frames =
            (self.queue.len() / ch) as f64 + self.stretch.held_frames() + self.stretched_media;
        frames / f64::from(self.stream_rate)
    }

    /// A block went to the device: `secs` long, `media` seconds of film.
    fn note_sent(&mut self, secs: f64, media: f64) {
        if self.sent.len() == self.sent.capacity() {
            self.sent.pop_front();
        }
        self.sent.push_back((secs, media));
    }

    /// Film the device holds and has not played, at a latency of `latency`
    /// seconds: that of the last blocks, and at `speed` where none is known.
    fn media_in_device(&self, latency: f64, speed: f64) -> f64 {
        let (mut left, mut media) = (latency.max(0.0), 0.0);
        for &(secs, of_film) in self.sent.iter().rev() {
            if left <= 0.0 || secs <= 0.0 {
                break;
            }
            media += of_film * (left / secs).min(1.0);
            left -= secs;
        }
        media + left.max(0.0) * speed
    }

    /// Forget the old timeline (a seek): keeps every buffer's capacity.
    fn reset_timeline(&mut self) {
        self.sent.clear();
        self.behind = 0;
        self.queue.clear();
        self.resampler.reset();
        self.stretch.reset();
        self.stretched.clear();
        self.stretched_media = 0.0;
        self.consumed = 0;
        self.empty_timeline = true;
        self.needs_sync = true;
        self.night.reset();
    }
}

/// State only `push` touches: rate conversion, the source-layout DSP, the
/// remix to the queue layout and the producer side of the sample ring. The
/// heavy per-packet maths never holds anything the real-time callback waits
/// for. Lock order: `push_state` before `render`.
struct PushState {
    /// Streaming conversion of frames whose rate differs from the stream's.
    converter: Option<RateConverter>,
    /// Reused output buffer of `converter`.
    scratch_rate: Vec<f32>,
    remixers: Vec<Remixer>,
    /// Reused remix buffer for `push`, so steady playback never allocates
    /// a fresh `Vec` per packet.
    scratch_mix: Vec<f32>,
    /// Reused source-layout buffer for the push-side DSP.
    scratch_dsp: Vec<f32>,
    /// What was pushed and may still be queued, as it came: another mix of it
    /// is made when the effects change (see [`Inner::mix_again`]).
    recent: VecDeque<Unmixed>,
    /// Buffers of those that were heard, for the next ones.
    spare: Vec<Vec<f32>>,
    /// The effects changed and the callback has not caught up with the last
    /// change: what was set then.
    mix_later: Option<AudioDspSettings>,
    /// Dialogue Boost / Spatial Audio, at the stream rate on push.
    source_dsp: SourceDsp,
    /// Current DSP settings (sanitised).
    dsp: AudioDspSettings,
    /// Samples that did not fit the ring yet (a long silence fill, or a
    /// burst pushed with no callback running), in order after it.
    pending: VecDeque<f32>,
    /// No frame pushed since the last clear.
    empty_timeline: bool,
    /// Media time of the first frame pushed since the last clear.
    base_pts: f64,
    /// Frames queued (ring and pending) since `base_pts`.
    pushed: u64,
    /// Seconds of audio in a row whose timestamps say there is a gap above
    /// [`GAP_FILL_MAX_SECS`] before it.
    hole_secs: f64,
}

/// Pushed sound in the layout and at the level it came in, at the stream rate.
struct Unmixed {
    /// Its first frame, counted from the timeline's.
    start: u64,
    channels: usize,
    samples: Vec<f32>,
}

impl Unmixed {
    fn end(&self) -> u64 {
        self.start + (self.samples.len() / self.channels) as u64
    }
}

impl PushState {
    /// `input` (of `in_ch` channels) in the queue's layout, appended to
    /// `mixed`: Dialogue Boost and the like on the source layout, the device
    /// remix, then the Spatial Audio crossfade on a stereo output.
    fn mix(&mut self, input: &[f32], in_ch: usize, out_ch: usize, mixed: &mut Vec<f32>) {
        if self.source_dsp.is_idle(in_ch, out_ch) {
            self.remixer(in_ch, out_ch).process_into(input, mixed);
            return;
        }
        let mut pre = std::mem::take(&mut self.scratch_dsp);
        pre.clear();
        pre.extend_from_slice(input);
        // Headroom for the centre boost only matters when the centre is
        // folded into a stereo (or mono) downmix.
        self.source_dsp
            .pre_mix(&mut pre, in_ch, out_ch <= 2 && out_ch < in_ch);
        let from = mixed.len();
        self.remixer(in_ch, out_ch).process_into(&pre, mixed);
        if out_ch == 2 {
            self.source_dsp.spatial(&pre, in_ch, &mut mixed[from..]);
        }
        self.scratch_dsp = pre;
    }

    /// Keeps `samples`, that begin at frame `start`, for another mix, and lets
    /// go of what was heard before `heard`.
    fn remember(&mut self, start: u64, samples: &[f32], channels: usize, heard: u64) {
        while self.recent.front().is_some_and(|r| r.end() <= heard) {
            if let Some(old) = self.recent.pop_front() {
                self.spare.push(old.samples);
            }
        }
        let mut kept = self.spare.pop().unwrap_or_default();
        kept.clear();
        kept.extend_from_slice(samples);
        self.recent.push_back(Unmixed {
            start,
            channels,
            samples: kept,
        });
        self.spare.truncate(4);
    }

    fn remixer(&mut self, in_ch: usize, out_ch: usize) -> &Remixer {
        let idx = match self.remixers.iter().position(|r| r.in_channels() == in_ch) {
            Some(i) => i,
            None => {
                self.remixers.push(Remixer::new(in_ch, out_ch));
                self.remixers.len() - 1
            }
        };
        &self.remixers[idx]
    }

    /// Move what waits in `pending` into the ring, oldest first.
    fn flush_pending(&mut self, ring: &SampleRing) {
        while !self.pending.is_empty() {
            let (a, _) = self.pending.as_slices();
            let n = ring.push_slice(a);
            let whole = n == a.len();
            self.pending.drain(..n);
            if !whole {
                break;
            }
        }
    }

    /// Queue `data` after everything queued so far.
    fn enqueue(&mut self, ring: &SampleRing, data: &[f32]) {
        self.flush_pending(ring);
        let n = if self.pending.is_empty() {
            ring.push_slice(data)
        } else {
            0
        };
        self.pending.extend(data[n..].iter().copied());
    }

    /// Queue `count` samples of silence after everything queued so far.
    fn enqueue_silence(&mut self, ring: &SampleRing, count: usize) {
        self.flush_pending(ring);
        let n = if self.pending.is_empty() {
            ring.push_silence(count)
        } else {
            0
        };
        self.pending.extend(std::iter::repeat_n(0.0f32, count - n));
    }
}

/// Everything the device callback needs; kept apart from the device stream
/// so it is testable without an audio device.
///
/// Decoded audio travels push -> [`SampleRing`] -> the callback's own queue;
/// a seek ([`Inner::clear`]) is a generation bump plus the ring position it
/// cuts at, which the callback applies itself. The callback therefore never
/// waits on the producer, never frees memory and never grows a buffer.
struct Inner {
    render: Mutex<RenderState>,
    /// Push-only DSP state; see [`PushState`].
    push_state: Mutex<PushState>,
    /// Push -> callback samples (queue layout, stream rate).
    ring: SampleRing,
    /// Bumped by every clear; the callback resets when it sees a new one.
    clear_gen: AtomicU64,
    /// Ring position the last clear cut at: what precedes it is stale.
    clear_upto: AtomicU64,
    /// Media time of the first frame of timeline `timeline_gen` (f64 bits),
    /// published by the first push after a clear, before its samples.
    timeline_base: AtomicU64,
    timeline_gen: AtomicU64,
    /// The timeline the callback plays (its generation), and how many frames
    /// of it it took.
    playing_gen: AtomicU64,
    consumed: AtomicU64,
    /// Generation `splice_gen` is no new timeline: what was queued from frame
    /// `splice_at` of this one on was mixed anew.
    splice_gen: AtomicU64,
    splice_at: AtomicU64,
    /// Nothing was done to the samples queued that could take them past full
    /// scale.
    untouched: AtomicBool,
    /// `PushState::pending.len()`, readable without the push lock.
    pending_samples: AtomicU64,
    /// [`RenderState::held_secs`] as `f64` bits, valid for clear generation
    /// `render_gen` only.
    render_secs: AtomicU64,
    render_gen: AtomicU64,
    /// Smart Night Mode on (applied by the callback).
    night_mode: AtomicBool,
    /// Re-anchor the clock at the next callback (a reopened stream).
    force_sync: AtomicBool,
    /// The clock may have run past the queue: drop what is overdue instead
    /// of playing it late (see [`Inner::drop_overdue`]).
    catch_up: AtomicBool,
    /// Wall ms between unpaused device callbacks (diagnostics); the
    /// callback skips a sample rather than wait for a reader.
    callback_ring: Mutex<Ring>,
    /// [`now_ms`] of the last unpaused callback (stall watchdog).
    last_callback_ms: AtomicU64,
    /// Paused since the last callback: some backends stop calling while
    /// paused, which is no outage.
    was_paused: AtomicBool,
    paused: AtomicBool,
    /// Linear output volume as `f64` bits (`1.0` = 100%).
    volume: AtomicU64,
    muted: AtomicBool,
    /// Seconds (`f64` bits) the sound is to come up from silence in, from its next sample on; 0
    /// once the callback took it.
    fade_in: AtomicU64,
    /// Audio delay in seconds as `f64` bits (positive = audio later).
    delay: AtomicU64,
    /// Last measured master clock minus audible audio, seconds as `f64` bits.
    sync_offset: AtomicU64,
    clock: Arc<MasterClock>,
    /// Rate of the queue (fixed at open).
    stream_rate: u32,
    /// Rate the device plays at: fixed at open, except that a reopen may
    /// land on a device running at another rate (a new default device,
    /// e.g. a 44.1 kHz Bluetooth headset); see [`Inner::set_device_rate`].
    device_rate: AtomicU32,
    /// Channel layout of the queue (fixed at open: what the device had).
    device_channels: usize,
    /// Channels the device plays now: the queue layout, unless a reopen
    /// landed on a device with another count (5.1 HDMI unplugged, stereo
    /// speakers left), which the stream callback remixes to.
    out_channels: AtomicU32,
    /// cpal stream-error recovery (unused by the Pulse backend, which
    /// reconnects on its own thread).
    reopen: ReopenState,
    /// Wakes the cpal stream owner thread for a reopen.
    reopen_tx: Mutex<Option<mpsc::Sender<CpalCmd>>>,
    /// Diagnostics, all relaxed: callbacks that got no audio at all ...
    underruns: AtomicU64,
    /// ... callbacks that got less than they asked for ...
    short_callbacks: AtomicU64,
    /// ... and the device frames of silence those played instead.
    underrun_frames: AtomicU64,
    /// Timestamp gaps filled with silence, and their stream-rate frames.
    gap_fills: AtomicU64,
    gap_fill_frames: AtomicU64,
    /// Device latency of the last callback, seconds as `f64` bits.
    device_latency_bits: AtomicU64,
    /// Media time the first sample of the last callback belongs at, the audio
    /// delay included, as `f64` bits; NaN when it was all silence. For an
    /// output that places the sound itself.
    block_pts: AtomicU64,
}

/// Audio output diagnostics counters since the output opened; see
/// [`AudioOutput::diag_counters`].
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct AudioCounters {
    /// Device callbacks that got no audio at all (while not paused and
    /// with a timeline: the end of the stream counts too, so callers
    /// accumulate deltas only mid-stream).
    pub underruns: u64,
    /// Device callbacks that got less audio than they asked for.
    pub short_callbacks: u64,
    /// Device frames of silence those callbacks played instead.
    pub underrun_frames: u64,
    /// Timestamp gaps in the pushed audio filled with silence.
    pub gap_fills: u64,
    /// Stream-rate frames of that silence.
    pub gap_fill_frames: u64,
    /// PulseAudio / PipeWire writes that found the server buffer nearly
    /// empty (0 on cpal).
    pub server_near_underruns: u64,
    /// Device latency reported to the last callback, in seconds.
    pub device_latency_secs: f64,
    pub device_rate: u32,
    pub stream_rate: u32,
    /// Wall ms between device callbacks over the last [`crate::diag::DIAG_WINDOW`].
    pub callback_interval: WindowStats,
}

impl AudioCounters {
    /// [`AudioCounters::underrun_frames`] in milliseconds.
    pub fn underrun_ms(&self) -> f64 {
        frames_ms(self.underrun_frames, self.device_rate)
    }

    /// [`AudioCounters::gap_fill_frames`] in milliseconds.
    pub fn gap_fill_ms(&self) -> f64 {
        frames_ms(self.gap_fill_frames, self.stream_rate)
    }
}

fn frames_ms(frames: u64, rate: u32) -> f64 {
    if rate == 0 {
        0.0
    } else {
        frames as f64 * 1000.0 / f64::from(rate)
    }
}

/// Seconds of audio the push -> callback ring holds before the producer
/// spills into its pending queue (the engine keeps ~1.5 s buffered).
const RING_SECS: usize = 2;
/// Seconds the callback's own queue and the stretcher output hold: far
/// more than any one callback needs, at any speed.
const LOCAL_QUEUE_SECS: usize = 1;
/// Blocks remembered as sent to the device: 2.5 s of the shortest in use.
const SENT_BLOCKS: usize = 256;
/// A change of the effects is heard this much later: what is about to be
/// played stays.
const SPLICE_AHEAD_SECS: f64 = 0.12;
/// Sound the filters are run over before that place, to stand as they stood.
const SPLICE_RUN_IN_SECS: f64 = 0.1;

impl Inner {
    fn new(
        stream_rate: u32,
        device_rate: u32,
        device_channels: usize,
        clock: Arc<MasterClock>,
    ) -> Self {
        let ch = device_channels.max(1);
        let local = (stream_rate as usize)
            .saturating_mul(ch)
            .saturating_mul(LOCAL_QUEUE_SECS);
        Self {
            render: Mutex::new(RenderState {
                queue: VecDeque::with_capacity(local),
                resampler: Resampler::new(ch),
                stretch: TimeStretch::new(ch, stream_rate),
                stretched: VecDeque::with_capacity(local),
                stretched_media: 0.0,
                stream_rate,
                base_pts: 0.0,
                consumed: 0,
                empty_timeline: true,
                needs_sync: true,
                gen: 0,
                applied_gain: None,
                sent: VecDeque::with_capacity(SENT_BLOCKS),
                behind: 0,
                fade: None,
                night: NightMode::new(device_rate),
                night_on: false,
                last_callback: None,
            }),
            push_state: Mutex::new(PushState {
                converter: None,
                scratch_rate: Vec::new(),
                remixers: Vec::new(),
                scratch_mix: Vec::new(),
                scratch_dsp: Vec::new(),
                recent: VecDeque::new(),
                spare: Vec::new(),
                mix_later: None,
                source_dsp: SourceDsp::new(stream_rate),
                dsp: AudioDspSettings::default(),
                pending: VecDeque::new(),
                empty_timeline: true,
                base_pts: 0.0,
                pushed: 0,
                hole_secs: 0.0,
            }),
            ring: SampleRing::new(
                (stream_rate as usize)
                    .saturating_mul(ch)
                    .saturating_mul(RING_SECS),
            ),
            clear_gen: AtomicU64::new(0),
            clear_upto: AtomicU64::new(0),
            timeline_base: AtomicU64::new(0.0f64.to_bits()),
            timeline_gen: AtomicU64::new(u64::MAX),
            playing_gen: AtomicU64::new(u64::MAX),
            consumed: AtomicU64::new(0),
            splice_gen: AtomicU64::new(u64::MAX),
            splice_at: AtomicU64::new(0),
            untouched: AtomicBool::new(false),
            pending_samples: AtomicU64::new(0),
            render_secs: AtomicU64::new(0.0f64.to_bits()),
            render_gen: AtomicU64::new(0),
            night_mode: AtomicBool::new(false),
            force_sync: AtomicBool::new(false),
            catch_up: AtomicBool::new(false),
            callback_ring: Mutex::new(Ring::new()),
            last_callback_ms: AtomicU64::new(NEVER),
            was_paused: AtomicBool::new(false),
            paused: AtomicBool::new(false),
            volume: AtomicU64::new(1.0f64.to_bits()),
            muted: AtomicBool::new(false),
            fade_in: AtomicU64::new(0),
            delay: AtomicU64::new(0.0f64.to_bits()),
            sync_offset: AtomicU64::new(0.0f64.to_bits()),
            clock,
            stream_rate,
            device_rate: AtomicU32::new(device_rate),
            device_channels: ch,
            out_channels: AtomicU32::new(ch as u32),
            reopen: ReopenState::default(),
            reopen_tx: Mutex::new(None),
            underruns: AtomicU64::new(0),
            short_callbacks: AtomicU64::new(0),
            underrun_frames: AtomicU64::new(0),
            gap_fills: AtomicU64::new(0),
            gap_fill_frames: AtomicU64::new(0),
            device_latency_bits: AtomicU64::new(0.0f64.to_bits()),
            block_pts: AtomicU64::new(f64::NAN.to_bits()),
        }
    }

    fn set_paused(&self, paused: bool) {
        self.paused.store(paused, Ordering::Release);
        if paused {
            self.was_paused.store(true, Ordering::Release);
        }
        // (Some devices ask for nothing while paused.)
        self.last_callback_ms.store(now_ms(), Ordering::Relaxed);
    }

    /// A callback asked for `frames_out` frames and got `written`.
    fn note_short_callback(&self, frames_out: usize, written: usize) {
        if written >= frames_out {
            return;
        }
        self.short_callbacks.fetch_add(1, Ordering::Relaxed);
        self.underrun_frames
            .fetch_add((frames_out - written) as u64, Ordering::Relaxed);
        if written == 0 {
            self.underruns.fetch_add(1, Ordering::Relaxed);
        }
    }

    /// Counters since the output opened (`server_near_underruns` is the
    /// backend's and left at 0 here).
    fn diag_counters(&self) -> AudioCounters {
        let ring = *self.callback_ring.lock().unwrap_or_else(|p| p.into_inner());
        AudioCounters {
            underruns: self.underruns.load(Ordering::Relaxed),
            short_callbacks: self.short_callbacks.load(Ordering::Relaxed),
            underrun_frames: self.underrun_frames.load(Ordering::Relaxed),
            gap_fills: self.gap_fills.load(Ordering::Relaxed),
            gap_fill_frames: self.gap_fill_frames.load(Ordering::Relaxed),
            server_near_underruns: 0,
            device_latency_secs: f64::from_bits(self.device_latency_bits.load(Ordering::Relaxed)),
            device_rate: self.device_rate(),
            stream_rate: self.stream_rate,
            callback_interval: ring.stats(),
        }
    }

    /// The rate the device plays at now.
    fn device_rate(&self) -> u32 {
        self.device_rate.load(Ordering::Acquire)
    }

    /// Channels the device plays now (see [`Inner::out_channels`]).
    fn out_channels(&self) -> usize {
        self.out_channels.load(Ordering::Acquire) as usize
    }

    /// The device now plays at `rate` (a reopened stream landed on a device
    /// with another rate): the callback resamples the queue, which stays at
    /// the stream rate, to `rate` from its next call on. The resampler's
    /// history and Night Mode's time constants belonged to the old rate;
    /// the clock re-anchors (the device latency changes with the device).
    /// Call it before the new stream starts calling back.
    #[cfg_attr(any(target_os = "android", feature = "webos"), allow(dead_code))]
    fn set_device_rate(&self, rate: u32) {
        let rate = rate.clamp(8_000, 192_000);
        let mut rs = self.lock_render();
        if self.device_rate.swap(rate, Ordering::AcqRel) == rate {
            return;
        }
        rs.resampler.reset();
        rs.night.set_sample_rate(rate);
        rs.needs_sync = true;
    }

    /// Re-anchor the clock at the next callback (the device changed), after
    /// dropping what fell due while no device played.
    #[cfg_attr(any(target_os = "android", feature = "webos"), allow(dead_code))]
    fn request_sync(&self) {
        self.catch_up.store(true, Ordering::Release);
        self.force_sync.store(true, Ordering::Release);
    }

    /// After a stream error: ask the owner thread to rebuild the stream,
    /// rate-limited by [`ReopenState::try_begin`].
    fn request_reopen_if_needed(&self) {
        if !self.reopen.needs_reopen() || !self.reopen.try_begin(now_ms()) {
            return;
        }
        let tx = self.reopen_tx.lock().unwrap_or_else(|p| p.into_inner());
        let sent = tx
            .as_ref()
            .is_some_and(|tx| tx.send(CpalCmd::Reopen).is_ok());
        if !sent {
            // No owner thread to do it: hand the attempt back.
            let attempts = &self.reopen.attempts;
            let a = attempts.load(Ordering::Acquire);
            if a > 0 {
                let _ = attempts.compare_exchange(a, a - 1, Ordering::AcqRel, Ordering::Acquire);
            }
        }
    }

    /// The callback state, waiting for it (never on the real-time thread).
    #[cfg_attr(feature = "webos", allow(dead_code))]
    fn lock_render(&self) -> MutexGuard<'_, RenderState> {
        self.render.lock().unwrap_or_else(|p| p.into_inner())
    }

    fn lock_push(&self) -> MutexGuard<'_, PushState> {
        self.push_state.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// Publish how much `pending` holds for the lock-free readers.
    fn publish_pending(&self, ps: &PushState) {
        self.pending_samples
            .store(ps.pending.len() as u64, Ordering::Release);
    }

    fn push(&self, frame: &AudioFrame) -> Result<()> {
        if frame.channels == 0 || frame.sample_rate == 0 {
            return Err(PlayerError::Audio(format!(
                "invalid audio frame: {} channels at {} Hz",
                frame.channels, frame.sample_rate
            )));
        }
        self.request_reopen_if_needed();
        let in_ch = usize::from(frame.channels);
        if frame.samples.len() < in_ch {
            return Ok(());
        }
        let out_ch = self.device_channels;
        // The stream rate never changes after open.
        let rate = self.stream_rate;

        let mut guard = self.lock_push();
        let ps = &mut *guard;
        self.drop_unheard(ps);
        if let Some(old) = ps.mix_later.take() {
            self.mix_again(ps, old);
        }
        // Another rate (a track switch): a stateful streaming converter, so
        // consecutive frames join without clicks or phase jumps.
        let mut converted = std::mem::take(&mut ps.scratch_rate);
        let input: &[f32] = if frame.sample_rate != rate {
            let conv = match ps.converter.take() {
                Some(c) if c.matches(in_ch, frame.sample_rate, rate) => c,
                _ => RateConverter::new(in_ch, frame.sample_rate, rate),
            };
            let conv = ps.converter.insert(conv);
            converted.clear();
            conv.process_into(&frame.samples, &mut converted);
            &converted
        } else {
            ps.converter = None;
            &frame.samples
        };

        let mut mixed = std::mem::take(&mut ps.scratch_mix);
        mixed.clear();
        self.untouched.store(
            in_ch == out_ch && ps.source_dsp.is_idle(in_ch, out_ch),
            Ordering::Relaxed,
        );
        ps.mix(input, in_ch, out_ch, &mut mixed);

        let mut skip = 0;
        if ps.empty_timeline {
            // A codec's first samples may belong before the start (what it
            // takes to get going): played, all the rest would come late.
            if (-CODEC_START_SECS..0.0).contains(&frame.pts_secs) {
                skip = (-frame.pts_secs * f64::from(rate)).round() as usize;
                if skip * out_ch >= mixed.len() {
                    ps.scratch_mix = mixed;
                    ps.scratch_rate = converted;
                    return Ok(());
                }
            }
            let base = if frame.pts_secs.is_finite() {
                frame.pts_secs.max(0.0)
            } else {
                0.0
            };
            self.start_timeline(ps, base);
        } else if frame.pts_secs.is_finite() {
            // Where this frame lands against where its timestamp says it
            // belongs. Timestamps jitter (millisecond container clocks), so
            // nothing is done until the drift adds up to `DRIFT_FIX_SECS`;
            // then a gap is filled with silence and an overlap trimmed, so
            // the audio stays on the media timeline. Bigger jumps either
            // way are discontinuities, left alone; a bigger gap that stays
            // is a hole in the track.
            let mut tail = ps.base_pts + ps.pushed as f64 / f64::from(rate);
            if self.begin_after_hole(ps, tail, frame.pts_secs) {
                tail = frame.pts_secs;
            }
            let drift = frame.pts_secs - tail;
            let hole = drift > GAP_FILL_MAX_SECS && drift <= hole_fill_max_secs(out_ch);
            let confirmed = hole && ps.hole_secs >= HOLE_CONFIRM_SECS;
            ps.hole_secs = if hole && !confirmed {
                ps.hole_secs + (mixed.len() / out_ch) as f64 / f64::from(rate)
            } else {
                0.0
            };
            if confirmed || (DRIFT_FIX_SECS..=GAP_FILL_MAX_SECS).contains(&drift) {
                let frames = (drift * f64::from(rate)).round() as usize;
                if drift >= GAP_FILL_MIN_SECS {
                    log::debug!("audio: filling {drift:.3}s gap with silence");
                    // Part of it may be over already.
                    self.catch_up.store(true, Ordering::Release);
                }
                ps.enqueue_silence(&self.ring, frames * out_ch);
                ps.pushed += frames as u64;
                self.gap_fills.fetch_add(1, Ordering::Relaxed);
                self.gap_fill_frames
                    .fetch_add(frames as u64, Ordering::Relaxed);
            } else if (-OVERLAP_TRIM_MAX_SECS..=-DRIFT_FIX_SECS).contains(&drift) {
                let frames = (-drift * f64::from(rate)).round() as usize;
                skip = frames.min(mixed.len() / out_ch);
                log::debug!("audio: trimming {skip} overlapping frames");
            }
        }
        let body = &mixed[skip * out_ch..];
        let heard = if self.playing_gen.load(Ordering::Acquire) == self.gen() {
            let run_in = (SPLICE_RUN_IN_SECS * f64::from(rate)) as u64;
            self.consumed.load(Ordering::Acquire).saturating_sub(run_in)
        } else {
            0
        };
        ps.remember(ps.pushed, &input[skip * in_ch..], in_ch, heard);
        ps.enqueue(&self.ring, body);
        ps.pushed += (body.len() / out_ch) as u64;
        self.publish_pending(ps);
        ps.scratch_mix = mixed;
        ps.scratch_rate = converted;
        Ok(())
    }

    /// The track has a hole: everything up to `tail` was heard, the time went on without sound, and
    /// what comes now belongs at `pts`. It begins a timeline of its own, where the time is (queued
    /// behind the old one it would take the clock, and the picture, back to where the hole began).
    /// Returns whether it does.
    fn begin_after_hole(&self, ps: &mut PushState, tail: f64, pts: f64) -> bool {
        /// Sound is read no further ahead than that.
        const NEAR: f64 = 10.0;
        let now = self.clock.current_time() - self.delay();
        let dry = self.buffered_secs() < CATCH_UP_MIN_SECS;
        let hole = pts - tail > GAP_FILL_MAX_SECS;
        if !(hole && dry && now > tail + GAP_FILL_MIN_SECS && (pts - now).abs() < NEAR) {
            return false;
        }
        // Heard once it is through the device: that much of the time is over by then.
        let way = f64::from_bits(self.device_latency_bits.load(Ordering::Relaxed));
        let from = (now + way * self.clock.speed()).clamp(0.0, pts.max(0.0));
        log::debug!("audio: a hole of {:.1}s; going on at {pts:.3}s", pts - tail);
        self.cut(ps);
        self.start_timeline(ps, from);
        let frames = ((pts - from) * f64::from(self.stream_rate)).round() as usize;
        ps.enqueue_silence(&self.ring, frames * self.device_channels);
        ps.pushed = frames as u64;
        true
    }

    /// No device has taken anything for a while (it was unplugged, and nothing is in its place):
    /// what fell due meanwhile goes, or the sound of the whole film would pile up here.
    fn drop_unheard(&self, ps: &mut PushState) {
        let last = self.last_callback_ms.load(Ordering::Relaxed);
        let gone = last != NEVER && now_ms().saturating_sub(last) >= NO_DEVICE_MS;
        let (clock_paused, speed, _) = self.clock.audio_view();
        if !gone || clock_paused || self.paused.load(Ordering::Acquire) {
            return;
        }
        // (Nobody else wants it now.)
        let Ok(mut rs) = self.render.try_lock() else {
            return;
        };
        if self.take_from_ring(&mut rs) && !rs.empty_timeline {
            self.drop_overdue(&mut rs, Some(ps), speed, 0.0);
            self.publish_held(&rs);
        }
    }

    /// Begins a new timeline (after an open or a clear) at `base`, ahead of its
    /// first frame: the silence up to that is filled in like any gap, a long one
    /// at once (played first, that frame would be heard far too early). Nothing
    /// happens once there is a frame, or where the gap is too long to fill.
    fn begin_at(&self, base: f64, first: f64) {
        let mut ps = self.lock_push();
        let base = base - self.delay();
        let longest = hole_fill_max_secs(self.device_channels);
        if ps.empty_timeline && (0.0..=longest).contains(&(first - base)) {
            // (Before the film's start where its sound is set to come later.)
            self.start_timeline(&mut ps, base.max(-MAX_AUDIO_DELAY_SECS));
            ps.hole_secs = HOLE_CONFIRM_SECS;
        }
    }

    fn start_timeline(&self, ps: &mut PushState, base: f64) {
        ps.base_pts = base;
        ps.pushed = 0;
        ps.empty_timeline = false;
        // Before the first sample: the callback reads the base once it
        // sees samples of this generation.
        self.timeline_base.store(base.to_bits(), Ordering::Release);
        self.timeline_gen
            .store(self.clear_gen.load(Ordering::Acquire), Ordering::Release);
    }

    fn set_dsp(&self, settings: AudioDspSettings) {
        let s = settings.sanitized();
        let mut ps = self.lock_push();
        let old = std::mem::replace(&mut ps.dsp, s);
        ps.source_dsp.set_settings(s);
        self.night_mode.store(s.night_mode, Ordering::Release);
        // (Night Mode works on what the callback plays.)
        let mixed_in = |s: AudioDspSettings| AudioDspSettings {
            night_mode: false,
            ..s
        };
        if mixed_in(old) != mixed_in(s) {
            self.mix_again(&mut ps, old);
        }
    }

    /// The generation in force.
    fn gen(&self) -> u64 {
        self.clear_gen.load(Ordering::Acquire)
    }

    /// The effects changed from `old`. What is queued was mixed with those, a
    /// second and a half of it: from a moment ahead on it is mixed anew, so the
    /// change is heard at once.
    fn mix_again(&self, ps: &mut PushState, old: AudioDspSettings) {
        if ps.empty_timeline {
            return;
        }
        let (gen, ch) = (self.gen(), self.device_channels);
        let playing = self.playing_gen.load(Ordering::Acquire) == gen;
        if !playing && self.splice_gen.load(Ordering::Acquire) == gen {
            // The last change is not taken yet (paused, say): with the next
            // frame then.
            ps.mix_later = Some(old);
            return;
        }
        let secs = |s: f64| (s * f64::from(self.stream_rate)) as u64;
        let total = ps.pushed;
        let at = if playing {
            // What waits in `pending` is not to be had for the time until then.
            let near = total - (ps.pending.len() / ch) as u64;
            let ahead = secs(SPLICE_AHEAD_SECS * self.clock.speed().max(1.0));
            (self.consumed.load(Ordering::Acquire) + ahead).min(near)
        } else {
            0
        };
        if at >= total {
            return;
        }
        let recent = std::mem::take(&mut ps.recent);
        let mut mixed = std::mem::take(&mut ps.scratch_mix);
        // Up to there the filters stand as they stood.
        ps.source_dsp.set_settings(old);
        ps.source_dsp.reset();
        let from = at.saturating_sub(secs(SPLICE_RUN_IN_SECS));
        for r in recent.iter().filter(|r| r.end() > from && r.start < at) {
            let range = from.max(r.start) - r.start..at.min(r.end()) - r.start;
            let range = range.start as usize * r.channels..range.end as usize * r.channels;
            mixed.clear();
            ps.mix(&r.samples[range], r.channels, ch, &mut mixed);
        }
        ps.source_dsp.set_settings(ps.dsp);
        ps.pending.clear();
        self.clear_upto
            .store(self.ring.write_pos(), Ordering::Release);
        self.splice_at.store(at, Ordering::Release);
        if playing {
            self.splice_gen.store(gen + 1, Ordering::Release);
        }
        self.clear_gen.fetch_add(1, Ordering::AcqRel);
        self.timeline_gen.store(gen + 1, Ordering::Release);
        ps.pushed = at;
        for r in &recent {
            if r.end() <= ps.pushed {
                continue;
            }
            // Between them there was silence.
            let gap = r.start.saturating_sub(ps.pushed);
            ps.enqueue_silence(&self.ring, gap as usize * ch);
            ps.pushed += gap;
            let skip = (ps.pushed - r.start) as usize * r.channels;
            mixed.clear();
            ps.mix(&r.samples[skip..], r.channels, ch, &mut mixed);
            ps.enqueue(&self.ring, &mixed);
            ps.pushed = r.end();
        }
        let rest = total.saturating_sub(ps.pushed);
        ps.enqueue_silence(&self.ring, rest as usize * ch);
        ps.pushed = total;
        self.publish_pending(ps);
        let idle = ps.source_dsp.is_idle(ch, ch);
        self.untouched.store(
            idle && recent.iter().all(|r| r.channels == ch),
            Ordering::Relaxed,
        );
        ps.recent = recent;
        ps.scratch_mix = mixed;
    }

    /// The callback's part of that: what was queued stays up to the frame from
    /// which on it was mixed anew.
    fn splice(&self, rs: &mut RenderState) {
        let ch = self.device_channels;
        let upto = self.clear_upto.load(Ordering::Acquire);
        let at = self.splice_at.load(Ordering::Acquire);
        let have = rs.queue.len() / ch;
        let want = at.saturating_sub(rs.consumed) as usize;
        if have > want {
            rs.queue.truncate(want * ch);
        } else {
            let room = rs.queue.capacity() - rs.queue.len();
            let more = ((want - have) * ch).min(room);
            self.ring.pop_into(&mut rs.queue, more, upto, ch);
        }
        self.ring.skip_to(upto);
        // Later than reckoned with: what is over by now goes.
        rs.behind = rs.consumed.saturating_sub(at);
    }

    fn dsp(&self) -> AudioDspSettings {
        self.lock_push().dsp
    }

    fn set_delay(&self, delay: f64) {
        if let Some(delay) = clamp_audio_delay(delay) {
            self.delay.store(delay.to_bits(), Ordering::Release);
        }
    }

    fn delay(&self) -> f64 {
        f64::from_bits(self.delay.load(Ordering::Acquire))
    }

    fn sync_offset_ms(&self) -> f64 {
        f64::from_bits(self.sync_offset.load(Ordering::Acquire)) * 1_000.0
    }

    /// Drop everything queued (a seek). Lock-free for the callback: the cut
    /// is a ring position plus a new generation, which the callback applies
    /// on its next call (resetting its own queue and filters).
    fn clear(&self) {
        let mut ps = self.lock_push();
        ps.converter = None;
        ps.source_dsp.reset();
        self.cut(&mut ps);
    }

    /// Everything queued so far belongs to a timeline that is over.
    fn cut(&self, ps: &mut PushState) {
        ps.pending.clear();
        // A long seek-ahead can leave the spill queue large: hand it back.
        let keep = (self.stream_rate as usize)
            .saturating_mul(self.device_channels)
            .saturating_mul(QUEUE_KEEP_SECS);
        ps.pending.shrink_to(keep);
        ps.empty_timeline = true;
        ps.pushed = 0;
        ps.hole_secs = 0.0;
        ps.mix_later = None;
        ps.recent.clear();
        self.publish_pending(ps);
        self.clear_upto
            .store(self.ring.write_pos(), Ordering::Release);
        self.clear_gen.fetch_add(1, Ordering::AcqRel);
    }

    fn set_volume(&self, volume: f64) {
        if let Some(volume) = clamp_volume(volume) {
            self.volume.store(volume.to_bits(), Ordering::Release);
        }
    }

    fn volume(&self) -> f64 {
        f64::from_bits(self.volume.load(Ordering::Acquire))
    }

    fn set_muted(&self, muted: bool) {
        self.muted.store(muted, Ordering::Release);
    }

    fn is_muted(&self) -> bool {
        self.muted.load(Ordering::Acquire)
    }

    fn fade_in(&self, secs: f64) {
        let secs = if secs.is_finite() {
            secs.clamp(0.0, 10.0)
        } else {
            0.0
        };
        self.fade_in.store(secs.to_bits(), Ordering::Release);
    }

    /// The gain the device output should reach: 0 when muted.
    fn target_gain(&self) -> f32 {
        if self.is_muted() {
            0.0
        } else {
            self.volume() as f32
        }
    }

    /// Media seconds queued and not yet handed to the device: the ring past
    /// the last clear, the producer's spill queue, and what the callback
    /// holds (its queue and the time-stretcher) unless a clear made that
    /// stale. Lock-free.
    fn buffered_secs(&self) -> f64 {
        let gen = self.clear_gen.load(Ordering::Acquire);
        let upto = self.clear_upto.load(Ordering::Acquire);
        let samples =
            self.ring.len_after(upto) as u64 + self.pending_samples.load(Ordering::Acquire);
        let (render_gen, held) = (
            self.render_gen.load(Ordering::Acquire),
            f64::from_bits(self.render_secs.load(Ordering::Acquire)),
        );
        let held = if render_gen == gen {
            held
        } else if render_gen + 1 == gen && self.splice_gen.load(Ordering::Acquire) == gen {
            // It keeps what comes before the splice.
            held.min(SPLICE_AHEAD_SECS)
        } else {
            0.0
        };
        samples as f64 / self.device_channels as f64 / f64::from(self.stream_rate) + held
    }

    /// Bring the callback state up to date with the producers: apply a
    /// clear, adopt a new timeline's base, and move ring samples into the
    /// local queue. Never blocks; returns `false` when a clear raced it
    /// (play silence this once).
    fn take_from_ring(&self, rs: &mut RenderState) -> bool {
        let ch = self.device_channels;
        // Samples waiting in the spill queue: move them along if the
        // producer is not busy (it does the same on every push).
        if self.pending_samples.load(Ordering::Acquire) > 0 && self.ring.free() > 0 {
            if let Ok(mut ps) = self.push_state.try_lock() {
                ps.flush_pending(&self.ring);
                self.publish_pending(&ps);
            }
        }
        // Order matters: the write position first (everything before it is
        // visible, including the base a first push stored before writing),
        // then the base, then the generation. A clear between them shows
        // up in `gen`.
        let until = self.ring.write_pos();
        let base = f64::from_bits(self.timeline_base.load(Ordering::Acquire));
        let tl_gen = self.timeline_gen.load(Ordering::Acquire);
        let gen = self.clear_gen.load(Ordering::Acquire);
        if gen != rs.gen {
            let spliced = self.splice_gen.load(Ordering::Acquire) == gen;
            if spliced && rs.gen + 1 == gen && !rs.empty_timeline {
                self.splice(rs);
                self.playing_gen.store(gen, Ordering::Release);
            } else {
                rs.reset_timeline();
                self.ring.skip_to(self.clear_upto.load(Ordering::Acquire));
                self.consumed.store(0, Ordering::Release);
            }
            rs.gen = gen;
            self.publish_held(rs);
            self.render_gen.store(gen, Ordering::Release);
        }
        if rs.empty_timeline {
            if tl_gen != gen || until <= self.ring.read_pos() {
                return true;
            }
            rs.base_pts = base;
            rs.consumed = 0;
            rs.empty_timeline = false;
            rs.needs_sync = true;
            self.playing_gen.store(gen, Ordering::Release);
        }
        let waiting = |ring: &SampleRing| until.saturating_sub(ring.read_pos()) as usize;
        if rs.behind > 0 {
            let over = rs.behind.min((waiting(&self.ring) / ch) as u64);
            self.ring.skip_to(self.ring.read_pos() + over * ch as u64);
            rs.behind -= over;
        }
        let spare = rs.queue.capacity() - rs.queue.len();
        // Told before it moves: whoever looks in between counts it twice, not
        // as gone (the engine would take that for a stall).
        let moving = waiting(&self.ring).min(spare) / ch;
        let held = rs.held_secs(ch) + moving as f64 / f64::from(rs.stream_rate);
        self.render_secs.store(held.to_bits(), Ordering::Release);
        self.ring.pop_into(&mut rs.queue, spare, until, ch);
        // A clear after `gen` was read: this callback's samples may mix
        // two timelines; the next one starts over cleanly.
        self.clear_gen.load(Ordering::Acquire) == gen
    }

    /// Without callbacks (no output device) the clock runs on wall time and
    /// the queue waits. Playing it from where it stopped would pull the
    /// clock and the picture back by the whole outage, so what fell due
    /// meanwhile is dropped. Real-time safe like [`Inner::render`]. `ps`: the
    /// producer's side, if the caller has it. Returns whether anything was
    /// dropped.
    fn drop_overdue(
        &self,
        rs: &mut RenderState,
        ps: Option<&mut PushState>,
        speed: f64,
        device_latency: f64,
    ) -> bool {
        // In step, the clock is behind the queue head by all the latency
        // there is; never past it.
        let late = self.clock.current_time() - self.delay() - rs.head_pts();
        if !late.is_finite() || late < CATCH_UP_MIN_SECS {
            return false;
        }
        // The head is heard `device_latency` from now.
        let late = late + device_latency.max(0.0) * speed;
        let ch = self.device_channels;
        let mut frames = (late * f64::from(rs.stream_rate)) as usize;
        let mut dropped = 0;
        rs.resampler.reset();
        rs.stretch.reset();
        rs.stretched.clear();
        rs.stretched_media = 0.0;
        let n = frames.min(rs.queue.len() / ch);
        rs.queue.drain(..n * ch);
        (frames, dropped) = (frames - n, dropped + n);
        let n = frames.min(self.ring.len_after(0) / ch);
        self.ring.skip_to(self.ring.read_pos() + (n * ch) as u64);
        (frames, dropped) = (frames - n, dropped + n);
        let mut spill = |ps: &mut PushState| {
            let n = frames.min(ps.pending.len() / ch);
            ps.pending.drain(..n * ch);
            dropped += n;
            self.publish_pending(ps);
        };
        match ps {
            _ if frames == 0 => {}
            Some(ps) => spill(ps),
            None => {
                if let Ok(mut ps) = self.push_state.try_lock() {
                    spill(&mut ps);
                }
            }
        }
        rs.consumed += dropped as u64;
        dropped > 0
    }

    /// Publish what the callback holds, for [`Inner::buffered_secs`].
    fn publish_held(&self, rs: &RenderState) {
        let secs = rs.held_secs(self.device_channels);
        self.render_secs.store(secs.to_bits(), Ordering::Release);
        self.consumed.store(rs.consumed, Ordering::Release);
    }

    /// Note an unpaused callback for the interval statistics.
    fn note_callback_time(&self, rs: &mut RenderState) {
        let now = crate::time::awake_now();
        if let Some(prev) = rs.last_callback.replace(now) {
            if let Ok(mut ring) = self.callback_ring.try_lock() {
                ring.push(now.saturating_duration_since(prev).as_secs_f32() * 1000.0);
            }
        }
    }

    /// Device callback body: fill `out` (interleaved, queue layout) and move
    /// the clock. `device_latency` is wall seconds until `out` is audible.
    /// Returns `false` when paused: `out` is silence outside the timeline and
    /// nothing was consumed (a pause's rewind must not write it again).
    ///
    /// Real-time safe: no allocation, no freeing, and no waiting on another
    /// thread (the callback state is only ever `try_lock`ed here, the clock
    /// is locked twice).
    fn render(&self, out: &mut [f32], device_latency: f64) -> bool {
        out.fill(0.0);
        self.block_pts.store(f64::NAN.to_bits(), Ordering::Relaxed);
        // Paused or not, the stream is alive (the stall watchdog's input).
        self.last_callback_ms.store(now_ms(), Ordering::Relaxed);
        let (clock_paused, speed, audio_pos) = self.clock.audio_view();
        let mut guard = match self.render.try_lock() {
            Ok(g) => g,
            Err(std::sync::TryLockError::Poisoned(p)) => p.into_inner(),
            // A control call (a device-rate change) holds it: silence now.
            Err(std::sync::TryLockError::WouldBlock) => return true,
        };
        let rs = &mut *guard;
        // A frozen master clock (pause, re-buffer) counts as paused too: the
        // host may pause the clock before the output flag catches up, and
        // audio consumed then would be lost and drift the timeline.
        if self.paused.load(Ordering::Acquire) || clock_paused {
            // A pause is no callback gap: restart the interval timing.
            rs.last_callback = None;
            return false;
        }
        if device_latency.is_finite() {
            self.device_latency_bits
                .store(device_latency.to_bits(), Ordering::Relaxed);
        }
        if self.was_paused.swap(false, Ordering::AcqRel) {
            rs.last_callback = None;
            // The device played out meanwhile.
            rs.sent.clear();
        }
        let silent = |t: Instant| crate::time::awake_now().saturating_duration_since(t);
        if rs.last_callback.is_some_and(|t| silent(t) >= OUTAGE_MIN) {
            // The device was gone (every backend reopens it by itself).
            self.catch_up.store(true, Ordering::Release);
        }
        self.note_callback_time(rs);
        if self.force_sync.swap(false, Ordering::AcqRel) {
            rs.needs_sync = true;
        }
        let night_on = self.night_mode.load(Ordering::Acquire);
        if night_on != rs.night_on {
            rs.night.set_enabled(night_on);
            rs.night_on = night_on;
        }
        let ch = self.device_channels;
        let frames_out = out.len() / ch;
        let device_rate = f64::from(self.device_rate());
        // (Silence takes its time too.)
        let block_secs = frames_out as f64 / device_rate;
        let mut clean = self.take_from_ring(rs);
        if clean
            && !rs.empty_timeline
            && self.catch_up.load(Ordering::Acquire)
            && self.drop_overdue(rs, None, speed, device_latency)
        {
            rs.needs_sync = true;
            clean = self.take_from_ring(rs);
        }
        if rs.empty_timeline || !clean {
            self.publish_held(rs);
            rs.note_sent(block_secs, block_secs * speed);
            return true;
        }
        let idle = rs.queue.is_empty() && rs.stretched.is_empty() && !rs.stretch.is_active();
        if !rs.needs_sync && idle {
            // Nothing queued: the whole callback is silence.
            self.note_short_callback(frames_out, 0);
            rs.note_sent(block_secs, block_secs * speed);
            return true;
        }
        let rate = rs.stream_rate;
        let stretching = !stretch::is_unity(speed);
        // Media frames per device frame, whichever path plays them.
        let media_step = f64::from(rate) * speed / device_rate;
        // Device frames per stretched frame: the WSOLA output already plays
        // at `speed`, so the resampler only converts the rate.
        let stretch_step = f64::from(rate) / device_rate;

        // Media time of the queue head before this callback takes anything.
        let head = rs.head_pts();
        if !stretching && rs.stretch.is_active() {
            // Back to 1x: what the stretcher holds plays on unstretched.
            rs.stretch_more(ch, speed, None);
        }
        let mut written = 0;
        let mut taken = 0;
        while written < frames_out {
            let rest = &mut out[written * ch..frames_out * ch];
            if stretching {
                let want = ((frames_out - written) as f64 * stretch_step).ceil() as usize + 4;
                let have = rs.stretched.len() / ch;
                if have < want {
                    taken += rs.stretch_more(ch, speed, Some(want - have));
                }
                written += rs.play_stretched(ch, rest, stretch_step);
                if written < frames_out {
                    // The queue ran dry (end of stream, underrun): play out
                    // what the stretcher holds rather than strand it.
                    if rs.stretch.is_active() {
                        rs.stretch_more(ch, speed, None);
                        if !rs.stretched.is_empty() {
                            continue;
                        }
                    }
                    break;
                }
            } else if !rs.stretched.is_empty() {
                // Stretched leftovers play first, then the queue again.
                let n = rs.play_stretched(ch, rest, media_step);
                written += n;
                if n == 0 {
                    break;
                }
            } else {
                let r = rs.resampler.fill(&mut rs.queue, rest, media_step);
                taken += r.consumed;
                written += r.written;
                break;
            }
        }
        rs.consumed += taken as u64;
        self.publish_held(rs);
        self.note_short_callback(frames_out, written);
        if written == 0 {
            // Underrun (e.g. one leftover frame the resampler cannot use
            // yet): output silence and leave the clock alone. Re-anchoring
            // it here would pin the master clock at `head` on every callback
            // and starve the video presenter waiting for it.
            rs.note_sent(block_secs, block_secs * speed);
            return true;
        }
        // In step again.
        self.catch_up.store(false, Ordering::Release);

        // The clock follows the audio shifted by the user's audio delay: a
        // positive delay makes the clock read `head + delay` while `head` is
        // played, so the matching video shows `delay` seconds earlier (the
        // audio is late). The clock cannot go below 0.
        let delay = self.delay();
        let anchor = (head + delay).max(0.0);
        // Resync on a fresh timeline, a delay change, or if someone moved the
        // clock's audio position (e.g. `MasterClock::set_time` without a
        // `clear`).
        let resync = rs.needs_sync || (audio_pos - anchor).abs() > RESYNC_TOLERANCE_SECS;
        // Smart Night Mode on what is about to be heard, before volume and
        // the limiter, so its make-up gain can never clip.
        rs.night.process(&mut out[..written * ch], ch);
        // Volume and mute: ramp linearly from the previous callback's gain
        // to the target over this buffer (no zipper noise or clicks), then
        // soft-limit what a gain above unity (or resampler overshoot) pushed
        // towards full scale. Muted output
        // still consumes the queue, so the clock keeps running.
        let mut target = self.target_gain();
        let frames = out.len() / ch;
        let asked = f64::from_bits(self.fade_in.swap(0, Ordering::AcqRel));
        if asked > 0.0 {
            rs.fade = Some((0.0, asked));
            rs.applied_gain = Some(0.0);
        }
        if let Some((heard, all)) = &mut rs.fade {
            *heard += frames as f64 / device_rate;
            let part = (*heard / *all).min(1.0) as f32;
            // The ear goes by ratios: a square comes up evenly.
            target *= part * part;
            if part >= 1.0 {
                rs.fade = None;
            }
        }
        // The first block heard is at its volume from the start: ramped down
        // from 100% it would tick out of a muted film.
        let start = rs.applied_gain.unwrap_or(target);
        let as_it_is = self.untouched.load(Ordering::Relaxed)
            && !rs.night.is_active()
            && start.max(target) <= 1.0;
        let limit = if as_it_is { FULL_SCALE } else { LIMITER_KNEE };
        let block = &mut *out;
        if start == target {
            if target == 1.0 {
                // Unity: only the limiter, and only when a sample reaches it.
                limit_block(block, limit);
            } else {
                scale_and_limit(block, target, limit);
            }
        } else if frames > 0 {
            let step = (target - start) / frames as f32;
            for (i, frame) in block.chunks_mut(ch).enumerate() {
                let gain = start + step * (i + 1) as f32;
                frame.iter_mut().for_each(|s| *s *= gain);
            }
            limit_block(block, limit);
        }
        rs.applied_gain = Some(target);
        // The clock's audio position is now the queue head. What is audible
        // right now is the first sample just written, still `device_latency`
        // away, which sits behind the head by what the stretcher holds, the
        // stretched frames and resampler look-ahead not played yet (each
        // worth `speed` media frames while stretching), plus the media this
        // callback produced.
        let lookahead = rs.resampler.lag_frames() * if stretching { speed } else { 1.0 };
        let of_film = written as f64 * media_step;
        let lag_frames = rs.stretch.held_frames() + rs.stretched_media + lookahead + of_film;
        let first = head + (taken as f64 - lag_frames) / f64::from(rate);
        let in_device = rs.media_in_device(device_latency, speed);
        let latency = lag_frames / f64::from(rate) + in_device;
        let silent_secs = block_secs - written as f64 / device_rate;
        rs.note_sent(
            block_secs,
            of_film / f64::from(rate) + silent_secs.max(0.0) * speed,
        );
        // One clock update: latency, re-anchor, advance (in that order).
        let (synced, now) =
            self.clock
                .on_audio_callback(resync.then_some(anchor), latency, taken as u64, rate);
        if synced {
            // A clock paused mid-callback refuses the anchor: keep asking.
            rs.needs_sync = false;
        }
        // Stats: master clock minus the media time of the audible sample.
        let audible = first - in_device;
        self.block_pts
            .store((first + delay).to_bits(), Ordering::Relaxed);
        let offset = now - audible;
        if offset.is_finite() {
            self.sync_offset.store(offset.to_bits(), Ordering::Release);
        }
        true
    }

    /// Everything queued, in play order, without consuming it (tests).
    #[cfg(test)]
    fn queued_samples(&self) -> Vec<f32> {
        let rs = self.lock_render();
        let mut v: Vec<f32> = rs.queue.iter().copied().collect();
        v.extend(
            self.ring
                .peek_after(self.clear_upto.load(Ordering::Acquire)),
        );
        v.extend(self.lock_push().pending.iter().copied());
        v
    }
}

/// Real-time audio output on the default device. On Linux the PulseAudio
/// simple API (served natively by PipeWire-Pulse) is tried first: it follows
/// the default sink across hot-plugs such as Bluetooth headphones and
/// reports the full sink latency. Otherwise, or if no Pulse server answers,
/// cpal (ALSA, WASAPI, CoreAudio).
///
/// Decoded frames are remixed to the device channel count on push and
/// handed to the device callback through a lock-free ring; the callback
/// resamples them (including playback speed) and keeps the shared
/// [`MasterClock`] on the audible sample, without allocating or waiting on
/// the producer. Each backend lives on its own thread, so this handle is
/// `Send + Sync`.
pub struct AudioOutput {
    inner: Arc<Inner>,
    backend: OutputBackend,
}

/// Android output APIs, best first.
#[cfg(target_os = "android")]
#[derive(Debug, Clone, Copy)]
enum AndroidBackend {
    AAudio,
    OpenSlEs,
}

/// The device side of an [`AudioOutput`].
enum OutputBackend {
    #[cfg(target_os = "linux")]
    Pulse(pulse::PulseStream),
    #[cfg(feature = "webos")]
    Starfish(starfish::StarfishStream),
    #[cfg(all(test, feature = "webos"))]
    Nothing,
    /// cpal streams are not `Send`: the stream is owned by a dedicated
    /// thread that drops it when `stop` is closed.
    #[cfg(not(any(target_os = "android", feature = "webos")))]
    Cpal {
        stop: Option<mpsc::Sender<CpalCmd>>,
        thread: Option<JoinHandle<()>>,
    },
    #[cfg(target_os = "android")]
    AAudio(aaudio::AAudioStream),
    #[cfg(target_os = "android")]
    OpenSlEs(opensles::OpenSlStream),
}

impl OutputBackend {
    fn name(&self) -> &'static str {
        match self {
            #[cfg(target_os = "linux")]
            Self::Pulse(_) => "pulse",
            #[cfg(feature = "webos")]
            Self::Starfish(_) => "starfish",
            #[cfg(all(test, feature = "webos"))]
            Self::Nothing => "nothing",
            #[cfg(not(any(target_os = "android", feature = "webos")))]
            Self::Cpal { .. } => "cpal",
            #[cfg(target_os = "android")]
            Self::AAudio(_) => "aaudio",
            #[cfg(target_os = "android")]
            Self::OpenSlEs(_) => "opensles",
        }
    }
}

impl std::fmt::Debug for AudioOutput {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AudioOutput")
            .field("device_rate", &self.inner.device_rate())
            .field("device_channels", &self.inner.out_channels())
            .field("backend", &self.backend.name())
            .finish()
    }
}

/// Pick a device config: `want_channels` (5.1 / 7.1) when the device offers
/// it, else stereo (or the device's own count if it cannot do stereo), at
/// the stream rate when supported, preferring f32 samples.
#[cfg(not(any(target_os = "android", feature = "webos")))]
fn choose_config(
    device: &cpal::Device,
    stream_rate: u32,
    want_channels: u16,
) -> Result<cpal::SupportedStreamConfig> {
    let default = device
        .default_output_config()
        .map_err(|e| audio_err("querying default output config", e))?;
    let Ok(ranges) = device.supported_output_configs() else {
        return Ok(default);
    };
    let ranges: Vec<_> = ranges.collect();
    Ok(pick_config(&ranges, &default, stream_rate, want_channels).unwrap_or(default))
}

/// The pure part of [`choose_config`]: `None` means "use the default".
#[cfg(not(any(target_os = "android", feature = "webos")))]
fn pick_config(
    ranges: &[cpal::SupportedStreamConfigRange],
    default: &cpal::SupportedStreamConfig,
    stream_rate: u32,
    want_channels: u16,
) -> Option<cpal::SupportedStreamConfig> {
    let has = |ch: u16| ranges.iter().any(|r| r.channels() == ch);
    let mut counts = Vec::with_capacity(3);
    if want_channels > 2 && has(want_channels) {
        counts.push(want_channels);
    }
    counts.push(if has(2) { 2 } else { default.channels() });
    let formats = [cpal::SampleFormat::F32, default.sample_format()];
    // macOS: the device's own (nominal) rate first. Opening CoreAudio at
    // another rate switches the device's nominal rate system-wide; the
    // resampler converts instead.
    #[cfg(target_os = "macos")]
    let rates = [default.sample_rate(), stream_rate];
    #[cfg(not(target_os = "macos"))]
    let rates = [stream_rate, default.sample_rate()];
    for want_ch in counts {
        for rate in rates {
            for fmt in formats {
                let found = ranges.iter().find(|r| {
                    r.channels() == want_ch
                        && r.sample_format() == fmt
                        && r.min_sample_rate() <= rate
                        && rate <= r.max_sample_rate()
                });
                if let Some(r) = found {
                    return Some(r.with_sample_rate(rate));
                }
            }
        }
    }
    None
}

/// A device's stable identifier.
#[cfg(not(any(target_os = "android", feature = "webos")))]
fn device_id(device: &cpal::Device) -> Option<String> {
    device.id().ok().map(|id| id.to_string())
}

#[cfg(not(any(target_os = "android", feature = "webos")))]
fn callback_latency(info: &cpal::OutputCallbackInfo) -> f64 {
    // Since cpal 0.18 the playback instant includes the device's own latency (the WASAPI
    // pipeline, CoreAudio's device latency and safety offset), so a Bluetooth headset or a
    // soundbar stays in sync with the picture.
    let ts = info.timestamp();
    ts.playback.duration_since(ts.callback).as_secs_f64()
}

/// A stream that has not called back for this long is rebuilt: its device may
/// have gone without a word. (An error alone may be a recoverable xrun.)
#[cfg(not(any(target_os = "android", feature = "webos")))]
const STALLED_STREAM_MS: u64 = 1_500;
/// How often the owner thread checks which device is the default one.
#[cfg(not(any(target_os = "android", feature = "webos")))]
const DEFAULT_DEVICE_POLL_MS: u64 = 2_000;

/// The stream error callback. A device that went away, or a default device
/// that changed (WASAPI, CoreAudio), is reopened at once: the new device
/// gets its own channel layout and rate. Under- and overruns are counted;
/// any other error is logged (see [`STALLED_STREAM_MS`]).
#[cfg(not(any(target_os = "android", feature = "webos")))]
fn error_callback(inner: &Arc<Inner>) -> impl FnMut(cpal::Error) + Send + 'static {
    let inner = Arc::clone(inner);
    let mut backend_errors = 0u64;
    let mut xruns = 0u64;
    move |e: cpal::Error| match e.kind() {
        cpal::ErrorKind::DeviceNotAvailable | cpal::ErrorKind::StreamInvalidated => {
            if !inner.reopen.needs_reopen() {
                log::error!("audio output: the device went away; will reopen the stream");
            }
            inner.reopen.signal();
        }
        cpal::ErrorKind::DeviceChanged => {
            if !inner.reopen.needs_reopen() {
                log::info!("audio output: the default device changed; following it");
            }
            inner.reopen.signal();
        }
        cpal::ErrorKind::Xrun => {
            xruns += 1;
            if xruns <= 4 || xruns.is_power_of_two() {
                log::warn!("audio output: buffer under- or overrun #{xruns}");
            }
        }
        _ => {
            backend_errors += 1;
            if backend_errors <= 8 || backend_errors.is_power_of_two() {
                log::warn!("audio output stream error #{backend_errors}: {e}");
            }
        }
    }
}

/// Plays a queue laid out for one channel count on a device with another
/// (a reopen onto a different device). Built off the real-time thread; its
/// scratch only grows if a callback is larger than any seen before.
#[cfg(not(any(target_os = "android", feature = "webos")))]
struct OutputRemix {
    remixer: Remixer,
    scratch: Vec<f32>,
}

#[cfg(not(any(target_os = "android", feature = "webos")))]
impl OutputRemix {
    /// `None` when the layouts match.
    fn new(queue_ch: usize, device_ch: usize) -> Option<Self> {
        (queue_ch != device_ch).then(|| Self {
            remixer: Remixer::new(queue_ch, device_ch),
            scratch: vec![0.0; CALLBACK_SCRATCH_FRAMES * queue_ch],
        })
    }
}

/// Frames the stream callbacks' scratch buffers are sized for up front.
#[cfg(not(any(target_os = "android", feature = "webos")))]
const CALLBACK_SCRATCH_FRAMES: usize = 16_384;

/// Render one device buffer of `data` (device layout), remixing from the
/// queue layout when they differ.
#[cfg(not(any(target_os = "android", feature = "webos")))]
fn render_device(inner: &Inner, remix: &mut Option<OutputRemix>, data: &mut [f32], latency: f64) {
    let Some(m) = remix else {
        inner.render(data, latency);
        return;
    };
    let out_ch = m.remixer.out_channels();
    let frames = data.len() / out_ch;
    let need = frames * m.remixer.in_channels();
    if m.scratch.len() < need {
        m.scratch.resize(need, 0.0);
    }
    let buf = &mut m.scratch[..need];
    inner.render(buf, latency);
    m.remixer
        .process_to_slice(buf, &mut data[..frames * out_ch]);
    data[frames * out_ch..].fill(0.0);
}

/// Lets the thread that answers the device go before whatever else keeps the
/// processor busy, by the service Windows has for that; it is taken back when
/// the thread ends. (The other systems' threads are real-time ones already.)
#[cfg(windows)]
fn raise_this_thread() {
    use windows::core::w;
    use windows::Win32::System::Threading::{
        AvSetMmThreadCharacteristicsW, GetCurrentThread, SetThreadPriority,
        THREAD_PRIORITY_TIME_CRITICAL,
    };
    let mut task = 0;
    // SAFETY: a static string and a valid out pointer.
    if let Err(e) = unsafe { AvSetMmThreadCharacteristicsW(w!("Pro Audio"), &mut task) } {
        log::info!("audio output: no multimedia class for the sound thread ({e})");
        // SAFETY: the pseudo handle of this thread.
        let _ = unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_TIME_CRITICAL) };
    }
}

#[cfg(not(any(target_os = "android", feature = "webos", windows)))]
fn raise_this_thread() {}

#[cfg(not(any(target_os = "android", feature = "webos")))]
fn build_stream<T>(
    device: &cpal::Device,
    config: &cpal::StreamConfig,
    inner: Arc<Inner>,
    mut remix: Option<OutputRemix>,
) -> Result<cpal::Stream>
where
    T: cpal::SizedSample + cpal::FromSample<f32> + 'static,
{
    let err_cb = error_callback(&inner);
    let mut scratch: Vec<f32> =
        vec![0.0; CALLBACK_SCRATCH_FRAMES * usize::from(config.channels.max(1))];
    let mut raise = Some(raise_this_thread as fn());
    let data_cb = move |data: &mut [T], info: &cpal::OutputCallbackInfo| {
        if let Some(raise) = raise.take() {
            raise();
        }
        let latency = callback_latency(info);
        if scratch.len() < data.len() {
            scratch.resize(data.len(), 0.0);
        }
        let buf = &mut scratch[..data.len()];
        render_device(&inner, &mut remix, buf, latency);
        for (d, s) in data.iter_mut().zip(buf.iter()) {
            *d = <T as cpal::Sample>::from_sample(*s);
        }
    };
    device
        .build_output_stream(*config, data_cb, err_cb, None)
        .map_err(|e| audio_err("opening output stream", e))
}

/// f32 devices (the common PipeWire case) render straight into the buffer.
#[cfg(not(any(target_os = "android", feature = "webos")))]
fn build_stream_f32(
    device: &cpal::Device,
    config: &cpal::StreamConfig,
    inner: Arc<Inner>,
    mut remix: Option<OutputRemix>,
) -> Result<cpal::Stream> {
    let err_cb = error_callback(&inner);
    let mut raise = Some(raise_this_thread as fn());
    let data_cb = move |data: &mut [f32], info: &cpal::OutputCallbackInfo| {
        if let Some(raise) = raise.take() {
            raise();
        }
        render_device(&inner, &mut remix, data, callback_latency(info));
    };
    device
        .build_output_stream(*config, data_cb, err_cb, None)
        .map_err(|e| audio_err("opening output stream", e))
}

/// An open cpal stream and the id of the device it plays on.
#[cfg(not(any(target_os = "android", feature = "webos")))]
type OpenedStream = (cpal::Stream, Option<String>);

#[cfg(not(any(target_os = "android", feature = "webos")))]
fn open_stream(
    stream_rate: u32,
    clock: Arc<MasterClock>,
    want_channels: u16,
) -> Result<(OpenedStream, Arc<Inner>)> {
    let device = cpal::default_host()
        .default_output_device()
        .ok_or_else(|| PlayerError::Audio("no default audio output device".into()))?;
    let supported = choose_config(&device, stream_rate, want_channels)?;
    let format = supported.sample_format();
    let mut config: cpal::StreamConfig = supported.config();
    config.buffer_size =
        device_buffer_size(supported.buffer_size(), config.sample_rate, cfg!(windows));
    let inner = Arc::new(Inner::new(
        stream_rate,
        config.sample_rate,
        usize::from(config.channels.max(1)),
        clock,
    ));
    log::info!(
        "audio output: cpal {} Hz {} ch {format:?}, buffer {:?} (stream {stream_rate} Hz)",
        config.sample_rate,
        config.channels,
        config.buffer_size
    );
    let stream = match build_for_format(&device, &config, format, &inner, None) {
        Ok(stream) => stream,
        Err(e) if config.buffer_size != cpal::BufferSize::Default => {
            log::warn!("audio output: fixed buffer refused ({e}); using the default");
            config.buffer_size = cpal::BufferSize::Default;
            build_for_format(&device, &config, format, &inner, None)?
        }
        Err(e) => return Err(e),
    };
    stream
        .play()
        .map_err(|e| audio_err("starting output stream", e))?;
    Ok(((stream, device_id(&device)), inner))
}

/// The rate a reopened stream plays at on a device offering `ranges`: the
/// current one when the device takes it with `channels` (nothing changes),
/// else the device's own default rate, else the supported rate nearest to
/// the current one. `None` when no range has `channels` at all.
///
/// `keep_own`: the device's own rate first. On macOS another one is set for
/// the whole system, and stays (see [`pick_config`]).
#[cfg(not(any(target_os = "android", feature = "webos")))]
fn reopen_rate(
    ranges: &[cpal::SupportedStreamConfigRange],
    channels: u16,
    current: u32,
    default_rate: Option<u32>,
    keep_own: bool,
) -> Option<u32> {
    let takes = |rate: u32| {
        ranges.iter().any(|r| {
            r.channels() == channels && r.min_sample_rate() <= rate && rate <= r.max_sample_rate()
        })
    };
    let own = default_rate.filter(|&r| takes(r));
    let current_rate = Some(current).filter(|&r| takes(r));
    let first = if keep_own {
        own.or(current_rate)
    } else {
        current_rate.or(own)
    };
    if first.is_some() {
        return first;
    }
    ranges
        .iter()
        .filter(|r| r.channels() == channels)
        .map(|r| current.clamp(r.min_sample_rate(), r.max_sample_rate()))
        .min_by_key(|&rate| rate.abs_diff(current))
}

/// Channels and rate of a reopened stream: the queue's own layout when the
/// device has it (nothing to convert), else the device's default count,
/// else stereo, else whatever count the device offers nearest the queue's;
/// the rate as [`reopen_rate`] picks it for that count. `None` only for a
/// device that offers nothing.
#[cfg(not(any(target_os = "android", feature = "webos")))]
fn reopen_format(
    ranges: &[cpal::SupportedStreamConfigRange],
    queue_channels: u16,
    default: Option<(u16, u32)>,
    current_rate: u32,
) -> Option<(u16, u32)> {
    let mut counts = vec![queue_channels];
    counts.extend(default.map(|(ch, _)| ch));
    counts.push(2);
    let mut others: Vec<u16> = ranges.iter().map(|r| r.channels()).collect();
    others.sort_by_key(|&ch| (ch.abs_diff(queue_channels), ch));
    counts.extend(others);
    let default_rate = default.map(|(_, rate)| rate);
    counts.into_iter().filter(|&ch| ch > 0).find_map(|ch| {
        let keep_own = cfg!(target_os = "macos");
        reopen_rate(ranges, ch, current_rate, default_rate, keep_own).map(|r| (ch, r))
    })
}

/// Rebuild the stream for an existing `inner` (after a stream error, or
/// when the default device changed) on the default device. The queue's
/// layout and rate stay; the stream follows the device: at another rate (a 44.1 kHz Bluetooth headset replacing a 48 kHz
/// output) the callback resamples to it ([`Inner::set_device_rate`]), with
/// another channel count (5.1 HDMI unplugged, stereo speakers left) it
/// remixes to it ([`OutputRemix`]), instead of failing every retry into
/// silence.
#[cfg(not(any(target_os = "android", feature = "webos")))]
fn reopen_stream(inner: &Arc<Inner>) -> Result<OpenedStream> {
    let device = cpal::default_host()
        .default_output_device()
        .ok_or_else(|| PlayerError::Audio("no audio output device".into()))?;
    let queue_ch = inner.device_channels as u16;
    let current = inner.device_rate();
    let ranges: Vec<_> = device
        .supported_output_configs()
        .map_err(|e| audio_err("querying output configs", e))?
        .collect();
    let default = device
        .default_output_config()
        .ok()
        .map(|c| (c.channels(), c.sample_rate()));
    let (channels, rate) = reopen_format(&ranges, queue_ch, default, current)
        .ok_or_else(|| PlayerError::Audio("the device offers no output format".into()))?;
    let fits = |r: &&cpal::SupportedStreamConfigRange| {
        r.channels() == channels && r.min_sample_rate() <= rate && rate <= r.max_sample_rate()
    };
    let range = ranges
        .iter()
        .filter(fits)
        .find(|r| r.sample_format() == cpal::SampleFormat::F32)
        .or_else(|| ranges.iter().find(fits))
        .ok_or_else(|| {
            PlayerError::Audio(format!("device cannot play {channels} ch at {rate} Hz"))
        })?;
    let format = range.sample_format();
    let mut config = cpal::StreamConfig {
        channels,
        sample_rate: rate,
        buffer_size: device_buffer_size(range.buffer_size(), rate, cfg!(windows)),
    };
    if rate != current {
        log::info!(
            "audio output: the device plays {rate} Hz now (was {current} Hz); resampling to it"
        );
    }
    if channels != queue_ch {
        log::info!(
            "audio output: the device plays {channels} ch now; remixing {queue_ch} ch to it"
        );
    }
    // Before the new stream's first callback: it renders at `rate`.
    inner.set_device_rate(rate);
    let remix = || OutputRemix::new(usize::from(queue_ch), usize::from(channels));
    let stream = match build_for_format(&device, &config, format, inner, remix()) {
        Ok(s) => s,
        Err(_) if config.buffer_size != cpal::BufferSize::Default => {
            config.buffer_size = cpal::BufferSize::Default;
            build_for_format(&device, &config, format, inner, remix())?
        }
        Err(e) => return Err(e),
    };
    inner
        .out_channels
        .store(u32::from(channels), Ordering::Release);
    stream
        .play()
        .map_err(|e| audio_err("starting output stream", e))?;
    Ok((stream, device_id(&device)))
}

/// Body of the `veylo-audio-out` thread once the stream is open: keep it
/// alive; rebuild it after the device went away, when it asks for nothing any
/// more, or when another device became the default; drop it on
/// [`CpalCmd::Stop`] or when every sender is gone.
#[cfg(not(any(target_os = "android", feature = "webos")))]
fn own_cpal_stream(opened: OpenedStream, inner: &Arc<Inner>, cmd_rx: &mpsc::Receiver<CpalCmd>) {
    let (stream, mut playing_on) = opened;
    let mut stream = Some(stream);
    let host = cpal::default_host();
    let mut next_default_poll = now_ms() + DEFAULT_DEVICE_POLL_MS;
    // Paused for a while the device rests: it would ask for silence a hundred times a second, and
    // keep the computer awake, for as long as the film stands there.
    let mut paused_since: Option<u64> = None;
    let mut rests = false;
    // When the stream last began.
    let mut began = now_ms();
    loop {
        // Also poll: when the stream is dead nothing is played, so the
        // producer may stop pushing (its queue is full) and never ask.
        let reopen = match cmd_rx.recv_timeout(Duration::from_millis(REOPEN_INTERVAL_MS)) {
            Ok(CpalCmd::Stop) | Err(mpsc::RecvTimeoutError::Disconnected) => break,
            Ok(CpalCmd::Reopen) => true,
            Ok(CpalCmd::Wake) => {
                paused_since = None;
                let asleep = std::mem::take(&mut rests);
                if let Some(s) = stream.as_ref().filter(|_| asleep) {
                    began = now_ms();
                    if let Err(e) = s.play() {
                        log::warn!("audio output: the device does not go on: {e}");
                        inner.reopen.signal();
                    }
                }
                inner.reopen.try_begin(now_ms())
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {
                let now = now_ms();
                if !inner.paused.load(Ordering::Acquire) {
                    paused_since = None;
                } else if now - *paused_since.get_or_insert(now) >= REST_AFTER_MS && !rests {
                    rests = stream.as_ref().is_some_and(|s| s.pause().is_ok());
                }
                let last = inner.last_callback_ms.load(Ordering::Relaxed);
                let called = last != NEVER && last > began;
                if called {
                    inner.reopen.works();
                }
                let quiet = now.saturating_sub(if called { last } else { began });
                if stream.is_some() && !rests && quiet > STALLED_STREAM_MS {
                    log::warn!("audio output: the stream asks for nothing any more; reopening it");
                    inner.reopen.signal();
                }
                // Following the default device: a cheap name check every
                // couple of seconds, off the real-time thread (WASAPI and
                // CoreAudio streams stay on the old device otherwise).
                if stream.is_some() && now >= next_default_poll {
                    next_default_poll = now + DEFAULT_DEVICE_POLL_MS;
                    let default = host.default_output_device().as_ref().and_then(device_id);
                    if default.is_some() && default != playing_on {
                        log::info!("audio output: the default device changed; following it");
                        inner.reopen.signal();
                    }
                }
                inner.reopen.try_begin(now)
            }
        };
        if !reopen {
            continue;
        }
        // Free the broken stream (and its device handle) first.
        drop(stream.take());
        // What is reported from now on is about the new one: its device may be
        // gone again before it is even started.
        inner.reopen.begins();
        match reopen_stream(inner) {
            Ok((s, name)) => {
                log::info!("audio output: cpal stream reopened");
                inner.request_sync();
                rests = false;
                began = now_ms();
                stream = Some(s);
                playing_on = name;
                next_default_poll = now_ms() + DEFAULT_DEVICE_POLL_MS;
            }
            Err(e) => {
                inner.reopen.signal();
                // One line per attempt only while they are news.
                let attempts = inner.reopen.attempts();
                if attempts <= FAST_REOPEN_ATTEMPTS || attempts.is_power_of_two() {
                    log::warn!("audio output: reopening the stream failed ({attempts}): {e}");
                }
            }
        }
    }
    drop(stream);
}

#[cfg(not(any(target_os = "android", feature = "webos")))]
fn build_for_format(
    device: &cpal::Device,
    config: &cpal::StreamConfig,
    format: cpal::SampleFormat,
    inner: &Arc<Inner>,
    remix: Option<OutputRemix>,
) -> Result<cpal::Stream> {
    let i = Arc::clone(inner);
    match format {
        cpal::SampleFormat::F32 => build_stream_f32(device, config, i, remix),
        cpal::SampleFormat::F64 => build_stream::<f64>(device, config, i, remix),
        cpal::SampleFormat::I16 => build_stream::<i16>(device, config, i, remix),
        cpal::SampleFormat::I32 => build_stream::<i32>(device, config, i, remix),
        cpal::SampleFormat::U16 => build_stream::<u16>(device, config, i, remix),
        cpal::SampleFormat::U8 => build_stream::<u8>(device, config, i, remix),
        cpal::SampleFormat::I8 => build_stream::<i8>(device, config, i, remix),
        other => Err(PlayerError::Audio(format!(
            "unsupported device sample format {other:?}"
        ))),
    }
}

impl AudioOutput {
    /// An output with no device behind it: nothing ever renders, so it
    /// never moves `clock` (engine tests of an audio device that stalls).
    #[cfg(all(test, not(target_os = "android")))]
    pub(crate) fn without_device(sample_rate: u32, channels: u16, clock: Arc<MasterClock>) -> Self {
        Self {
            inner: Arc::new(Inner::new(
                sample_rate,
                sample_rate,
                usize::from(channels.max(1)),
                clock,
            )),
            #[cfg(not(feature = "webos"))]
            backend: OutputBackend::Cpal {
                stop: None,
                thread: None,
            },
            #[cfg(feature = "webos")]
            backend: OutputBackend::Nothing,
        }
    }

    /// Open the default output device for a stream of `sample_rate` Hz and
    /// `channels` channels, driving `clock` from what is actually played.
    pub fn new(sample_rate: u32, channels: u16, clock: Arc<MasterClock>) -> Result<Self> {
        Self::new_with_config(sample_rate, channels, clock, AudioOutputConfig::default())
    }

    /// [`new`](Self::new) with, for a source of more than two channels,
    /// optional discrete 5.1 / 7.1 output (see [`AudioOutputConfig`]). Falls
    /// back to the stereo downmix when the output cannot open the
    /// multichannel layout.
    pub fn new_with_config(
        sample_rate: u32,
        channels: u16,
        clock: Arc<MasterClock>,
        config: AudioOutputConfig,
    ) -> Result<Self> {
        if sample_rate == 0 || channels == 0 {
            return Err(PlayerError::Audio(format!(
                "invalid audio format: {channels} channels at {sample_rate} Hz"
            )));
        }
        // The queue is laid out for this rate, and a damaged header can say
        // anything: gigabytes' worth. (Frames are converted from their own.)
        let sample_rate = if STREAM_RATES.contains(&sample_rate) {
            sample_rate
        } else {
            log::warn!("audio output: {sample_rate} Hz in the file's header; opening at 48 kHz");
            48_000
        };
        let want = wanted_output_channels(channels, &config);
        #[cfg(feature = "webos")]
        match Self::open_starfish(sample_rate, Arc::clone(&clock)) {
            Ok(Some(out)) => return Ok(out),
            Ok(None) => log::info!("audio output: no picture's pipeline to go with"),
            Err(e) => log::warn!("audio output: {e}"),
        }
        #[cfg(target_os = "linux")]
        {
            let mut counts = vec![want];
            if want != 2 {
                counts.push(2);
            }
            for ch in counts {
                match Self::open_pulse(sample_rate, ch as u8, Arc::clone(&clock)) {
                    Ok(out) => return Ok(out),
                    Err(e) => log::info!("audio output: pulse {ch} ch unavailable ({e})"),
                }
            }
            #[cfg(not(feature = "webos"))]
            log::info!("audio output: using cpal");
        }
        #[cfg(feature = "webos")]
        {
            Err(PlayerError::Audio("no audio output".into()))
        }
        #[cfg(not(any(target_os = "android", feature = "webos")))]
        {
            Self::open_cpal(sample_rate, clock, want)
        }
        #[cfg(target_os = "android")]
        {
            let mut counts = vec![want];
            if want != 2 {
                counts.push(2);
            }
            let mut last = None;
            for backend in [AndroidBackend::AAudio, AndroidBackend::OpenSlEs] {
                for &ch in &counts {
                    match Self::open_android(backend, sample_rate, ch, Arc::clone(&clock)) {
                        Ok(out) => return Ok(out),
                        Err(e) => {
                            log::info!("audio output: {backend:?} {ch} ch unavailable ({e})");
                            last = Some(e);
                        }
                    }
                }
            }
            Err(last.unwrap_or_else(|| PlayerError::Audio("no audio output".into())))
        }
    }

    /// AAudio or OpenSL ES at the stream rate (the backend resamples to
    /// the device), interleaved f32 in the WAVE channel order.
    #[cfg(target_os = "android")]
    fn open_android(
        backend: AndroidBackend,
        sample_rate: u32,
        channels: u16,
        clock: Arc<MasterClock>,
    ) -> Result<Self> {
        let device_rate = sample_rate.clamp(8_000, 192_000);
        let inner = Arc::new(Inner::new(
            sample_rate,
            device_rate,
            usize::from(channels),
            clock,
        ));
        let render_inner = Arc::clone(&inner);
        let render = move |buf: &mut [f32], latency: f64| {
            render_inner.render(buf, latency);
        };
        let backend = match backend {
            AndroidBackend::AAudio => {
                OutputBackend::AAudio(aaudio::AAudioStream::open(device_rate, channels, render)?)
            }
            AndroidBackend::OpenSlEs => OutputBackend::OpenSlEs(opensles::OpenSlStream::open(
                device_rate,
                channels,
                render,
            )?),
        };
        log::info!(
            "audio output: {} {device_rate} Hz {channels} ch f32 (stream {sample_rate} Hz)",
            backend.name()
        );
        Ok(Self { inner, backend })
    }

    /// On the pipeline that shows the picture; `None` when there is none.
    #[cfg(feature = "webos")]
    fn open_starfish(sample_rate: u32, clock: Arc<MasterClock>) -> Result<Option<Self>> {
        use crate::hwdec::starfish::payload::{PCM_CHANNELS, PCM_RATE};
        let inner = Arc::new(Inner::new(sample_rate, PCM_RATE, PCM_CHANNELS, clock));
        let Some(stream) = starfish::StarfishStream::open(Arc::clone(&inner))? else {
            return Ok(None);
        };
        log::info!("audio output: with the picture, {PCM_RATE} Hz (stream {sample_rate} Hz)");
        Ok(Some(Self {
            inner,
            backend: OutputBackend::Starfish(stream),
        }))
    }

    /// f32 on the default Pulse sink at the stream rate: stereo, or 5.1 / 7.1
    /// with an explicit channel map. PipeWire converts to the sink's own
    /// format and layout itself.
    #[cfg(target_os = "linux")]
    fn open_pulse(sample_rate: u32, channels: u8, clock: Arc<MasterClock>) -> Result<Self> {
        let device_rate = sample_rate.clamp(8_000, 192_000);
        let inner = Arc::new(Inner::new(
            sample_rate,
            device_rate,
            usize::from(channels),
            clock,
        ));
        let render_inner = Arc::clone(&inner);
        let stream = pulse::PulseStream::open(device_rate, channels, move |buf, latency| {
            render_inner.render(buf, latency)
        })?;
        debug_assert_eq!(stream.rate(), device_rate);
        debug_assert_eq!(stream.channels(), channels);
        log::info!(
            "audio output: pulse (PipeWire/PulseAudio) {device_rate} Hz {channels} ch f32 \
             (stream {sample_rate} Hz)"
        );
        Ok(Self {
            inner,
            backend: OutputBackend::Pulse(stream),
        })
    }

    #[cfg(not(any(target_os = "android", feature = "webos")))]
    fn open_cpal(sample_rate: u32, clock: Arc<MasterClock>, want_channels: u16) -> Result<Self> {
        let (ready_tx, ready_rx) = mpsc::channel::<Result<Arc<Inner>>>();
        let (stop_tx, cmd_rx) = mpsc::channel::<CpalCmd>();
        let reopen_tx = stop_tx.clone();
        // cpal streams are not Send: own the stream on a dedicated thread
        // that lives until this handle is dropped.
        let thread = std::thread::Builder::new()
            .name("veylo-audio-out".into())
            .spawn(move || {
                // WASAPI shared mode refuses layouts other than the mix
                // format's (StreamConfigNotSupported): retry in stereo,
                // which the remixer folds down to.
                #[cfg(windows)]
                let opened = match open_stream(sample_rate, Arc::clone(&clock), want_channels) {
                    Err(e) if want_channels > 2 => {
                        log::warn!(
                            "audio output: {want_channels} ch refused ({e}); retrying in stereo"
                        );
                        open_stream(sample_rate, clock, 2)
                    }
                    other => other,
                };
                #[cfg(not(windows))]
                let opened = open_stream(sample_rate, clock, want_channels);
                match opened {
                    Ok((opened, inner)) => {
                        *inner.reopen_tx.lock().unwrap_or_else(|p| p.into_inner()) =
                            Some(reopen_tx);
                        let _ = ready_tx.send(Ok(Arc::clone(&inner)));
                        own_cpal_stream(opened, &inner, &cmd_rx);
                        // Break the Inner -> Sender link on the way out.
                        inner
                            .reopen_tx
                            .lock()
                            .unwrap_or_else(|p| p.into_inner())
                            .take();
                    }
                    Err(e) => {
                        let _ = ready_tx.send(Err(e));
                    }
                }
            })?;
        let inner = match ready_rx.recv() {
            Ok(Ok(inner)) => inner,
            Ok(Err(e)) => {
                let _ = thread.join();
                return Err(e);
            }
            Err(_) => {
                let _ = thread.join();
                return Err(PlayerError::Audio("audio output thread died".into()));
            }
        };
        Ok(Self {
            inner,
            backend: OutputBackend::Cpal {
                stop: Some(stop_tx),
                thread: Some(thread),
            },
        })
    }

    /// Queue a decoded frame (remixed to the device layout; resampled if its
    /// rate differs from the stream's). Never blocks on the device: throttle
    /// the producer with [`AudioOutput::buffered_secs`].
    pub fn push_frame(&self, frame: &AudioFrame) -> Result<()> {
        self.inner.push(frame)
    }

    /// The first sound after an open or a seek (at `first`) comes later than
    /// the picture (at `from`): silence until then.
    pub(crate) fn begin_at(&self, from: f64, first: f64) {
        self.inner.begin_at(from, first);
    }

    /// The track that is played from now on: an output that plays some codecs
    /// as they are in the file gets to know this one.
    pub(crate) fn set_track(&self, track: &AudioTrackInfo) {
        #[cfg(feature = "webos")]
        if let OutputBackend::Starfish(s) = &self.backend {
            s.set_track(track);
        }
        let _ = track;
    }

    /// Whether [`Self::push_packet`] is of use.
    pub(crate) fn takes_packets(&self) -> bool {
        #[cfg(feature = "webos")]
        if let OutputBackend::Starfish(_) = &self.backend {
            return true;
        }
        false
    }

    /// The packet as it is in the file, before it is decoded.
    pub(crate) fn push_packet(&self, packet: &Packet) {
        #[cfg(feature = "webos")]
        if let OutputBackend::Starfish(s) = &self.backend {
            s.push_packet(packet);
        }
        let _ = packet;
    }

    /// Output silence and stop consuming while paused. The clock is paused
    /// separately via [`MasterClock::set_paused`].
    pub fn set_paused(&self, paused: bool) {
        self.inner.set_paused(paused);
        #[cfg(not(any(target_os = "android", feature = "webos")))]
        if let (
            false,
            OutputBackend::Cpal {
                stop: Some(tell), ..
            },
        ) = (paused, &self.backend)
        {
            let _ = tell.send(CpalCmd::Wake);
        }
        #[cfg(target_os = "linux")]
        if let OutputBackend::Pulse(p) = &self.backend {
            p.set_paused(paused);
        }
        #[cfg(feature = "webos")]
        if let OutputBackend::Starfish(s) = &self.backend {
            s.wake();
        }
        #[cfg(target_os = "android")]
        match &self.backend {
            OutputBackend::AAudio(s) => s.set_paused(paused),
            OutputBackend::OpenSlEs(s) => s.set_paused(paused),
        }
    }

    pub fn is_paused(&self) -> bool {
        self.inner.paused.load(Ordering::Acquire)
    }

    /// Output volume as a linear gain: `1.0` is 100% (unity), `0.0` silent,
    /// up to [`MAX_VOLUME`] (150%). Out-of-range values are clamped, NaN and
    /// infinities ignored. Applied in the device callback, ramped over one
    /// buffer, with peaks above 0.9 soft-limited below full scale.
    pub fn set_volume(&self, volume: f64) {
        self.inner.set_volume(volume);
    }

    /// Current linear volume (see [`set_volume`](Self::set_volume)).
    pub fn volume(&self) -> f64 {
        self.inner.volume()
    }

    /// Has the sound come up from silence over `secs`, from the next sample heard on. The volume
    /// stays what it is. What a device plays undecoded starts as it is in the file.
    pub fn fade_in(&self, secs: f64) {
        self.inner.fade_in(secs);
    }

    /// Silences the output without pausing: the queue keeps draining and
    /// the clock keeps running. The volume is kept for unmuting.
    pub fn set_muted(&self, muted: bool) {
        self.inner.set_muted(muted);
    }

    pub fn is_muted(&self) -> bool {
        self.inner.is_muted()
    }

    /// Drop everything queued (seek); the next pushed frame re-anchors the clock.
    pub fn clear(&self) {
        self.inner.clear();
        #[cfg(target_os = "linux")]
        if let OutputBackend::Pulse(p) = &self.backend {
            p.request_flush();
        }
        #[cfg(feature = "webos")]
        if let OutputBackend::Starfish(s) = &self.backend {
            s.restart();
        }
        #[cfg(target_os = "android")]
        match &self.backend {
            OutputBackend::AAudio(s) => s.request_flush(),
            OutputBackend::OpenSlEs(s) => s.request_flush(),
        }
    }

    /// Which backend opened: `"pulse"`, `"cpal"`, `"aaudio"` or
    /// `"opensles"`.
    pub fn backend_name(&self) -> &'static str {
        self.backend.name()
    }

    /// Seconds of audio queued and not yet handed to the device.
    pub fn buffered_secs(&self) -> f64 {
        self.inner.buffered_secs()
    }

    /// Seconds of audio still to be heard: those, and what an output that
    /// hands the sound over well ahead of its time has on its way.
    pub(crate) fn unheard_secs(&self) -> f64 {
        let on_its_way = match &self.backend {
            #[cfg(feature = "webos")]
            OutputBackend::Starfish(s) => s.lead(),
            _ => 0.0,
        };
        self.buffered_secs() + on_its_way
    }

    /// Dialogue Boost, Smart Night Mode and Headphone Spatial Audio. Applied
    /// live: Night Mode in the device callback, the layout-dependent stages
    /// on the next pushed frame; every change ramps in without a click.
    /// `dialogue_boost_db` is clamped to `0.0..=12.0` (NaN is 0).
    pub fn set_dsp(&self, settings: AudioDspSettings) {
        self.inner.set_dsp(settings);
    }

    /// Current DSP settings (as sanitised by [`set_dsp`](Self::set_dsp)).
    pub fn dsp(&self) -> AudioDspSettings {
        self.inner.dsp()
    }

    /// Audio delay in seconds: positive plays the audio later than the
    /// video, negative earlier. Clamped to +-[`MAX_AUDIO_DELAY_SECS`]; NaN and
    /// infinities are ignored. Takes effect on the next device callback by
    /// re-anchoring the [`MasterClock`] to `audio pts + delay`.
    pub fn set_delay(&self, delay_secs: f64) {
        self.inner.set_delay(delay_secs);
    }

    /// Current audio delay in seconds (see [`set_delay`](Self::set_delay)).
    pub fn delay(&self) -> f64 {
        self.inner.delay()
    }

    /// Master clock minus the media time of the sample being heard, in ms,
    /// as of the last device callback (for "Stats for Nerds"). Tracks the
    /// audio delay when one is set; 0 before anything played.
    pub fn sync_offset_ms(&self) -> f64 {
        self.inner.sync_offset_ms()
    }

    pub fn device_sample_rate(&self) -> u32 {
        self.inner.device_rate()
    }

    /// Channels the device plays now (a reopen onto another device may
    /// change it; the output remixes to it).
    pub fn device_channels(&self) -> u16 {
        self.inner.out_channels() as u16
    }

    /// Underrun, gap-fill and latency counters since the output opened
    /// (lock-free except for one short copy of the callback timing ring).
    pub fn diag_counters(&self) -> AudioCounters {
        let c = self.inner.diag_counters();
        #[cfg(target_os = "linux")]
        let c = match &self.backend {
            OutputBackend::Pulse(p) => AudioCounters {
                server_near_underruns: p.near_underruns(),
                ..c
            },
            _ => c,
        };
        c
    }
}

impl Drop for OutputBackend {
    // Only the cpal variant needs teardown here; on Windows and macOS it
    // is the only variant.
    #[allow(irrefutable_let_patterns)]
    fn drop(&mut self) {
        #[cfg(not(any(target_os = "android", feature = "webos")))]
        if let Self::Cpal { stop, thread } = self {
            // `Inner` holds another sender (for reopen requests), so closing
            // ours is not enough: say stop explicitly.
            if let Some(stop) = stop.take() {
                let _ = stop.send(CpalCmd::Stop);
            }
            if let Some(t) = thread.take() {
                let _ = t.join();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::TrackKind;

    fn track(codec: AudioCodec, rate: u32, ch: u16, extra: Vec<u8>) -> AudioTrackInfo {
        AudioTrackInfo {
            track_id: 1,
            codec,
            sample_rate: rate,
            channels: ch,
            extra_data: extra,
            duration_secs: 0.0,
            lang: String::new(),
            title: String::new(),
            default: false,
            forced: false,
            pcm_format: None,
        }
    }

    fn packet(pts: f64, data: Vec<u8>) -> Packet {
        Packet {
            track_id: 1,
            kind: TrackKind::Audio,
            pts_secs: pts,
            dts_secs: pts,
            duration_secs: 0.0,
            is_keyframe: true,
            data,
        }
    }

    /// 44.1 kHz stereo FLAC STREAMINFO body (34 bytes).
    fn streaminfo() -> Vec<u8> {
        let mut v = vec![0x10, 0x00, 0x10, 0x00, 0, 0, 0, 0, 0, 0];
        v.extend([0x0A, 0xC4, 0x42, 0xF0, 0, 0, 0, 0]);
        v.extend([0u8; 16]);
        assert_eq!(v.len(), 34);
        v
    }

    #[test]
    fn decoder_creation_per_codec() {
        assert!(AudioDecoder::new(&track(AudioCodec::Mp3, 44_100, 2, vec![])).is_ok());
        // AAC-LC 44.1 kHz stereo AudioSpecificConfig.
        let aac = AudioDecoder::new(&track(AudioCodec::Aac, 44_100, 2, vec![0x12, 0x10])).unwrap();
        assert_eq!(aac.codec(), &AudioCodec::Aac);
        // ADTS-style AAC without an ASC still opens from rate/channels.
        assert!(AudioDecoder::new(&track(AudioCodec::Aac, 48_000, 2, vec![])).is_ok());
        assert!(AudioDecoder::new(&track(AudioCodec::Pcm, 48_000, 2, vec![])).is_ok());
        assert!(AudioDecoder::new(&track(AudioCodec::Flac, 44_100, 2, streaminfo())).is_ok());
    }

    #[test]
    fn decoder_rejects_unsupported_or_incomplete() {
        for codec in [
            AudioCodec::Unknown("x".into()),
            AudioCodec::Unknown("A_FAKE".into()),
            AudioCodec::Unknown(String::new()),
        ] {
            let err = AudioDecoder::new(&track(codec, 48_000, 2, vec![])).unwrap_err();
            assert!(matches!(err, PlayerError::UnsupportedCodec(_)), "{err:?}");
        }
        // Opus needs libopus and a valid OpusHead when one is given.
        let bad_head = track(AudioCodec::Opus, 48_000, 2, b"OpusHead".to_vec());
        assert!(matches!(
            AudioDecoder::new(&bad_head).unwrap_err(),
            PlayerError::UnsupportedCodec(_)
        ));
        // FLAC and Vorbis cannot start without their headers.
        assert!(AudioDecoder::new(&track(AudioCodec::Flac, 44_100, 2, vec![])).is_err());
        assert!(AudioDecoder::new(&track(AudioCodec::Vorbis, 44_100, 2, vec![])).is_err());
    }

    #[test]
    fn dolby_and_dts_ids_pick_native_backends() {
        let backend = |codec: AudioCodec| {
            let dec = AudioDecoder::new(&track(codec.clone(), 48_000, 6, vec![]))
                .unwrap_or_else(|e| panic!("{codec:?}: {e}"));
            match dec.backend {
                AudioBackend::Symphonia(_) => "symphonia",
                AudioBackend::Pcm(_) => "pcm",
                AudioBackend::Opus(_) => "opus",
                AudioBackend::Ac3(_) => "ac3",
                AudioBackend::Mlp(_) => "mlp",
                AudioBackend::Dts(_) => "dts",
                AudioBackend::Aac(_) => "aac",
            }
        };
        let unknown = |s: &str| AudioCodec::Unknown(s.into());
        assert_eq!(backend(AudioCodec::Ac3), "ac3");
        assert_eq!(backend(AudioCodec::Eac3), "ac3");
        for id in ["A_AC3", "a_eac3", "ac-3", "EC-3"] {
            assert_eq!(backend(unknown(id)), "ac3", "{id}");
        }
        for id in ["A_TRUEHD", "A_MLP", "mlpa", "TrueHD", "mlp"] {
            assert_eq!(backend(unknown(id)), "mlp", "{id}");
        }
        for id in [
            "A_DTS",
            "A_DTS/EXPRESS",
            "a_dts/lossless",
            "dtsc",
            "dtsh",
            "dtse",
            "dtsl",
            "dts+",
            "DTS",
        ] {
            assert_eq!(backend(unknown(id)), "dts", "{id}");
        }
        assert_eq!(backend(AudioCodec::Mp3), "symphonia");
        let dec = AudioDecoder::new(&track(AudioCodec::Eac3, 48_000, 6, vec![])).unwrap();
        assert!(format!("{dec:?}").contains("\"ac3\""));
        // Garbage and empty packets are skipped, not fatal.
        for codec in [AudioCodec::Ac3, unknown("A_TRUEHD"), unknown("A_DTS")] {
            let mut dec = AudioDecoder::new(&track(codec, 48_000, 6, vec![])).unwrap();
            assert!(dec.decode(&packet(0.0, vec![0x5a; 64])).unwrap().is_empty());
            assert!(dec.decode(&packet(0.0, vec![])).unwrap().is_empty());
            dec.reset();
        }
    }

    /// Encodes 0.5 s of 48 kHz 5.1 with ffmpeg into a raw elementary stream.
    fn encode_51(dir: &std::path::Path, encoder: &str, format: &str, extra: &[&str]) -> Vec<u8> {
        let out = dir.join(format!("s.{format}"));
        let exprs: Vec<String> = [500, 1100, 1700, 60, 2300, 2900]
            .iter()
            .map(|f| format!("0.3*sin(2*PI*{f}*t)"))
            .collect();
        let src = format!(
            "aevalsrc=exprs={}:c=5.1(side):s=48000:d=0.5",
            exprs.join("|")
        );
        let status = std::process::Command::new("/usr/bin/ffmpeg")
            .args([
                "-hide_banner",
                "-loglevel",
                "error",
                "-y",
                "-f",
                "lavfi",
                "-i",
                &src,
            ])
            .args(["-c:a", encoder, "-strict", "-2"])
            .args(extra)
            .args(["-f", format])
            .arg(&out)
            .status()
            .expect("run ffmpeg");
        assert!(status.success(), "ffmpeg {encoder}");
        std::fs::read(out).unwrap()
    }

    /// AC-3, E-AC-3, TrueHD and DTS 5.1 decode through the unified decoder
    /// API (also after a reset) and the output downmixes onto stereo.
    #[test]
    fn dolby_and_dts_5_1_decode_end_to_end() {
        let ffmpeg_has = |enc: &str| {
            std::process::Command::new("/usr/bin/ffmpeg")
                .args(["-hide_banner", "-h", &format!("encoder={enc}")])
                .output()
                .map(|o| {
                    o.status.success()
                        && !o.stdout.is_empty()
                        && !String::from_utf8_lossy(&o.stdout).contains("not recognized")
                })
                .unwrap_or(false)
        };
        if !ffmpeg_has("ac3") {
            eprintln!("skipping: /usr/bin/ffmpeg with Dolby/DTS encoders is not available");
            return;
        }
        let dir = std::env::temp_dir().join(format!("veylo-audio-e2e-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let cases = [
            (AudioCodec::Ac3, "ac3", "ac3", &["-b:a", "448k"][..]),
            (AudioCodec::Eac3, "eac3", "eac3", &["-b:a", "384k"][..]),
            (
                AudioCodec::Unknown("A_TRUEHD".into()),
                "truehd",
                "truehd",
                &["-sample_fmt", "s32p"][..],
            ),
            (AudioCodec::Unknown("A_DTS".into()), "dca", "dts", &[][..]),
        ];
        for (codec, encoder, format, extra) in cases {
            if !ffmpeg_has(encoder) {
                eprintln!("skipping {codec:?}: no {encoder} encoder");
                continue;
            }
            let stream = encode_51(&dir, encoder, format, extra);
            let mut dec = AudioDecoder::new(&track(codec.clone(), 48_000, 6, vec![])).unwrap();
            assert_eq!(
                probe_format(&codec, &stream),
                Some((48_000, 6)),
                "{codec:?} probe"
            );
            for pass in 0..2 {
                let frames = dec.decode(&packet(1.0, stream.clone())).unwrap();
                assert!(!frames.is_empty(), "{codec:?} pass {pass}: no frames");
                let total: usize = frames.iter().map(|f| f.samples.len() / 6).sum();
                assert!(total >= 20_000, "{codec:?} pass {pass}: {total} frames");
                assert_eq!(frames[0].pts_secs, 1.0);
                for w in frames.windows(2) {
                    assert!(w[1].pts_secs > w[0].pts_secs, "{codec:?}: pts advance");
                }
                for f in &frames {
                    assert_eq!((f.sample_rate, f.channels), (48_000, 6), "{codec:?}");
                    assert!(f.samples.iter().all(|s| s.is_finite() && s.abs() <= 1.5));
                }
                let peak = frames
                    .iter()
                    .flat_map(|f| f.samples.iter())
                    .fold(0.0f32, |m, s| m.max(s.abs()));
                assert!(peak > 0.1, "{codec:?}: silent output (peak {peak})");

                // 5.1 onto a stereo device: remixed and buffered.
                let inner = Inner::new(48_000, 48_000, 2, paused_clock());
                for f in &frames {
                    inner.push(f).unwrap();
                }
                let want = total as f64 / 48_000.0;
                assert!(
                    (inner.buffered_secs() - want).abs() < 1e-3,
                    "{codec:?} buffered"
                );
                let stereo = Remixer::new(6, 2).process(&frames[frames.len() / 2].samples);
                assert_eq!(stereo.len() * 3, frames[frames.len() / 2].samples.len());
                assert!(stereo.iter().all(|s| s.is_finite()));
                assert!(
                    stereo.iter().any(|s| s.abs() > 0.01),
                    "{codec:?}: silent downmix"
                );
                dec.reset();
            }
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn flac_extra_data_variants_normalise() {
        let si = streaminfo();
        assert_eq!(flac_streaminfo(&si), si);
        // Matroska CodecPrivate: marker + last-block STREAMINFO header.
        let mkv = [&b"fLaC"[..], &[0x80, 0, 0, 34], &si].concat();
        assert_eq!(flac_streaminfo(&mkv), si);
        // MP4 dfLa: version/flags, STREAMINFO, then a padding block.
        let mp4 = [
            &[0u8, 0, 0, 0][..],
            &[0x00, 0, 0, 34],
            &si,
            &[0x81, 0, 0, 2, 0, 0],
        ]
        .concat();
        assert_eq!(flac_streaminfo(&mp4), si);
        assert!(AudioDecoder::new(&track(AudioCodec::Flac, 44_100, 2, mkv)).is_ok());
    }

    #[test]
    fn damaged_vorbis_headers_are_an_error() {
        use crate::demux::{open_reader, test_util::ffmpeg_sample};
        let sine = "sine=frequency=440:sample_rate=44100:duration=1";
        let args = ["-f", "lavfi", "-i", sine, "-ac", "2", "-c:a", "libvorbis"];
        let Some(path) = ffmpeg_sample("headers.mka", &args) else {
            return;
        };
        let bytes = std::fs::read(&path).unwrap();
        let _ = std::fs::remove_file(&path);
        let film = open_reader(Box::new(std::io::Cursor::new(bytes))).unwrap();
        let whole = film.info().audio_tracks[0].clone();
        crate::robust::hammer("vorbis headers", &whole.extra_data, |extra_data| {
            AudioDecoder::new(&AudioTrackInfo {
                extra_data,
                ..whole.clone()
            })
            .is_ok()
        });
    }

    #[test]
    fn vorbis_extra_data_variants_normalise() {
        let mut ident = b"\x01vorbis".to_vec();
        ident.resize(30, 0);
        let comment = b"\x03vorbis-comment".to_vec();
        let setup = b"\x05vorbis-setup".to_vec();
        let want = [ident.clone(), setup.clone()].concat();
        // Xiph laced (Matroska CodecPrivate).
        let laced = [
            vec![2u8, 30, comment.len() as u8],
            ident.clone(),
            comment.clone(),
            setup.clone(),
        ]
        .concat();
        assert_eq!(vorbis_headers(&laced), want);
        // Three headers concatenated.
        assert_eq!(
            vorbis_headers(&[ident.clone(), comment, setup.clone()].concat()),
            want
        );
        // Already ident + setup.
        assert_eq!(vorbis_headers(&want), want);
    }

    #[test]
    fn pcm_decodes_to_interleaved_f32() {
        let mut dec = AudioDecoder::new(&track(AudioCodec::Pcm, 48_000, 2, vec![])).unwrap();
        let samples: [i16; 4] = [16_384, -16_384, 0, i16::MAX];
        let data: Vec<u8> = samples.iter().flat_map(|s| s.to_le_bytes()).collect();
        let frames = dec.decode(&packet(1.5, data)).unwrap();
        assert_eq!(frames.len(), 1);
        let f = &frames[0];
        assert_eq!((f.sample_rate, f.channels, f.pts_secs), (48_000, 2, 1.5));
        assert_eq!(f.samples.len(), 4);
        assert!((f.samples[0] - 0.5).abs() < 1e-4);
        assert!((f.samples[1] + 0.5).abs() < 1e-4);
        assert_eq!(f.samples[2], 0.0);
        assert!((f.samples[3] - 1.0).abs() < 1e-3);
        dec.reset();
    }

    #[test]
    fn pcm_large_packets_are_split_not_truncated() {
        let mut dec = AudioDecoder::new(&track(AudioCodec::Pcm, 48_000, 1, vec![])).unwrap();
        let n = pcm::PCM_MAX_FRAMES * 2 + 100;
        let data = vec![0u8; n * 2];
        let frames = dec.decode(&packet(0.0, data)).unwrap();
        assert_eq!(frames.len(), 3);
        assert_eq!(frames.iter().map(|f| f.samples.len()).sum::<usize>(), n);
        let expect = pcm::PCM_MAX_FRAMES as f64 / 48_000.0;
        assert!((frames[1].pts_secs - expect).abs() < 1e-9);
    }

    #[test]
    fn corrupt_packets_are_skipped_not_fatal() {
        let mut mp3 = AudioDecoder::new(&track(AudioCodec::Mp3, 44_100, 2, vec![])).unwrap();
        assert!(mp3
            .decode(&packet(0.0, vec![0xde, 0xad, 0xbe, 0xef, 1, 2, 3]))
            .unwrap()
            .is_empty());
        assert!(mp3.decode(&packet(0.0, vec![])).unwrap().is_empty());
        let mut aac =
            AudioDecoder::new(&track(AudioCodec::Aac, 44_100, 2, vec![0x12, 0x10])).unwrap();
        assert!(aac.decode(&packet(0.0, vec![0xff; 32])).is_ok());
        // With a known duration the lost packet plays as silence, keeping
        // the timeline.
        let mut bad = packet(1.0, vec![0xde, 0xad, 0xbe, 0xef, 1, 2, 3]);
        bad.duration_secs = 1152.0 / 44_100.0;
        let out = mp3.decode(&bad).unwrap();
        assert_eq!(out.len(), 1);
        assert_eq!((out[0].pts_secs, out[0].channels), (1.0, 2));
        assert_eq!(out[0].samples.len(), 1152 * 2);
        assert!(out[0].samples.iter().all(|&s| s == 0.0));
    }

    #[test]
    fn channel_masks_match_counts() {
        for n in 1..=26u16 {
            assert_eq!(channels_for_count(n).unwrap().count(), usize::from(n));
        }
        assert!(channels_for_count(0).is_none());
        assert!(channels_for_count(27).is_none());
    }

    fn frame(pts: f64, rate: u32, ch: u16, frames: usize, value: f32) -> AudioFrame {
        AudioFrame {
            pts_secs: pts,
            sample_rate: rate,
            channels: ch,
            samples: vec![value; frames * usize::from(ch)],
        }
    }

    fn paused_clock() -> Arc<MasterClock> {
        let c = Arc::new(MasterClock::new());
        c.set_paused(true);
        c
    }

    #[test]
    fn output_push_remixes_and_buffers() {
        let inner = Inner::new(48_000, 48_000, 2, paused_clock());
        inner.push(&frame(0.0, 48_000, 1, 4_800, 0.25)).unwrap();
        assert!((inner.buffered_secs() - 0.1).abs() < 1e-9);
        // 5.1 frame is downmixed onto the stereo device.
        inner.push(&frame(0.1, 48_000, 6, 4_800, 0.5)).unwrap();
        assert!((inner.buffered_secs() - 0.2).abs() < 1e-9);
        // A 44.1 kHz frame is converted to the stream rate (a few frames
        // stay behind as the streaming converter's look-ahead).
        inner.push(&frame(0.2, 44_100, 2, 4_410, 0.0)).unwrap();
        assert!((inner.buffered_secs() - 0.3).abs() < 1e-3);
        assert!(inner.push(&frame(0.3, 0, 2, 10, 0.0)).is_err());
        assert!(inner.push(&frame(0.3, 48_000, 0, 0, 0.0)).is_err());
        inner.clear();
        assert_eq!(inner.buffered_secs(), 0.0);
    }

    #[test]
    fn output_fills_timeline_gaps_with_silence() {
        let inner = Inner::new(48_000, 48_000, 2, paused_clock());
        inner.push(&frame(0.0, 48_000, 2, 4_800, 0.1)).unwrap();
        // 0.5 s hole before the next frame.
        inner.push(&frame(0.6, 48_000, 2, 4_800, 0.1)).unwrap();
        assert!((inner.buffered_secs() - 0.7).abs() < 1e-6);
        // Small jitter and backwards steps are not padded.
        inner.push(&frame(0.71, 48_000, 2, 4_800, 0.1)).unwrap();
        inner.push(&frame(0.0, 48_000, 2, 4_800, 0.1)).unwrap();
        assert!((inner.buffered_secs() - 0.9).abs() < 1e-6);
        let c = inner.diag_counters();
        assert_eq!(c.gap_fills, 1);
        assert_eq!(c.gap_fill_frames, 24_000);
        assert!((c.gap_fill_ms() - 500.0).abs() < 1e-9);
    }

    #[test]
    fn a_long_hole_is_filled_once_it_is_certain() {
        let inner = Inner::new(48_000, 48_000, 2, paused_clock());
        let push = |pts: f64| inner.push(&frame(pts, 48_000, 2, 4_800, 0.1)).unwrap();
        push(0.0);
        // One wild timestamp is not a hole.
        push(9.0);
        push(0.2);
        assert!((inner.buffered_secs() - 0.3).abs() < 1e-6);
        // 6 s without audio: after a moment the sound is back in its place.
        for i in 0..10 {
            push(6.3 + f64::from(i) * 0.1);
        }
        assert!((inner.buffered_secs() - 7.3).abs() < 1e-6);
        assert_eq!(inner.diag_counters().gap_fills, 1);
        // A jump of minutes is no hole either.
        for i in 0..10 {
            push(500.0 + f64::from(i) * 0.1);
        }
        assert!((inner.buffered_secs() - 8.3).abs() < 1e-6);
    }

    #[test]
    fn sound_that_begins_late_has_silence_before_it() {
        let start = |channels: usize, from: f64, first: f64| {
            let inner = Inner::new(48_000, 48_000, channels, paused_clock());
            inner.begin_at(from, first);
            inner.push(&frame(first, 48_000, 2, 4_800, 0.1)).unwrap();
            let base = f64::from_bits(inner.timeline_base.load(Ordering::Acquire));
            let silent = inner
                .queued_samples()
                .iter()
                .take_while(|s| **s == 0.0)
                .count();
            (base, silent / channels, inner)
        };
        // Within what a hole in the middle may be, too.
        for (from, first) in [(0.0, 0.3), (0.5, 2.0), (0.0, 15.0)] {
            let (base, silent, inner) = start(2, from, first);
            assert_eq!(base, from);
            assert_eq!(silent, ((first - from) * 48_000.0) as usize);
            inner
                .push(&frame(first + 0.1, 48_000, 2, 4_800, 0.1))
                .unwrap();
            assert!((inner.buffered_secs() - (first - from) - 0.2).abs() < 1e-6);
        }
        // Too much to hold, or from before: where the sound is.
        for (channels, from, first) in [(8, 0.0, 40.0), (2, 0.0, 90.0), (2, 3.0, 2.0)] {
            let (base, silent, _) = start(channels, from, first);
            assert_eq!((base, silent), (first, 0));
        }
        // Once there is sound nothing begins any more.
        let (_, _, inner) = start(2, 7.0, 7.0);
        inner.begin_at(1.0, 9.0);
        let base = f64::from_bits(inner.timeline_base.load(Ordering::Acquire));
        assert_eq!(base, 7.0);
    }

    #[test]
    fn an_outage_drops_what_fell_due_instead_of_turning_the_clock_back() {
        let clock = paused_clock();
        clock.set_time(0.0);
        clock.set_paused(false);
        let inner = Inner::new(48_000, 48_000, 2, Arc::clone(&clock));
        // 5 s queued: more than the ring holds, so some waits outside it.
        for i in 0..50 {
            inner
                .push(&frame(f64::from(i) * 0.1, 48_000, 2, 4_800, 0.1))
                .unwrap();
        }
        let mut out = vec![0.0f32; 1_024];
        inner.render(&mut out, 0.0);
        // The device is gone while the film goes on (3 s, told as a jump of
        // the clock; the audio position stays behind).
        std::thread::sleep(OUTAGE_MIN);
        let before = clock.current_time();
        assert!(before > 0.4);
        for late in [false, true] {
            if late {
                // The other backends say so instead of leaving a gap.
                let audio = clock.audio_position();
                clock.set_time(3.0);
                assert!(audio < 1.0);
                inner.request_sync();
            }
            let before = clock.current_time();
            let queued = inner.buffered_secs();
            inner.render(&mut out, 0.02);
            let after = clock.current_time();
            assert!((after - before).abs() < 0.05, "{before} -> {after}");
            assert!(inner.buffered_secs() < queued - 0.3);
            assert!(out.iter().any(|&s| s != 0.0), "the sound goes on at once");
            assert!((inner.lock_render().head_pts() - after).abs() < 0.05);
        }
        assert!((inner.buffered_secs() - 2.0).abs() < 0.1);
    }

    /// Regression: a backend that makes no callbacks while paused looked like one whose device
    /// was gone, and sound was dropped when the device was slow to start again.
    #[test]
    fn a_pause_without_callbacks_loses_no_sound() {
        let clock = paused_clock();
        clock.set_time(0.0);
        clock.set_paused(false);
        let inner = Inner::new(48_000, 48_000, 2, Arc::clone(&clock));
        for i in 0..30 {
            inner
                .push(&frame(f64::from(i) * 0.1, 48_000, 2, 4_800, 0.1))
                .unwrap();
        }
        let mut out = vec![0.0f32; 1_024];
        inner.render(&mut out, 0.02);
        clock.set_paused(true);
        inner.set_paused(true);
        std::thread::sleep(OUTAGE_MIN);
        let queued = inner.buffered_secs();
        inner.set_paused(false);
        clock.set_paused(false);
        // The device takes its time.
        std::thread::sleep(std::time::Duration::from_millis(250));
        inner.render(&mut out, 0.02);
        let played = queued - inner.buffered_secs();
        assert!(played < 0.05, "{played} s went");
        // An outage right after it is still one.
        std::thread::sleep(OUTAGE_MIN);
        inner.render(&mut out, 0.02);
        assert!(queued - inner.buffered_secs() > 0.4);
    }

    /// Regression: the first sound after a hole of half a minute was queued as if it belonged where
    /// the sound had stopped, and took the clock and the picture back there.
    #[test]
    fn sound_after_a_hole_that_was_played_through_begins_where_the_film_is() {
        let clock = paused_clock();
        clock.set_time(0.0);
        clock.set_paused(false);
        let inner = Inner::new(48_000, 48_000, 2, Arc::clone(&clock));
        inner.push(&frame(0.0, 48_000, 2, 48_000, 0.1)).unwrap();
        let mut out = vec![0.0f32; 9_600];
        while inner.buffered_secs() > 0.0 {
            inner.render(&mut out, 0.0);
        }
        // The film goes on without sound; what is read next belongs three seconds on.
        clock.set_time(27.0);
        inner.push(&frame(30.0, 48_000, 2, 1_536, 0.1)).unwrap();
        inner.push(&frame(30.032, 48_000, 2, 1_536, 0.1)).unwrap();
        inner.render(&mut out, 0.0);
        let now = clock.current_time();
        assert!((27.0..27.3).contains(&now), "{now}");
        assert!(out.iter().all(|s| *s == 0.0), "not heard yet");
        let ahead = inner.buffered_secs();
        assert!((ahead - 2.964).abs() < 0.1, "{ahead}");
        // While sound is queued one wild time still changes nothing.
        inner.push(&frame(99.0, 48_000, 2, 1_536, 0.1)).unwrap();
        assert!((inner.buffered_secs() - ahead - 0.032).abs() < 0.001);
    }

    /// Regression: with no device left the sound of the whole rest of a film was kept in memory.
    #[test]
    fn sound_nobody_takes_goes_as_its_time_passes() {
        let clock = paused_clock();
        clock.set_time(0.0);
        clock.set_paused(false);
        let inner = Inner::new(48_000, 48_000, 2, Arc::clone(&clock));
        inner.set_paused(false);
        let push = |i: u32| {
            let at = f64::from(i) * 0.1;
            clock.set_time(at);
            let frame = frame(at + 1.0, 48_000, 2, 4_800, 0.1);
            inner.push(&frame).unwrap();
        };
        (0..20).for_each(push);
        assert!(
            inner.buffered_secs() > 1.9,
            "the device may be slow to begin"
        );
        std::thread::sleep(std::time::Duration::from_millis(NO_DEVICE_MS + 50));
        (20..600).for_each(push);
        let left = inner.buffered_secs();
        assert!((0.9..1.3).contains(&left), "{left}");
        // Paused, nothing falls due.
        clock.set_paused(true);
        inner.set_paused(true);
        inner.push(&frame(61.0, 48_000, 2, 4_800, 0.1)).unwrap();
        assert!(inner.buffered_secs() > left);
    }

    #[test]
    fn render_counts_underruns_and_short_callbacks() {
        let clock = paused_clock();
        clock.set_time(0.0);
        clock.set_paused(false);
        let inner = Inner::new(48_000, 48_000, 2, Arc::clone(&clock));
        // Nothing pushed yet: no timeline, nothing to count.
        let mut out = vec![0.0f32; 512];
        inner.render(&mut out, 0.004);
        assert_eq!(inner.diag_counters().short_callbacks, 0);

        // 1000 frames, played 256 at a time: three full callbacks, then
        // a short one, then nothing at all.
        inner.push(&frame(0.0, 48_000, 2, 1_000, 0.5)).unwrap();
        for _ in 0..3 {
            inner.render(&mut out, 0.004);
        }
        assert_eq!(inner.diag_counters().short_callbacks, 0);
        inner.render(&mut out, 0.004);
        let c = inner.diag_counters();
        assert_eq!((c.short_callbacks, c.underruns), (1, 0), "{c:?}");
        for _ in 0..2 {
            inner.render(&mut out, 0.004);
        }
        let c = inner.diag_counters();
        assert!(c.underruns >= 1, "{c:?}");
        assert_eq!(c.short_callbacks, 1 + 2);
        // 3 x 256 + short + 2 empty = 6 x 256 asked, 1000 frames played
        // (the resampler may keep a frame or two of look-ahead).
        assert!(
            (6 * 256 - 1000..=6 * 256 - 990).contains(&c.underrun_frames),
            "{c:?}"
        );
        assert!((c.underrun_ms() - c.underrun_frames as f64 / 48.0).abs() < 1e-9);
        assert!((c.device_latency_secs - 0.004).abs() < 1e-12);
        assert_eq!((c.device_rate, c.stream_rate), (48_000, 48_000));
        // Seven callbacks, six intervals.
        assert_eq!(c.callback_interval.n, 6, "{c:?}");

        // Paused callbacks are not underruns and restart the timing.
        inner.paused.store(true, Ordering::Release);
        inner.render(&mut out, 0.004);
        assert_eq!(inner.diag_counters().short_callbacks, c.short_callbacks);
        inner.paused.store(false, Ordering::Release);
        inner.render(&mut out, 0.004);
        assert_eq!(inner.diag_counters().callback_interval.n, 6);
    }

    /// Needs a PulseAudio / PipeWire-Pulse server.
    #[cfg(target_os = "linux")]
    #[test]
    #[ignore = "needs a PulseAudio or PipeWire-Pulse server"]
    fn audio_output_prefers_pulse_on_linux() {
        let out = AudioOutput::new(44_100, 6, Arc::new(MasterClock::new())).expect("output");
        assert_eq!(out.backend_name(), "pulse");
        assert_eq!(
            (out.device_sample_rate(), out.device_channels()),
            (44_100, 2)
        );
        out.push_frame(&frame(0.0, 44_100, 6, 4410, 0.0)).unwrap();
        std::thread::sleep(std::time::Duration::from_millis(100));
        out.set_paused(true);
        out.clear();
        out.set_paused(false);
        let t = std::time::Instant::now();
        drop(out);
        assert!(t.elapsed() < std::time::Duration::from_millis(200));
    }

    #[test]
    fn render_outputs_silence_when_paused_or_empty() {
        let clock = Arc::new(MasterClock::new());
        let inner = Inner::new(48_000, 48_000, 2, Arc::clone(&clock));
        let mut out = vec![1.0f32; 512];
        inner.render(&mut out, 0.0);
        assert!(out.iter().all(|s| *s == 0.0));

        inner.push(&frame(0.0, 48_000, 2, 1_000, 0.5)).unwrap();
        inner.paused.store(true, Ordering::Release);
        let mut out = vec![1.0f32; 512];
        inner.render(&mut out, 0.0);
        assert!(out.iter().all(|s| *s == 0.0));
        assert!((inner.buffered_secs() - 1_000.0 / 48_000.0).abs() < 1e-9);

        // The output flag still says "playing" but the master clock was
        // frozen first (a pause sent from the host thread): no audio is
        // consumed and the frozen clock stays where it is.
        inner.paused.store(false, Ordering::Release);
        clock.set_paused(true);
        clock.set_time(3.0);
        let mut out = vec![1.0f32; 512];
        inner.render(&mut out, 0.0);
        assert!(out.iter().all(|s| *s == 0.0));
        assert!((inner.buffered_secs() - 1_000.0 / 48_000.0).abs() < 1e-9);
        assert_eq!(clock.current_time(), 3.0);
        assert_eq!(clock.audio_position(), 3.0);
    }

    #[test]
    fn render_plays_and_drives_clock() {
        let clock = paused_clock();
        clock.set_time(0.0);
        clock.set_paused(false);
        let inner = Inner::new(48_000, 48_000, 2, Arc::clone(&clock));
        inner.push(&frame(10.0, 48_000, 2, 48_000, 0.5)).unwrap();

        // 10 ms per callback, 5 ms device latency.
        let mut out = vec![0.0f32; 480 * 2];
        inner.render(&mut out, 0.005);
        assert!(out.iter().all(|s| (*s - 0.5).abs() < 1e-6));
        // First written sample is 10.000 s and is 5 ms away.
        assert!(
            (clock.current_time() - 9.995).abs() < 0.003,
            "{}",
            clock.current_time()
        );
        for _ in 0..9 {
            inner.render(&mut out, 0.005);
        }
        // Ten callbacks: the tenth one starts at 10.090 s.
        assert!(
            (clock.current_time() - 10.085).abs() < 0.003,
            "{}",
            clock.current_time()
        );
        assert!((inner.buffered_secs() - (1.0 - 0.1)).abs() < 0.001);

        // Underrun after the queue drains: silence, clock untouched by audio.
        inner.clear();
        inner.render(&mut out, 0.005);
        assert!(out.iter().all(|s| *s == 0.0));
    }

    #[test]
    fn volume_is_clamped_and_ignores_non_finite() {
        assert_eq!(clamp_volume(0.5), Some(0.5));
        assert_eq!(clamp_volume(-1.0), Some(0.0));
        assert_eq!(clamp_volume(9.0), Some(MAX_VOLUME));
        assert_eq!(clamp_volume(f64::NAN), None);
        assert_eq!(clamp_volume(f64::INFINITY), None);

        let inner = Inner::new(48_000, 48_000, 2, paused_clock());
        assert_eq!(inner.volume(), 1.0);
        assert!(!inner.is_muted());
        inner.set_volume(0.25);
        assert_eq!(inner.volume(), 0.25);
        inner.set_volume(f64::NAN);
        assert_eq!(inner.volume(), 0.25, "NaN keeps the volume");
        inner.set_volume(2.0);
        assert_eq!(inner.volume(), MAX_VOLUME);
        inner.set_volume(-0.5);
        assert_eq!(inner.volume(), 0.0);
    }

    /// Renders one 10 ms stereo callback and returns its samples.
    fn render_block(inner: &Inner) -> Vec<f32> {
        let mut out = vec![0.0f32; 480 * 2];
        inner.render(&mut out, 0.0);
        out
    }

    #[test]
    fn render_applies_volume_with_a_ramp_and_clips() {
        let clock = paused_clock();
        clock.set_time(0.0);
        clock.set_paused(false);
        let inner = Inner::new(48_000, 48_000, 2, Arc::clone(&clock));
        inner.push(&frame(0.0, 48_000, 2, 48_000, 0.5)).unwrap();

        // Unity gain passes samples through untouched.
        assert!(render_block(&inner).iter().all(|s| (*s - 0.5).abs() < 1e-6));

        // Half volume: the first callback ramps 1.0 -> 0.5, the next is flat.
        inner.set_volume(0.5);
        let ramp = render_block(&inner);
        assert!(ramp[0] < 0.5 && ramp[0] > 0.49, "ramp start {}", ramp[0]);
        assert!((ramp[ramp.len() - 1] - 0.25).abs() < 1e-6);
        assert!(ramp.windows(2).all(|w| w[1] <= w[0] + 1e-7), "monotonic");
        assert_eq!(ramp[0], ramp[1], "both channels of a frame share a gain");
        assert!(render_block(&inner)
            .iter()
            .all(|s| (*s - 0.25).abs() < 1e-6));

        // 150% of 0.5 is 0.75; a louder signal is soft-limited just below
        // full scale instead of clipping hard.
        inner.set_volume(1.5);
        render_block(&inner);
        assert!(render_block(&inner)
            .iter()
            .all(|s| (*s - 0.75).abs() < 1e-6));
        inner.clear();
        inner.push(&frame(1.0, 48_000, 2, 48_000, 0.9)).unwrap();
        assert!(
            render_block(&inner).iter().all(|s| *s < 1.0 && *s > 0.999),
            "soft-limited"
        );
    }

    #[test]
    fn the_sound_comes_up_from_silence_when_asked() {
        let clock = paused_clock();
        clock.set_time(0.0);
        clock.set_paused(false);
        let inner = Inner::new(48_000, 48_000, 2, Arc::clone(&clock));
        inner.push(&frame(0.0, 48_000, 2, 48_000, 0.5)).unwrap();
        inner.set_volume(0.8);
        inner.fade_in(0.2);
        // Twenty callbacks of 10 ms: never a step down, never a jump, then the volume.
        let mut last = 0.0;
        for i in 0..20 {
            let block = render_block(&inner);
            assert!(
                block.windows(2).all(|w| w[1] >= w[0] - 1e-6),
                "callback {i}"
            );
            assert!(
                block[0] - last < 0.002,
                "callback {i}: {} after {last}",
                block[0]
            );
            last = block[block.len() - 1];
        }
        assert!((last - 0.4).abs() < 1e-6, "{last}");
        assert!(render_block(&inner).iter().all(|s| (*s - 0.4).abs() < 1e-6));
        assert_eq!(inner.volume(), 0.8);
        // Half way it has a quarter of its strength.
        inner.fade_in(0.2);
        for _ in 0..10 {
            last = *render_block(&inner).last().unwrap();
        }
        assert!((last - 0.1).abs() < 1e-3, "{last}");
        // No number, no fade.
        for _ in 0..12 {
            render_block(&inner);
        }
        inner.fade_in(f64::NAN);
        assert!(render_block(&inner).iter().all(|s| (*s - 0.4).abs() < 1e-6));
    }

    #[test]
    fn mute_silences_but_keeps_consuming() {
        let clock = paused_clock();
        clock.set_time(0.0);
        clock.set_paused(false);
        let inner = Inner::new(48_000, 48_000, 2, Arc::clone(&clock));
        inner.push(&frame(0.0, 48_000, 2, 48_000, 0.5)).unwrap();
        render_block(&inner);

        inner.set_muted(true);
        assert!(inner.is_muted());
        let fade = render_block(&inner);
        assert!(fade[0] > 0.0 && fade[fade.len() - 1] == 0.0, "fades out");
        let before = inner.buffered_secs();
        let time = clock.current_time();
        assert!(render_block(&inner).iter().all(|s| *s == 0.0), "silent");
        assert!(inner.buffered_secs() < before, "muted audio still drains");
        assert!(clock.current_time() > time, "clock keeps running");

        // Unmuting fades back in to the kept volume.
        inner.set_volume(0.5);
        inner.set_muted(false);
        let fade_in = render_block(&inner);
        assert!(fade_in[0] < 0.01);
        assert!((fade_in[fade_in.len() - 1] - 0.25).abs() < 1e-6);
        assert!(render_block(&inner)
            .iter()
            .all(|s| (*s - 0.25).abs() < 1e-6));
    }

    #[test]
    fn render_resamples_to_device_rate_and_speed() {
        let clock = paused_clock();
        clock.set_paused(false);
        // 44.1 kHz stream on a 48 kHz device.
        let inner = Inner::new(44_100, 48_000, 2, Arc::clone(&clock));
        inner.push(&frame(0.0, 44_100, 2, 44_100, 0.25)).unwrap();
        let mut out = vec![0.0f32; 4_800 * 2];
        inner.render(&mut out, 0.0);
        // 0.1 s of device time consumed ~0.1 s of stream.
        assert!(
            (inner.buffered_secs() - 0.9).abs() < 0.001,
            "{}",
            inner.buffered_secs()
        );
        assert!(out.iter().all(|s| (*s - 0.25).abs() < 1e-6));

        // At 2x the same callback eats twice the media.
        clock.set_speed(2.0);
        inner.render(&mut out, 0.0);
        assert!(
            (inner.buffered_secs() - 0.7).abs() < 0.001,
            "{}",
            inner.buffered_secs()
        );
    }

    #[test]
    fn render_reanchors_after_clear_and_external_seek() {
        let clock = paused_clock();
        clock.set_paused(false);
        let inner = Inner::new(48_000, 48_000, 2, Arc::clone(&clock));
        inner.push(&frame(0.0, 48_000, 2, 48_000, 0.1)).unwrap();
        let mut out = vec![0.0f32; 480 * 2];
        inner.render(&mut out, 0.0);

        // Seek: clear, then frames from 30 s arrive.
        inner.clear();
        clock.set_time(30.0);
        inner.push(&frame(29.98, 48_000, 2, 48_000, 0.1)).unwrap();
        inner.render(&mut out, 0.0);
        assert!(
            (clock.current_time() - 29.98).abs() < 0.003,
            "{}",
            clock.current_time()
        );

        // Someone moves the clock without clearing: audio wins again.
        clock.set_time(100.0);
        inner.render(&mut out, 0.0);
        assert!(
            (clock.current_time() - 29.99).abs() < 0.003,
            "{}",
            clock.current_time()
        );
    }

    #[test]
    fn underrun_never_reanchors_the_clock() {
        // Regression: with a few leftover frames the resampler cannot use, the
        // old callback re-anchored the master clock to the queue head on
        // every call, freezing it and the video waiting on it.
        let clock = paused_clock();
        clock.set_time(5.0);
        clock.set_paused(false);
        let inner = Inner::new(48_000, 44_100, 2, Arc::clone(&clock));
        inner.push(&frame(0.0, 48_000, 2, 4, 0.5)).unwrap();
        let mut out = vec![1.0f32; 480 * 2];
        let mut last = clock.current_time();
        for _ in 0..5 {
            inner.render(&mut out, 0.0);
            assert!(out.iter().all(|s| *s == 0.0), "underrun is silent");
            let now = clock.current_time();
            assert!(now >= last && now >= 5.0, "clock pinned: {now}");
            last = now;
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        assert!(last > 5.005, "clock kept running: {last}");
        // They are kept, and real audio re-anchors the clock.
        assert!((inner.buffered_secs() - 4.0 / 48_000.0).abs() < 1e-9);
        inner.push(&frame(0.0, 48_000, 2, 4_800, 0.5)).unwrap();
        inner.render(&mut out, 0.0);
        assert!(out.iter().all(|s| (*s - 0.5).abs() < 1e-6));
        assert!(clock.current_time() < 0.1, "{}", clock.current_time());
    }

    #[test]
    fn set_dsp_is_sanitised_and_boosts_the_centre_on_push() {
        let inner = Inner::new(48_000, 48_000, 2, paused_clock());
        assert_eq!(inner.dsp(), AudioDspSettings::default());
        inner.set_dsp(AudioDspSettings {
            dialogue_boost_db: 99.0,
            night_mode: true,
            spatial_audio: false,
            ..Default::default()
        });
        let s = inner.dsp();
        assert_eq!(s.dialogue_boost_db, dsp::MAX_DIALOGUE_BOOST_DB);
        assert!(s.night_mode && !s.spatial_audio);
        inner.clear(); // settles the gain ramp, like a seek

        // 5.1 centre-only vs front-left-only, downmixed to stereo: the
        // centre comes out 12 dB hotter relative to the plain downmix.
        let push_one = |inner: &Inner, ch_idx: usize| {
            inner.clear();
            let mut f = frame(0.0, 48_000, 6, 480, 0.0);
            f.samples.chunks_exact_mut(6).for_each(|s| s[ch_idx] = 0.5);
            inner.push(&f).unwrap();
            inner.queued_samples()[0]
        };
        let (c, l) = (push_one(&inner, 2), push_one(&inner, 0));
        let plain = Inner::new(48_000, 48_000, 2, paused_clock());
        let (c0, l0) = (push_one(&plain, 2), push_one(&plain, 0));
        let gain = (c / l) / (c0 / l0);
        let want = 10f32.powf(dsp::MAX_DIALOGUE_BOOST_DB / 20.0);
        assert!((gain - want).abs() < 0.01, "{gain} vs {want}");
        assert!(l < l0, "headroom: the rest steps down");

        // Default settings keep the plain path bit-identical.
        inner.set_dsp(AudioDspSettings::default());
        inner.clear();
        let mut f = frame(0.0, 48_000, 6, 480, 0.25);
        f.samples[2] = 0.5;
        inner.push(&f).unwrap();
        let ref_mix = Remixer::new(6, 2).process(&f.samples);
        let got: Vec<f32> = inner.queued_samples();
        assert_eq!(got, ref_mix);
    }

    #[test]
    fn night_mode_runs_in_the_callback_and_never_clips() {
        let clock = paused_clock();
        clock.set_paused(false);
        let inner = Inner::new(48_000, 48_000, 2, Arc::clone(&clock));
        inner.set_dsp(AudioDspSettings {
            night_mode: true,
            ..Default::default()
        });
        inner.clear();
        inner.set_volume(MAX_VOLUME);
        inner.push(&frame(0.0, 48_000, 2, 48_000, 0.95)).unwrap();
        let mut last = Vec::new();
        for _ in 0..20 {
            last = render_block(&inner);
            assert!(last.iter().all(|s| s.is_finite() && s.abs() <= 1.0));
        }
        // 0.95 at 150% would hit the limiter; compressed it sits well below.
        assert!(last[0] < 0.75, "{}", last[0]);
        inner.clear();
        inner.set_volume(1.0);
        inner.push(&frame(1.0, 48_000, 2, 48_000, 0.05)).unwrap();
        for _ in 0..20 {
            last = render_block(&inner);
        }
        assert!(last[0] > 0.08, "quiet lifted: {}", last[0]);
    }

    #[test]
    fn audio_delay_is_clamped_and_shifts_the_clock() {
        assert_eq!(clamp_audio_delay(0.25), Some(0.25));
        assert_eq!(clamp_audio_delay(-9.0), Some(-MAX_AUDIO_DELAY_SECS));
        assert_eq!(clamp_audio_delay(9.0), Some(MAX_AUDIO_DELAY_SECS));
        assert_eq!(clamp_audio_delay(f64::NAN), None);

        let clock = paused_clock();
        clock.set_paused(false);
        let inner = Inner::new(48_000, 48_000, 2, Arc::clone(&clock));
        assert_eq!(inner.delay(), 0.0);
        inner.set_delay(f64::INFINITY);
        assert_eq!(inner.delay(), 0.0, "non-finite ignored");
        inner.push(&frame(10.0, 48_000, 2, 48_000, 0.1)).unwrap();
        let mut out = vec![0.0f32; 480 * 2];
        inner.render(&mut out, 0.0);
        assert!((clock.current_time() - 10.0).abs() < 0.003);
        assert!(
            inner.sync_offset_ms().abs() < 3.0,
            "{}",
            inner.sync_offset_ms()
        );

        // +0.5 s: audio is late, so the clock (and video) run 0.5 s ahead
        // of what is heard.
        inner.set_delay(0.5);
        assert_eq!(inner.delay(), 0.5);
        inner.render(&mut out, 0.0);
        assert!(
            (clock.current_time() - 10.51).abs() < 0.003,
            "{}",
            clock.current_time()
        );
        assert!((inner.sync_offset_ms() - 500.0).abs() < 3.0);
        // Keeps tracking without re-anchoring every callback.
        inner.render(&mut out, 0.0);
        assert!((clock.current_time() - 10.52).abs() < 0.003);

        // -0.25 s: audio early, clock behind what is heard.
        inner.set_delay(-0.25);
        inner.render(&mut out, 0.0);
        assert!(
            (clock.current_time() - 9.78).abs() < 0.003,
            "{}",
            clock.current_time()
        );
        assert!((inner.sync_offset_ms() + 250.0).abs() < 3.0);
        // Out of range is clamped.
        inner.set_delay(-60.0);
        assert_eq!(inner.delay(), -MAX_AUDIO_DELAY_SECS);
    }

    #[test]
    fn soft_limiter_is_linear_below_the_knee() {
        for s in [0.0f32, 0.1, -0.5, 0.75, -0.9, 0.9] {
            assert_eq!(soft_limit(s), s);
        }
        let mut prev = soft_limit(0.9);
        for i in 1..=200 {
            let x = 0.9 + i as f32 * 0.01;
            let y = soft_limit(x);
            assert!(y >= prev && y <= 1.0, "{x} -> {y}");
            assert_eq!(soft_limit(-x), -y, "odd symmetry");
            prev = y;
        }
        // Continuous at the knee, never past full scale.
        assert!((soft_limit(0.9001) - 0.9001).abs() < 1e-4);
        assert!(soft_limit(1.5) < 1.0 && soft_limit(1.5) > 0.999);
        assert_eq!(soft_limit(f32::INFINITY), 1.0);
        assert_eq!(soft_limit(f32::NEG_INFINITY), -1.0);
        assert_eq!(soft_limit(f32::NAN), 0.0);
    }

    #[test]
    fn block_limiters_match_the_per_sample_originals_bit_for_bit() {
        let mut x = 0x1234_5678_9abc_def1u64;
        let mut rnd = move || {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            x
        };
        let specials = [
            f32::NAN,
            f32::INFINITY,
            f32::NEG_INFINITY,
            0.0,
            -0.0,
            0.9,
            -0.9,
            0.900_000_1,
            1.0,
            -1.0,
            3.5,
            -17.0,
            f32::MAX,
            f32::MIN_POSITIVE,
        ];
        for len in [0usize, 1, 7, 255, 256, 257, 1000, 4096] {
            for loud in [0u32, 1, 8, 100] {
                for gain in [1.0f32, 0.5, 1.7, 3.0, 0.0] {
                    let mut block: Vec<f32> = (0..len)
                        .map(|_| ((rnd() % 20001) as f32 - 10000.0) / 11000.0)
                        .collect();
                    for _ in 0..loud.min(len as u32) {
                        let i = (rnd() % len as u64) as usize;
                        block[i] = if rnd() % 3 == 0 {
                            specials[(rnd() % specials.len() as u64) as usize]
                        } else {
                            ((rnd() % 4001) as f32 - 2000.0) / 500.0
                        };
                    }
                    let bits = |v: &[f32]| v.iter().map(|s| s.to_bits()).collect::<Vec<_>>();

                    let mut want = block.clone();
                    want.iter_mut().for_each(|s| *s = soft_limit(*s));
                    let mut got = block.clone();
                    limit_block(&mut got, LIMITER_KNEE);
                    assert_eq!(bits(&got), bits(&want), "limit len {len} loud {loud}");

                    let mut want = block.clone();
                    want.iter_mut().for_each(|s| *s = soft_limit(*s * gain));
                    let mut got = block;
                    scale_and_limit(&mut got, gain, LIMITER_KNEE);
                    assert_eq!(
                        bits(&got),
                        bits(&want),
                        "scale len {len} loud {loud} gain {gain}"
                    );
                }
            }
        }
    }

    #[cfg(not(any(target_os = "android", feature = "webos")))]
    #[test]
    fn device_buffer_is_fixed_within_the_supported_range() {
        use cpal::{BufferSize, SupportedBufferSize};
        assert_eq!(
            device_buffer_size(
                &SupportedBufferSize::Range { min: 64, max: 8192 },
                48_000,
                false
            ),
            BufferSize::Fixed(DEVICE_BUFFER_FRAMES)
        );
        assert_eq!(
            device_buffer_size(
                &SupportedBufferSize::Range {
                    min: 2048,
                    max: 8192
                },
                48_000,
                false
            ),
            BufferSize::Fixed(2048)
        );
        assert_eq!(
            device_buffer_size(
                &SupportedBufferSize::Range { min: 16, max: 256 },
                48_000,
                false
            ),
            BufferSize::Fixed(256)
        );
        assert_eq!(
            device_buffer_size(&SupportedBufferSize::Unknown, 48_000, false),
            BufferSize::Default
        );
        // Windows names how often it asks, not how much it holds.
        let period = SupportedBufferSize::Range { min: 480, max: 480 };
        assert_eq!(
            device_buffer_size(&period, 48_000, true),
            BufferSize::Fixed(2880)
        );
    }

    #[test]
    fn push_reuses_its_remix_buffer() {
        let inner = Inner::new(48_000, 48_000, 2, paused_clock());
        inner.push(&frame(0.0, 48_000, 6, 1_024, 0.5)).unwrap();
        let cap = inner.lock_push().scratch_mix.capacity();
        assert!(cap >= 2_048);
        inner
            .push(&frame(1_024.0 / 48_000.0, 48_000, 6, 1_024, 0.5))
            .unwrap();
        assert_eq!(inner.lock_push().scratch_mix.capacity(), cap);
        assert!((inner.buffered_secs() - 2_048.0 / 48_000.0).abs() < 1e-9);
    }

    #[test]
    fn audio_output_is_send_sync() {
        fn assert_send_sync<T: Send + Sync>() {}
        assert_send_sync::<AudioOutput>();
        assert_send_sync::<AudioDecoder>();
    }

    #[test]
    fn audio_output_rejects_invalid_format() {
        let clock = Arc::new(MasterClock::new());
        assert!(AudioOutput::new(0, 2, Arc::clone(&clock)).is_err());
        assert!(AudioOutput::new(48_000, 0, clock).is_err());
    }

    /// Opens the real default device; run with `--ignored` on a desktop.
    #[test]
    #[ignore]
    fn audio_output_opens_default_device() {
        let clock = Arc::new(MasterClock::new());
        let out = AudioOutput::new(44_100, 2, Arc::clone(&clock)).expect("default device");
        assert!(out.device_sample_rate() > 0 && out.device_channels() > 0);
        out.push_frame(&frame(0.0, 44_100, 2, 22_050, 0.0)).unwrap();
        assert!(out.buffered_secs() > 0.0);
        std::thread::sleep(std::time::Duration::from_millis(200));
        assert!(clock.current_time() > 0.0);
        out.clear();
        assert_eq!(out.buffered_secs(), 0.0);
    }

    // -- whole files through the demuxers ------------------------------------

    /// A file ffmpeg makes from `args`, decoded: the frames and the decoder.
    /// `None` without ffmpeg or the encoder.
    fn decode_file(name: &str, args: &[&str]) -> Option<(Vec<AudioFrame>, AudioDecoder)> {
        let path = crate::demux::test_util::ffmpeg_sample(name, args)?;
        let mut demux = crate::demux::open_file(&path).unwrap();
        let track = demux.info().audio.clone().expect("audio track");
        let mut dec = AudioDecoder::new(&track).unwrap_or_else(|e| panic!("{name}: {e}"));
        let mut frames = Vec::new();
        while let Some(p) = demux.next_packet().unwrap() {
            if p.kind == TrackKind::Audio {
                frames.extend(dec.decode(&p).unwrap());
            }
        }
        std::fs::remove_file(&path).ok();
        Some((frames, dec))
    }

    /// Regression: 32-bit FLAC made the decoder panic, and with it the film's
    /// thread.
    #[test]
    fn a_decoder_that_panics_is_a_track_that_does_not_decode() {
        let args = [
            "-f",
            "lavfi",
            "-i",
            "sine=440:d=1",
            "-ac",
            "2",
            "-sample_fmt",
            "s32",
            "-c:a",
            "flac",
            "-bits_per_raw_sample",
            "32",
            "-strict",
            "-2",
        ];
        let Some(path) = crate::demux::test_util::ffmpeg_sample("flac-32.mkv", &args) else {
            return;
        };
        let mut demux = crate::demux::open_file(&path).unwrap();
        let mut track = demux.info().audio.clone().expect("audio track");
        let info = flac_streaminfo(&track.extra_data);
        if flac_bits(&info) != Some(32) {
            // An ffmpeg that writes 24 whatever it is asked for.
            std::fs::remove_file(&path).ok();
            return;
        }
        let refused = AudioDecoder::new(&track);
        assert!(matches!(refused, Err(PlayerError::UnsupportedCodec(_))));
        // It says 24 bits, and has 32.
        track.extra_data = info;
        track.extra_data[13] = 0x70 | track.extra_data[13] & 0x0f;
        assert_eq!(flac_bits(&track.extra_data), Some(24));
        let mut dec = AudioDecoder::new(&track).unwrap();
        while let Some(p) = demux.next_packet().unwrap() {
            let _ = dec.decode(&p);
        }
        // (Whether it panics or refuses is its own business; nothing got out.)
        assert!(dec.panics <= MAX_DECODER_PANICS);
        std::fs::remove_file(&path).ok();
    }

    #[test]
    fn a_codec_that_starts_early_is_not_late_for_it() {
        // 21.3 ms from before the start, then the sound: AAC in Matroska or MP4.
        let early = 1024.0 / 48_000.0;
        for (first, kept) in [(-early, 0), (-256.0 / 48_000.0, 768), (0.0, 1024)] {
            let inner = Inner::new(48_000, 48_000, 2, paused_clock());
            inner.push(&frame(first, 48_000, 2, 1024, 0.0)).unwrap();
            let next = first + early;
            inner.push(&frame(next, 48_000, 2, 1024, 0.5)).unwrap();
            let base = f64::from_bits(inner.timeline_base.load(Ordering::Acquire));
            assert_eq!(base, 0.0);
            let queued = inner.queued_samples();
            assert_eq!(queued.len() / 2, kept + 1024, "{first}");
            assert!(queued[..kept * 2].iter().all(|s| *s == 0.0));
            assert!(queued[kept * 2..].iter().all(|s| *s == 0.5));
        }
        // A time that makes no sense is no such start.
        let inner = Inner::new(48_000, 48_000, 2, paused_clock());
        inner.push(&frame(-9.0, 48_000, 2, 1024, 0.5)).unwrap();
        assert_eq!(inner.queued_samples().len(), 2048);
    }

    /// 1.5 s of `layout` with a tone of its own (300 Hz, 500, 700, ...) at
    /// 0.2 in every channel; the LFE's stays low.
    fn tones(layout: &str, channels: usize) -> String {
        let voices: Vec<String> = (0..channels)
            .map(|c| format!("0.2*sin(2*PI*{}*t)", tone_hz(c, channels)))
            .collect();
        format!("aevalsrc={}:c={layout}:s=48000:d=1.5", voices.join("|"))
    }

    fn tone_hz(c: usize, channels: usize) -> f64 {
        if c == 3 && channels >= 6 {
            60.0
        } else {
            300.0 + 200.0 * c as f64
        }
    }

    /// Amplitude of `hz` in channel `c` over the middle of `frames`.
    fn amplitude(frames: &[AudioFrame], c: usize, hz: f64) -> f64 {
        let ch = usize::from(frames[0].channels);
        let rate = f64::from(frames[0].sample_rate);
        let samples: Vec<f64> = frames
            .iter()
            .flat_map(|f| f.samples.iter().skip(c).step_by(ch))
            .map(|&s| f64::from(s))
            .collect();
        let middle = &samples[samples.len() / 4..samples.len() * 3 / 4];
        let (mut re, mut im, mut sum) = (0.0, 0.0, 0.0);
        for (i, s) in middle.iter().enumerate() {
            // Hann window: the neighbours' tones leak nothing.
            let t = i as f64 / middle.len() as f64;
            let w = 0.5 - 0.5 * (2.0 * std::f64::consts::PI * t).cos();
            let a = 2.0 * std::f64::consts::PI * hz * i as f64 / rate;
            re += s * w * a.cos();
            im += s * w * a.sin();
            sum += w;
        }
        2.0 * re.hypot(im) / sum
    }

    /// Every channel carries its own tone and no other's.
    fn assert_tones(what: &str, frames: &[AudioFrame], channels: usize) {
        assert!(!frames.is_empty(), "{what}: no sound");
        assert!(
            frames.iter().all(|f| usize::from(f.channels) == channels),
            "{what}: {} channels",
            frames[0].channels
        );
        for c in 0..channels {
            for t in 0..channels {
                let a = amplitude(frames, c, tone_hz(t, channels));
                let want = if c == t { 0.17..0.25 } else { -1.0..0.01 };
                assert!(want.contains(&a), "{what}: channel {c}, tone {t}: {a:.4}");
            }
        }
    }

    #[test]
    fn surround_aac_plays_from_every_container() {
        for name in ["aac51.mkv", "aac51.mp4", "aac51.ts"] {
            let src = tones("5.1", 6);
            let args = ["-f", "lavfi", "-i", &src, "-c:a", "aac", "-b:a", "448k"];
            let Some((frames, _)) = decode_file(name, &args) else {
                return;
            };
            assert_tones(name, &frames, 6);
            let end = frames.last().unwrap().pts_secs;
            assert!((1.4..1.6).contains(&end), "{name}: ends at {end}");
        }
        // 7.1 is a program config element in the AudioSpecificConfig.
        let src = tones("7.1", 8);
        let args = ["-f", "lavfi", "-i", &src, "-c:a", "aac", "-b:a", "640k"];
        let (frames, _) = decode_file("aac71.mkv", &args).unwrap();
        assert_tones("7.1", &frames, 8);
    }

    #[test]
    fn mpeg_layer_two_plays() {
        for name in ["mp2.ts", "mp2.mkv"] {
            let src = tones("stereo", 2);
            let args = ["-f", "lavfi", "-i", &src, "-c:a", "mp2", "-b:a", "256k"];
            let Some((frames, dec)) = decode_file(name, &args) else {
                return;
            };
            assert_tones(name, &frames, 2);
            assert_eq!(dec.failing_secs(), 0.0);
        }
    }

    #[test]
    fn mp3_goes_on_after_a_change_of_format() {
        let encode = |name: &str, layout: &str, channels, rate: &str| {
            let src = tones(layout, channels);
            let path = crate::demux::test_util::ffmpeg_sample(
                name,
                &[
                    "-f",
                    "lavfi",
                    "-i",
                    &src,
                    "-ar",
                    rate,
                    "-c:a",
                    "libmp3lame",
                    "-b:a",
                    "192k",
                    "-write_xing",
                    "0",
                    "-id3v2_version",
                    "0",
                ],
            )?;
            let data = std::fs::read(&path).unwrap();
            std::fs::remove_file(&path).ok();
            Some(data)
        };
        let Some(mono) = encode("a.mp3", "mono", 1, "44100") else {
            return;
        };
        let stereo = encode("b.mp3", "stereo", 2, "48000").unwrap();
        let mut dec = AudioDecoder::new(&track(AudioCodec::Mp3, 44_100, 1, vec![])).unwrap();
        for (data, rate, channels) in [(mono, 44_100, 1), (stereo, 48_000, 2)] {
            let (mut frames, mut at) = (Vec::new(), 0);
            while let Some(h) = crate::demux::ts::parse_mpeg_audio_header(&data[at..]) {
                let end = (at + h.frame_len).min(data.len());
                frames.extend(dec.decode(&packet(0.0, data[at..end].to_vec())).unwrap());
                at = end;
            }
            assert!(frames.iter().all(|f| f.sample_rate == rate));
            assert_tones("joined", &frames, channels);
        }
    }

    #[test]
    fn a_track_of_only_damaged_packets_is_noticed() {
        let aac = track(AudioCodec::Aac, 48_000, 2, vec![0x11, 0x90]);
        let mp3 = track(AudioCodec::Mp3, 48_000, 2, vec![]);
        let dts = track(AudioCodec::Unknown("A_DTS".into()), 48_000, 6, vec![]);
        let ac3 = track(AudioCodec::Ac3, 48_000, 6, vec![]);
        let garbage = vec![0xe5; 600];
        // Changed by a tool that left the checksum alone.
        let mut frame = include_bytes!("silence.ac3").to_vec();
        frame[200] ^= 1;
        for (t, data) in [
            (aac, &garbage),
            (mp3, &garbage),
            (dts, &garbage),
            (ac3, &frame),
        ] {
            let mut dec = AudioDecoder::new(&t).unwrap();
            for i in 0..200 {
                let mut p = packet(f64::from(i) * 0.024, data.clone());
                p.duration_secs = 0.024;
                dec.decode(&p).unwrap();
            }
            assert!((dec.failing_secs() - 199.0 * 0.024).abs() < 1e-9, "{dec:?}");
            dec.reset();
            assert_eq!(dec.failing_secs(), 0.0);
        }
    }

    // -- PCM ------------------------------------------------------------------

    #[test]
    fn pcm_track_formats_decode_through_the_decoder() {
        use crate::PcmFormat::*;
        // (format, bytes of the two stereo samples [+0.5, -0.5])
        let cases: [(crate::PcmFormat, Vec<u8>); 12] = [
            (U8, vec![192, 64]),
            (S8, vec![0x40, 0xc0]),
            (
                S16Le,
                [16_384i16, -16_384]
                    .iter()
                    .flat_map(|v| v.to_le_bytes())
                    .collect(),
            ),
            (
                S16Be,
                [16_384i16, -16_384]
                    .iter()
                    .flat_map(|v| v.to_be_bytes())
                    .collect(),
            ),
            (S24Le, vec![0, 0, 0x40, 0, 0, 0xc0]),
            (S24Be, vec![0x40, 0, 0, 0xc0, 0, 0]),
            (
                S32Le,
                [1i32 << 30, -1 << 30]
                    .iter()
                    .flat_map(|v| v.to_le_bytes())
                    .collect(),
            ),
            (
                S32Be,
                [1i32 << 30, -1 << 30]
                    .iter()
                    .flat_map(|v| v.to_be_bytes())
                    .collect(),
            ),
            (
                F32Le,
                [0.5f32, -0.5]
                    .iter()
                    .flat_map(|v| v.to_le_bytes())
                    .collect(),
            ),
            (
                F32Be,
                [0.5f32, -0.5]
                    .iter()
                    .flat_map(|v| v.to_be_bytes())
                    .collect(),
            ),
            (
                F64Le,
                [0.5f64, -0.5]
                    .iter()
                    .flat_map(|v| v.to_le_bytes())
                    .collect(),
            ),
            (
                F64Be,
                [0.5f64, -0.5]
                    .iter()
                    .flat_map(|v| v.to_be_bytes())
                    .collect(),
            ),
        ];
        for (format, bytes) in cases {
            let mut t = track(AudioCodec::Pcm, 96_000, 2, vec![]);
            t.pcm_format = Some(format);
            let mut dec = AudioDecoder::new(&t).unwrap();
            assert!(format!("{dec:?}").contains("\"pcm\""));
            // A stray trailing byte is dropped, never mis-aligned.
            let mut data = bytes.clone();
            data.push(0x7f);
            let frames = dec.decode(&packet(3.0, data)).unwrap();
            assert_eq!(frames.len(), 1, "{format:?}");
            let f = &frames[0];
            assert_eq!((f.sample_rate, f.channels, f.pts_secs), (96_000, 2, 3.0));
            assert_eq!(f.samples, vec![0.5, -0.5], "{format:?}");
            dec.reset();
        }
    }

    // -- Opus -----------------------------------------------------------------

    /// Ogg pages -> packets (no CRC check; test input only).
    fn ogg_packets(data: &[u8]) -> Vec<Vec<u8>> {
        let mut packets = Vec::new();
        let mut cur = Vec::new();
        let mut pos = 0;
        while pos + 27 <= data.len() && &data[pos..pos + 4] == b"OggS" {
            let nsegs = usize::from(data[pos + 26]);
            let table = &data[pos + 27..pos + 27 + nsegs];
            let mut body = pos + 27 + nsegs;
            for &len in table {
                cur.extend_from_slice(&data[body..body + usize::from(len)]);
                body += usize::from(len);
                if len < 255 {
                    packets.push(std::mem::take(&mut cur));
                }
            }
            pos = body;
        }
        packets
    }

    /// Encode `src` (an lavfi source) to Ogg Opus with ffmpeg's libopus.
    /// `None` when ffmpeg or its libopus encoder is unavailable.
    fn encode_opus(name: &str, src: &str, extra: &[&str]) -> Option<Vec<Vec<u8>>> {
        let dir = std::env::temp_dir().join(format!("veylo-opus-{}-{name}", std::process::id()));
        std::fs::create_dir_all(&dir).ok()?;
        let out = dir.join("s.opus");
        let status = std::process::Command::new("ffmpeg")
            .args([
                "-hide_banner",
                "-loglevel",
                "error",
                "-y",
                "-f",
                "lavfi",
                "-i",
                src,
            ])
            .args(["-c:a", "libopus", "-b:a", "256k"])
            .args(extra)
            .args(["-f", "ogg"])
            .arg(&out)
            .status()
            .ok()?;
        let data = status.success().then(|| std::fs::read(&out).ok()).flatten();
        let _ = std::fs::remove_dir_all(&dir);
        Some(ogg_packets(&data?))
    }

    fn rms(samples: &[f32], ch: usize, c: usize) -> f32 {
        let v: Vec<f32> = samples.iter().skip(c).step_by(ch).copied().collect();
        (v.iter().map(|s| s * s).sum::<f32>() / v.len().max(1) as f32).sqrt()
    }

    /// Frequency of channel `c` from rising zero crossings.
    fn zero_cross_hz(samples: &[f32], ch: usize, c: usize, rate: f64) -> f64 {
        let v: Vec<f32> = samples.iter().skip(c).step_by(ch).copied().collect();
        let ups: Vec<usize> = (1..v.len())
            .filter(|&i| v[i - 1] < 0.0 && v[i] >= 0.0)
            .collect();
        (ups.len() - 1) as f64 * rate / (ups[ups.len() - 1] - ups[0]) as f64
    }

    #[test]
    fn opus_stereo_decodes_a_sine_with_pre_skip() {
        if !opus::available() {
            eprintln!("skipping: libopus.so.0 is not available");
            return;
        }
        let Some(packets) = encode_opus(
            "stereo",
            "sine=frequency=1000:sample_rate=48000:duration=1",
            &["-ac", "2"],
        ) else {
            eprintln!("skipping: ffmpeg with libopus is not available");
            return;
        };
        let head = opus::OpusHead::parse(&packets[0]).unwrap();
        assert_eq!((head.channels, head.mapping_family), (2, 0));
        assert!(head.pre_skip > 0);
        assert!(packets[1].starts_with(b"OpusTags"));

        let t = track(AudioCodec::Opus, 48_000, 2, packets[0].clone());
        let mut dec = AudioDecoder::new(&t).unwrap();
        assert!(format!("{dec:?}").contains("\"opus\""));
        let decode_all = |dec: &mut AudioDecoder| {
            let mut out = Vec::new();
            for (i, p) in packets[2..].iter().enumerate() {
                for f in dec.decode(&packet(i as f64 * 0.02, p.clone())).unwrap() {
                    assert_eq!((f.sample_rate, f.channels), (48_000, 2));
                    out.extend(f.samples);
                }
            }
            out
        };
        let pcm = decode_all(&mut dec);
        let frames = pcm.len() / 2;
        let coded = (packets.len() - 2) * 960;
        assert_eq!(frames, coded - usize::from(head.pre_skip));
        let body = &pcm[2 * 4_800..pcm.len() - 2 * 4_800];
        let hz = zero_cross_hz(body, 2, 0, 48_000.0);
        assert!((hz - 1_000.0).abs() < 5.0, "{hz} Hz");
        // ffmpeg's sine source is at 1/8 full scale, upmixed to stereo at
        // -3 dB per side: amplitude 0.125 / sqrt(2), RMS 0.0625.
        let level = rms(body, 2, 0);
        assert!((level - 0.0625).abs() < 0.005, "rms {level}");
        assert!((rms(body, 2, 1) - level).abs() < 0.01);

        // After a reset the pre-skip applies again: identical output.
        dec.reset();
        let again = decode_all(&mut dec);
        assert_eq!(again.len(), pcm.len());
        // Headerless 1-2 channel streams still decode.
        let mut bare = AudioDecoder::new(&track(AudioCodec::Opus, 48_000, 2, vec![])).unwrap();
        assert!(!bare
            .decode(&packet(0.0, packets[5].clone()))
            .unwrap()
            .is_empty());
    }

    #[test]
    fn opus_surround_comes_out_in_wave_order() {
        if !opus::available() {
            eprintln!("skipping: libopus.so.0 is not available");
            return;
        }
        // 5.1 (FL FR FC LFE BL BR) with a tone on FC and a quieter one on BR.
        let src = "aevalsrc=exprs=0|0|0.5*sin(2*PI*440*t)|0|0|0.25*sin(2*PI*660*t)\
                   :c=5.1:s=48000:d=0.5";
        let Some(packets) = encode_opus("surround", src, &["-mapping_family", "1"]) else {
            eprintln!("skipping: ffmpeg with libopus is not available");
            return;
        };
        let head = opus::OpusHead::parse(&packets[0]).unwrap();
        assert_eq!((head.channels, head.mapping_family), (6, 1));
        let t = track(AudioCodec::Opus, 48_000, 6, packets[0].clone());
        let mut dec = AudioDecoder::new(&t).unwrap();
        let mut pcm = Vec::new();
        for p in &packets[2..] {
            for f in dec.decode(&packet(0.0, p.clone())).unwrap() {
                assert_eq!(f.channels, 6);
                pcm.extend(f.samples);
            }
        }
        let body = &pcm[6 * 2_400..pcm.len() - 6 * 2_400];
        let levels: Vec<f32> = (0..6).map(|c| rms(body, 6, c)).collect();
        assert!((levels[2] - 0.5 / 2f32.sqrt()).abs() < 0.03, "{levels:?}");
        assert!((levels[5] - 0.25 / 2f32.sqrt()).abs() < 0.03, "{levels:?}");
        for c in [0, 1, 3, 4] {
            assert!(levels[c] < 0.03, "channel {c} leaks: {levels:?}");
        }
        assert!((zero_cross_hz(body, 6, 2, 48_000.0) - 440.0).abs() < 3.0);
        assert!((zero_cross_hz(body, 6, 5, 48_000.0) - 660.0).abs() < 3.0);
    }

    // -- sample-rate switch ---------------------------------------------------

    #[test]
    fn rate_switch_to_44k1_is_click_free() {
        // A continuous 997 Hz sine: 0.25 s pushed at 48 kHz, then (a track
        // switch) the rest at 44.1 kHz in 1024-frame packets.
        let freq = 997.0f64;
        let sine = |t: f64| (0.5 * (std::f64::consts::TAU * freq * t).sin()) as f32;
        let inner = Inner::new(48_000, 48_000, 1, paused_clock());
        let first: Vec<f32> = (0..12_000).map(|i| sine(i as f64 / 48_000.0)).collect();
        inner
            .push(&AudioFrame {
                pts_secs: 0.0,
                sample_rate: 48_000,
                channels: 1,
                samples: first,
            })
            .unwrap();
        for k in 0..20usize {
            let samples: Vec<f32> = (0..1_024)
                .map(|i| sine(0.25 + (k * 1_024 + i) as f64 / 44_100.0))
                .collect();
            inner
                .push(&AudioFrame {
                    pts_secs: 0.25 + (k * 1_024) as f64 / 44_100.0,
                    sample_rate: 44_100,
                    channels: 1,
                    samples,
                })
                .unwrap();
        }
        let queue: Vec<f32> = inner.queued_samples();
        // Every output sample sits on the ideal 48 kHz sine: no phase jump
        // at the switch or at any packet boundary.
        let worst = queue
            .iter()
            .enumerate()
            .map(|(n, s)| (s - sine(n as f64 / 48_000.0)).abs())
            .fold(0.0f32, f32::max);
        assert!(worst < 2e-3, "worst deviation {worst}");
        // And no step bigger than the sine's own slope.
        let slope = 0.5 * std::f64::consts::TAU * freq / 48_000.0;
        let max_step = queue
            .windows(2)
            .map(|w| (w[1] - w[0]).abs())
            .fold(0.0f32, f32::max);
        assert!(
            f64::from(max_step) < slope * 1.02,
            "step {max_step} vs {slope}"
        );
        let want = 12_000 + 20 * 1_024 * 48_000 / 44_100;
        assert!(want - queue.len() <= 32, "{} vs {want}", queue.len());
    }

    // -- pitch-preserving speed -----------------------------------------------

    #[test]
    fn render_time_stretches_at_speed_and_keeps_the_clock() {
        let clock = paused_clock();
        clock.set_paused(false);
        let inner = Inner::new(48_000, 48_000, 2, Arc::clone(&clock));
        let w = std::f64::consts::TAU * 440.0 / 48_000.0;
        let samples: Vec<f32> = (0..48_000 * 6)
            .flat_map(|i| {
                let s = (0.5 * (w * i as f64).sin()) as f32;
                [s, s]
            })
            .collect();
        inner
            .push(&AudioFrame {
                pts_secs: 0.0,
                sample_rate: 48_000,
                channels: 2,
                samples,
            })
            .unwrap();
        for speed in [1.5, 0.5, 2.0] {
            clock.set_speed(speed);
            let before = inner.buffered_secs();
            let mut heard = Vec::new();
            for _ in 0..50 {
                let mut out = vec![0.0f32; 960 * 2];
                inner.render(&mut out, 0.0);
                heard.extend(out);
            }
            // 1 s of device time used `speed` s of media. A speed change
            // lands after at most one stretch hop (15 ms) already produced
            // at the previous speed.
            let used = before - inner.buffered_secs();
            assert!((used - speed).abs() < 0.015 * 2.0, "{speed}x used {used}");
            // At the original pitch, without clicks.
            let body = &heard[2 * 4_800..];
            let hz = zero_cross_hz(body, 2, 0, 48_000.0);
            assert!((hz - 440.0).abs() < 440.0 * 0.02, "{speed}x: {hz} Hz");
            let jump = body
                .chunks_exact(2)
                .collect::<Vec<_>>()
                .windows(2)
                .map(|f| (f[1][0] - f[0][0]).abs())
                .fold(0.0f32, f32::max);
            assert!(jump < 0.045, "{speed}x: jump {jump}");
        }
        // Back to 1x: the stretcher drains seamlessly and bypasses.
        clock.set_speed(1.0);
        let mut out = vec![0.0f32; 960 * 2];
        let mut last = None;
        for _ in 0..5 {
            inner.render(&mut out, 0.0);
            for f in out.chunks_exact(2) {
                if let Some(prev) = last {
                    let d: f32 = f[0] - prev;
                    assert!(d.abs() < 0.045, "1x jump {d}");
                }
                last = Some(f[0]);
            }
        }
        assert!(!inner.lock_render().stretch.is_active());
        // The clock followed the media actually played.
        let audible = clock.current_time();
        let consumed = 6.0 - inner.buffered_secs();
        assert!(
            (audible - consumed).abs() < 0.03,
            "clock {audible} vs {consumed}"
        );
    }

    #[test]
    fn audio_output_config_defaults_to_stereo_on_the_default_device() {
        let c = AudioOutputConfig::default();
        assert!(!c.prefer_multichannel);
        // Default config: always the stereo downmix.
        for ch in [1, 2, 6, 8] {
            assert_eq!(wanted_output_channels(ch, &c), 2);
        }
        let multi = AudioOutputConfig {
            prefer_multichannel: true,
        };
        assert_eq!(wanted_output_channels(1, &multi), 2);
        assert_eq!(wanted_output_channels(2, &multi), 2);
        assert_eq!(wanted_output_channels(3, &multi), 6);
        assert_eq!(wanted_output_channels(6, &multi), 6);
        assert_eq!(wanted_output_channels(7, &multi), 8);
        assert_eq!(wanted_output_channels(8, &multi), 8);
    }

    #[cfg(not(any(target_os = "android", feature = "webos")))]
    fn range(ch: u16, fmt: cpal::SampleFormat) -> cpal::SupportedStreamConfigRange {
        cpal::SupportedStreamConfigRange::new(
            ch,
            8_000,
            192_000,
            cpal::SupportedBufferSize::Range { min: 64, max: 8192 },
            fmt,
        )
    }

    #[cfg(not(any(target_os = "android", feature = "webos")))]
    fn default_cfg(ch: u16) -> cpal::SupportedStreamConfig {
        cpal::SupportedStreamConfig::new(
            ch,
            48_000,
            cpal::SupportedBufferSize::Unknown,
            cpal::SampleFormat::I16,
        )
    }

    #[cfg(not(any(target_os = "android", feature = "webos")))]
    #[test]
    fn pick_config_prefers_multichannel_and_falls_back_to_stereo() {
        use cpal::SampleFormat::{F32, I16};
        let surround = [range(2, F32), range(6, F32), range(8, I16)];
        let pick = |ranges: &[cpal::SupportedStreamConfigRange], want| {
            pick_config(ranges, &default_cfg(2), 44_100, want).unwrap()
        };
        let c = pick(&surround, 6);
        // macOS keeps the device's own rate (48 kHz here).
        let rate = if cfg!(target_os = "macos") {
            48_000
        } else {
            44_100
        };
        assert_eq!(
            (c.channels(), c.sample_rate(), c.sample_format()),
            (6, rate, F32)
        );
        // 7.1 only in i16: taken in i16 rather than dropping to stereo.
        let c = pick(&surround, 8);
        assert_eq!((c.channels(), c.sample_format()), (8, I16));
        // Stereo wanted: stereo even on a surround device.
        assert_eq!(pick(&surround, 2).channels(), 2);
        // A stereo-only device: 5.1 / 7.1 requests fall back to stereo.
        let stereo = [range(2, F32)];
        assert_eq!(pick(&stereo, 6).channels(), 2);
        assert_eq!(pick(&stereo, 8).channels(), 2);
        // No stereo at all: the device's default count.
        let quad = [range(4, F32)];
        let c = pick_config(&quad, &default_cfg(4), 48_000, 6).unwrap();
        assert_eq!(c.channels(), 4);
        // Nothing usable: use the default config.
        assert!(pick_config(&[], &default_cfg(2), 48_000, 6).is_none());
    }

    #[cfg(not(any(target_os = "android", feature = "webos")))]
    #[test]
    fn reopen_keeps_the_rate_or_follows_a_device_at_another_one() {
        use cpal::SampleFormat::F32;
        let fixed = |ch: u16, rate: u32| {
            cpal::SupportedStreamConfigRange::new(
                ch,
                rate,
                rate,
                cpal::SupportedBufferSize::Unknown,
                F32,
            )
        };
        // The same device back: nothing changes.
        assert_eq!(
            reopen_rate(&[range(2, F32)], 2, 48_000, Some(44_100), false),
            Some(48_000)
        );
        // A 44.1 kHz-only Bluetooth headset is the default now: its rate,
        // where the old code refused the stream on every retry.
        assert_eq!(
            reopen_rate(&[fixed(2, 44_100)], 2, 48_000, Some(44_100), false),
            Some(44_100)
        );
        // No default config: the supported rate nearest the old one.
        let two = [fixed(2, 32_000), fixed(2, 96_000), fixed(2, 44_100)];
        assert_eq!(reopen_rate(&two, 2, 48_000, None, false), Some(44_100));
        // A default the device cannot play in this layout is skipped.
        assert_eq!(
            reopen_rate(&two, 2, 48_000, Some(22_050), false),
            Some(44_100)
        );
        // Per channel count: none of that count, no rate (`reopen_format`
        // then tries another count).
        assert_eq!(
            reopen_rate(&[fixed(6, 48_000)], 2, 48_000, Some(48_000), false),
            None
        );
        assert_eq!(reopen_rate(&[], 2, 48_000, Some(48_000), false), None);
        // A Mac's device keeps the rate it was set to, for every other app too.
        for (own, want) in [(Some(96_000), 96_000), (None, 48_000)] {
            let all = [range(2, F32)];
            assert_eq!(reopen_rate(&all, 2, 48_000, own, true), Some(want));
        }
    }

    #[cfg(not(any(target_os = "android", feature = "webos")))]
    #[test]
    fn reopen_follows_a_device_with_another_channel_count() {
        use cpal::SampleFormat::F32;
        // 5.1 HDMI was unplugged; the new default is a stereo-only device.
        // The old code demanded 6 ch and failed every retry into silence.
        let stereo = [range(2, F32)];
        assert_eq!(
            reopen_format(&stereo, 6, Some((2, 48_000)), 48_000),
            Some((2, 48_000))
        );
        // The device still has the queue's layout: kept. (A Mac's keeps its
        // rate too: other programs have set it.)
        let surround = [range(2, F32), range(6, F32)];
        let rate = if cfg!(target_os = "macos") {
            44_100
        } else {
            48_000
        };
        assert_eq!(
            reopen_format(&surround, 6, Some((2, 44_100)), 48_000),
            Some((6, rate))
        );
        // Neither the layout nor stereo: the device default, then the
        // nearest count it offers.
        let quad = [range(4, F32)];
        assert_eq!(
            reopen_format(&quad, 6, Some((4, 48_000)), 48_000),
            Some((4, 48_000))
        );
        assert_eq!(reopen_format(&quad, 6, None, 48_000), Some((4, 48_000)));
        assert_eq!(reopen_format(&[], 6, Some((2, 48_000)), 48_000), None);

        // The stream on that device: the 5.1 queue is remixed in the
        // callback, the clock and the queue are untouched.
        let clock = paused_clock();
        clock.set_paused(false);
        let inner = Inner::new(48_000, 48_000, 6, Arc::clone(&clock));
        let mut f = frame(0.0, 48_000, 6, 4_800, 0.0);
        f.samples.chunks_exact_mut(6).for_each(|s| {
            s[0] = 0.25; // front left
            s[5] = 0.5; // rear right
        });
        inner.push(&f).unwrap();
        let mut remix = OutputRemix::new(6, 2);
        assert!(remix.is_some() && OutputRemix::new(2, 2).is_none());
        let mut out = vec![9.0f32; 480 * 2];
        render_device(&inner, &mut remix, &mut out, 0.0);
        let want = Remixer::new(6, 2).process(&[0.25, 0.0, 0.0, 0.0, 0.0, 0.5]);
        for fr in out.chunks_exact(2).skip(2) {
            assert!(
                (fr[0] - want[0]).abs() < 1e-6 && (fr[1] - want[1]).abs() < 1e-6,
                "{fr:?}"
            );
        }
        assert!((inner.buffered_secs() - 0.09).abs() < 0.001);
        assert!((clock.audio_position() - 0.01).abs() < 0.001);
    }

    #[test]
    fn small_timestamp_drift_is_filled_or_trimmed_once_it_adds_up() {
        let inner = Inner::new(48_000, 48_000, 2, paused_clock());
        inner.push(&frame(1.0, 48_000, 2, 960, 0.1)).unwrap();
        // Each packet's timestamp runs 5 ms ahead of its samples: nothing
        // until the drift reaches 20 ms, then one fill brings it back.
        for k in 1..=4 {
            let pts = 1.0 + k as f64 * 0.025;
            inner.push(&frame(pts, 48_000, 2, 960, 0.1)).unwrap();
        }
        let c = inner.diag_counters();
        assert_eq!(c.gap_fills, 1, "{c:?}");
        assert_eq!(c.gap_fill_frames, 960, "{c:?}");
        // 5 x 20 ms of audio + 20 ms of fill: the tail is at the next pts.
        assert!(
            (inner.buffered_secs() - 0.12).abs() < 1e-6,
            "{}",
            inner.buffered_secs()
        );
        // A 40 ms packet overlapping by 30 ms: its first 30 ms are trimmed.
        inner.push(&frame(1.09, 48_000, 2, 1_920, 0.1)).unwrap();
        assert!(
            (inner.buffered_secs() - 0.13).abs() < 1e-6,
            "{}",
            inner.buffered_secs()
        );
        // A big jump back is a discontinuity: appended as before.
        inner.push(&frame(0.0, 48_000, 2, 960, 0.1)).unwrap();
        assert!(
            (inner.buffered_secs() - 0.15).abs() < 1e-6,
            "{}",
            inner.buffered_secs()
        );
    }

    #[test]
    fn a_clear_between_callbacks_starts_the_new_timeline_cleanly() {
        let clock = paused_clock();
        clock.set_paused(false);
        let inner = Inner::new(48_000, 48_000, 2, Arc::clone(&clock));
        inner.push(&frame(10.0, 48_000, 2, 9_600, 0.5)).unwrap();
        let mut out = vec![0.0f32; 480 * 2];
        inner.render(&mut out, 0.0);
        assert!((clock.audio_position() - 10.01).abs() < 0.001);
        // Seek: clear, then the new position's audio. The callback has not
        // run in between; buffered_secs already ignores the stale audio.
        inner.clear();
        assert_eq!(inner.buffered_secs(), 0.0);
        inner.push(&frame(42.0, 48_000, 2, 4_800, -0.25)).unwrap();
        assert!((inner.buffered_secs() - 0.1).abs() < 1e-9);
        inner.render(&mut out, 0.0);
        assert!(
            out.iter().skip(4).all(|s| (*s + 0.25).abs() < 1e-6),
            "only the new timeline's audio plays"
        );
        assert!(
            (clock.audio_position() - 42.01).abs() < 0.001,
            "{}",
            clock.audio_position()
        );
        assert!((inner.buffered_secs() - 0.09).abs() < 0.001);
        // Pushes far beyond the ring spill into the pending queue and
        // still play in order.
        inner.clear();
        let big = 48_000 * 2 * (RING_SECS + 2);
        let mut f = frame(0.0, 48_000, 2, big / 2, 0.0);
        for (i, s) in f.samples.iter_mut().enumerate() {
            *s = (i / 2) as f32 / big as f32;
        }
        inner.push(&f).unwrap();
        assert!((inner.buffered_secs() - (RING_SECS + 2) as f64).abs() < 1e-6);
        let mut last = -1.0f32;
        let mut out = vec![0.0f32; 4_800 * 2];
        for _ in 0..30 {
            inner.render(&mut out, 0.0);
            for fr in out.chunks_exact(2).skip(1) {
                assert!(fr[0] > last, "in order: {} after {last}", fr[0]);
                last = fr[0];
            }
        }
        assert!((inner.buffered_secs() - (RING_SECS + 2) as f64 + 3.0).abs() < 0.01);
    }

    #[test]
    fn a_new_device_rate_resamples_the_same_queue() {
        let clock = paused_clock();
        clock.set_paused(false);
        let inner = Inner::new(48_000, 48_000, 2, Arc::clone(&clock));
        inner.set_dsp(AudioDspSettings {
            night_mode: true,
            ..AudioDspSettings::default()
        });
        inner.push(&frame(0.0, 48_000, 2, 48_000, 0.25)).unwrap();
        let mut out = vec![0.0f32; 4_800 * 2];
        inner.render(&mut out, 0.0);
        assert!(
            (inner.buffered_secs() - 0.9).abs() < 0.001,
            "{}",
            inner.buffered_secs()
        );

        // The stream reopened on a 44.1 kHz device: 0.1 s of device time is
        // 4410 frames now and still eats 0.1 s of the (48 kHz) queue.
        inner.set_device_rate(44_100);
        assert_eq!(inner.device_rate(), 44_100);
        assert_eq!(inner.diag_counters().device_rate, 44_100);
        assert_eq!(inner.lock_render().night.sample_rate(), 44_100);
        assert!(
            inner.lock_render().needs_sync,
            "the clock re-anchors on the new device"
        );
        let mut out = vec![0.0f32; 4_410 * 2];
        inner.render(&mut out, 0.0);
        assert!(
            (inner.buffered_secs() - 0.8).abs() < 0.001,
            "{}",
            inner.buffered_secs()
        );
        assert!(!inner.lock_render().needs_sync);
        // The picture's clock follows the audible sample, not a stale rate.
        assert!(
            (clock.current_time() - 0.1).abs() < 0.01,
            "{}",
            clock.current_time()
        );
        // Unchanged rate: nothing is reset.
        inner.set_device_rate(44_100);
        assert!(!inner.lock_render().needs_sync);
    }

    /// A second of `frames` at `at`, each sample made of its place in time.
    fn wave(at: f64, secs: f64, ch: u16, f: impl Fn(f64) -> f32) -> AudioFrame {
        let frames = (secs * 48_000.0).round() as usize;
        AudioFrame {
            pts_secs: at,
            sample_rate: 48_000,
            channels: ch,
            samples: (0..frames)
                .flat_map(|i| vec![f(at + i as f64 / 48_000.0); usize::from(ch)])
                .collect(),
        }
    }

    fn running_clock() -> Arc<MasterClock> {
        let c = paused_clock();
        c.set_paused(false);
        c
    }

    /// Regression: 100% volume bent every sample above 0.9.
    #[test]
    fn untouched_sound_leaves_as_it_came() {
        let inner = Inner::new(48_000, 48_000, 2, running_clock());
        let loud = |t: f64| {
            if (t * 48_000.0).round() as usize % 7 == 0 {
                1.0
            } else {
                -0.95
            }
        };
        inner.push(&wave(0.0, 0.5, 2, loud)).unwrap();
        let mut out = vec![0.0f32; 4800 * 2];
        inner.render(&mut out, 0.0);
        assert_eq!(out, wave(0.0, 0.1, 2, loud).samples);
        inner.set_volume(0.5);
        inner.render(&mut out, 0.0);
        inner.render(&mut out, 0.0);
        assert!(out.iter().all(|&s| s == 0.5 || s == -0.475));
        // Beyond full scale there is a bend instead of a crack, and a downmix
        // or a volume above 100% gets it from the knee on.
        let inner = Inner::new(48_000, 48_000, 2, running_clock());
        inner.push(&wave(0.0, 0.5, 2, |_| 1.3)).unwrap();
        inner.render(&mut out, 0.0);
        assert!(out.iter().all(|&s| s > 0.99 && s < 1.0));
        let inner = Inner::new(48_000, 48_000, 2, running_clock());
        inner.push(&wave(0.0, 0.5, 6, |_| 0.95)).unwrap();
        inner.render(&mut out, 0.0);
        assert!(out.iter().all(|&s| s > 0.9 && s < 1.0));
    }

    /// Regression: the first 20 ms of a muted film were heard.
    #[test]
    fn the_first_block_is_at_its_volume_already() {
        let inner = Inner::new(48_000, 48_000, 2, running_clock());
        inner.set_muted(true);
        let mut out = vec![9.0f32; 960 * 2];
        // The device asks before there is anything.
        inner.render(&mut out, 0.0);
        inner.push(&wave(0.0, 1.0, 2, |_| 0.5)).unwrap();
        inner.render(&mut out, 0.0);
        assert!(out.iter().all(|&s| s == 0.0), "{:?}", &out[..4]);
        // From then on a change is ramped.
        inner.set_muted(false);
        inner.render(&mut out, 0.0);
        assert!(out[0] > 0.0 && out[0] < 0.01 && out[out.len() - 1] == 0.5);
    }

    /// Regression: what the device still holds was counted at the new speed.
    #[test]
    fn a_change_of_speed_does_not_make_the_clock_hop() {
        let clock = running_clock();
        let inner = Inner::new(48_000, 48_000, 2, Arc::clone(&clock));
        inner.push(&wave(0.0, 4.0, 2, |_| 0.1)).unwrap();
        let mut out = vec![0.0f32; 960 * 2];
        for _ in 0..40 {
            inner.render(&mut out, 0.2);
        }
        for speed in [2.0, 1.0, 0.5] {
            let before = clock.current_time();
            clock.set_speed(speed);
            inner.render(&mut out, 0.2);
            let after = clock.current_time();
            // (The blocks come faster than time goes: 20 ms each.)
            assert!(
                (after - before - 0.02).abs() < 0.03,
                "at {speed}: {before} to {after}"
            );
            for _ in 0..15 {
                inner.render(&mut out, 0.2);
            }
        }
    }

    /// Regression: each press on an effect was heard 1.5 s later.
    #[test]
    fn a_change_of_effects_is_heard_at_once() {
        let louder = |db: f32| AudioDspSettings {
            replay_gain_db: db,
            ..Default::default()
        };
        let clock = running_clock();
        let inner = Inner::new(48_000, 48_000, 2, Arc::clone(&clock));
        let tone = |t: f64| (0.05 * (std::f64::consts::TAU * 200.0 * t).sin()) as f32;
        for k in 0..60 {
            inner
                .push(&wave(f64::from(k) * 0.025, 0.025, 2, tone))
                .unwrap();
        }
        let mut out = vec![0.0f32; 480 * 2];
        let mut heard: Vec<f32> = Vec::new();
        let mut play = |blocks: usize, heard: &mut Vec<f32>| {
            for _ in 0..blocks {
                inner.render(&mut out, 0.0);
                heard.extend(out.chunks(2).map(|f| f[0]));
            }
        };
        play(20, &mut heard);
        let queued = inner.buffered_secs();
        inner.set_dsp(louder(6.0));
        assert!(inner.buffered_secs() <= queued + 0.13 && inner.buffered_secs() > queued - 0.2);
        // Again before the callback took the first change.
        inner.set_dsp(louder(12.0));
        play(1, &mut heard);
        inner.push(&wave(1.5, 0.025, 2, tone)).unwrap();
        play(60, &mut heard);
        let peak = |from: f64, to: f64| {
            let at = |t: f64| (t * 48_000.0) as usize;
            heard[at(from)..at(to)]
                .iter()
                .fold(0.0f32, |m, s| m.max(s.abs()))
        };
        assert!((peak(0.1, 0.3) - 0.05).abs() < 1e-3, "{}", peak(0.1, 0.3));
        let (at_once, then) = (peak(0.45, 0.5), peak(0.7, 0.8));
        assert!(at_once > 0.08, "a quarter of a second later: {at_once}");
        assert!((then - 0.05 * 3.98).abs() < 0.01, "{then}");
        // Nothing jumps: neither the sound nor its place.
        for (n, w) in heard.windows(2).enumerate() {
            let slope = 0.2 * std::f32::consts::TAU * 200.0 / 48_000.0;
            assert!((w[1] - w[0]).abs() < 1.5 * slope, "a step at {n}");
        }
        for (n, s) in heard.iter().enumerate().skip(48_000 * 7 / 10) {
            let want = tone(n as f64 / 48_000.0) * (then / 0.05);
            assert!((s - want).abs() < 2e-3, "{n}: {s} {want}");
        }
        assert!((inner.buffered_secs() - (1.525 - heard.len() as f64 / 48_000.0)).abs() < 1e-6);
    }

    #[test]
    fn effects_with_a_memory_go_on_across_the_splice() {
        // The equaliser rings; a mix made anew from the middle has to ring as
        // the one before it did.
        let eq = |gain: f32| AudioDspSettings {
            eq_gains_db: [gain, 0.0, -gain, 0.0, gain],
            ..Default::default()
        };
        let sound = |t: f64| {
            let w = std::f64::consts::TAU * t;
            (0.2 * (w * 90.0).sin() + 0.1 * (w * 1100.0).sin()) as f32
        };
        let play = |changed: bool| {
            let inner = Inner::new(48_000, 48_000, 2, running_clock());
            inner.set_dsp(eq(6.0));
            for k in 0..50 {
                inner
                    .push(&wave(f64::from(k) * 0.02, 0.02, 2, sound))
                    .unwrap();
            }
            let mut heard = Vec::new();
            let mut out = vec![0.0f32; 480 * 2];
            for i in 0..90 {
                if i == 30 && changed {
                    // The same again, mixed anew.
                    let mut ps = inner.lock_push();
                    let dsp = ps.dsp;
                    inner.mix_again(&mut ps, dsp);
                }
                inner.render(&mut out, 0.0);
                heard.extend_from_slice(&out);
            }
            heard
        };
        let (plain, anew) = (play(false), play(true));
        let off = plain.iter().zip(&anew).map(|(a, b)| (a - b).abs());
        let worst = off.fold(0.0f32, f32::max);
        assert!(worst < 1e-3, "{worst}");
    }

    /// Regression: the sound set later put the clock forward at every start.
    #[test]
    fn a_later_sound_begins_with_silence() {
        let begin = |from: f64| {
            let clock = running_clock();
            let inner = Inner::new(48_000, 48_000, 2, Arc::clone(&clock));
            // (A short one: what it takes to hand over counts below.)
            let sound = wave(from, 0.05, 2, |_| 0.5);
            inner.set_delay(0.3);
            let began = Instant::now();
            clock.set_time(from);
            inner.begin_at(from, from);
            inner.push(&sound).unwrap();
            let blocks: Vec<_> = (0..31)
                .map(|_| {
                    let mut out = vec![9.0f32; 480 * 2];
                    inner.render(&mut out, 0.0);
                    (out, clock.current_time())
                })
                .collect();
            // The clock runs on while the machine does something else, and
            // what is late by then is left out: such a run tells nothing.
            (began.elapsed() < std::time::Duration::from_millis(9)).then_some(blocks)
        };
        for from in [100.0, 0.0] {
            let blocks = (0..5000).find_map(|_| begin(from)).expect("a quiet moment");
            for (out, time) in &blocks[..29] {
                assert!(out.iter().all(|&s| s == 0.0));
                // (Blocks come at once here; the clock is told each time.)
                assert!(*time < from + 0.31);
            }
            assert!(blocks[30].0.iter().all(|&s| s == 0.5));
        }
    }

    /// Regression: the level read as empty while samples were on their way
    /// from the ring to the callback's queue.
    #[test]
    fn the_level_never_dips_while_samples_move() {
        let inner = Inner::new(48_000, 48_000, 2, running_clock());
        inner.push(&wave(0.0, 0.9, 2, |_| 0.1)).unwrap();
        let mut rs = inner.lock_render();
        inner.take_from_ring(&mut rs);
        // As if the callback were interrupted here.
        assert!(
            inner.buffered_secs() >= 0.9 - 1e-9,
            "{}",
            inner.buffered_secs()
        );
    }

    #[test]
    fn a_decoder_that_gave_up_is_asked_again() {
        let ac3 = track(AudioCodec::Ac3, 48_000, 6, vec![]);
        let good = include_bytes!("silence.ac3").to_vec();
        let mut dec = AudioDecoder::new(&ac3).unwrap();
        dec.panics = MAX_DECODER_PANICS;
        dec.gave_up = 10.0;
        assert!(dec.decode(&packet(10.5, good.clone())).unwrap().is_empty());
        // A jump, or a few seconds later.
        assert_eq!(dec.decode(&packet(13.5, good.clone())).unwrap().len(), 1);
        dec.panics = MAX_DECODER_PANICS;
        dec.reset();
        assert_eq!(dec.decode(&packet(10.5, good)).unwrap().len(), 1);
    }

    /// Regression: a damaged header asked for 34 GB.
    #[cfg(target_os = "linux")]
    #[test]
    fn an_absurd_rate_is_not_believed() {
        assert!(!STREAM_RATES.contains(&u32::MAX) && !STREAM_RATES.contains(&0));
        for rate in [8_000, 44_100, 48_000, 192_000, 384_000] {
            assert!(STREAM_RATES.contains(&rate));
        }
    }

    #[test]
    fn reopen_state_is_flag_gated_rate_limited_and_never_gives_up() {
        let r = ReopenState::default();
        assert!(!r.needs_reopen());
        assert!(!r.try_begin(10_000), "no error, no reopen");
        r.signal();
        assert!(r.needs_reopen());
        assert!(r.try_begin(10_000), "first attempt immediately");
        assert!(!r.try_begin(10_000), "one claim per slot");
        assert!(
            !r.try_begin(10_000 + REOPEN_INTERVAL_MS - 1),
            "rate limited"
        );
        assert!(r.try_begin(10_000 + REOPEN_INTERVAL_MS));
        r.begins();
        r.works();
        assert!(!r.needs_reopen() && r.attempts() == 0);
        assert!(!r.try_begin(20_000));
        // A device gone for an hour: quick attempts first, then a slow one
        // now and then, never none.
        r.signal();
        let (mut quick, mut slow) = (0, 0);
        for t in (30_000..30_000 + 3_600_000u64).step_by(REOPEN_INTERVAL_MS as usize) {
            if r.try_begin(t) {
                *if t < 90_000 { &mut quick } else { &mut slow } += 1;
            }
        }
        assert_eq!(quick, FAST_REOPEN_ATTEMPTS);
        assert!((700..=710).contains(&slow), "{slow}");
        assert!(r.needs_reopen());
        r.begins();
        r.works();
        r.signal();
        assert!(r.try_begin(4_000_000));
        // The new device goes before it is even started.
        r.begins();
        r.signal();
        r.works();
        assert!(r.needs_reopen(), "that is not wiped out");
        assert!(r.try_begin(4_000_000 + REOPEN_INTERVAL_MS));
    }

    #[test]
    fn push_after_a_stream_error_asks_the_owner_to_reopen() {
        let inner = Inner::new(48_000, 48_000, 2, paused_clock());
        let (tx, rx) = mpsc::channel();
        *inner.reopen_tx.lock().unwrap() = Some(tx);
        inner.push(&frame(0.0, 48_000, 2, 64, 0.1)).unwrap();
        assert!(rx.try_recv().is_err(), "no error, no request");
        inner.reopen.signal();
        inner
            .push(&frame(64.0 / 48_000.0, 48_000, 2, 64, 0.1))
            .unwrap();
        assert!(matches!(rx.try_recv(), Ok(CpalCmd::Reopen)));
        // Rate limited: the next push right away does not ask again.
        inner
            .push(&frame(128.0 / 48_000.0, 48_000, 2, 64, 0.1))
            .unwrap();
        assert!(rx.try_recv().is_err());
        // Without an owner thread the attempt is handed back.
        let lone = Inner::new(48_000, 48_000, 2, paused_clock());
        lone.reopen.signal();
        lone.push(&frame(0.0, 48_000, 2, 64, 0.1)).unwrap();
        assert_eq!(lone.reopen.attempts.load(Ordering::Acquire), 0);
    }

    fn ramp_frame(pts: f64, ch: u16, frames: usize) -> AudioFrame {
        let samples = (0..frames * usize::from(ch))
            .map(|i| ((i % usize::from(ch)) as f32 + 1.0) * 0.05)
            .collect();
        AudioFrame {
            pts_secs: pts,
            sample_rate: 48_000,
            channels: ch,
            samples,
        }
    }

    #[test]
    fn multichannel_output_keeps_channels_apart_through_dsp_and_render() {
        for (src_ch, dev_ch) in [(6u16, 6usize), (8, 8), (6, 8), (8, 6), (2, 6), (8, 2)] {
            let clock = paused_clock();
            clock.set_paused(false);
            let inner = Inner::new(48_000, 48_000, dev_ch, Arc::clone(&clock));
            inner.set_dsp(AudioDspSettings {
                dialogue_boost_db: 6.0,
                night_mode: true,
                spatial_audio: true,
                ..Default::default()
            });
            inner.set_volume(1.5);
            let mut pts = 0.0;
            for _ in 0..8 {
                inner.push(&ramp_frame(pts, src_ch, 1_024)).unwrap();
                pts += 1_024.0 / 48_000.0;
            }
            let mut out = vec![0.0f32; 512 * dev_ch];
            for speed in [1.0, 1.5, 0.75] {
                clock.set_speed(speed);
                inner.render(&mut out, 0.0);
                assert!(out.iter().all(|s| s.is_finite() && s.abs() <= 1.0));
            }
            // Every frame keeps the device layout, nothing shifted between
            // channels (each source channel carries a distinct constant).
            clock.set_speed(1.0);
            inner.render(&mut out, 0.0);
            let first = &out[..dev_ch];
            if dev_ch >= 6 && src_ch >= 6 {
                // Front left, right and centre are distinct and in order.
                assert!(
                    first[0] > 0.0 && first[0] < first[1] && first[1] < first[2],
                    "{src_ch}->{dev_ch}: {first:?}"
                );
            }
            if dev_ch > 2 && src_ch == 2 {
                assert!(first[2..].iter().all(|s| *s == 0.0), "{first:?}");
            }
        }
    }
}
