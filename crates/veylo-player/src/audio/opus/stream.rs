//! One elementary Opus stream (`OpusDecoder` of the reference): the SILK
//! and CELT layers glued per RFC 6716 section 4.5 - SILK-only, hybrid and
//! CELT-only frames, the redundant CELT frames of mode switches, the
//! cross-fades of switches without redundancy, and concealment of lost
//! frames - for 1 or 2 output channels at 48 kHz.

use super::celt::{CeltDecoder, OVERLAP};
use super::celt_tables::WINDOW120;
use super::packet::{self, Bandwidth, Mode};
use super::range::RangeDecoder;
use super::silk::{SilkBandwidth, SilkDecoder};

const F20: usize = 960;
const F10: usize = 480;
const F5: usize = 240;
const F2_5: usize = 120;
/// 120 ms, the longest packet.
pub(super) const MAX_PACKET_SAMPLES: usize = 5760;

/// A packet (or frame) the stream decoder rejected.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum StreamError {
    /// Malformed framing.
    InvalidPacket,
    /// A layer failed (corrupt frame, or a bad call).
    Internal,
}

pub(super) struct StreamDecoder {
    channels: usize,
    celt: CeltDecoder,
    silk: SilkDecoder,
    /// Configuration of the last valid packet.
    mode: Mode,
    bandwidth: Bandwidth,
    frame_size: usize,
    stream_channels: usize,
    /// Mode of the last decoded frame (`None` before the first).
    prev_mode: Option<Mode>,
    prev_redundancy: bool,
    range_final: u32,
    transition: Vec<f32>,
    redundant: Vec<f32>,
    silk_tmp: Vec<f32>,
}

impl std::fmt::Debug for StreamDecoder {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StreamDecoder")
            .field("channels", &self.channels)
            .field("mode", &self.mode)
            .field("prev_mode", &self.prev_mode)
            .finish()
    }
}

impl StreamDecoder {
    pub fn new(channels: usize) -> Self {
        let channels = channels.clamp(1, 2);
        Self {
            channels,
            celt: CeltDecoder::new(channels),
            silk: SilkDecoder::new(),
            mode: Mode::Celt,
            bandwidth: Bandwidth::Full,
            frame_size: F2_5,
            stream_channels: channels,
            prev_mode: None,
            prev_redundancy: false,
            range_final: 0,
            transition: vec![0.0; F5 * channels],
            redundant: vec![0.0; F5 * channels],
            silk_tmp: vec![0.0; F10 * channels],
        }
    }

    pub fn channels(&self) -> usize {
        self.channels
    }

    /// `OPUS_RESET_STATE`.
    pub fn reset(&mut self) {
        self.celt.reset();
        self.silk = SilkDecoder::new();
        self.mode = Mode::Celt;
        self.bandwidth = Bandwidth::Full;
        self.frame_size = F2_5;
        self.stream_channels = self.channels;
        self.prev_mode = None;
        self.prev_redundancy = false;
        self.range_final = 0;
    }

    /// `OPUS_GET_FINAL_RANGE` (the bitstream check value).
    #[cfg(test)]
    pub fn final_range(&self) -> u32 {
        self.range_final
    }

    /// Decode one packet into `pcm` (interleaved, room for
    /// [`MAX_PACKET_SAMPLES`] per channel). Returns the samples per channel
    /// and the bytes of `data` the packet used (all of it unless
    /// `self_delimited`).
    pub fn decode(
        &mut self,
        data: &[u8],
        self_delimited: bool,
        pcm: &mut [f32],
    ) -> Result<(usize, usize), StreamError> {
        let p = packet::parse(data, self_delimited).ok_or(StreamError::InvalidPacket)?;
        let frame_size = packet::toc_frame_size(p.toc);
        if p.samples() > MAX_PACKET_SAMPLES || pcm.len() < p.samples() * self.channels {
            return Err(StreamError::Internal);
        }
        // The state changes only for a valid packet.
        self.mode = packet::toc_mode(p.toc);
        self.bandwidth = packet::toc_bandwidth(p.toc);
        self.frame_size = frame_size;
        self.stream_channels = packet::toc_channels(p.toc);
        let mut offset = p.payload_offset;
        let mut done = 0;
        for &size in &p.sizes[..p.count] {
            let size = usize::from(size);
            let frame = &data[offset..offset + size];
            let n = self.decode_frame(Some(frame), &mut pcm[done * self.channels..], frame_size)?;
            offset += size;
            done += n;
        }
        Ok((done, p.packet_len))
    }

    /// Conceal `samples` lost samples per channel (a multiple of 2.5 ms).
    pub fn decode_lost(&mut self, pcm: &mut [f32], samples: usize) -> Result<usize, StreamError> {
        let samples = samples.min(pcm.len() / self.channels) / F2_5 * F2_5;
        let mut done = 0;
        while done < samples {
            let n = self.decode_frame(None, &mut pcm[done * self.channels..], samples - done)?;
            if n == 0 {
                break;
            }
            done += n;
        }
        Ok(done)
    }

    /// `opus_decode_frame`.
    fn decode_frame(
        &mut self,
        data: Option<&[u8]>,
        pcm: &mut [f32],
        frame_size: usize,
    ) -> Result<usize, StreamError> {
        let ch = self.channels;
        if frame_size < F2_5 {
            return Err(StreamError::Internal);
        }
        let mut frame_size = frame_size.min(MAX_PACKET_SAMPLES);
        // Payloads of 0 or 1 byte are concealed, at most a TOC frame's worth.
        let data = data.filter(|d| d.len() > 1);
        if data.is_none() {
            frame_size = frame_size.min(self.frame_size);
        }
        let (mut audiosize, mode, bandwidth) = match data {
            Some(_) => (self.frame_size, self.mode, Some(self.bandwidth)),
            None => {
                let mode = if self.prev_redundancy {
                    Some(Mode::Celt)
                } else {
                    self.prev_mode
                };
                let Some(mode) = mode else {
                    // Nothing decoded yet: silence.
                    let n = frame_size.min(pcm.len() / ch);
                    pcm[..n * ch].fill(0.0);
                    return Ok(n);
                };
                let mut audiosize = frame_size;
                if audiosize > F20 {
                    let mut done = 0;
                    while done < audiosize {
                        let n = self.decode_frame(
                            None,
                            &mut pcm[done * ch..],
                            (audiosize - done).min(F20),
                        )?;
                        if n == 0 {
                            break;
                        }
                        done += n;
                    }
                    return Ok(frame_size);
                } else if audiosize < F20 {
                    if audiosize > F10 {
                        audiosize = F10;
                    } else if mode != Mode::Silk && audiosize > F5 && audiosize < F10 {
                        audiosize = F5;
                    }
                }
                (audiosize, mode, None)
            }
        };
        if pcm.len() < audiosize * ch {
            return Err(StreamError::Internal);
        }
        let mut transition_buf = std::mem::take(&mut self.transition);
        let mut redundant_buf = std::mem::take(&mut self.redundant);
        let r = self.decode_frame_body(
            data,
            pcm,
            frame_size,
            &mut audiosize,
            mode,
            bandwidth,
            &mut transition_buf,
            &mut redundant_buf,
        );
        self.transition = transition_buf;
        self.redundant = redundant_buf;
        r.map(|()| audiosize)
    }

    #[allow(clippy::too_many_arguments, clippy::too_many_lines)]
    fn decode_frame_body(
        &mut self,
        data: Option<&[u8]>,
        pcm: &mut [f32],
        frame_size: usize,
        audiosize: &mut usize,
        mode: Mode,
        bandwidth: Option<Bandwidth>,
        transition_buf: &mut [f32],
        redundant_buf: &mut [f32],
    ) -> Result<(), StreamError> {
        let ch = self.channels;
        let celt_accum = mode != Mode::Celt;
        let mut transition = data.is_some()
            && self.prev_mode.is_some()
            && ((mode == Mode::Celt
                && self.prev_mode != Some(Mode::Celt)
                && !self.prev_redundancy)
                || (mode != Mode::Celt && self.prev_mode == Some(Mode::Celt)));
        if transition && mode == Mode::Celt {
            // The reference ignores the result of the transition PLC.
            let _ = self.decode_frame(None, transition_buf, F5.min(*audiosize));
        }
        if *audiosize > frame_size {
            return Err(StreamError::Internal);
        }
        let frame_size = *audiosize;
        let mut dec = data.map(RangeDecoder::new);
        let mut len = data.map_or(0, <[u8]>::len);

        // SILK layer.
        if mode != Mode::Celt {
            let too_small = frame_size < F10;
            if self.prev_mode == Some(Mode::Celt) {
                self.silk.reset();
            }
            let payload_ms = (frame_size / 48).max(10) as u32;
            let bw = match (mode, bandwidth) {
                (Mode::Silk, Some(Bandwidth::Narrow)) => SilkBandwidth::Narrow,
                (Mode::Silk, Some(Bandwidth::Medium)) => SilkBandwidth::Medium,
                _ => SilkBandwidth::Wide,
            };
            let mut tmp = std::mem::take(&mut self.silk_tmp);
            let out: &mut [f32] = if too_small {
                &mut tmp[..]
            } else {
                &mut pcm[..frame_size * ch]
            };
            let lost = dec.is_none();
            let r = self.silk.decode(
                dec.as_mut(),
                bw,
                payload_ms,
                self.stream_channels == 2,
                ch,
                out,
            );
            if r.is_err() {
                if lost {
                    out.fill(0.0);
                } else {
                    self.silk_tmp = tmp;
                    return Err(StreamError::Internal);
                }
            }
            if too_small {
                pcm[..frame_size * ch].copy_from_slice(&tmp[..frame_size * ch]);
            }
            self.silk_tmp = tmp;
        }

        // Redundant CELT frame of a mode switch.
        let mut redundancy = false;
        let mut celt_to_silk = false;
        let mut redundancy_bytes = 0usize;
        if let Some(dec) = dec.as_mut() {
            let hybrid = mode == Mode::Hybrid;
            if mode != Mode::Celt && dec.tell() + 17 + 20 * i32::from(hybrid) <= 8 * len as i32 {
                redundancy = if hybrid {
                    dec.decode_bit_logp(12)
                } else {
                    true
                };
                if redundancy {
                    celt_to_silk = dec.decode_bit_logp(1);
                    redundancy_bytes = if hybrid {
                        dec.decode_uint(256) as usize + 2
                    } else {
                        len.saturating_sub(((dec.tell() + 7) >> 3) as usize)
                    };
                    if redundancy_bytes > len
                        || ((len - redundancy_bytes) * 8) < dec.tell() as usize
                    {
                        len = 0;
                        redundancy_bytes = 0;
                        redundancy = false;
                    } else {
                        len -= redundancy_bytes;
                    }
                    dec.shrink_storage(redundancy_bytes as u32);
                }
            }
        }
        let start_band = if mode != Mode::Celt { 17 } else { 0 };
        if redundancy {
            transition = false;
        }
        if transition && mode != Mode::Celt {
            let _ = self.decode_frame(None, transition_buf, F5.min(*audiosize));
        }
        if let Some(bw) = bandwidth {
            self.celt.set_end_band(bw.celt_end_band());
        }
        self.celt.set_stream_channels(self.stream_channels);

        let redundant_data = match data {
            Some(d) if redundancy => &d[len..len + redundancy_bytes],
            _ => &[][..],
        };
        let mut redundant_rng = 0;
        if redundancy && celt_to_silk {
            self.celt.set_start_band(0);
            let _ = self
                .celt
                .decode(Some(redundant_data), None, redundant_buf, F5, false);
            redundant_rng = self.celt.final_range();
        }
        self.celt.set_start_band(start_band);

        let mut celt_result = Ok(0);
        if mode != Mode::Silk {
            let celt_frame_size = F20.min(frame_size);
            if Some(mode) != self.prev_mode && self.prev_mode.is_some() && !self.prev_redundancy {
                self.celt.reset();
            }
            let frame = data.map(|d| &d[..len]);
            celt_result = self
                .celt
                .decode(frame, dec.as_mut(), pcm, celt_frame_size, celt_accum);
            self.range_final = self.celt.final_range();
        } else {
            if !celt_accum {
                pcm[..frame_size * ch].fill(0.0);
            }
            // Hybrid -> SILK: let the CELT MDCT fade out on a silent frame.
            if self.prev_mode == Some(Mode::Hybrid)
                && !(redundancy && celt_to_silk && self.prev_redundancy)
            {
                self.celt.set_start_band(0);
                let _ = self
                    .celt
                    .decode(Some(&[0xFF, 0xFF]), None, pcm, F2_5, celt_accum);
            }
            self.range_final = dec.as_ref().map_or(0, RangeDecoder::rng);
        }

        // SILK -> CELT redundancy: fade into the redundant frame.
        if redundancy && !celt_to_silk {
            self.celt.reset();
            self.celt.set_start_band(0);
            let _ = self
                .celt
                .decode(Some(redundant_data), None, redundant_buf, F5, false);
            redundant_rng = self.celt.final_range();
            let at = ch * (frame_size - F2_5);
            fade_to(
                &mut pcm[at..at + ch * F2_5],
                &redundant_buf[ch * F2_5..ch * F5],
                ch,
            );
        }
        // CELT -> SILK redundancy (ignored if the previous frame had no CELT).
        if redundancy
            && celt_to_silk
            && (self.prev_mode != Some(Mode::Silk) || self.prev_redundancy)
        {
            pcm[..ch * F2_5].copy_from_slice(&redundant_buf[..ch * F2_5]);
            fade_from(
                &redundant_buf[ch * F2_5..ch * F5],
                &mut pcm[ch * F2_5..ch * F5],
                ch,
            );
        }
        if transition {
            if *audiosize >= F5 {
                pcm[..ch * F2_5].copy_from_slice(&transition_buf[..ch * F2_5]);
                fade_from(
                    &transition_buf[ch * F2_5..ch * F5],
                    &mut pcm[ch * F2_5..ch * F5],
                    ch,
                );
            } else {
                fade_from(&transition_buf[..ch * F2_5], &mut pcm[..ch * F2_5], ch);
            }
        }

        if len <= 1 {
            self.range_final = 0;
        } else {
            self.range_final ^= redundant_rng;
        }
        self.prev_mode = Some(mode);
        self.prev_redundancy = redundancy && !celt_to_silk;
        celt_result.map(|_| ()).map_err(|_| StreamError::Internal)
    }
}

/// `smooth_fade` with `out == in1`: cross-fade `out` into `in2` over
/// 2.5 ms (the squared CELT window).
#[allow(clippy::needless_range_loop)]
fn fade_to(out: &mut [f32], in2: &[f32], channels: usize) {
    for i in 0..F2_5 {
        let w = WINDOW120[i] * WINDOW120[i];
        for c in 0..channels {
            let k = i * channels + c;
            out[k] = w * in2[k] + (1.0 - w) * out[k];
        }
    }
}

/// `smooth_fade` with `out == in2`: cross-fade from `in1` into `out`.
#[allow(clippy::needless_range_loop)]
fn fade_from(in1: &[f32], out: &mut [f32], channels: usize) {
    for i in 0..F2_5 {
        let w = WINDOW120[i] * WINDOW120[i];
        for c in 0..channels {
            let k = i * channels + c;
            out[k] = w * out[k] + (1.0 - w) * in1[k];
        }
    }
}

const _: () = assert!(OVERLAP == F2_5);
