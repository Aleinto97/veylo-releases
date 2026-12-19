//! Pure-Rust Opus decoder (RFC 6716 with the RFC 8251 errata; Ogg/Matroska
//! mapping per RFC 7845). No system library: SILK (`silk.rs`), CELT
//! (`celt.rs`, `celt_bands.rs`, `mdct.rs`), the range decoder (`range.rs`),
//! packet framing (`packet.rs`) and the per-stream mode glue (`stream.rs`)
//! are all here. Opus always decodes at 48 kHz.
//!
//! The `OpusHead` (Ogg/Matroska `CodecPrivate`, MP4 `dOps` converted by the
//! demuxer) sets up one elementary decoder per stream. Channel mapping
//! family 0 is one mono or stereo stream; family 1 (Vorbis surround order,
//! 1..=8 channels) and any other family split each packet into
//! self-delimited streams (RFC 6716 appendix B). Family 1 output is put in
//! the SMPTE/WAVE order [`super::mix::Remixer`] expects (FL FR FC LFE BL BR
//! SL SR) by permuting the mapping table. Pre-skip is dropped at the stream
//! start, 80 ms of pre-roll after a seek, output timestamps are exact media
//! times, and the header's output gain is applied once,
//! to the final samples. A packet that fails to decode is concealed (the
//! decoders' loss concealment) for its duration, keeping the timeline.
//!
//! The SILK and CELT code follows the reference implementation (libopus),
//! from which it is derived; its licence:
//!
//! ```text
//! Copyright 2001-2023 Xiph.Org, Skype Limited, Octasic,
//!                     Jean-Marc Valin, Timothy B. Terriberry,
//!                     CSIRO, Gregory Maxwell, Mark Borgerding,
//!                     Erik de Castro Lopo, Mozilla, Amazon
//!
//! Redistribution and use in source and binary forms, with or without
//! modification, are permitted provided that the following conditions
//! are met:
//!
//! - Redistributions of source code must retain the above copyright
//! notice, this list of conditions and the following disclaimer.
//!
//! - Redistributions in binary form must reproduce the above copyright
//! notice, this list of conditions and the following disclaimer in the
//! documentation and/or other materials provided with the distribution.
//!
//! - Neither the name of Internet Society, IETF or IETF Trust, nor the
//! names of specific contributors, may be used to endorse or promote
//! products derived from this software without specific prior written
//! permission.
//!
//! THIS SOFTWARE IS PROVIDED BY THE COPYRIGHT HOLDERS AND CONTRIBUTORS
//! ``AS IS'' AND ANY EXPRESS OR IMPLIED WARRANTIES, INCLUDING, BUT NOT
//! LIMITED TO, THE IMPLIED WARRANTIES OF MERCHANTABILITY AND FITNESS FOR
//! A PARTICULAR PURPOSE ARE DISCLAIMED. IN NO EVENT SHALL THE COPYRIGHT OWNER
//! OR CONTRIBUTORS BE LIABLE FOR ANY DIRECT, INDIRECT, INCIDENTAL, SPECIAL,
//! EXEMPLARY, OR CONSEQUENTIAL DAMAGES (INCLUDING, BUT NOT LIMITED TO,
//! PROCUREMENT OF SUBSTITUTE GOODS OR SERVICES; LOSS OF USE, DATA, OR
//! PROFITS; OR BUSINESS INTERRUPTION) HOWEVER CAUSED AND ON ANY THEORY OF
//! LIABILITY, WHETHER IN CONTRACT, STRICT LIABILITY, OR TORT (INCLUDING
//! NEGLIGENCE OR OTHERWISE) ARISING IN ANY WAY OUT OF THE USE OF THIS
//! SOFTWARE, EVEN IF ADVISED OF THE POSSIBILITY OF SUCH DAMAGE.
//! ```

mod celt;
mod celt_bands;
mod celt_tables;
mod mdct;
#[cfg(test)]
mod oracle_tests;
mod packet;
pub(crate) mod range;
mod silk;
mod stream;

use crate::{AudioFrame, PlayerError, Result};
use stream::{StreamDecoder, MAX_PACKET_SAMPLES};

/// Opus decodes at this rate (every rate it supports divides it).
pub const OPUS_RATE: u32 = 48_000;

/// Always `true`: the decoder is built in. (Kept for callers that used to
/// probe for a system libopus.)
/// Samples decoded and discarded after a seek (80 ms, RFC 7845 4.6).
const SEEK_PREROLL_SAMPLES: usize = 3_840;
/// Packets at or before this timestamp after a reset are the stream start.
const START_EPSILON_SECS: f64 = 0.001;

pub fn available() -> bool {
    true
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

/// Where one output channel comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Source {
    Silence,
    /// Stream index and channel within that stream.
    Stream(usize, usize),
}

/// One Opus track: its elementary streams, the channel routing and the
/// pre-skip / gain bookkeeping.
pub struct OpusDecoder {
    head: OpusHead,
    streams: Vec<StreamDecoder>,
    /// Per output channel (WAVE order).
    routes: Vec<Source>,
    gain: f32,
    /// Samples (per channel) still to drop before output starts.
    skip: usize,
    /// A reset happened: the next packet decides what to drop (the
    /// pre-skip at the stream start, the seek pre-roll anywhere else).
    after_reset: bool,
    /// Duration of the last good packet (concealment length for a bad one).
    last_duration: usize,
    /// One stream's decoded samples (at most stereo).
    buf: Vec<f32>,
    pcm: Vec<f32>,
}

impl std::fmt::Debug for OpusDecoder {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OpusDecoder")
            .field("streams", &self.streams.len())
            .field("head", &self.head)
            .finish()
    }
}

impl OpusDecoder {
    /// Create a decoder from the track's `OpusHead` (`extra`); without one a
    /// plain mono (`channels == 1`) or stereo stream is assumed.
    pub fn new(extra: &[u8], channels: u16) -> Result<Self> {
        let head = if extra.is_empty() {
            OpusHead::simple(channels)
        } else {
            OpusHead::parse(extra)?
        };
        let mapping: Vec<u8> = match (head.mapping_family, vorbis_to_wave(head.mapping.len())) {
            (1, Some(order)) => order.iter().map(|&i| head.mapping[i]).collect(),
            _ => head.mapping.clone(),
        };
        let coupled = usize::from(head.coupled_count);
        let streams: Vec<StreamDecoder> = (0..usize::from(head.stream_count))
            .map(|s| StreamDecoder::new(if s < coupled { 2 } else { 1 }))
            .collect();
        let routes = mapping
            .iter()
            .map(|&m| {
                let m = usize::from(m);
                if m == 255 {
                    Source::Silence
                } else if m < 2 * coupled {
                    Source::Stream(m / 2, m % 2)
                } else {
                    Source::Stream(m - coupled, 0)
                }
            })
            .collect();
        let channels = usize::from(head.channels);
        Ok(Self {
            streams,
            routes,
            gain: head.gain(),
            skip: usize::from(head.pre_skip),
            after_reset: false,
            last_duration: 960,
            buf: vec![0.0; 2 * MAX_PACKET_SAMPLES],
            pcm: vec![0.0; channels * MAX_PACKET_SAMPLES],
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
    /// An undecodable packet is logged and concealed for its duration.
    pub fn decode(&mut self, data: &[u8], pts: f64) -> Result<Vec<AudioFrame>> {
        if data.is_empty() {
            return Ok(Vec::new());
        }
        if std::mem::take(&mut self.after_reset) {
            // RFC 7845 4.6: the pre-skip belongs to the stream start only;
            // after a seek the decoder needs ~80 ms to converge, which is
            // decoded and discarded (the timestamps stay exact either way).
            let pre_skip = usize::from(self.head.pre_skip);
            self.skip = if pts.is_finite() && pts > START_EPSILON_SECS {
                SEEK_PREROLL_SAMPLES.max(pre_skip)
            } else {
                pre_skip
            };
        }
        let frames = match self.decode_packet(data) {
            Some(n) => {
                self.last_duration = n;
                n
            }
            None => {
                let n = self.duration_of(data).unwrap_or(self.last_duration);
                log::warn!("audio: concealing undecodable Opus packet at {pts:.3}s");
                self.conceal(n)
            }
        };
        Ok(self.emit(frames, pts).into_iter().collect())
    }

    /// The duration a packet claims (its first stream's TOC).
    fn duration_of(&self, data: &[u8]) -> Option<usize> {
        let p = packet::parse(data, self.streams.len() > 1)?;
        Some(p.samples()).filter(|&n| n > 0 && n <= MAX_PACKET_SAMPLES)
    }

    /// `opus_multistream_decode_native`: decode every stream and route its
    /// channels into `pcm`. `None` for an invalid or undecodable packet.
    fn decode_packet(&mut self, data: &[u8]) -> Option<usize> {
        let nb = self.streams.len();
        if data.len() < 2 * nb - 1 {
            return None;
        }
        // Validate the framing first: every stream must be present and
        // equally long.
        let mut rest = data;
        let mut samples = None;
        for s in 0..nb {
            let p = packet::parse(rest, s + 1 != nb)?;
            if *samples.get_or_insert(p.samples()) != p.samples() {
                return None;
            }
            rest = &rest[p.packet_len..];
        }
        let mut rest = data;
        let mut frames = 0;
        for s in 0..nb {
            let (n, used) = self.streams[s]
                .decode(rest, s + 1 != nb, &mut self.buf)
                .ok()?;
            rest = &rest[used..];
            frames = n;
            self.route(s, n);
        }
        self.silence_unmapped(frames);
        Some(frames)
    }

    /// Conceal `frames` samples per channel on every stream.
    fn conceal(&mut self, frames: usize) -> usize {
        for s in 0..self.streams.len() {
            let n = self.streams[s]
                .decode_lost(&mut self.buf, frames)
                .unwrap_or(0);
            if n < frames {
                let ch = self.streams[s].channels();
                self.buf[n * ch..frames * ch].fill(0.0);
            }
            self.route(s, frames);
        }
        self.silence_unmapped(frames);
        frames
    }

    /// Copy stream `s` (in `buf`) to the output channels it feeds.
    fn route(&mut self, s: usize, frames: usize) {
        let out_ch = self.routes.len();
        let in_ch = self.streams[s].channels();
        for (c, &src) in self.routes.iter().enumerate() {
            if let Source::Stream(stream, k) = src {
                if stream == s {
                    for (o, i) in self.pcm[c..frames * out_ch]
                        .iter_mut()
                        .step_by(out_ch)
                        .zip(self.buf[k..frames * in_ch].iter().step_by(in_ch))
                    {
                        *o = *i;
                    }
                }
            }
        }
    }

    fn silence_unmapped(&mut self, frames: usize) {
        let out_ch = self.routes.len();
        for (c, &src) in self.routes.iter().enumerate() {
            if src == Source::Silence {
                for o in self.pcm[c..frames * out_ch].iter_mut().step_by(out_ch) {
                    *o = 0.0;
                }
            }
        }
    }

    /// Drop the pre-skip, apply the gain and wrap the samples.
    ///
    /// `pts` is the packet's container timestamp, which counts the
    /// pre-skip (Matroska's `CodecDelay`, Ogg's granule offset) as media
    /// time: the packet's first decoded sample plays at
    /// `pts - pre_skip / 48000`. The frame is stamped with the media time
    /// of its first kept sample, so timestamps are exact after the
    /// pre-skip, after a seek's pre-roll and in steady playback alike.
    fn emit(&mut self, frames: usize, pts: f64) -> Option<AudioFrame> {
        let frames = frames.min(MAX_PACKET_SAMPLES);
        let skip = self.skip.min(frames);
        self.skip -= skip;
        if skip == frames {
            return None;
        }
        let pts = pts + (skip as f64 - f64::from(self.head.pre_skip)) / f64::from(OPUS_RATE);
        let ch = usize::from(self.head.channels);
        let src = &self.pcm[skip * ch..frames * ch];
        // One pass: copy and apply the header gain together.
        let samples: Vec<f32> = if self.gain != 1.0 {
            let g = self.gain;
            src.iter().map(|&s| s * g).collect()
        } else {
            src.to_vec()
        };
        Some(AudioFrame {
            pts_secs: pts,
            sample_rate: OPUS_RATE,
            channels: u16::from(self.head.channels),
            samples,
        })
    }

    /// Drop decoder history (seek). The next packet's output is discarded
    /// for the pre-skip if it is the stream start, else for the 80 ms
    /// pre-roll the decoder needs to converge.
    pub fn reset(&mut self) {
        for s in &mut self.streams {
            s.reset();
        }
        self.skip = 0;
        self.after_reset = true;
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
    fn bad_header_is_unsupported_and_garbage_is_concealed() {
        assert!(available());
        assert!(matches!(
            OpusDecoder::new(b"NotOpus.....", 2),
            Err(PlayerError::UnsupportedCodec(_))
        ));
        let mut dec = OpusDecoder::new(&[], 1).unwrap();
        assert_eq!(dec.channels(), 1);
        // Garbage is concealed or skipped, never fatal; reset works.
        assert!(dec.decode(&[0xff; 3], 0.0).is_ok());
        assert!(dec.decode(&[], 0.0).unwrap().is_empty());
        dec.reset();
    }

    #[test]
    fn seek_pre_roll_and_exact_timestamps() {
        // 20 ms of CELT silence per packet (TOC config 31, mono, code 0;
        // an empty payload decodes as silence).
        let packet = [31u8 << 3, 0, 0];
        let head = |pre_skip: u16| {
            let mut h = b"OpusHead".to_vec();
            h.extend([1, 1]);
            h.extend(pre_skip.to_le_bytes());
            h.extend(48_000u32.to_le_bytes());
            h.extend([0, 0, 0]);
            h
        };
        let mut dec = OpusDecoder::new(&head(312), 1).unwrap();
        // Stream start: the pre-skip goes, and the first kept sample is
        // media time 0.
        let f = dec.decode(&packet, 0.0).unwrap();
        assert_eq!(f[0].samples.len(), 960 - 312);
        assert!(f[0].pts_secs.abs() < 1e-9, "{}", f[0].pts_secs);
        // Steady playback: a packet at 20 ms starts 6.5 ms earlier.
        let f = dec.decode(&packet, 0.02).unwrap();
        assert_eq!(f[0].samples.len(), 960);
        assert!((f[0].pts_secs - (0.02 - 312.0 / 48_000.0)).abs() < 1e-9);
        // A seek: 80 ms (four packets) decoded and dropped, then exact.
        dec.reset();
        for k in 0..4 {
            assert!(dec
                .decode(&packet, 10.0 + 0.02 * k as f64)
                .unwrap()
                .is_empty());
        }
        let f = dec.decode(&packet, 10.08).unwrap();
        assert_eq!(f[0].samples.len(), 960);
        assert!((f[0].pts_secs - (10.08 - 312.0 / 48_000.0)).abs() < 1e-9);
        // A seek back to the start: just the pre-skip, as at open.
        dec.reset();
        let f = dec.decode(&packet, 0.0).unwrap();
        assert_eq!(f[0].samples.len(), 960 - 312);
    }
}
