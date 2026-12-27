//! MPEG-2 Transport Stream demuxer (`.ts`, `.m2ts`, HLS segments).
//!
//! [`TsDemuxer`] reads 188-byte transport packets (or 192-byte BDAV/M2TS
//! packets with a 4-byte timecode prefix, or 204-byte ones with the parity of
//! a DVB capture) from any [`ReadSeek`] source: a file, an
//! [`crate::io::HttpRangeReader`], or an in-memory [`std::io::Cursor`]
//! holding one HLS segment.
//!
//! - Sync: leading garbage is skipped on open, lost sync is recovered by
//!   scanning for the next `0x47` that another one follows a packet later.
//! - Program tables: every program of the PAT is looked at; the first one
//!   whose PMT holds a playable video stream is used (else the first with
//!   playable audio, else the first program). Its PMT lists the
//!   elementary streams. Supported stream types: H.264 (`0x1B`), HEVC
//!   (`0x24`), AAC (`0x0F`, `0x11` in LATM), MPEG audio (`0x03`/`0x04`),
//!   AC-3 (`0x81`, or `0x06` + AC-3 descriptor), E-AC-3 (`0x87`, or `0x06` +
//!   E-AC-3 descriptor), DTS (`0x06` + DTS descriptor or DTS1/2/3
//!   registration) and, from Blu-rays (BDAV/M2TS packets, or a program
//!   registered `HDMV`), LPCM (`0x80`), DTS / DTS-HD (`0x82`, `0x85`,
//!   `0x86`), TrueHD (`0x83`), E-AC-3 (`0x84`) and PGS subtitles (`0x90`).
//!   Sound nobody here decodes (Opus, AC-4) is listed as what it is. The PID
//!   at the open is the track id.
//! - The tables are followed while reading: when the streams go on under
//!   other PIDs (another programme, two recordings put together), so do the
//!   tracks.
//! - Subtitle (PGS) packets are whole PES payloads (PGS segments) timed by
//!   the PES PTS; one subtitle track is active at a time.
//! - Video packets are whole PES payloads in Annex-B form (`extra_data` is
//!   empty, `nal_length_size` is 0); parameter sets travel in-band.
//! - AAC is split into raw access units (ADTS headers stripped, LATM
//!   unpacked) with an AudioSpecificConfig in `extra_data`; MPEG audio, AC-3
//!   and E-AC-3 are split into frames ([`sound`]).
//! - Timestamps go through a [`TsClock`], which unwraps the 33-bit 90 kHz
//!   counter and maps it onto a seconds timeline (by default the earliest
//!   timestamp of the probe is 0 s). HLS hands one clock from segment to
//!   segment so the timeline stays continuous.
//! - The program's PCR (from its `PCR_PID`) is watched while reading: a
//!   `discontinuity_indicator` or a large PCR jump starts a new time base,
//!   and the clock is re-anchored so timestamps carry on from where they
//!   were instead of leaping by hours. PES packets still on the old time
//!   base (finished after the jump) keep the old mapping.
//! - Seeks and the length go by the stream's own times. Where these leap
//!   ahead (a part was cut out) the film's time does too, and playback just
//!   goes on ([`Demuxer::holes`] says how much was left out); where they
//!   begin again (a second recording) the film's time goes on from there,
//!   and what lies behind that place is measured by it from then on.
//! - [`Demuxer::seek`] binary-searches the byte position by timestamp, then
//!   scans for the last keyframe at or before the target.

use std::collections::{HashMap, VecDeque};
use std::fs::File;
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom};
use std::path::Path;
use std::sync::Arc;

use self::sound::{Cutter, Format, Framing};
use super::{capped_len, shared, Access};
use crate::bitstream;
use crate::{
    AudioCodec, AudioTrackInfo, Demuxer, MediaInfo, Packet, PlayerError, ReadSeek, Result,
    SubtitleCodec, SubtitleTrackInfo, TrackKind, VideoCodec, VideoTrackInfo,
};

mod latm;
mod sound;

/// Size of one transport packet.
pub const TS_PACKET_SIZE: usize = 188;
/// How packets lie in a file: their size with what is around them, and what
/// of it comes in front. A Blu-ray puts 4 bytes of time there, a DVB capture
/// may keep 16 bytes of parity behind.
pub(super) const PACKET_LAYOUTS: [(usize, usize); 3] = [
    (TS_PACKET_SIZE, 0),
    (BLURAY_PACKET, 4),
    (TS_PACKET_SIZE + 16, 0),
];
const BLURAY_PACKET: usize = TS_PACKET_SIZE + 4;
const MAX_PACKET: usize = TS_PACKET_SIZE + 16;
/// First byte of every transport packet.
pub const TS_SYNC_BYTE: u8 = 0x47;
/// PTS/DTS/PCR base clock.
pub const TS_CLOCK_HZ: f64 = 90_000.0;

const TS_WRAP: i64 = 1 << 33;
const TS_MASK: u64 = (1 << 33) - 1;
const PAT_PID: u16 = 0x0000;
const READ_BUFFER: usize = 64 * 1024;
/// Bytes searched for the first sync byte.
const SYNC_SEARCH: usize = 64 * 1024;
/// Hard cap on bytes read while probing tables and streams.
const PROBE_LIMIT: u64 = 8 << 20;
/// Once the selected streams are known, other streams get this much more.
const PROBE_SOFT_LIMIT: u64 = 1 << 20;
/// Video timestamps collected to estimate the frame rate.
const FPS_SAMPLES: usize = 24;
/// Bytes read at the end of the source to find the last timestamp.
const TAIL_SCAN: u64 = 2 << 20;
/// The first, cheaper look at the end of the source for the duration; the
/// full [`TAIL_SCAN`] only if it shows fewer than [`TAIL_MIN_PES`] picture
/// starts (very high bitrates).
const TAIL_SCAN_FAST: u64 = 512 << 10;
/// Picture starts the fast tail scan needs to cover the reordering depth
/// (the latest presentation time is among the last few pictures).
const TAIL_MIN_PES: usize = 8;
/// The deepest reordering: earlier ones may be on another clock.
const TAIL_PES: usize = 16;
/// Largest accepted PES packet (guards against corrupt streams).
const MAX_PES_SIZE: usize = 32 << 20;
/// Bytes looked through at once for the next packet, once sync was lost.
const RESYNC_WINDOW: usize = 16 * 1024;
/// Binary search stops when the interval is this small.
const SEEK_WINDOW: u64 = 1 << 20;
/// Most bytes one seek reads while looking for a keyframe (a remote file
/// without keyframes, or with timestamps that never pass the target, would
/// otherwise be read whole).
const SEEK_SCAN_BUDGET: u64 = 32 << 20;
/// Bytes scanned for one timestamp during the binary search.
const SEEK_PROBE: u64 = 4 << 20;
/// Bytes kept per PES while looking for keyframe NAL units.
const KEY_SCAN_BYTES: usize = 512 * 1024;
/// A seek's keyframe scan first looks at this much of a picture: the first
/// picture slice (or recovery-point SEI) nearly always lies in it, and then
/// the rest of the picture is not copied at all.
const KEY_SCAN_QUICK: usize = 32 * 1024;
/// Most `(offset, time)` points a seek remembers for the next one.
const SEEK_POINTS_MAX: usize = 256;
/// Most interpolated probes of one seek before plain bisection takes over.
const SEEK_INTERPOLATIONS: u32 = 4;
/// Ranges up to this wide are bisected: plain halving already needs only
/// a few probes there, and interpolation just widens the scan that follows.
const SEEK_INTERPOLATE_MIN: u64 = 8 * SEEK_WINDOW;
/// Transport packets copied out of the read buffer in one go.
const BATCH_PACKETS: usize = 32;
/// PCR steps outside `-PCR_MAX_BACK..=PCR_MAX_FORWARD` (90 kHz ticks) are a
/// new time base even without a `discontinuity_indicator` (the PCR must be
/// sent at least every 100 ms).
const PCR_MAX_FORWARD: i64 = 5 * 90_000;
const PCR_MAX_BACK: i64 = 90_000;
/// With a `discontinuity_indicator`, steps beyond this (or backwards) are a
/// new time base.
const PCR_DISC_FORWARD: i64 = 90_000;
/// Timeline gap assumed across a re-anchor when the PCR spacing is unknown.
const PCR_DEFAULT_STEP: i64 = 3_600;
/// Largest PCR spacing carried across a re-anchor.
const PCR_MAX_STEP: i64 = 45_000;
/// PES packets of the time base before a re-anchor come for no longer than
/// this after it.
const PCR_OLD_FOR: i64 = 5 * 90_000;
/// Times that leap ahead by more than this are no cut: they began elsewhere.
const LONGEST_CUT: i64 = 3 * 3600 * 90_000;

fn err(msg: impl Into<String>) -> PlayerError {
    PlayerError::Demux(msg.into())
}

fn be16(b: &[u8], at: usize) -> u16 {
    u16::from_be_bytes([b[at], b[at + 1]])
}

// ---------------------------------------------------------------------------
// Clock
// ---------------------------------------------------------------------------

/// Maps 33-bit 90 kHz timestamps onto a seconds timeline.
///
/// Raw values are unwrapped against the last one seen (so a stream that
/// crosses the 2^33 wrap keeps counting up), then measured from `anchor`,
/// which sits at `anchor_secs`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TsClock {
    anchor: i64,
    anchor_secs: f64,
    last: i64,
}

impl TsClock {
    /// A clock placing raw timestamp `anchor_raw` at `anchor_secs`.
    pub fn new(anchor_raw: u64, anchor_secs: f64) -> Self {
        let anchor = (anchor_raw & TS_MASK) as i64;
        Self {
            anchor,
            anchor_secs,
            last: anchor,
        }
    }

    /// Unwraps `raw` to the 90 kHz value nearest the last one seen.
    pub fn unwrap(&mut self, raw: u64) -> i64 {
        let raw = (raw & TS_MASK) as i64;
        let epoch = self.last - self.last.rem_euclid(TS_WRAP);
        let mut v = epoch + raw;
        if v - self.last > TS_WRAP / 2 {
            v -= TS_WRAP;
        } else if self.last - v > TS_WRAP / 2 {
            v += TS_WRAP;
        }
        self.last = v;
        v
    }

    /// Seconds on the timeline for `raw` (updates the unwrap reference).
    pub fn secs(&mut self, raw: u64) -> f64 {
        let v = self.unwrap(raw);
        self.anchor_secs + (v - self.anchor) as f64 / TS_CLOCK_HZ
    }

    /// Like [`TsClock::secs`] without moving the unwrap reference.
    pub fn peek_secs(&self, raw: u64) -> f64 {
        let mut c = *self;
        c.secs(raw)
    }

    /// Moves the unwrap reference to timeline position `secs` (after a jump).
    pub fn expect_near(&mut self, secs: f64) {
        self.last = self
            .anchor
            .saturating_add(((secs - self.anchor_secs) * TS_CLOCK_HZ).round() as i64);
    }

    /// Timeline position of the anchor.
    pub fn anchor_secs(&self) -> f64 {
        self.anchor_secs
    }
}

/// Signed distance `a - b` of two raw timestamps, across the wrap.
fn wrap_delta(a: u64, b: u64) -> i64 {
    let d = ((a & TS_MASK) as i64 - (b & TS_MASK) as i64).rem_euclid(TS_WRAP);
    if d >= TS_WRAP / 2 {
        d - TS_WRAP
    } else {
        d
    }
}

// ---------------------------------------------------------------------------
// Packets, sections, PES headers
// ---------------------------------------------------------------------------

/// Finds the first packet: (byte offset, packet size, sync offset within the packet).
pub(crate) fn find_sync(head: &[u8]) -> Option<(u64, usize, usize)> {
    for (size, prefix) in PACKET_LAYOUTS {
        for off in 0..size {
            let at: Vec<usize> = (0..3)
                .map(|k| off + prefix + k * size)
                .take_while(|&i| i < head.len())
                .collect();
            if at.len() >= 2 && at.iter().all(|&i| head[i] == TS_SYNC_BYTE) {
                return Some((off as u64, size, prefix));
            }
        }
    }
    // A lone packet (tiny inputs).
    (head.len() >= TS_PACKET_SIZE && head[0] == TS_SYNC_BYTE).then_some((0, TS_PACKET_SIZE, 0))
}

/// The parts of a transport packet a demuxer needs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct TsPacket<'a> {
    pub pid: u16,
    /// payload_unit_start_indicator: a PES or section starts here.
    pub pusi: bool,
    pub payload: &'a [u8],
    /// Program clock reference base (33-bit, 90 kHz), when the adaptation
    /// field carries one. The 27 MHz extension is in `pcr_ext`.
    pub pcr: Option<u64>,
    /// The 9-bit PCR extension (0..300).
    pub pcr_ext: u16,
    /// Adaptation field `discontinuity_indicator`.
    pub discontinuity: bool,
    /// The continuity counter of the PID's packets.
    pub counter: u8,
}

/// Parses one 188-byte transport packet; `None` for corrupt packets.
pub(crate) fn parse_ts_packet(p: &[u8]) -> Option<TsPacket<'_>> {
    if p.len() < TS_PACKET_SIZE || p[0] != TS_SYNC_BYTE || p[1] & 0x80 != 0 {
        return None;
    }
    let pid = be16(p, 1) & 0x1FFF;
    let pusi = p[1] & 0x40 != 0;
    let scrambled = p[3] >> 6 != 0;
    let afc = (p[3] >> 4) & 0x03;
    let mut off = 4;
    let mut pcr = None;
    let mut pcr_ext = 0;
    let mut discontinuity = false;
    if afc & 0x02 != 0 {
        let af_len = usize::from(p[4]);
        off += 1 + af_len;
        if af_len >= 1 {
            let flags = p[5];
            discontinuity = flags & 0x80 != 0;
            if flags & 0x10 != 0 && af_len >= 7 {
                let b = &p[6..12];
                pcr = Some(
                    (u64::from(b[0]) << 25)
                        | (u64::from(b[1]) << 17)
                        | (u64::from(b[2]) << 9)
                        | (u64::from(b[3]) << 1)
                        | u64::from(b[4] >> 7),
                );
                pcr_ext = (u16::from(b[4] & 0x01) << 8) | u16::from(b[5]);
            }
        }
    }
    let payload = if afc & 0x01 != 0 && off < TS_PACKET_SIZE && !scrambled {
        &p[off..TS_PACKET_SIZE]
    } else {
        &[][..]
    };
    Some(TsPacket {
        pid,
        pusi,
        payload,
        pcr,
        pcr_ext,
        discontinuity,
        counter: p[3] & 0x0F,
    })
}

/// CRC-32/MPEG-2 (a whole section including its CRC sums to 0).
pub(crate) fn crc32_mpeg2(data: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for &b in data {
        crc ^= u32::from(b) << 24;
        for _ in 0..8 {
            crc = if crc & 0x8000_0000 != 0 {
                (crc << 1) ^ 0x04C1_1DB7
            } else {
                crc << 1
            };
        }
    }
    crc
}

/// Reassembles the PSI sections of a PID from transport packet payloads.
#[derive(Default)]
struct SectionBuf {
    /// The begun one (empty: none is).
    data: Vec<u8>,
}

impl SectionBuf {
    /// The sections that `payload` completes: one may end in the packet that
    /// the next begins in, and several fit into one packet.
    fn feed(&mut self, pusi: bool, payload: &[u8]) -> Vec<Vec<u8>> {
        let mut whole = Vec::new();
        if !pusi {
            if !self.data.is_empty() {
                self.data.extend_from_slice(payload);
                self.take_whole(&mut whole);
            }
            return whole;
        }
        let Some((&pointer, rest)) = payload.split_first() else {
            return whole;
        };
        let (end, begun) = rest.split_at(usize::from(pointer).min(rest.len()));
        if !self.data.is_empty() {
            self.data.extend_from_slice(end);
            self.take_whole(&mut whole);
        }
        self.data.clear();
        self.data.extend_from_slice(begun);
        self.take_whole(&mut whole);
        whole
    }

    fn take_whole(&mut self, whole: &mut Vec<Vec<u8>>) {
        while let [table, high, low, ..] = self.data[..] {
            if table == 0xFF {
                break; // only stuffing follows
            }
            let len = 3 + (usize::from(high & 0x0F) << 8 | usize::from(low));
            if self.data.len() < len {
                return;
            }
            let rest = self.data.split_off(len);
            whole.push(std::mem::replace(&mut self.data, rest));
        }
        if self.data.first() == Some(&0xFF) {
            self.data.clear();
        }
    }
}

/// Checks the long-form section header and CRC; returns the section body
/// range (after the 8-byte header, before the CRC). `None` for one that is
/// not in force yet, too.
fn section_body(section: &[u8], table_id: u8) -> Option<std::ops::Range<usize>> {
    if section.len() < 12 || section[0] != table_id || section[1] & 0x80 == 0 {
        return None;
    }
    if section[5] & 0x01 == 0 {
        return None;
    }
    if crc32_mpeg2(section) != 0 {
        return None;
    }
    Some(8..section.len() - 4)
}

/// `(program_number, pmt_pid)` pairs of a PAT section (network PID skipped).
pub(crate) fn parse_pat(section: &[u8]) -> Option<Vec<(u16, u16)>> {
    let body = section_body(section, 0x00)?;
    let mut out = Vec::new();
    let mut i = body.start;
    while i + 4 <= body.end {
        let program = be16(section, i);
        let pid = be16(section, i + 2) & 0x1FFF;
        if program != 0 {
            out.push((program, pid));
        }
        i += 4;
    }
    Some(out)
}

/// One elementary stream listed in a PMT.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PmtStream {
    pub stream_type: u8,
    pub pid: u16,
    /// ISO 639 language code from descriptor 0x0A (may be empty).
    pub lang: String,
    /// Whom its sound is for, where that is not everybody.
    pub made_for: Option<MadeFor>,
    /// Descriptor tags present in the ES info loop, and those of DVB's
    /// extension descriptors (0x7F).
    pub descriptor_tags: Vec<u8>,
    pub extensions: Vec<u8>,
    /// Format identifier of a registration descriptor (0x05).
    pub registration: Option<[u8; 4]>,
    /// Dolby Vision profile from a DOVI video stream descriptor (0xB0).
    pub dovi_profile: Option<u8>,
    /// Base-layer PID a Dolby Vision enhancement-layer stream depends on
    /// (the descriptor's `dependency_pid`, present when `bl_present` is 0).
    pub dovi_base_pid: Option<u16>,
}

/// Sound made for somebody.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum MadeFor {
    HearingImpaired,
    /// It tells what there is to see.
    VisuallyImpaired,
}

impl MadeFor {
    /// By the `audio_type` of the language descriptor.
    fn audio_type(code: u8) -> Option<Self> {
        match code {
            2 => Some(Self::HearingImpaired),
            3 => Some(Self::VisuallyImpaired),
            _ => None,
        }
    }

    /// By DVB's supplementary audio descriptor (its body, tag and all).
    fn supplementary(body: &[u8]) -> Option<Self> {
        match (body, body.get(1)? >> 2 & 0x1F) {
            ([0x06, ..], 1 | 3) => Some(Self::VisuallyImpaired),
            ([0x06, ..], 2) => Some(Self::HearingImpaired),
            _ => None,
        }
    }

    /// The name of its track (in words the app knows).
    fn title(self) -> &'static str {
        match self {
            Self::HearingImpaired => "Hearing impaired",
            Self::VisuallyImpaired => "Audio description",
        }
    }
}

/// DOVI video stream descriptor (tag 0xB0, Dolby's "Dolby Vision streams
/// within the MPEG-2 transport stream"): `dv_version_major`,
/// `dv_version_minor`, then the same profile / level / rpu / el / bl bits
/// as `dvcC`, and the base layer's PID when this stream carries only the
/// enhancement layer. Tag 0xB0 is user private, so it is believed only
/// with a 'DOVI' registration in the stream or program loop, or when its
/// version byte is a Dolby Vision one (1 or 2).
fn parse_dovi_descriptor(body: &[u8], registered: bool) -> Option<(u8, Option<u16>)> {
    let profile = super::dovi_profile(body)?;
    if !registered && !matches!(body[0], 1 | 2) {
        return None;
    }
    let bl_present = body.get(3).is_some_and(|b| b & 0x01 != 0);
    let base_pid = match body.get(4..6) {
        Some(p) if !bl_present => Some(u16::from_be_bytes([p[0], p[1]]) >> 3),
        _ => None,
    };
    Some((profile, base_pid))
}

/// A parsed PMT section.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PmtSection {
    pub program_number: u16,
    /// PID carrying the program's PCR (`None` for `0x1FFF`: no PCR).
    pub pcr_pid: Option<u16>,
    /// It is registered as that of a Blu-ray.
    pub hdmv: bool,
    pub streams: Vec<PmtStream>,
}

/// Elementary streams of a PMT section.
#[cfg(test)]
pub(crate) fn parse_pmt(section: &[u8]) -> Option<Vec<PmtStream>> {
    parse_pmt_section(section).map(|s| s.streams)
}

/// Program number, PCR PID and elementary streams of a PMT section.
pub(crate) fn parse_pmt_section(section: &[u8]) -> Option<PmtSection> {
    let body = section_body(section, 0x02)?;
    let program_number = be16(section, 3);
    let mut i = body.start;
    if i + 4 > body.end {
        return None;
    }
    let pcr_pid = Some(be16(section, i) & 0x1FFF).filter(|&p| p != 0x1FFF);
    let program_info_len = usize::from(be16(section, i + 2) & 0x0FFF);
    // A 'DOVI' registration in the program loop vouches for the 0xB0
    // descriptors of every stream.
    let registered_as = |name: &[u8]| {
        descriptors(section, i + 4, (i + 4 + program_info_len).min(body.end))
            .any(|(tag, b)| tag == 0x05 && b.starts_with(name))
    };
    let (program_dovi, hdmv) = (registered_as(b"DOVI"), registered_as(b"HDMV"));
    i += 4 + program_info_len;
    let mut out = Vec::new();
    while i + 5 <= body.end {
        let stream_type = section[i];
        let pid = be16(section, i + 1) & 0x1FFF;
        let es_info_len = usize::from(be16(section, i + 3) & 0x0FFF);
        let desc_end = (i + 5 + es_info_len).min(body.end);
        let mut s = PmtStream {
            stream_type,
            pid,
            lang: String::new(),
            made_for: None,
            descriptor_tags: Vec::new(),
            extensions: Vec::new(),
            registration: None,
            dovi_profile: None,
            dovi_base_pid: None,
        };
        let mut dovi = None;
        for (tag, body) in descriptors(section, i + 5, desc_end) {
            s.descriptor_tags.push(tag);
            match tag {
                0x0A if body.len() >= 3 => {
                    s.lang = String::from_utf8_lossy(&body[..3])
                        .trim_matches(char::from(0))
                        .trim()
                        .to_string();
                    let made_for = body.get(3).and_then(|t| MadeFor::audio_type(*t));
                    s.made_for = s.made_for.or(made_for);
                }
                0x7F => {
                    s.made_for = s.made_for.or(MadeFor::supplementary(body));
                    s.extensions.extend(body.first());
                }
                0x05 if body.len() >= 4 => {
                    s.registration = Some([body[0], body[1], body[2], body[3]]);
                }
                0xB0 => dovi = Some(body),
                _ => {}
            }
        }
        // The registration may follow the 0xB0 descriptor, so decide last.
        let registered = program_dovi || s.registration == Some(*b"DOVI");
        if let Some((profile, base)) = dovi.and_then(|b| parse_dovi_descriptor(b, registered)) {
            s.dovi_profile = Some(profile);
            s.dovi_base_pid = base;
        }
        out.push(s);
        i += 5 + es_info_len;
    }
    Some(PmtSection {
        program_number,
        pcr_pid,
        hdmv,
        streams: out,
    })
}

/// `(tag, body)` of each descriptor in `section[start..end]`.
fn descriptors(section: &[u8], start: usize, end: usize) -> impl Iterator<Item = (u8, &[u8])> {
    let mut d = start;
    std::iter::from_fn(move || {
        if d + 2 > end {
            return None;
        }
        let tag = section[d];
        let len = usize::from(section[d + 1]);
        let body = section.get(d + 2..(d + 2 + len).min(end))?;
        d += 2 + len;
        Some((tag, body))
    })
}

/// Dolby Vision profile of the video stream on `pid`: its own DOVI
/// descriptor, else that of a separate enhancement-layer stream (profile 7
/// dual-PID) that names it as the base layer. Only the base layer plays;
/// the profile still tells the decoders what the picture is.
fn dovi_profile_for(streams: &[PmtStream], pid: u16) -> Option<u8> {
    let own = streams.iter().find(|s| s.pid == pid)?.dovi_profile;
    own.or_else(|| {
        streams
            .iter()
            .find(|s| s.pid != pid && s.dovi_base_pid == Some(pid))
            .and_then(|s| s.dovi_profile)
    })
}

/// DTS-HD Master Audio on Blu-ray, ad markers in broadcasts.
const SCTE35_OR_DTS_HD: u8 = 0x86;

#[derive(Debug, Clone, PartialEq, Eq)]
enum EsKind {
    Video(VideoCodec),
    Audio(AudioCodec),
    Subtitle(SubtitleCodec),
}

/// `bluray`: 192-byte BDAV / M2TS packets, or a program registered `HDMV`,
/// where the stream types `0x80..=0x90` are those of a Blu-ray; plain
/// broadcast TS uses them for other things.
fn classify(s: &PmtStream, bluray: bool) -> Option<EsKind> {
    let reg = s.registration.as_ref().map(|r| &r[..]);
    let named = |codec: &str| EsKind::Audio(AudioCodec::Unknown(codec.into()));
    let dts = || named("dts");
    Some(match s.stream_type {
        0x1B => EsKind::Video(VideoCodec::H264),
        0x24 => EsKind::Video(VideoCodec::Hevc),
        0x02 => EsKind::Video(VideoCodec::Unknown("mpeg2".into())),
        0x10 => EsKind::Video(VideoCodec::Unknown("mpeg4".into())),
        0xEA => EsKind::Video(VideoCodec::Unknown("vc1".into())),
        0x06 if reg == Some(b"VC-1") => EsKind::Video(VideoCodec::Unknown("vc1".into())),
        // (In LATM where it is 0x11: see [`framing`].)
        0x0F | 0x11 => EsKind::Audio(AudioCodec::Aac),
        0x03 | 0x04 => EsKind::Audio(AudioCodec::Mp3),
        0x81 => EsKind::Audio(AudioCodec::Ac3),
        0x87 => EsKind::Audio(AudioCodec::Eac3),
        0x06 if s.descriptor_tags.contains(&0x7A) || reg == Some(b"EAC3") => {
            EsKind::Audio(AudioCodec::Eac3)
        }
        0x06 if s.descriptor_tags.contains(&0x6A) || reg == Some(b"AC-3") => {
            EsKind::Audio(AudioCodec::Ac3)
        }
        // DVB DTS descriptor, or a DTS1/DTS2/DTS3 registration.
        0x06 if s.descriptor_tags.contains(&0x7B)
            || matches!(reg, Some(b"DTS1" | b"DTS2" | b"DTS3")) =>
        {
            dts()
        }
        // Sound that is there and does not play here is told as such, so
        // that the film is not shown silent but taken from elsewhere.
        0x06 if reg == Some(b"Opus") => named("opus-ts"),
        0x06 if reg == Some(b"AC-4") || s.extensions.contains(&0x15) => named("ac4"),
        // HDMV: LPCM.
        0x80 if bluray => EsKind::Audio(AudioCodec::Pcm),
        // HDMV: DTS, DTS-HD High Resolution / Master Audio (core decoded).
        0x82 | 0x85 | 0x86 if bluray => dts(),
        // HDMV: Dolby TrueHD (with its interleaved AC-3 core, which is skipped).
        0x83 if bluray => named("truehd"),
        0x84 if bluray => EsKind::Audio(AudioCodec::Eac3),
        // HDMV: Presentation Graphics (Blu-ray PGS subtitles).
        0x90 if bluray => EsKind::Subtitle(SubtitleCodec::Pgs),
        _ => return None,
    })
}

/// How the sound `s` is of `codec` lies in its PES packets.
fn framing(s: &PmtStream, codec: &AudioCodec) -> Framing {
    match codec {
        AudioCodec::Aac if s.stream_type == 0x11 => Framing::Latm,
        AudioCodec::Aac => Framing::Adts,
        AudioCodec::Mp3 => Framing::MpegAudio,
        AudioCodec::Ac3 | AudioCodec::Eac3 => Framing::Dolby,
        AudioCodec::Pcm => Framing::Lpcm,
        _ => Framing::Whole,
    }
}

/// DTS, TrueHD or E-AC-3 under its Blu-ray stream type in a plain TS, as
/// ffmpeg and remuxers write it. Broadcasts use the same types for other data
/// (SCTE-27 subtitles, SCTE-35 ad markers), so the stream counts as sound
/// only once the probe has recognised a frame in it.
fn unproven_audio(s: &PmtStream, bluray: bool) -> Option<AudioCodec> {
    if bluray || s.registration == Some(*b"CUEI") {
        return None;
    }
    match s.stream_type {
        0x82 | 0x85 | SCTE35_OR_DTS_HD => Some(AudioCodec::Unknown("dts".into())),
        0x83 => Some(AudioCodec::Unknown("truehd".into())),
        0x84 => Some(AudioCodec::Eac3),
        _ => None,
    }
}

/// A video elementary stream [`classify`] cannot play: MPEG-1/2 video,
/// MPEG-4 Part 2, VC-1, AVS, JPEG 2000, VVC, AV1 and the like. A program
/// carrying one is still a video program: it must fail with
/// [`PlayerError::UnsupportedCodec`] (so the caller can fall back to
/// another player) rather than quietly play its audio alone.
fn unsupported_video(s: &PmtStream, bluray: bool) -> bool {
    if matches!(classify(s, bluray), Some(EsKind::Video(_))) {
        return false;
    }
    let reg = s.registration.as_ref().map(|r| &r[..]);
    match s.stream_type {
        // MPEG-1, MPEG-2, MPEG-4 Part 2, H.264 SVC/MVC sub-bitstreams,
        // JPEG 2000, HEVC temporal/layered sub-bitstreams, VVC, AVS
        // family, Dirac, VC-1.
        0x01
        | 0x02
        | 0x10
        | 0x1E
        | 0x1F
        | 0x20
        | 0x21
        | 0x25
        | 0x26
        | 0x28..=0x2B
        | 0x32..=0x35
        | 0x42
        | 0xD1
        | 0xD2
        | 0xD4
        | 0xEA => true,
        // Private data registered as video (AV1, VC-1, AVS).
        0x06 => matches!(reg, Some(b"AV01" | b"VC-1" | b"AVSV")),
        _ => false,
    }
}

/// Parsed PES packet header.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct PesHeader {
    pub stream_id: u8,
    /// PES_packet_length (0: unbounded, typical for video).
    pub packet_length: usize,
    pub pts: Option<u64>,
    pub dts: Option<u64>,
    /// Offset of the elementary stream data.
    pub payload_offset: usize,
}

/// Reads a 33-bit timestamp from its 5-byte PES encoding.
pub(crate) fn read_timestamp(b: &[u8]) -> u64 {
    (u64::from((b[0] >> 1) & 0x07) << 30)
        | (u64::from(b[1]) << 22)
        | (u64::from(b[2] >> 1) << 15)
        | (u64::from(b[3]) << 7)
        | u64::from(b[4] >> 1)
}

/// Parses a PES header at the start of `d`.
pub(crate) fn parse_pes_header(d: &[u8]) -> Option<PesHeader> {
    if d.len() < 6 || d[..3] != [0, 0, 1] {
        return None;
    }
    let stream_id = d[3];
    let packet_length = usize::from(be16(d, 4));
    // Streams without the optional PES header.
    if matches!(
        stream_id,
        0xBC | 0xBE | 0xBF | 0xF0 | 0xF1 | 0xF2 | 0xF8 | 0xFF
    ) {
        return Some(PesHeader {
            stream_id,
            packet_length,
            pts: None,
            dts: None,
            payload_offset: 6,
        });
    }
    if d.len() < 9 || d[6] & 0xC0 != 0x80 {
        return None;
    }
    let flags = d[7] >> 6;
    let header_len = usize::from(d[8]);
    let payload_offset = 9 + header_len;
    if d.len() < payload_offset {
        return None;
    }
    let pts = (flags & 0x02 != 0 && header_len >= 5).then(|| read_timestamp(&d[9..14]));
    let dts = (flags == 0x03 && header_len >= 10).then(|| read_timestamp(&d[14..19]));
    Some(PesHeader {
        stream_id,
        packet_length,
        pts,
        dts,
        payload_offset,
    })
}

// ---------------------------------------------------------------------------
// Elementary stream helpers
// ---------------------------------------------------------------------------

/// Header of one audio frame found in an elementary stream.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AudioFrameHeader {
    /// AAC audio object type (ADTS profile + 1); 0 for other codecs.
    pub object_type: u8,
    pub sample_rate: u32,
    pub channels: u16,
    /// Bytes to strip before the codec payload (ADTS header; 0 for MPEG audio).
    pub header_len: usize,
    /// Whole frame size including the header.
    pub frame_len: usize,
    /// PCM samples per channel in the frame.
    pub samples: u32,
}

const AAC_RATES: [u32; 13] = [
    96000, 88200, 64000, 48000, 44100, 32000, 24000, 22050, 16000, 12000, 11025, 8000, 7350,
];

/// Parses an ADTS header (AAC in MPEG-TS).
pub fn parse_adts_header(b: &[u8]) -> Option<AudioFrameHeader> {
    if b.len() < 7 || b[0] != 0xFF || b[1] & 0xF6 != 0xF0 {
        return None;
    }
    let protection_absent = b[1] & 0x01 != 0;
    let object_type = ((b[2] >> 6) & 0x03) + 1;
    let sample_rate = *AAC_RATES.get(usize::from((b[2] >> 2) & 0x0F))?;
    let channels = (u16::from(b[2] & 0x01) << 2) | u16::from(b[3] >> 6);
    let frame_len =
        (usize::from(b[3] & 0x03) << 11) | (usize::from(b[4]) << 3) | usize::from(b[5] >> 5);
    let blocks = u32::from(b[6] & 0x03) + 1;
    let header_len = if protection_absent { 7 } else { 9 };
    if frame_len <= header_len {
        return None;
    }
    Some(AudioFrameHeader {
        object_type,
        sample_rate,
        channels,
        header_len,
        frame_len,
        samples: 1024 * blocks,
    })
}

/// Parses an MPEG-1/2/2.5 audio (Layer I/II/III) frame header.
pub(crate) fn parse_mpeg_audio_header(b: &[u8]) -> Option<AudioFrameHeader> {
    const BITRATES: [[u16; 15]; 5] = [
        // V1 L1, V1 L2, V1 L3, V2 L1, V2 L2/L3 (kbit/s)
        [
            0, 32, 64, 96, 128, 160, 192, 224, 256, 288, 320, 352, 384, 416, 448,
        ],
        [
            0, 32, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320, 384,
        ],
        [
            0, 32, 40, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320,
        ],
        [
            0, 32, 48, 56, 64, 80, 96, 112, 128, 144, 160, 176, 192, 224, 256,
        ],
        [0, 8, 16, 24, 32, 40, 48, 56, 64, 80, 96, 112, 128, 144, 160],
    ];
    if b.len() < 4 || b[0] != 0xFF || b[1] & 0xE0 != 0xE0 {
        return None;
    }
    let version = (b[1] >> 3) & 0x03; // 0: 2.5, 2: 2, 3: 1
    let layer = (b[1] >> 1) & 0x03; // 1: III, 2: II, 3: I
    if version == 1 || layer == 0 {
        return None;
    }
    let bitrate_index = usize::from(b[2] >> 4);
    let rate_index = usize::from((b[2] >> 2) & 0x03);
    if bitrate_index == 0 || bitrate_index == 15 || rate_index == 3 {
        return None;
    }
    let v1 = version == 3;
    let table = match (v1, layer) {
        (true, 3) => 0,
        (true, 2) => 1,
        (true, _) => 2,
        (false, 3) => 3,
        (false, _) => 4,
    };
    let bitrate = u32::from(BITRATES[table][bitrate_index]) * 1000;
    let base = [44100u32, 48000, 32000][rate_index];
    let sample_rate = match version {
        3 => base,
        2 => base / 2,
        _ => base / 4,
    };
    let padding = u32::from((b[2] >> 1) & 0x01);
    let (frame_len, samples) = match layer {
        3 => ((12 * bitrate / sample_rate + padding) * 4, 384),
        2 => (144 * bitrate / sample_rate + padding, 1152),
        _ if v1 => (144 * bitrate / sample_rate + padding, 1152),
        _ => (72 * bitrate / sample_rate + padding, 576),
    };
    let channels = if b[3] >> 6 == 3 { 1 } else { 2 };
    (frame_len >= 4).then_some(AudioFrameHeader {
        object_type: 0,
        sample_rate,
        channels,
        header_len: 0,
        frame_len: frame_len as usize,
        samples,
    })
}

/// The header of an AC-3 or E-AC-3 (`true`) frame. One without samples goes
/// with the frame before it: more channels of the same sound.
pub(crate) fn parse_ac3_header(b: &[u8]) -> Option<(bool, AudioFrameHeader)> {
    let h = crate::audio::ac3::frame_info(b)?;
    let header = AudioFrameHeader {
        object_type: 0,
        sample_rate: h.sample_rate,
        channels: h.channels,
        header_len: 0,
        frame_len: h.size,
        samples: h.samples,
    };
    Some((h.eac3, header))
}

fn nal_type(codec: &VideoCodec, nal: &[u8]) -> u8 {
    match codec {
        VideoCodec::Hevc => (nal[0] >> 1) & 0x3F,
        _ => nal[0] & 0x1F,
    }
}

/// Index just past the next `00 00 01` start code at or after `from`.
fn next_start_code(data: &[u8], mut from: usize) -> Option<usize> {
    while from + 3 <= data.len() {
        if data[from + 2] > 1 {
            // No start code can begin at the next two bytes either.
            from += 3;
        } else if data[from] == 0 && data[from + 1] == 0 && data[from + 2] == 1 {
            return Some(from + 3);
        } else {
            from += 1;
        }
    }
    None
}

/// Whether an Annex-B access unit starts a decodable picture: an H.264
/// IDR (or a recovery-point SEI), or an HEVC IRAP picture (BLA/IDR/CRA).
///
/// The answer is known at the access unit's first picture slice (all slices
/// of a picture are alike, and its SEI comes first), so the rest of the
/// frame, megabytes of a 4K one, is never scanned.
pub(crate) fn is_keyframe(codec: &VideoCodec, data: &[u8]) -> bool {
    keyframe_verdict(codec, data, true).unwrap_or(false)
}

/// [`is_keyframe`] on a prefix: `Some(verdict)` once a NAL unit decides it,
/// `None` when `data` ends first. With `complete == false`, `data` is the
/// start of a longer access unit, so a last NAL unit that may be cut short
/// (an SEI whose payload type is not yet readable) leaves it undecided.
pub(crate) fn keyframe_verdict(codec: &VideoCodec, data: &[u8], complete: bool) -> Option<bool> {
    let mut at = next_start_code(data, 0);
    while let Some(start) = at {
        let following = next_start_code(data, start);
        let mut end = following.map_or(data.len(), |n| n - 3);
        while end > start && data[end - 1] == 0 {
            end -= 1;
        }
        if end > start {
            let nal = &data[start..end];
            let t = nal_type(codec, nal);
            match codec {
                // VCL NAL units are types 0..=31: the first one decides.
                VideoCodec::Hevc if t < 32 => return Some((16..=21).contains(&t)),
                VideoCodec::Hevc => {}
                VideoCodec::Unknown(id) if id == "mpeg2" => {
                    if nal[0] == 0xB3 {
                        return Some(true);
                    }
                    if nal[0] == 0x00 && nal.len() >= 3 {
                        return Some(((nal[2] >> 3) & 0x07) == 1);
                    }
                }
                // MPEG-4: the picture's first two bits are 0 for a key one.
                VideoCodec::Unknown(id) if id == "mpeg4" => {
                    if nal[0] == 0xB6 && nal.len() >= 2 {
                        return Some(nal[1] >> 6 == 0);
                    }
                }
                // VC-1: a sequence header or an entry point before a picture.
                VideoCodec::Unknown(id) if id == "vc1" => match nal[0] {
                    0x0E | 0x0F => return Some(true),
                    0x0D => return Some(false),
                    _ => {}
                },
                VideoCodec::Unknown(_) => return Some(false),
                _ if t == 5 => return Some(true),
                _ if t == 6 && following.is_none() && !complete => return None,
                _ if t == 6 && sei_has_recovery_point(&nal[1..]) => return Some(true),
                // A non-IDR slice (or slice data partition).
                _ if (1..=4).contains(&t) => return Some(false),
                _ => {}
            }
        }
        at = following;
    }
    complete.then_some(false)
}

/// Whether an H.264 SEI NAL unit (after its header byte) holds a recovery
/// point message (payload type 6). Encoders may put it behind others, such
/// as the buffering period, in one NAL unit.
fn sei_has_recovery_point(ebsp: &[u8]) -> bool {
    bitstream::h264::recovery_frame_cnt(ebsp).is_some()
}

/// The size of a picture, and the shape of its pixels.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Shape {
    pub size: (u32, u32),
    pub sar: (u32, u32),
    /// Its colours, where they are stated.
    pub color: bitstream::ColorSignal,
}

impl Default for Shape {
    /// Nothing known: square pixels.
    fn default() -> Self {
        Self {
            size: (0, 0),
            sar: (1, 1),
            color: bitstream::ColorSignal::default(),
        }
    }
}

impl Shape {
    /// By an H.264 or HEVC parameter set (a NAL unit).
    pub(crate) fn of_sps(codec: &VideoCodec, nal: &[u8]) -> Option<Self> {
        let (size, color) = match codec {
            VideoCodec::H264 if !nal.is_empty() && nal_type(codec, nal) == 7 => {
                let sps = bitstream::rbsp_from_ebsp(&nal[1..]);
                let sps = bitstream::h264::Sps::parse(&sps).ok()?;
                (
                    (sps.cropped_width(), sps.cropped_height()),
                    sps.color_signal(),
                )
            }
            VideoCodec::Hevc if nal.len() > 2 && nal_type(codec, nal) == 33 => {
                let sps = bitstream::rbsp_from_ebsp(&nal[2..]);
                let sps = bitstream::hevc::Sps::parse(&sps).ok()?;
                (
                    (sps.cropped_width(), sps.cropped_height()),
                    sps.color_signal(),
                )
            }
            _ => return None,
        };
        Some(Self {
            size,
            sar: color.sar.unwrap_or((1, 1)),
            color,
        })
    }

    /// By the configuration record of a track.
    pub(crate) fn of_record(codec: &VideoCodec, record: &[u8]) -> Option<Self> {
        let units = bitstream::units::TrackUnits::parse(codec, record).ok()?;
        units.nals.iter().find_map(|nal| Self::of_sps(codec, nal))
    }

    /// By an MPEG-2 sequence header, which gives the shape of the picture.
    fn of_mpeg2(header: &[u8]) -> Option<Self> {
        if header.len() < 4 || header[0] != 0xB3 {
            return None;
        }
        let size = (
            u32::from(be16(header, 1) >> 4),
            u32::from(be16(header, 2) & 0x0FFF),
        );
        let picture = match header.get(4).map_or(0, |b| b >> 4) {
            2 => (4, 3),
            3 => (16, 9),
            4 => (221, 100),
            _ => size,
        };
        let sar = (picture.0 * size.1, picture.1 * size.0);
        let common = |mut a: u32, mut b: u32| {
            while b > 0 {
                (a, b) = (b, a % b);
            }
            a.max(1)
        };
        let by = common(sar.0, sar.1);
        (size.0 > 0 && size.1 > 0).then_some(Self {
            size,
            sar: (sar.0 / by, sar.1 / by),
            color: bitstream::ColorSignal::default(),
        })
    }
}

/// The shape of the picture by the first SPS of an Annex-B access unit, or by
/// its MPEG-2 sequence header.
pub(crate) fn video_shape(codec: &VideoCodec, data: &[u8]) -> Option<Shape> {
    let mut nals = bitstream::split_annexb_nals(data).into_iter();
    nals.find_map(|nal| match codec {
        VideoCodec::Unknown(id) if id == "mpeg2" => Shape::of_mpeg2(nal),
        _ => Shape::of_sps(codec, nal),
    })
}

/// Whether [`video_shape`] can find the size in `codec`'s stream (else
/// the probe must not wait for it).
fn states_dimensions(codec: &VideoCodec) -> bool {
    match codec {
        VideoCodec::H264 | VideoCodec::Hevc => true,
        VideoCodec::Unknown(id) => id == "mpeg2",
        _ => false,
    }
}

// ---------------------------------------------------------------------------
// Byte source
// ---------------------------------------------------------------------------

/// Reads whole transport packets, recovering from lost sync.
struct PacketReader {
    r: BufReader<Box<dyn ReadSeek>>,
    /// Offset of the next read.
    pos: u64,
    len: u64,
    /// See [`PACKET_LAYOUTS`].
    size: usize,
    prefix: usize,
}

impl PacketReader {
    fn seek(&mut self, pos: u64) -> Result<()> {
        self.r.seek(SeekFrom::Start(pos))?;
        self.pos = pos;
        Ok(())
    }

    /// Fills `buf` as far as there is data: how much of it.
    fn read_up_to(&mut self, buf: &mut [u8]) -> Result<usize> {
        let mut n = 0;
        while n < buf.len() {
            match self.r.read(&mut buf[n..]) {
                Ok(0) => break,
                Ok(k) => n += k,
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                Err(e) => return Err(e.into()),
            }
        }
        Ok(n)
    }

    /// Reads the next packet into `buf[..size]`, returning its offset.
    fn next(&mut self, buf: &mut [u8; MAX_PACKET]) -> Result<Option<u64>> {
        loop {
            let start = self.pos;
            let n = self.read_up_to(&mut buf[..self.size])?;
            // (The last packet may come without what is behind it.)
            if n < self.prefix + TS_PACKET_SIZE {
                return Ok(None);
            }
            self.pos += self.size as u64;
            if buf[self.prefix] == TS_SYNC_BYTE {
                return Ok(Some(start));
            }
            if !self.resync(start + 1)? {
                return Ok(None);
            }
        }
    }

    /// Goes to the next packet from `from` on, where there was none: a sync
    /// byte with another one a packet later, or the last of the data. In the
    /// bytes between two packets there is one by chance quite often.
    /// `false`: there is none left.
    fn resync(&mut self, mut from: u64) -> Result<bool> {
        let mut window = vec![0u8; RESYNC_WINDOW + self.prefix + self.size];
        loop {
            self.seek(from)?;
            let n = self.read_up_to(&mut window)?;
            let sync = |at: usize| window[..n].get(at).map(|b| *b == TS_SYNC_BYTE);
            let packet = |&at: &usize| {
                let whole = at + TS_PACKET_SIZE <= n;
                sync(at) == Some(true) && whole && sync(at + self.size) != Some(false)
            };
            let found = (self.prefix..self.prefix + RESYNC_WINDOW).find(packet);
            if let Some(at) = found {
                self.seek(from + (at - self.prefix) as u64)?;
                return Ok(true);
            }
            if n < window.len() {
                return Ok(false);
            }
            from += RESYNC_WINDOW as u64;
        }
    }

    fn packet<'a>(&self, buf: &'a [u8; MAX_PACKET]) -> &'a [u8] {
        &buf[self.prefix..self.prefix + TS_PACKET_SIZE]
    }

    /// Copies the whole, in-sync packets that sit in the read buffer (at
    /// most [`BATCH_PACKETS`]) into `out` with one copy; returns how many.
    /// Zero at a refill boundary, at lost sync or at the end: the caller
    /// then takes the one-packet path, which handles those.
    fn batch(&mut self, out: &mut [u8]) -> Result<usize> {
        let size = self.size;
        let avail = self.r.fill_buf()?;
        let whole = (avail.len() / size).min(BATCH_PACKETS);
        let mut good = 0;
        while good < whole && avail[good * size + self.prefix] == TS_SYNC_BYTE {
            good += 1;
        }
        out[..good * size].copy_from_slice(&avail[..good * size]);
        self.r.consume(good * size);
        self.pos += (good * size) as u64;
        Ok(good)
    }

    /// Gives the last `packets` packets of a [`PacketReader::batch`] back
    /// (they were not processed after all).
    fn unread(&mut self, packets: usize) -> Result<()> {
        if packets > 0 {
            let bytes = packets * self.size;
            self.r.seek_relative(-(bytes as i64))?;
            self.pos -= bytes as u64;
        }
        Ok(())
    }
}

/// A PES packet being reassembled.
struct PesPending {
    /// The PES header, parsed from the first transport packet's payload when
    /// it arrived whole there (nearly always). `data` then holds the
    /// elementary stream bytes only: the header is never copied in, so it
    /// never has to be shifted out of a multi-megabyte frame again.
    header: Option<PesHeader>,
    /// With `header`: the payload so far. Without (a header that does not
    /// fit the first packet, or garbage): the raw PES bytes.
    data: Vec<u8>,
}

impl PesPending {
    /// Starts a PES from the payload of its first transport packet, with
    /// room for `hint` bytes (the previous PES of the PID).
    fn start(payload: &[u8], hint: usize) -> Self {
        let (header, first) = match parse_pes_header(payload) {
            Some(h) => (Some(h), &payload[h.payload_offset..]),
            None => (None, payload),
        };
        let mut data = Vec::with_capacity(first.len().max(hint));
        data.extend_from_slice(first);
        Self { header, data }
    }

    /// Bytes of the PES as transmitted so far (header included).
    fn raw_len(&self) -> usize {
        self.header.map_or(0, |h| h.payload_offset) + self.data.len()
    }

    /// Whether a length-bounded PES has all its bytes.
    fn complete(&self) -> bool {
        match self.header {
            Some(h) => h.packet_length != 0 && self.raw_len() >= 6 + h.packet_length,
            None => {
                let b = &self.data;
                b.len() >= 6 && {
                    let len = usize::from(be16(b, 4));
                    len != 0 && b.len() >= 6 + len
                }
            }
        }
    }
}

/// A completed PES packet: see [`PesPending::header`].
struct PesPacket {
    header: Option<PesHeader>,
    data: Vec<u8>,
}

impl PesPacket {
    /// Header and elementary stream payload; `None` for a malformed PES.
    fn into_parts(self) -> Option<(PesHeader, Vec<u8>)> {
        match self.header {
            Some(h) => Some((h, self.data)),
            None => split_pes(self.data),
        }
    }
}

/// One PID's reassembly state.
struct AsmSlot {
    pid: u16,
    pending: Option<PesPending>,
    /// Size of the last PES payload of the PID: the next one is likely about
    /// as large, so its buffer is allocated once, not grown by doubling (and
    /// copying) through a 4K frame.
    size: usize,
    /// The counter and the payload of the last packet: some senders send
    /// each one twice.
    last: (u8, Vec<u8>),
}

/// PES packets being reassembled, per PID. PIDs are 13 bits wide, so they
/// index a direct table (no hashing per transport packet).
struct PesAssembler {
    /// PID -> slot index + 1 (0: no slot yet).
    slot_of: Box<[u8; 8192]>,
    slots: Vec<AsmSlot>,
}

impl Default for PesAssembler {
    fn default() -> Self {
        let table: Box<[u8; 8192]> = vec![0u8; 8192]
            .into_boxed_slice()
            .try_into()
            .expect("8192-byte table");
        Self {
            slot_of: table,
            slots: Vec::new(),
        }
    }
}

impl PesAssembler {
    fn slot(&self, pid: u16) -> Option<usize> {
        match self.slot_of[usize::from(pid & 0x1FFF)] {
            0 => None,
            n => Some(usize::from(n) - 1),
        }
    }

    /// The slot of `pid`, created on first use (`None` past 255 PIDs, which
    /// no real stream feeds).
    fn slot_or_new(&mut self, pid: u16) -> Option<usize> {
        if let Some(i) = self.slot(pid) {
            return Some(i);
        }
        if self.slots.len() >= usize::from(u8::MAX) {
            return None;
        }
        self.slots.push(AsmSlot {
            pid,
            pending: None,
            size: 0,
            last: (0, Vec::with_capacity(TS_PACKET_SIZE)),
        });
        self.slot_of[usize::from(pid & 0x1FFF)] = self.slots.len() as u8;
        Some(self.slots.len() - 1)
    }

    /// Whether a PES of `pid` is being reassembled.
    #[cfg(test)]
    fn pending(&self, pid: u16) -> Option<&PesPending> {
        self.slots[self.slot(pid)?].pending.as_ref()
    }

    /// Drops the PES being reassembled for `pid`.
    fn remove(&mut self, pid: u16) {
        if let Some(i) = self.slot(pid) {
            self.slots[i].pending = None;
        }
    }

    /// Nothing more comes for `pid`: what there is of it goes to `out`.
    fn end(&mut self, pid: u16, out: &mut Vec<(u16, PesPacket)>) {
        if let Some(i) = self.slot(pid) {
            if let Some(b) = self.slots[i].pending.take() {
                self.finish(i, b, out);
            }
        }
    }

    /// Whether this packet of slot `i` is the one before it once more.
    fn is_repeated(&mut self, i: usize, counter: u8, payload: &[u8]) -> bool {
        let (last, bytes) = &mut self.slots[i].last;
        if *last == counter && bytes == payload {
            return true;
        }
        *last = counter;
        bytes.clear();
        bytes.extend_from_slice(payload);
        false
    }

    /// Feeds one packet; completed PES packets are appended to `out`.
    fn feed(&mut self, packet: &TsPacket<'_>, out: &mut Vec<(u16, PesPacket)>) {
        let TsPacket {
            pid,
            pusi,
            payload,
            counter,
            ..
        } = *packet;
        if payload.is_empty() {
            return;
        }
        let i = if pusi {
            let Some(i) = self.slot_or_new(pid) else {
                return;
            };
            if self.is_repeated(i, counter, payload) {
                return;
            }
            if let Some(prev) = self.slots[i].pending.take() {
                self.finish(i, prev, out);
            }
            let hint = self.slots[i].size;
            self.slots[i].pending = Some(PesPending::start(payload, hint + hint / 8));
            i
        } else {
            // Continuation of a PES whose start we did not see (after a
            // seek) is ignored.
            let Some(i) = self.slot(pid) else { return };
            if self.is_repeated(i, counter, payload) {
                return;
            }
            let Some(b) = self.slots[i].pending.as_mut() else {
                return;
            };
            b.data.extend_from_slice(payload);
            if b.raw_len() > MAX_PES_SIZE {
                log::warn!("ts: dropping oversized PES on PID {pid:#x}");
                self.slots[i].pending = None;
                return;
            }
            i
        };
        // Bounded PES packets complete without waiting for the next start.
        if self.slots[i]
            .pending
            .as_ref()
            .is_some_and(PesPending::complete)
        {
            if let Some(b) = self.slots[i].pending.take() {
                self.finish(i, b, out);
            }
        }
    }

    /// Hands a PES over: cut to its stated length, without slack capacity.
    fn finish(&mut self, slot: usize, pending: PesPending, out: &mut Vec<(u16, PesPacket)>) {
        let PesPending { header, mut data } = pending;
        if let Some(h) = header {
            if h.packet_length != 0 {
                // `6 + length` counts the header: a PES shorter than that
                // is malformed.
                let Some(keep) = (6 + h.packet_length).checked_sub(h.payload_offset) else {
                    return;
                };
                data.truncate(keep);
            }
            self.slots[slot].size = data.len().min(MAX_PES_SIZE);
        }
        // A buffer sized from a larger predecessor (or grown past the
        // frame) would sit in the packet queue with its slack.
        if data.capacity() > data.len() + data.len() / 4 + 4096 {
            data.shrink_to_fit();
        }
        out.push((self.slots[slot].pid, PesPacket { header, data }));
    }

    fn flush(&mut self, out: &mut Vec<(u16, PesPacket)>) {
        let mut order: Vec<usize> = (0..self.slots.len())
            .filter(|&i| self.slots[i].pending.is_some())
            .collect();
        order.sort_unstable_by_key(|&i| self.slots[i].pid);
        for i in order {
            if let Some(b) = self.slots[i].pending.take() {
                self.finish(i, b, out);
            }
        }
    }

    /// Reading goes on elsewhere.
    fn clear(&mut self) {
        for slot in &mut self.slots {
            slot.pending = None;
            slot.last.1.clear();
        }
    }
}

/// Header and elementary stream payload of a complete PES packet.
fn split_pes(mut data: Vec<u8>) -> Option<(PesHeader, Vec<u8>)> {
    let h = parse_pes_header(&data)?;
    if h.packet_length != 0 {
        data.truncate(6 + h.packet_length);
    }
    if data.len() < h.payload_offset {
        return None;
    }
    data.drain(..h.payload_offset);
    Some((h, data))
}

// ---------------------------------------------------------------------------
// Demuxer
// ---------------------------------------------------------------------------

/// One stream that is a track, as the tables name it now.
#[derive(Debug, Clone)]
struct Stream {
    /// The track id: the PID it had at the open.
    id: u32,
    pid: u16,
    kind: EsKind,
    /// ISO 639 language descriptor; may be empty.
    lang: String,
    made_for: Option<MadeFor>,
    /// How its frames lie in the PES packets (of sound).
    framing: Framing,
    /// The PMT's stream type, while only the probe can tell whether this is
    /// sound at all (see [`unproven_audio`]).
    unproven: Option<u8>,
}

impl Stream {
    /// The track that `s` of a table is, if it is one.
    fn of(s: &PmtStream, bluray: bool) -> Option<Self> {
        let sure = classify(s, bluray);
        let unproven = sure.is_none().then_some(s.stream_type);
        let kind = sure.or_else(|| unproven_audio(s, bluray).map(EsKind::Audio))?;
        let framing = match &kind {
            EsKind::Audio(codec) => framing(s, codec),
            _ => Framing::Whole,
        };
        Some(Self {
            id: u32::from(s.pid),
            pid: s.pid,
            kind,
            lang: s.lang.clone(),
            made_for: s.made_for,
            framing,
            unproven,
        })
    }
}

/// What the probe learned about one elementary stream.
#[derive(Default)]
struct StreamProbe {
    first_ts: Option<u64>,
    shape: Option<Shape>,
    pts: Vec<u64>,
    audio: Option<Format>,
}

/// The programme tables, followed while reading.
struct Tables {
    /// The PAT's, and the one that plays.
    programs: Vec<(u16, u16)>,
    program: u16,
    now: PmtSection,
    pat: SectionBuf,
    pmt: SectionBuf,
}

impl Tables {
    /// The PID its table comes on.
    fn pid(&self) -> Option<u16> {
        let ours = self.programs.iter().find(|p| p.0 == self.program);
        ours.map(|p| p.1)
    }

    /// Feeds a packet of theirs: the streams, when they are others from here
    /// on.
    fn feed(&mut self, p: &TsPacket<'_>) -> Option<PmtSection> {
        if p.pid == PAT_PID {
            for section in self.pat.feed(p.pusi, p.payload) {
                let Some(programs) = parse_pat(&section) else {
                    continue;
                };
                if programs.is_empty() || programs == self.programs {
                    continue;
                }
                let was = self.pid();
                self.programs = programs;
                if self.pid().is_none() {
                    self.program = self.programs[0].0;
                }
                if self.pid() != was {
                    self.pmt = SectionBuf::default();
                }
            }
            return None;
        }
        let mut changed = None;
        for section in self.pmt.feed(p.pusi, p.payload) {
            let Some(table) = parse_pmt_section(&section) else {
                continue;
            };
            // (One programme alone may be numbered otherwise in its PAT.)
            let ours = table.program_number == self.program || self.programs.len() == 1;
            if ours && table != self.now {
                self.now = table.clone();
                changed = Some(table);
            }
        }
        changed
    }
}

/// From here on in the file the stream's clock is another.
#[derive(Debug, Clone, Copy)]
struct Restart {
    from: u64,
    clock: TsClock,
    /// The last PCR of the clock before it, and the first of this one.
    old_pcr: u64,
    new_pcr: u64,
}

/// MPEG-2 Transport Stream demuxer.
pub struct TsDemuxer {
    reader: PacketReader,
    data_start: u64,
    info: MediaInfo,
    /// The tracks, in the order of the table.
    streams: Vec<Stream>,
    /// Which of them play: the picture, the sound, the subtitles and those
    /// beside them ([`Demuxer::subtitles_beside`]).
    video: Option<usize>,
    audio: Option<usize>,
    subtitle: Option<usize>,
    beside: Option<usize>,
    tables: Tables,
    /// The tables known so far, by where in the file they take over.
    known_tables: Vec<(u64, PmtSection)>,
    /// Every PID the picture (or a film of sound alone) has had.
    main_pids: Vec<u16>,
    assembler: PesAssembler,
    cutter: Cutter,
    queue: VecDeque<Packet>,
    clock: TsClock,
    /// The clock of the beginning, and where it was found to start over.
    base_clock: TsClock,
    restarts: Vec<Restart>,
    /// Where the next of these places is.
    next_restart: u64,
    /// Where times leapt ahead since the last seek, and by how much.
    holes: Vec<(f64, f64)>,
    /// The latest time of a picture in the file, by the stream's own clock.
    last_ts: Option<u64>,
    /// PID carrying the selected program's PCR.
    pcr_pid: Option<u16>,
    pcr: PcrTracker,
    first_ts: Option<u64>,
    frame_secs: f64,
    last_video_dts: Option<f64>,
    eof: bool,
    /// Sparse `(byte offset, first PES start time)` points learnt by seeks,
    /// sorted by offset: later seeks start their search from the nearest
    /// ones (times are on the first time base).
    seek_points: Vec<(u64, f64)>,
    /// Scratch for [`PacketReader::batch`].
    batch: Vec<u8>,
}

/// The time base before the last PCR discontinuity, for PES packets that
/// complete after the jump but were stamped before it.
#[derive(Debug, Clone, Copy)]
struct PrevTimeBase {
    clock: TsClock,
    /// Last PCR of the old time base.
    old_pcr: u64,
    /// First PCR of the new time base.
    new_pcr: u64,
}

/// PCR continuity state while reading.
#[derive(Debug, Clone, Copy, Default)]
struct PcrTracker {
    last: Option<u64>,
    /// Spacing of the last two PCRs (90 kHz ticks).
    step: Option<i64>,
    /// A `discontinuity_indicator` arrived without a PCR.
    disc_pending: bool,
    prev: Option<PrevTimeBase>,
}

impl std::fmt::Debug for TsDemuxer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TsDemuxer")
            .field("info", &self.info)
            .field("clock", &self.clock)
            .finish_non_exhaustive()
    }
}

impl TsDemuxer {
    /// Opens a transport stream file.
    pub fn open(path: &Path) -> Result<Self> {
        Self::open_reader(Box::new(File::open(path)?))
    }

    /// Opens a transport stream from any seekable byte source.
    pub fn open_reader(reader: Box<dyn ReadSeek>) -> Result<Self> {
        Self::open_with(reader, Access::Anywhere)
    }

    /// Opens a transport stream segment held in memory (HLS). Its duration
    /// is only scanned for when `with_duration`: a caller that takes the
    /// timeline from elsewhere skips reading the end of the segment. The
    /// packets are the same either way (without it `info().duration_secs`
    /// is 0).
    pub fn open_segment(bytes: Arc<Vec<u8>>, with_duration: bool) -> Result<Self> {
        let len = bytes.len() as u64;
        Self::open_sized(Box::new(shared(bytes)), len, with_duration)
    }

    /// [`TsDemuxer::open_reader`] of a source that may not be readable from
    /// everywhere: its length in time stands at its end, and stays unknown.
    pub(crate) fn open_with(mut reader: Box<dyn ReadSeek>, access: Access) -> Result<Self> {
        let len = access.length(&mut *reader)?;
        Self::open_sized(reader, len, access == Access::Anywhere)
    }

    fn open_sized(mut reader: Box<dyn ReadSeek>, len: u64, with_duration: bool) -> Result<Self> {
        let mut head = vec![0u8; capped_len(len, SYNC_SEARCH)];
        let mut n = 0;
        while n < head.len() {
            let got = reader.read(&mut head[n..])?;
            if got == 0 {
                break;
            }
            n += got;
        }
        head.truncate(n);
        let (data_start, size, prefix) =
            find_sync(&head).ok_or_else(|| err("no MPEG-TS sync byte found"))?;
        let mut pr = PacketReader {
            r: BufReader::with_capacity(READ_BUFFER, reader),
            pos: 0,
            len,
            size,
            prefix,
        };
        pr.seek(data_start)?;

        let tables = probe_tables(&mut pr, data_start, size == BLURAY_PACKET)?;
        let pcr_pid = tables.now.pcr_pid;
        let listed = tables.now.streams.clone();
        let bluray = size == BLURAY_PACKET || tables.now.hdmv;
        let mut streams: Vec<Stream> = Vec::new();
        for s in listed.iter().filter_map(|s| Stream::of(s, bluray)) {
            let is_video = |s: &Stream| matches!(s.kind, EsKind::Video(_));
            if !is_video(&s) || !streams.iter().any(is_video) {
                log::debug!("ts: PID {:#x} {:?} lang {:?}", s.pid, s.kind, s.lang);
                streams.push(s);
            }
        }
        let video = streams
            .iter()
            .position(|s| matches!(s.kind, EsKind::Video(_)));
        let types = || {
            listed
                .iter()
                .map(|s| format!("{:#04x}", s.stream_type))
                .collect::<Vec<_>>()
                .join(", ")
        };
        if video.is_none() {
            // Video the player cannot decode must not silently degrade to
            // an audio-only session: fail so the caller can fall back.
            if let Some(s) = listed.iter().find(|s| unsupported_video(s, bluray)) {
                return Err(PlayerError::UnsupportedCodec(format!(
                    "MPEG-TS video stream type {:#04x} (PID {:#x}) is not supported \
                     (stream types: {})",
                    s.stream_type,
                    s.pid,
                    types()
                )));
            }
        }
        let nothing_to_play = || {
            PlayerError::UnsupportedCodec(format!(
                "MPEG-TS has no supported video or audio stream (stream types: {})",
                types()
            ))
        };
        let first_audio = streams
            .iter()
            .position(|s| matches!(s.kind, EsKind::Audio(_)));
        if video.is_none() && first_audio.is_none() {
            return Err(nothing_to_play());
        }

        let mut d = Self {
            reader: pr,
            data_start,
            info: MediaInfo::default(),
            video,
            audio: first_audio,
            streams,
            subtitle: None,
            beside: None,
            known_tables: vec![(data_start, tables.now.clone())],
            tables,
            main_pids: Vec::new(),
            assembler: PesAssembler::default(),
            cutter: Cutter::default(),
            queue: VecDeque::new(),
            clock: TsClock::new(0, 0.0),
            base_clock: TsClock::new(0, 0.0),
            restarts: Vec::new(),
            next_restart: u64::MAX,
            holes: Vec::new(),
            last_ts: None,
            pcr_pid,
            pcr: PcrTracker::default(),
            first_ts: None,
            frame_secs: 0.0,
            last_video_dts: None,
            eof: false,
            seek_points: Vec::new(),
            batch: vec![0u8; BATCH_PACKETS * MAX_PACKET],
        };
        let mut probes = d.probe_streams()?;
        // Streams that turned out not to be sound are forgotten, with the
        // timestamps they may have.
        let heard = |probes: &HashMap<u16, StreamProbe>, s: &Stream| {
            probes.get(&s.pid).is_some_and(|p| p.audio.is_some())
        };
        d.streams.retain(|s| {
            let sound = s.unproven.is_none() || heard(&probes, s);
            if !sound {
                probes.remove(&s.pid);
            }
            sound
        });
        d.video = d
            .streams
            .iter()
            .position(|s| matches!(s.kind, EsKind::Video(_)));
        // Of the sounds the first that is on air, and meant for everybody.
        let sounds = d.streams.iter().enumerate();
        let mut sounds: Vec<(usize, &Stream)> = sounds
            .filter(|(_, s)| matches!(s.kind, EsKind::Audio(_)))
            .collect();
        sounds.sort_by_key(|(_, s)| (!heard(&probes, s), s.made_for.is_some()));
        d.audio = sounds.first().map(|(i, _)| *i);
        if d.video.is_none() && d.audio.is_none() {
            return Err(nothing_to_play());
        }
        d.main_pids.extend(d.primary().map(|(s, _)| s.pid));
        d.first_ts = earliest(probes.values().filter_map(|p| p.first_ts));
        d.clock = TsClock::new(d.first_ts.unwrap_or(0), 0.0);
        d.base_clock = d.clock;

        let mut fps = 0.0;
        if let Some(p) = d.video.and_then(|v| probes.get(&d.streams[v].pid)) {
            fps = estimate_fps(&p.pts, &d.clock);
        }
        d.frame_secs = if fps > 0.0 { 1.0 / fps } else { 0.0 };
        if with_duration {
            d.last_ts = d.find_last_time()?;
        }
        let duration = d.length();
        d.reader.seek(d.data_start)?;

        for (i, s) in d.streams.iter().enumerate() {
            let probe = probes.remove(&s.pid).unwrap_or_default();
            match &s.kind {
                EsKind::Video(codec) => {
                    let shape = probe.shape.unwrap_or_default();
                    d.info.video = Some(VideoTrackInfo {
                        track_id: s.id,
                        codec: codec.clone(),
                        width: shape.size.0,
                        height: shape.size.1,
                        fps,
                        timescale: TS_CLOCK_HZ as u32,
                        duration_secs: duration,
                        extra_data: Vec::new(),
                        nal_length_size: 0,
                        color_space: shape.color.color_space,
                        color_range: shape.color.color_range,
                        transfer: shape.color.transfer,
                        hdr_metadata: crate::HdrMetadata::default(),
                        sar: shape.sar,
                        rotation_deg: 0,
                        dolby_vision_profile: dovi_profile_for(&listed, s.pid),
                        dolby_vision_base: None,
                    });
                }
                EsKind::Audio(codec) => {
                    let format = probe.audio.as_ref();
                    let track = AudioTrackInfo {
                        track_id: s.id,
                        codec: codec.clone(),
                        sample_rate: format.map_or(0, |f| f.rate),
                        channels: format.map_or(0, |f| f.channels),
                        extra_data: format.map(|f| f.decoder.clone()).unwrap_or_default(),
                        duration_secs: duration,
                        lang: s.lang.clone(),
                        title: s
                            .made_for
                            .map(|m| m.title().to_string())
                            .unwrap_or_default(),
                        default: d.audio == Some(i),
                        forced: false,
                        pcm_format: format.and_then(|f| f.pcm),
                    };
                    if d.audio == Some(i) {
                        d.info.audio = Some(track.clone());
                    }
                    d.info.audio_tracks.push(track);
                }
                EsKind::Subtitle(codec) => d.info.subtitle_tracks.push(SubtitleTrackInfo {
                    track_id: s.id,
                    codec: codec.clone(),
                    lang: s.lang.clone(),
                    title: String::new(),
                    default: false,
                    forced: false,
                    extra_data: Vec::new(),
                }),
            }
        }
        d.set_length();
        log::debug!(
            "ts: {} track(s), {:.2} s, {}-byte packets",
            d.streams.len(),
            duration,
            d.reader.size
        );
        Ok(d)
    }

    /// Earliest raw 90 kHz timestamp seen while probing (the default 0 s point).
    pub fn first_timestamp(&self) -> Option<u64> {
        self.first_ts
    }

    /// The clock mapping raw timestamps to seconds.
    pub fn clock(&self) -> TsClock {
        self.clock
    }

    /// The clock its first timestamp goes by.
    pub(crate) fn base_clock(&self) -> TsClock {
        self.base_clock
    }

    /// Replaces the timestamp clock (HLS keeps one timeline across segments).
    pub fn set_clock(&mut self, clock: TsClock) {
        self.clock = clock;
        self.base_clock = clock;
        self.pcr = PcrTracker::default();
        self.restarts.clear();
        self.next_restart = u64::MAX;
        self.holes.clear();
    }

    /// The clock in force at byte `at`, as far as is known.
    fn clock_at(&self, at: u64) -> TsClock {
        let restart = self.restarts.iter().rev().find(|r| r.from <= at);
        restart.map_or(self.base_clock, |r| r.clock)
    }

    /// The film's length, by the last picture and the clock there.
    fn length(&self) -> f64 {
        let last = self
            .last_ts
            .map(|t| self.clock_at(self.reader.len).peek_secs(t));
        last.map_or(0.0, |l| {
            (l + self.frame_secs - self.base_clock.anchor_secs()).max(0.0)
        })
    }

    fn set_length(&mut self) {
        let secs = self.length();
        self.info.duration_secs = secs;
        if let Some(v) = &mut self.info.video {
            v.duration_secs = secs;
        }
        for a in self
            .info
            .audio_tracks
            .iter_mut()
            .chain(&mut self.info.audio)
        {
            a.duration_secs = secs;
        }
    }

    /// Reading comes to a place where the clock is known to start over.
    fn restart_at(&mut self, at: u64) {
        let Some(restart) = self.restarts.iter().rev().find(|r| r.from <= at).copied() else {
            return;
        };
        self.look_for_restart(at);
        self.pcr.prev = Some(PrevTimeBase {
            clock: self.clock,
            old_pcr: restart.old_pcr,
            new_pcr: restart.new_pcr,
        });
        self.clock = self.without_holes(restart.clock);
        (self.pcr.last, self.pcr.step) = (None, None);
    }

    /// Where the first of these places after `at` is.
    fn look_for_restart(&mut self, at: u64) {
        let next = self.restarts.iter().map(|r| r.from).find(|from| *from > at);
        self.next_restart = next.unwrap_or(u64::MAX);
    }

    /// `clock`, which tells the film's time, as playback has it since the
    /// last seek.
    fn without_holes(&self, clock: TsClock) -> TsClock {
        let left_out: f64 = self.holes.iter().map(|h| h.1).sum();
        TsClock {
            anchor_secs: clock.anchor_secs - left_out,
            ..clock
        }
    }

    /// PID carrying the selected program's PCR, if any.
    pub fn pcr_pid(&self) -> Option<u16> {
        self.pcr_pid
    }

    /// Follows the program clock: on a discontinuity or a large PCR jump (at
    /// byte `at`), re-anchors the clock so the new time base continues the
    /// timeline.
    fn on_pcr(&mut self, at: u64, pcr: Option<u64>, discontinuity: bool) {
        let disc = discontinuity || self.pcr.disc_pending;
        let Some(pcr) = pcr else {
            self.pcr.disc_pending = disc;
            return;
        };
        self.pcr.disc_pending = false;
        let over = |p: &PrevTimeBase| wrap_delta(pcr, p.new_pcr) > PCR_OLD_FOR;
        if self.pcr.prev.as_ref().is_some_and(over) {
            self.pcr.prev = None;
        }
        let Some(last) = self.pcr.last.replace(pcr) else {
            return;
        };
        let delta = wrap_delta(pcr, last);
        let jump = !(-PCR_MAX_BACK..=PCR_MAX_FORWARD).contains(&delta)
            || (disc && !(0..=PCR_DISC_FORWARD).contains(&delta));
        if !jump {
            if delta > 0 {
                self.pcr.step = Some(delta);
            }
            return;
        }
        let step = self
            .pcr
            .step
            .unwrap_or(PCR_DEFAULT_STEP)
            .clamp(0, PCR_MAX_STEP);
        let old_secs = self.clock.peek_secs(last);
        let new_secs = old_secs + step as f64 / TS_CLOCK_HZ;
        log::debug!(
            "ts: PCR discontinuity ({:+.3} s{}), re-anchoring at {new_secs:.3} s",
            delta as f64 / TS_CLOCK_HZ,
            if discontinuity { ", flagged" } else { "" }
        );
        self.pcr.prev = Some(PrevTimeBase {
            clock: self.clock,
            old_pcr: last,
            new_pcr: pcr,
        });
        self.clock = TsClock::new(pcr, new_secs);
        self.pcr.step = None;
        if (0..LONGEST_CUT).contains(&delta) {
            // A part was cut out: the film's own times have the hole.
            self.holes
                .push((new_secs, (delta - step).max(0) as f64 / TS_CLOCK_HZ));
            return;
        }
        // They begin anew: what lies behind this place goes by the new clock.
        let left_out: f64 = self.holes.iter().map(|h| h.1).sum();
        let i = self.restarts.partition_point(|r| r.from < at);
        let clock = TsClock::new(pcr, new_secs + left_out);
        let (old_pcr, new_pcr) = (last, pcr);
        self.restarts.insert(
            i,
            Restart {
                from: at,
                clock,
                old_pcr,
                new_pcr,
            },
        );
        self.seek_points.retain(|p| p.0 < at);
        self.look_for_restart(at);
        self.set_length();
    }

    /// Timeline seconds of a PES timestamp, on whichever time base (current
    /// or the one before the last PCR discontinuity) it is closer to.
    fn ts_secs(&mut self, raw: u64) -> f64 {
        if let Some(prev) = &mut self.pcr.prev {
            if wrap_delta(raw, prev.old_pcr).unsigned_abs()
                < wrap_delta(raw, prev.new_pcr).unsigned_abs()
            {
                return prev.clock.secs(raw);
            }
        }
        self.clock.secs(raw)
    }

    /// The subtitle track with this id.
    fn subtitle_track(&self, track_id: Option<u32>) -> Result<Option<usize>> {
        let Some(id) = track_id else { return Ok(None) };
        let ours = |s: &Stream| s.id == id && matches!(s.kind, EsKind::Subtitle(_));
        let i = self.streams.iter().position(ours);
        i.map(Some)
            .ok_or_else(|| err(format!("no subtitle track with id {id}")))
    }

    fn pid(&self, track: Option<usize>) -> Option<u16> {
        track.map(|i| self.streams[i].pid)
    }

    /// The tracks that play.
    fn chosen(&self) -> impl Iterator<Item = usize> {
        [self.video, self.audio, self.subtitle, self.beside]
            .into_iter()
            .flatten()
    }

    fn selected(&self, pid: u16) -> bool {
        self.chosen().any(|i| self.streams[i].pid == pid)
    }

    /// The programme goes on with other streams: each track with the one
    /// that takes its place. What was begun of the old ones goes to `done`.
    fn change_tables(&mut self, table: &PmtSection, done: &mut Vec<(u16, PesPacket)>) {
        let bluray = self.reader.size == BLURAY_PACKET || table.hdmv;
        let mut free: Vec<Stream> = table
            .streams
            .iter()
            .filter_map(|s| Stream::of(s, bluray))
            .collect();
        let mut left: Vec<usize> = (0..self.streams.len()).collect();
        // Those that play choose first: the one that still is where it was,
        // the one of the same language, any of the kind.
        let chosen: Vec<usize> = self.chosen().collect();
        left.sort_by_key(|i| !chosen.contains(i));
        for pass in 0..3 {
            left.retain(|&i| {
                let ours = &mut self.streams[i];
                let fits = |s: &Stream| {
                    s.kind == ours.kind
                        && match pass {
                            0 => s.pid == ours.pid,
                            1 => s.lang == ours.lang && s.made_for == ours.made_for,
                            _ => true,
                        }
                };
                let Some(k) = free.iter().position(fits) else {
                    return true;
                };
                let new = free.remove(k);
                if new.pid != ours.pid {
                    log::debug!("ts: PID {:#x} goes on as {:#x}", ours.pid, new.pid);
                    let before = done.len();
                    self.assembler.end(ours.pid, done);
                    for (pid, _) in &mut done[before..] {
                        *pid = new.pid;
                    }
                }
                (ours.pid, ours.framing) = (new.pid, new.framing);
                false
            });
        }
        for i in left {
            log::debug!("ts: PID {:#x} ends", self.streams[i].pid);
        }
        self.pcr_pid = table.pcr_pid;
        if let Some(pid) = self.primary().map(|(s, _)| s.pid) {
            if !self.main_pids.contains(&pid) {
                self.main_pids.push(pid);
            }
        }
    }

    /// Whether a PES packet that begins on `pid` is of the picture (or of the
    /// sound of a film without one).
    fn is_main(&self, pid: u16, header: &PesHeader) -> bool {
        // (Elsewhere in the file that PID may be a sound's.)
        let sound = matches!(header.stream_id, 0xBD | 0xBF | 0xC0..=0xDF);
        self.main_pids.contains(&pid) && !(sound && self.video.is_some())
    }

    /// Reads PES packets of every supported stream from the start until the
    /// track parameters are known (or the probe budget runs out).
    fn probe_streams(&mut self) -> Result<HashMap<u16, StreamProbe>> {
        let mut probes: HashMap<u16, StreamProbe> = HashMap::new();
        let video_pid = self.pid(self.video);
        let video = self.video.map(|v| &self.streams[v].kind);
        let sized = matches!(video, Some(EsKind::Video(codec)) if states_dimensions(codec));
        // The sound worth the whole budget: one that is sure, else one that
        // may be sound. Ad markers come once in minutes: not worth waiting for.
        let sounds: Vec<&Stream> = self
            .streams
            .iter()
            .filter(|s| matches!(s.kind, EsKind::Audio(_)))
            .collect();
        let sure: Vec<u16> = sounds
            .iter()
            .filter(|s| s.unproven.is_none())
            .map(|s| s.pid)
            .collect();
        let may_be = |s: &&&Stream| s.unproven != Some(SCTE35_OR_DTS_HD);
        let awaited = match sure.is_empty() {
            true => sounds
                .iter()
                .find(may_be)
                .map(|s| s.pid)
                .into_iter()
                .collect(),
            false => sure,
        };
        let sounds: Vec<u16> = sounds.iter().map(|s| s.pid).collect();
        let streams: HashMap<u16, Stream> =
            self.streams.iter().map(|s| (s.pid, s.clone())).collect();
        let mut asm = PesAssembler::default();
        let mut done = Vec::new();
        let mut buf = [0u8; MAX_PACKET];
        self.reader.seek(self.data_start)?;
        let mut eof = false;
        loop {
            match self.reader.next(&mut buf)? {
                Some(_) => {
                    if let Some(p) = parse_ts_packet(self.reader.packet(&buf)) {
                        if streams.contains_key(&p.pid) {
                            asm.feed(&p, &mut done);
                        }
                    }
                }
                None => {
                    asm.flush(&mut done);
                    eof = true;
                }
            }
            for (pid, pes) in done.drain(..) {
                let (Some(s), Some((h, payload))) = (streams.get(&pid), pes.into_parts()) else {
                    continue;
                };
                let p = probes.entry(pid).or_default();
                if let Some(ts) = h.dts.or(h.pts) {
                    p.first_ts.get_or_insert(ts);
                }
                match &s.kind {
                    EsKind::Video(codec) => {
                        if p.shape.is_none() {
                            p.shape = video_shape(codec, &payload);
                        }
                        if let Some(pts) = h.pts {
                            if p.pts.len() < FPS_SAMPLES {
                                p.pts.push(pts);
                            }
                        }
                    }
                    EsKind::Audio(codec) => {
                        if p.audio.is_none() {
                            p.audio = sound::format(s.framing, codec, &payload);
                        }
                    }
                    EsKind::Subtitle(_) => {}
                }
            }
            if eof {
                break;
            }
            let read = self.reader.pos - self.data_start;
            let picture = video_pid.is_none_or(|pid| {
                probes.get(&pid).is_some_and(|p| {
                    let shaped = p.shape.is_some() || !sized;
                    p.first_ts.is_some() && shaped && p.pts.len() >= FPS_SAMPLES
                })
            });
            // (A PID that is not on air has nothing: another that is will do.)
            let heard = |pid: &u16| {
                probes
                    .get(pid)
                    .is_some_and(|p| p.first_ts.is_some() && p.audio.is_some())
            };
            let essential = picture && (awaited.is_empty() || awaited.iter().any(heard));
            let all = essential && sounds.iter().all(heard);
            if all || (essential && read > PROBE_SOFT_LIMIT) || read > PROBE_LIMIT {
                break;
            }
        }
        Ok(probes)
    }

    /// The latest time of a picture (or sound) near the end of the source.
    fn find_last_time(&mut self) -> Result<Option<u64>> {
        // A short look at the very end is nearly always enough (and, over
        // HTTP, a quarter of the bytes); a stream whose pictures are so
        // large that few start in it gets the full window.
        let fast_from = self.align(self.reader.len.saturating_sub(TAIL_SCAN_FAST));
        let full_from = self.align(self.reader.len.saturating_sub(TAIL_SCAN));
        let (mut last, starts) = self.scan_tail(fast_from)?;
        if starts < TAIL_MIN_PES && full_from < fast_from {
            last = self.scan_tail(full_from)?.0;
        }
        Ok(last)
    }

    /// The latest presentation time of the pictures that begin from `from`
    /// to the end, and how many do.
    fn scan_tail(&mut self, from: u64) -> Result<(Option<u64>, usize)> {
        self.reader.seek(from)?;
        let mut buf = [0u8; MAX_PACKET];
        let mut last: VecDeque<u64> = VecDeque::new();
        let mut starts = 0;
        // (The tables of the end may name others than those of the start.)
        let mut tables = SectionBuf::default();
        let table_pid = self.tables.pid();
        while self.reader.next(&mut buf)?.is_some() {
            let Some(p) = parse_ts_packet(self.reader.packet(&buf)) else {
                continue;
            };
            if Some(p.pid) == table_pid {
                for section in tables.feed(p.pusi, p.payload) {
                    let table = parse_pmt_section(&section);
                    let bluray = self.reader.size == BLURAY_PACKET;
                    let picture = table.and_then(|t| {
                        let mut all = t
                            .streams
                            .iter()
                            .filter_map(|s| Stream::of(s, bluray || t.hdmv));
                        all.find(|s| matches!(s.kind, EsKind::Video(_)))
                    });
                    if let Some(s) = picture.filter(|s| !self.main_pids.contains(&s.pid)) {
                        self.main_pids.push(s.pid);
                    }
                }
                continue;
            }
            if !p.pusi {
                continue;
            }
            let Some(h) = parse_pes_header(p.payload).filter(|h| self.is_main(p.pid, h)) else {
                continue;
            };
            if let Some(ts) = h.pts {
                last.push_back(ts);
                if last.len() > TAIL_PES {
                    last.pop_front();
                }
                starts += 1;
            }
        }
        let later = |a: u64, b: u64| if wrap_delta(b, a) > 0 { b } else { a };
        Ok((last.into_iter().reduce(later), starts))
    }

    /// Rounds `pos` down to a packet boundary at or after the data start.
    fn align(&self, pos: u64) -> u64 {
        let size = self.reader.size as u64;
        let pos = pos.max(self.data_start);
        self.data_start + (pos - self.data_start) / size * size
    }

    /// Reads packets until one yields output; `false` at end of stream
    /// (pending PES flushed). Whole runs of packets come out of the read
    /// buffer with one copy; the ones after the packet that produced output
    /// are given back, so the result is exactly that of one packet at a time.
    fn read_more(&mut self) -> Result<bool> {
        let mut done = Vec::new();
        let mut batch = std::mem::take(&mut self.batch);
        // The buffer goes back whatever happens: a read that gave way to a
        // command is followed by a seek and more reads on this demuxer.
        let more = self.fill(&mut batch, &mut done);
        self.batch = batch;
        let more = more?;
        for (pid, pes) in done {
            self.finish_pes(pid, pes);
        }
        Ok(more)
    }

    /// The reading loop of [`Self::read_more`], through `batch`.
    fn fill(&mut self, batch: &mut [u8], done: &mut Vec<(u16, PesPacket)>) -> Result<bool> {
        let size = self.reader.size;
        let prefix = self.reader.prefix;
        loop {
            let first = self.reader.pos;
            let n = self.reader.batch(batch)?;
            if n == 0 {
                return self.read_one(done);
            }
            let mut used = 0;
            while used < n {
                let at = used * size;
                used += 1;
                let packet = &batch[at + prefix..at + prefix + TS_PACKET_SIZE];
                self.packet_in(first + at as u64, packet, done);
                if !done.is_empty() || !self.queue.is_empty() {
                    break;
                }
            }
            if used < n {
                self.reader.unread(n - used)?;
            }
            if !done.is_empty() || !self.queue.is_empty() {
                return Ok(true);
            }
        }
    }

    /// The one-packet path: lost sync, refill boundaries, the end.
    fn read_one(&mut self, done: &mut Vec<(u16, PesPacket)>) -> Result<bool> {
        let mut buf = [0u8; MAX_PACKET];
        Ok(match self.reader.next(&mut buf)? {
            Some(at) => {
                let prefix = self.reader.prefix;
                self.packet_in(at, &buf[prefix..prefix + TS_PACKET_SIZE], done);
                true
            }
            None => {
                self.assembler.flush(done);
                false
            }
        })
    }

    /// Feeds one transport packet, which lies at byte `at`, to the PCR
    /// tracker, the tables and the assembler.
    fn packet_in(&mut self, at: u64, packet: &[u8], done: &mut Vec<(u16, PesPacket)>) {
        let Some(p) = parse_ts_packet(packet) else {
            return;
        };
        if at >= self.next_restart {
            self.restart_at(at);
        }
        if Some(p.pid) == self.pcr_pid && (p.pcr.is_some() || p.discontinuity) {
            self.on_pcr(at, p.pcr, p.discontinuity);
        }
        if self.selected(p.pid) {
            self.assembler.feed(&p, done);
        } else if p.pid == PAT_PID || Some(p.pid) == self.tables.pid() {
            if let Some(table) = self.tables.feed(&p) {
                self.change_tables(&table, done);
                let i = self.known_tables.partition_point(|t| t.0 < at);
                if self.known_tables.get(i).is_none_or(|t| t.0 != at) {
                    self.known_tables.insert(i, (at, table));
                }
            }
        }
    }

    fn finish_pes(&mut self, pid: u16, pes: PesPacket) {
        let Some((h, payload)) = pes.into_parts() else {
            return;
        };
        if payload.is_empty() {
            return;
        }
        let Some(i) = self.chosen().find(|i| self.streams[*i].pid == pid) else {
            return;
        };
        if Some(i) == self.video {
            self.emit_video(i, &h, payload);
        } else if Some(i) == self.audio {
            self.emit_audio(i, &h, payload);
        } else {
            let Some(pts) = h.pts.map(|p| self.ts_secs(p)) else {
                return;
            };
            self.queue.push_back(Packet {
                track_id: self.streams[i].id,
                kind: TrackKind::Subtitle,
                pts_secs: pts,
                dts_secs: pts,
                duration_secs: 0.0,
                is_keyframe: true,
                data: payload,
            });
        }
    }

    fn emit_video(&mut self, i: usize, h: &PesHeader, data: Vec<u8>) {
        let (pts, dts) = match (h.pts, h.dts.or(h.pts)) {
            (Some(p), Some(d)) => {
                let dts = self.ts_secs(d);
                (self.ts_secs(p), dts)
            }
            _ => {
                let t = self.last_video_dts.map_or(0.0, |d| d + self.frame_secs);
                (t, t)
            }
        };
        self.last_video_dts = Some(dts);
        let stream = &self.streams[i];
        self.queue.push_back(Packet {
            track_id: stream.id,
            kind: TrackKind::Video,
            pts_secs: pts,
            dts_secs: dts,
            duration_secs: self.frame_secs,
            is_keyframe: match &stream.kind {
                EsKind::Video(codec) => is_keyframe(codec, &data),
                _ => false,
            },
            data,
        });
    }

    fn emit_audio(&mut self, i: usize, h: &PesHeader, payload: Vec<u8>) {
        let at = h.pts.map(|p| self.ts_secs(p));
        let (track_id, framing) = (self.streams[i].id, self.streams[i].framing);
        let queue = &mut self.queue;
        self.cutter.feed(framing, at, payload, |frame| {
            queue.push_back(Packet {
                track_id,
                kind: TrackKind::Audio,
                pts_secs: frame.at,
                dts_secs: frame.at,
                duration_secs: frame.secs,
                is_keyframe: true,
                data: frame.data,
            });
        });
    }

    fn reset_state(&mut self) {
        self.pcr = PcrTracker::default();
        self.assembler.clear();
        self.cutter = Cutter::default();
        self.queue.clear();
        self.last_video_dts = None;
        self.eof = false;
    }

    /// The stream seeks are measured on, and whether it is video.
    fn primary(&self) -> Option<(&Stream, bool)> {
        let i = self.video.or(self.audio)?;
        Some((&self.streams[i], self.video.is_some()))
    }

    /// See [`Demuxer::seek`].
    fn seek_film(&mut self, time_secs: f64) -> Result<()> {
        self.reset_state();
        let start = self.base_clock.anchor_secs();
        if !time_secs.is_finite() || time_secs <= start {
            return self.go_to(self.data_start, start);
        }
        let (lo, _) = self.locate(time_secs, start)?;
        // Walk back until a keyframe at or before the target turns up.
        let mut from = lo;
        let mut window = SEEK_WINDOW;
        let mut budget = SEEK_SCAN_BUDGET;
        // The earliest keyframe seen, for when the budget runs out.
        let mut fallback: Option<(u64, f64)> = None;
        let (pos, at) = loop {
            let keys = self.scan_keyframes(from, time_secs, budget)?;
            if let Some(&k) = keys.iter().rev().find(|k| k.1 <= time_secs + 1e-6) {
                break k;
            }
            if let Some(&first) = keys.first() {
                fallback = Some(first);
            }
            if from == self.data_start {
                break keys.first().copied().unwrap_or((self.data_start, start));
            }
            // The keyframe search read up to the reader's position.
            let used = self.reader.pos.saturating_sub(from);
            budget = budget.saturating_sub(used);
            if budget == 0 {
                break fallback.unwrap_or((from, start));
            }
            from = self.align(from.saturating_sub(window));
            window = window.saturating_mul(2);
        };
        self.go_to(pos, at)
    }

    /// Reads on from byte `pos`, where the film is at `secs`.
    fn go_to(&mut self, pos: u64, secs: f64) -> Result<()> {
        self.clock = self.clock_at(pos);
        self.clock.expect_near(secs);
        self.look_for_restart(pos);
        // The tables there may be others than those of where it was.
        let table = self
            .known_tables
            .iter()
            .rev()
            .find(|t| t.0 <= pos)
            .map(|t| t.1.clone());
        if let Some(table) = table.filter(|t| *t != self.tables.now) {
            self.change_tables(&table, &mut Vec::new());
            self.tables.now = table;
        }
        self.reader.seek(pos)
    }

    /// Remembers that the first primary PES at or after `pos` starts at `t`.
    fn note_seek_point(&mut self, pos: u64, t: f64) {
        if let Err(i) = self.seek_points.binary_search_by_key(&pos, |p| p.0) {
            if self.seek_points.len() >= SEEK_POINTS_MAX {
                // Keep the spread: drop a point from the middle.
                self.seek_points.remove(self.seek_points.len() / 2);
            }
            let i = i.min(self.seek_points.len());
            self.seek_points.insert(i, (pos, t));
        }
    }

    /// Narrows the byte range holding the first picture at or before
    /// `time_secs` down to [`SEEK_WINDOW`]: returns `(lo, hi)` where the
    /// first PES after `lo` starts at or before the target.
    ///
    /// The search interpolates between the known `(offset, time)` ends
    /// (media is close to constant bitrate over a long stretch), probing a
    /// quarter window either side of its estimate, so a seek costs about
    /// two probes where plain bisection of a large file needs ten or more.
    /// Over HTTP each probe is a round trip. Probes are remembered, so later
    /// seeks start from the nearest known points; bisection takes over if
    /// interpolation does not close in. Every probe applies the same test
    /// as bisection (`first start after offset <= target`), so the result
    /// is the same keyframe.
    fn locate(&mut self, time_secs: f64, start: f64) -> Result<(u64, u64)> {
        let mut lo = self.data_start;
        let mut t_lo = start;
        let mut hi = self.reader.len;
        let duration = self.info.duration_secs;
        let mut t_hi = if duration > 0.0 {
            start + duration
        } else {
            f64::NAN
        };
        for &(pos, t) in &self.seek_points {
            if t <= time_secs {
                if pos > lo && pos < hi {
                    lo = pos;
                    t_lo = t;
                }
            } else if pos < hi && pos > lo {
                hi = pos;
                t_hi = t;
            }
        }
        let mut interpolated = 0;
        let mut last_left = false;
        while hi - lo > SEEK_WINDOW {
            let mut mid = lo + (hi - lo) / 2;
            let usable = t_hi > t_lo + 1e-3 && time_secs >= t_lo;
            if usable && interpolated < SEEK_INTERPOLATIONS && hi - lo > SEEK_INTERPOLATE_MIN {
                let frac = ((time_secs - t_lo) / (t_hi - t_lo)).clamp(0.0, 1.0);
                let estimate = lo as f64 + frac * (hi - lo) as f64;
                let side = (SEEK_WINDOW / 4) as f64;
                let probe = if last_left {
                    estimate + side
                } else {
                    estimate - side
                };
                let probe = probe.clamp(lo as f64 + 1.0, hi as f64 - 1.0) as u64;
                let aligned = self.align(probe);
                if aligned > lo && aligned < hi {
                    mid = aligned;
                }
                interpolated += 1;
            }
            let mid = if mid > lo && mid < hi {
                mid
            } else {
                self.align(lo + (hi - lo) / 2)
            };
            if mid <= lo || mid >= hi {
                break;
            }
            match self.first_start_after(mid)? {
                Some(t) if t <= time_secs => {
                    self.note_seek_point(mid, t);
                    lo = mid;
                    t_lo = t;
                    last_left = true;
                }
                found => {
                    if let Some(t) = found {
                        self.note_seek_point(mid, t);
                        t_hi = t;
                    }
                    hi = mid;
                    last_left = false;
                }
            }
        }
        Ok((lo, hi))
    }

    /// Decode time of the first primary-stream PES starting at or after `from`.
    fn first_start_after(&mut self, from: u64) -> Result<Option<f64>> {
        self.reader.seek(from)?;
        let mut buf = [0u8; MAX_PACKET];
        while self.reader.pos - from < SEEK_PROBE {
            let Some(at) = self.reader.next(&mut buf)? else {
                return Ok(None);
            };
            let Some(p) = parse_ts_packet(self.reader.packet(&buf)).filter(|p| p.pusi) else {
                continue;
            };
            let header = parse_pes_header(p.payload).filter(|h| self.is_main(p.pid, h));
            if let Some(ts) = header.and_then(|h| h.dts.or(h.pts)) {
                return Ok(Some(self.clock_at(at).peek_secs(ts)));
            }
        }
        Ok(None)
    }

    /// Keyframe PES starts `(offset, pts secs)` from `from` until a PES
    /// starts with a decode time after `until`, or `budget` bytes were read.
    fn scan_keyframes(&mut self, from: u64, until: f64, budget: u64) -> Result<Vec<(u64, f64)>> {
        self.reader.seek(from)?;
        let codec = self.video.and_then(|v| match &self.streams[v].kind {
            EsKind::Video(codec) => Some(codec.clone()),
            _ => None,
        });
        let video = codec.is_some();
        let mut keys = Vec::new();
        let mut current: Option<KeyCandidate> = None;
        let mut buf = [0u8; MAX_PACKET];
        let check = |d: &Self, cur: Option<KeyCandidate>, keys: &mut Vec<(u64, f64)>| {
            let Some(cur) = cur else { return };
            let Some(h) = parse_pes_header(&cur.data) else {
                return;
            };
            let Some(pts) = h.pts else { return };
            let key = !video
                || codec.as_ref().is_some_and(|c| {
                    cur.verdict.unwrap_or_else(|| {
                        is_keyframe(c, cur.data.get(h.payload_offset..).unwrap_or(&[]))
                    })
                });
            if key {
                keys.push((cur.pos, d.clock_at(cur.pos).peek_secs(pts)));
            }
        };
        loop {
            let Some(at) = self.reader.next(&mut buf)? else {
                check(self, current.take(), &mut keys);
                break;
            };
            if at - from > budget {
                // Out of budget: the picture being collected is cut short.
                break;
            }
            let Some(p) = parse_ts_packet(self.reader.packet(&buf)) else {
                continue;
            };
            if !self.main_pids.contains(&p.pid) {
                continue;
            }
            if p.pusi {
                let h = parse_pes_header(p.payload);
                if h.is_some_and(|h| !self.is_main(p.pid, &h)) {
                    continue;
                }
                check(self, current.take(), &mut keys);
                if let Some(ts) = h.and_then(|h| h.dts.or(h.pts)) {
                    if self.clock_at(at).peek_secs(ts) > until {
                        break;
                    }
                }
                current = Some(KeyCandidate {
                    pos: at,
                    pid: p.pid,
                    data: p.payload.to_vec(),
                    verdict: None,
                    next_check: KEY_SCAN_QUICK,
                });
            } else if let Some(cur) = current.as_mut().filter(|c| c.pid == p.pid) {
                // Collect the picture only until its first slice decides.
                if video && cur.verdict.is_none() && cur.data.len() < KEY_SCAN_BYTES {
                    cur.data.extend_from_slice(p.payload);
                    if cur.data.len() >= cur.next_check {
                        cur.next_check = cur.data.len() * 2;
                        if let (Some(h), Some(c)) = (parse_pes_header(&cur.data), &codec) {
                            cur.verdict = keyframe_verdict(
                                c,
                                cur.data.get(h.payload_offset..).unwrap_or(&[]),
                                false,
                            );
                        }
                    }
                } else if !video && cur.data.len() < KEY_SCAN_BYTES {
                    cur.data.extend_from_slice(p.payload);
                }
            }
        }
        Ok(keys)
    }
}

/// A PES start the keyframe scan is looking at.
struct KeyCandidate {
    pos: u64,
    pid: u16,
    /// The PES bytes collected so far.
    data: Vec<u8>,
    /// Decided early from a prefix (see [`keyframe_verdict`]).
    verdict: Option<bool>,
    /// Collected size at which the prefix is looked at next.
    next_check: usize,
}

/// The earliest of several raw timestamps, across the wrap.
fn earliest(ts: impl Iterator<Item = u64>) -> Option<u64> {
    ts.reduce(|a, b| if wrap_delta(b, a) < 0 { b } else { a })
}

/// Frame rate from presentation timestamps (median spacing after sorting).
fn estimate_fps(pts: &[u64], clock: &TsClock) -> f64 {
    let mut c = *clock;
    let mut v: Vec<i64> = pts.iter().map(|&p| c.unwrap(p)).collect();
    v.sort_unstable();
    let mut diffs: Vec<i64> = v
        .windows(2)
        .map(|w| w[1] - w[0])
        .filter(|&d| d > 0)
        .collect();
    if diffs.is_empty() {
        return 0.0;
    }
    diffs.sort_unstable();
    let median = diffs[diffs.len() / 2];
    TS_CLOCK_HZ / median as f64
}

/// How playable a program is: 3 with a supported video stream, 2 with only
/// unsupported video (it is still the video program, and fails clearly
/// instead of playing as audio-only), 1 audio-only (no video elementary
/// stream at all), 0 nothing.
fn program_rank(pmt: &PmtSection, bdav: bool) -> u8 {
    let bluray = bdav || pmt.hdmv;
    pmt.streams
        .iter()
        .map(|s| match classify(s, bluray) {
            Some(EsKind::Video(_)) => 3,
            _ if unsupported_video(s, bluray) => 2,
            Some(EsKind::Audio(_)) => 1,
            Some(EsKind::Subtitle(_)) | None => 0,
        })
        .max()
        .unwrap_or(0)
}

/// The program to play among the PMTs found so far (`pmts[i]` belongs to
/// the PAT's `i`-th program): the first with supported video, else the
/// first with any video elementary stream, else the first with audio, else
/// the first found. With `final_pick` unset, `None` while an
/// earlier program's PMT might still turn out better.
fn pick_program(pmts: &[Option<PmtSection>], bdav: bool, final_pick: bool) -> Option<usize> {
    let mut best: Option<(u8, usize)> = None;
    for (i, pmt) in pmts.iter().enumerate() {
        let Some(pmt) = pmt else {
            if !final_pick {
                // Only a video program already found ahead of this one is
                // certain to win.
                return None;
            }
            continue;
        };
        let rank = program_rank(pmt, bdav);
        if rank == 3 {
            return Some(i);
        }
        if best.is_none_or(|(r, _)| rank > r) {
            best = Some((rank, i));
        }
    }
    best.map(|(_, i)| i)
}

/// Reads packets until the PMT of the program to play is known: every
/// program of the PAT is considered (see [`pick_program`]). Once some
/// program is playable, the others get [`PROBE_SOFT_LIMIT`] more bytes to
/// show their PMT.
fn probe_tables(pr: &mut PacketReader, data_start: u64, bdav: bool) -> Result<Tables> {
    let mut pat = SectionBuf::default();
    let mut programs: Vec<(u16, u16)> = Vec::new();
    let mut pmts: Vec<Option<PmtSection>> = Vec::new();
    let mut bufs: HashMap<u16, SectionBuf> = HashMap::new();
    let mut playable_at: Option<u64> = None;
    let mut buf = [0u8; MAX_PACKET];
    'read: while pr.pos - data_start < PROBE_LIMIT {
        if pr.next(&mut buf)?.is_none() {
            break;
        }
        let Some(p) = parse_ts_packet(pr.packet(&buf)) else {
            continue;
        };
        if p.pid == PAT_PID {
            if programs.is_empty() {
                let mut sections = pat.feed(p.pusi, p.payload).into_iter();
                if let Some(list) = sections.find_map(|s| parse_pat(&s)) {
                    log::debug!("ts: PAT lists {} program(s)", list.len());
                    pmts = vec![None; list.len()];
                    programs = list;
                }
            }
            continue;
        }
        if !programs.iter().any(|&(_, pid)| pid == p.pid) {
            continue;
        }
        for section in bufs.entry(p.pid).or_default().feed(p.pusi, p.payload) {
            let Some(section) = parse_pmt_section(&section) else {
                continue;
            };
            // Programs sharing a PMT PID are told apart by program number; a
            // PID used by one program takes its PMT whatever the number says.
            let on_pid: Vec<usize> = (0..programs.len())
                .filter(|&i| programs[i].1 == p.pid)
                .collect();
            let slot = on_pid
                .iter()
                .copied()
                .find(|&i| programs[i].0 == section.program_number)
                .or_else(|| (on_pid.len() == 1).then_some(on_pid[0]));
            let Some(i) = slot else { continue };
            if pmts[i].is_none() {
                if program_rank(&section, bdav) > 0 {
                    playable_at.get_or_insert(pr.pos);
                }
                pmts[i] = Some(section);
            }
            let all = pmts.iter().all(Option::is_some);
            let waited = playable_at.is_some_and(|at| pr.pos - at > PROBE_SOFT_LIMIT);
            if pick_program(&pmts, bdav, all || waited).is_some() {
                break 'read;
            }
        }
    }
    if let Some(i) = pick_program(&pmts, bdav, true) {
        if let Some(now) = pmts[i].take() {
            let (program, pid) = programs[i];
            log::debug!(
                "ts: playing program {program} (PMT PID {pid:#x}, PCR PID {:?})",
                now.pcr_pid
            );
            return Ok(Tables {
                programs,
                program,
                now,
                pat: SectionBuf::default(),
                pmt: SectionBuf::default(),
            });
        }
    }
    Err(err(if programs.is_empty() {
        "MPEG-TS program association table not found"
    } else {
        "MPEG-TS program map table not found"
    }))
}

impl Demuxer for TsDemuxer {
    fn info(&self) -> &MediaInfo {
        &self.info
    }

    fn next_packet(&mut self) -> Result<Option<Packet>> {
        loop {
            if let Some(p) = self.queue.pop_front() {
                return Ok(Some(p));
            }
            if self.eof {
                return Ok(None);
            }
            if !self.read_more()? {
                self.eof = true;
            }
        }
    }

    fn seek(&mut self, time_secs: f64) -> Result<()> {
        let holes = std::mem::take(&mut self.holes);
        let sought = self.seek_film(time_secs);
        if sought.is_err() {
            self.holes = holes;
        }
        sought
    }

    fn holes(&self) -> Vec<(f64, f64)> {
        self.holes.clone()
    }

    fn select_audio_track(&mut self, track_id: u32) -> Result<()> {
        let ours = |s: &Stream| s.id == track_id && matches!(s.kind, EsKind::Audio(_));
        let i = self.streams.iter().position(ours);
        let i = i.ok_or_else(|| err(format!("no audio track with id {track_id}")))?;
        if self.audio == Some(i) {
            return Ok(());
        }
        if let Some(old) = self.pid(self.audio) {
            self.assembler.remove(old);
        }
        self.queue.retain(|p| p.kind != TrackKind::Audio);
        self.cutter = Cutter::default();
        self.audio = Some(i);
        let track = self
            .info
            .audio_tracks
            .iter()
            .find(|t| t.track_id == track_id);
        self.info.audio = track.cloned();
        Ok(())
    }

    fn select_subtitle_track(&mut self, track_id: Option<u32>) -> Result<()> {
        let track = self.subtitle_track(track_id)?;
        if track != self.subtitle {
            let old = std::mem::replace(&mut self.subtitle, track);
            if let Some(pid) = self.pid(old).filter(|pid| !self.selected(*pid)) {
                self.assembler.remove(pid);
            }
            self.queue.retain(|p| p.kind != TrackKind::Subtitle);
        }
        Ok(())
    }

    fn subtitles_beside(&mut self, track_id: Option<u32>) -> Result<()> {
        let track = self.subtitle_track(track_id)?;
        let old = std::mem::replace(&mut self.beside, track);
        if let Some(pid) = self.pid(old).filter(|pid| !self.selected(*pid)) {
            self.assembler.remove(pid);
        }
        Ok(())
    }
}

#[cfg(test)]
pub(crate) mod test_mux {
    //! A tiny transport stream writer for synthetic test streams.
    use super::crc32_mpeg2;

    pub fn encode_timestamp(prefix: u8, ts: u64) -> [u8; 5] {
        [
            (prefix << 4) | (((ts >> 29) as u8) & 0x0E) | 1,
            (ts >> 22) as u8,
            (((ts >> 14) as u8) & 0xFE) | 1,
            (ts >> 7) as u8,
            ((ts << 1) as u8) | 1,
        ]
    }

    /// One 188-byte packet; short payloads are padded with adaptation-field stuffing.
    pub fn packet(pid: u16, pusi: bool, cc: u8, payload: &[u8]) -> Vec<u8> {
        assert!(payload.len() <= 184);
        let mut p = vec![
            0x47,
            (u8::from(pusi) << 6) | ((pid >> 8) as u8 & 0x1F),
            pid as u8,
            0x10 | (cc & 0x0F),
        ];
        if payload.len() < 184 {
            p[3] |= 0x20;
            let af_len = 184 - payload.len() - 1;
            p.push(af_len as u8);
            if af_len > 0 {
                p.push(0x00);
                p.extend(std::iter::repeat_n(0xFF, af_len - 1));
            }
        }
        p.extend_from_slice(payload);
        assert_eq!(p.len(), 188);
        p
    }

    /// A long-form PSI section with a valid CRC.
    pub fn section(table_id: u8, body: &[u8]) -> Vec<u8> {
        section_ext(table_id, 1, body)
    }

    /// [`section`] with a table id extension (program number in a PMT).
    pub fn section_ext(table_id: u8, ext: u16, body: &[u8]) -> Vec<u8> {
        let len = 5 + body.len() + 4;
        let mut s = vec![
            table_id,
            0xB0 | ((len >> 8) as u8 & 0x0F),
            len as u8,
            (ext >> 8) as u8,
            ext as u8,
            0xC1,
            0x00,
            0x00,
        ];
        s.extend_from_slice(body);
        let crc = crc32_mpeg2(&s);
        s.extend_from_slice(&crc.to_be_bytes());
        s
    }

    pub fn pat(pmt_pid: u16) -> Vec<u8> {
        section(
            0x00,
            &[0x00, 0x01, 0xE0 | (pmt_pid >> 8) as u8, pmt_pid as u8],
        )
    }

    /// A PAT listing `(program_number, pmt_pid)` pairs.
    pub fn pat_programs(programs: &[(u16, u16)]) -> Vec<u8> {
        let body: Vec<u8> = programs
            .iter()
            .flat_map(|&(n, pid)| [(n >> 8) as u8, n as u8, 0xE0 | (pid >> 8) as u8, pid as u8])
            .collect();
        section(0x00, &body)
    }

    pub fn pmt(pcr_pid: u16, streams: &[(u8, u16, Vec<u8>)]) -> Vec<u8> {
        pmt_program(1, pcr_pid, streams)
    }

    /// A PMT for program `program`.
    pub fn pmt_program(program: u16, pcr_pid: u16, streams: &[(u8, u16, Vec<u8>)]) -> Vec<u8> {
        let mut body = vec![0xE0 | (pcr_pid >> 8) as u8, pcr_pid as u8, 0xF0, 0x00];
        for (stream_type, pid, desc) in streams {
            body.extend_from_slice(&[
                *stream_type,
                0xE0 | (pid >> 8) as u8,
                *pid as u8,
                0xF0 | (desc.len() >> 8) as u8,
                desc.len() as u8,
            ]);
            body.extend_from_slice(desc);
        }
        section_ext(0x02, program, &body)
    }

    /// One 188-byte packet whose adaptation field carries a PCR (90 kHz
    /// base) and optionally the discontinuity indicator.
    pub fn pcr_packet(
        pid: u16,
        pusi: bool,
        cc: u8,
        pcr: u64,
        discontinuity: bool,
        payload: &[u8],
    ) -> Vec<u8> {
        assert!(payload.len() <= 176);
        let mut p = vec![
            0x47,
            (u8::from(pusi) << 6) | ((pid >> 8) as u8 & 0x1F),
            pid as u8,
            0x30 | (cc & 0x0F),
        ];
        let af_len = 183 - payload.len();
        p.push(af_len as u8);
        p.push(0x10 | if discontinuity { 0x80 } else { 0 });
        p.extend_from_slice(&[
            (pcr >> 25) as u8,
            (pcr >> 17) as u8,
            (pcr >> 9) as u8,
            (pcr >> 1) as u8,
            (((pcr & 1) as u8) << 7) | 0x7E,
            0x00,
        ]);
        p.extend(std::iter::repeat_n(0xFF, af_len - 7));
        p.extend_from_slice(payload);
        assert_eq!(p.len(), 188);
        p
    }

    /// A PES packet; `bounded` writes PES_packet_length (else 0).
    pub fn pes(
        stream_id: u8,
        pts: Option<u64>,
        dts: Option<u64>,
        payload: &[u8],
        bounded: bool,
    ) -> Vec<u8> {
        let mut opt = Vec::new();
        let flags = match (pts, dts) {
            (Some(p), Some(d)) => {
                opt.extend_from_slice(&encode_timestamp(3, p));
                opt.extend_from_slice(&encode_timestamp(1, d));
                0xC0
            }
            (Some(p), None) => {
                opt.extend_from_slice(&encode_timestamp(2, p));
                0x80
            }
            _ => 0x00,
        };
        let len = if bounded {
            3 + opt.len() + payload.len()
        } else {
            0
        };
        let mut v = vec![
            0,
            0,
            1,
            stream_id,
            (len >> 8) as u8,
            len as u8,
            0x80,
            flags,
            opt.len() as u8,
        ];
        v.extend_from_slice(&opt);
        v.extend_from_slice(payload);
        v
    }

    /// Writes a section or PES as transport packets.
    pub struct Muxer {
        pub out: Vec<u8>,
        cc: std::collections::HashMap<u16, u8>,
    }

    impl Muxer {
        pub fn new() -> Self {
            Self {
                out: Vec::new(),
                cc: Default::default(),
            }
        }

        fn next_cc(&mut self, pid: u16) -> u8 {
            let c = self.cc.entry(pid).or_insert(0);
            let v = *c;
            *c = (*c + 1) & 0x0F;
            v
        }

        pub fn psi(&mut self, pid: u16, section: &[u8]) {
            let mut payload = vec![0u8];
            payload.extend_from_slice(section);
            self.data(pid, &payload);
        }

        pub fn data(&mut self, pid: u16, data: &[u8]) {
            for (i, chunk) in data.chunks(184).enumerate() {
                let cc = self.next_cc(pid);
                self.out.extend(packet(pid, i == 0, cc, chunk));
            }
        }

        /// [`Muxer::data`] with a PCR in the first packet.
        pub fn data_with_pcr(&mut self, pid: u16, data: &[u8], pcr: u64, discontinuity: bool) {
            let first = data.len().min(176);
            let cc = self.next_cc(pid);
            self.out.extend(pcr_packet(
                pid,
                true,
                cc,
                pcr,
                discontinuity,
                &data[..first],
            ));
            for chunk in data[first..].chunks(184) {
                let cc = self.next_cc(pid);
                self.out.extend(packet(pid, false, cc, chunk));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::test_mux::*;
    use super::*;
    use crate::demux::test_util::{counting_reader, ffmpeg_sample, h264_aac_args, remove};
    use std::io::Cursor;
    use std::sync::atomic::Ordering;

    const VIDEO_PID: u16 = 0x100;
    const AUDIO_PID: u16 = 0x101;
    const T0: u64 = 900_000; // 10 s

    fn adts(len: usize) -> Vec<u8> {
        // AAC LC, 48 kHz, stereo, no CRC.
        let mut f = vec![
            0xFF,
            0xF1,
            0x4C,
            0x80 | ((len >> 11) as u8 & 0x03),
            (len >> 3) as u8,
            ((len as u8 & 0x07) << 5) | 0x1F,
            0xFC,
        ];
        f.extend((0..len - 7).map(|i| i as u8));
        f
    }

    fn idr_au() -> Vec<u8> {
        let mut v = vec![0, 0, 0, 1, 0x09, 0xF0, 0, 0, 0, 1, 0x65, 0x88];
        v.extend(std::iter::repeat_n(0x5A, 400));
        v
    }

    fn p_au() -> Vec<u8> {
        vec![0, 0, 0, 1, 0x09, 0x30, 0, 0, 0, 1, 0x41, 0x9A, 0x11, 0x22]
    }

    /// PAT, PMT (H.264 + AAC), an IDR, two ADTS frames, a P frame.
    fn synthetic_stream() -> Vec<u8> {
        let mut m = Muxer::new();
        m.out.extend(std::iter::repeat_n(0x00, 100)); // leading garbage
        m.psi(0, &pat(0x1000));
        let lang = vec![0x0A, 4, b'i', b't', b'a', 0];
        m.psi(
            0x1000,
            &pmt(
                VIDEO_PID,
                &[(0x1B, VIDEO_PID, vec![]), (0x0F, AUDIO_PID, lang)],
            ),
        );
        m.data(
            VIDEO_PID,
            &pes(0xE0, Some(T0 + 3600), Some(T0), &idr_au(), false),
        );
        let mut two = adts(100);
        two.extend(adts(120));
        m.data(AUDIO_PID, &pes(0xC0, Some(T0 + 900), None, &two, true));
        m.data(
            VIDEO_PID,
            &pes(0xE0, Some(T0 + 7200), Some(T0 + 3600), &p_au(), false),
        );
        m.out
    }

    fn collect(d: &mut dyn Demuxer) -> Vec<Packet> {
        let mut out = Vec::new();
        while let Some(p) = d.next_packet().unwrap() {
            out.push(p);
        }
        out
    }

    #[test]
    fn pat_pmt_and_crc() {
        let pat_s = pat(0x1000);
        assert_eq!(crc32_mpeg2(&pat_s), 0);
        assert_eq!(parse_pat(&pat_s), Some(vec![(1, 0x1000)]));
        let mut bad = pat_s.clone();
        bad[9] ^= 0x01;
        assert_eq!(parse_pat(&bad), None, "CRC mismatch");

        let pmt_s = pmt(
            VIDEO_PID,
            &[
                (0x24, VIDEO_PID, vec![]),
                (0x0F, 0x101, vec![0x0A, 4, b'e', b'n', b'g', 0]),
                (0x06, 0x102, vec![0x6A, 1, 0x00]),
                (0x06, 0x103, vec![0x05, 4, b'E', b'A', b'C', b'3']),
                (0x87, 0x104, vec![]),
                (0x81, 0x105, vec![]),
                (0x03, 0x106, vec![]),
                (0x06, 0x107, vec![0x59, 0]),
            ],
        );
        let streams = parse_pmt(&pmt_s).unwrap();
        assert_eq!(streams.len(), 8);
        assert_eq!(streams[1].lang, "eng");
        let kinds: Vec<Option<EsKind>> = streams.iter().map(|s| classify(s, false)).collect();
        assert_eq!(
            kinds,
            vec![
                Some(EsKind::Video(VideoCodec::Hevc)),
                Some(EsKind::Audio(AudioCodec::Aac)),
                Some(EsKind::Audio(AudioCodec::Ac3)),
                Some(EsKind::Audio(AudioCodec::Eac3)),
                Some(EsKind::Audio(AudioCodec::Eac3)),
                Some(EsKind::Audio(AudioCodec::Ac3)),
                Some(EsKind::Audio(AudioCodec::Mp3)),
                None, // DVB subtitles
            ]
        );
        assert_eq!(parse_pmt(&pat_s), None, "wrong table id");
    }

    /// DOVI video stream descriptor body: version 1.0, `profile`, level 6,
    /// rpu + el/bl flags, then the base layer PID when `bl` is absent.
    fn dovi_desc(profile: u8, bl: bool, base_pid: Option<u16>) -> Vec<u8> {
        let flags = 0b100 | if bl { 0b001 } else { 0b010 };
        let mut b = vec![0xB0, 0, 1, 0, profile << 1, (6 << 3) | flags];
        if let Some(pid) = base_pid {
            b.extend((pid << 3 | 0x7).to_be_bytes());
        }
        b.push(0x10); // bl compatibility id 1
        b[1] = (b.len() - 2) as u8;
        b
    }

    #[test]
    fn dolby_vision_descriptor() {
        let reg = [0x05, 4, b'D', b'O', b'V', b'I'];
        let streams = parse_pmt(&pmt(
            VIDEO_PID,
            &[
                // Profile 8.1 HEVC with its registration after the descriptor.
                (
                    0x24,
                    VIDEO_PID,
                    [dovi_desc(8, true, None), reg.to_vec()].concat(),
                ),
                // Profile 9 on H.264, unregistered but with a DV version byte.
                (0x1B, 0x110, dovi_desc(9, true, None)),
                // Not a DV version byte and no registration: someone else's 0xB0.
                (0x24, 0x111, vec![0xB0, 3, 7, 0, 8 << 1]),
                // Profile 7 enhancement layer depending on 0x112.
                (
                    0x06,
                    0x113,
                    [reg.to_vec(), dovi_desc(7, false, Some(0x112))].concat(),
                ),
                (0x24, 0x112, vec![]),
            ],
        ))
        .unwrap();
        let got: Vec<_> = streams
            .iter()
            .map(|s| (s.dovi_profile, s.dovi_base_pid))
            .collect();
        assert_eq!(
            got,
            vec![
                (Some(8), None),
                (Some(9), None),
                (None, None),
                (Some(7), Some(0x112)),
                (None, None),
            ]
        );
        assert_eq!(dovi_profile_for(&streams, VIDEO_PID), Some(8));
        assert_eq!(
            dovi_profile_for(&streams, 0x112),
            Some(7),
            "from the EL PID"
        );
        assert_eq!(dovi_profile_for(&streams, 0x111), None);
        assert!(
            !unsupported_video(&streams[3], false),
            "the EL is not a video failure"
        );

        // The track info carries it; a program-level registration counts too.
        for program_reg in [false, true] {
            let mut desc = dovi_desc(5, true, None);
            desc[2] = 0; // version byte no longer vouches for it
            let mut m = Muxer::new();
            m.psi(0, &pat(0x1000));
            let mut section = pmt(
                VIDEO_PID,
                &[(0x24, VIDEO_PID, desc), (0x0F, AUDIO_PID, vec![])],
            );
            if program_reg {
                // Splice the registration into program_info (after the
                // PCR PID), then fix the lengths and CRC.
                section.truncate(section.len() - 4);
                section.splice(12..12, reg);
                section[11] = reg.len() as u8;
                let len = section.len() + 4 - 3;
                section[1] = 0xB0 | (len >> 8) as u8;
                section[2] = len as u8;
                let crc = crc32_mpeg2(&section);
                section.extend(crc.to_be_bytes());
            }
            m.psi(0x1000, &section);
            frames_with_pcr(&mut m, T0, false);
            let d = TsDemuxer::open_reader(Box::new(Cursor::new(m.out))).unwrap();
            let v = d.info().video.clone().unwrap();
            assert_eq!(v.codec, VideoCodec::Hevc);
            assert_eq!(v.dolby_vision_profile, program_reg.then_some(5));
        }
    }

    #[test]
    fn pgs_stream_type_in_bdav_only() {
        let pmt_s = pmt(
            VIDEO_PID,
            &[(0x90, 0x1200, vec![0x0A, 4, b'e', b'n', b'g', 0])],
        );
        let streams = parse_pmt(&pmt_s).unwrap();
        assert_eq!(
            classify(&streams[0], true),
            Some(EsKind::Subtitle(SubtitleCodec::Pgs))
        );
        assert_eq!(classify(&streams[0], false), None);
    }

    #[test]
    fn m2ts_pgs_track_is_listed_and_demuxed() {
        const PGS_PID: u16 = 0x1200;
        let mut m = Muxer::new();
        m.psi(0, &pat(0x1000));
        let lang = vec![0x0A, 4, b'e', b'n', b'g', 0];
        m.psi(
            0x1000,
            &pmt(
                VIDEO_PID,
                &[(0x1B, VIDEO_PID, vec![]), (0x90, PGS_PID, lang)],
            ),
        );
        m.data(
            VIDEO_PID,
            &pes(0xE0, Some(T0 + 3600), Some(T0), &idr_au(), false),
        );
        // One PGS segment per PES (END segment), on private stream 1.
        let segment = [0x80, 0x00, 0x00];
        m.data(PGS_PID, &pes(0xBD, Some(T0 + 9000), None, &segment, true));
        m.data(
            VIDEO_PID,
            &pes(0xE0, Some(T0 + 7200), Some(T0 + 3600), &p_au(), false),
        );
        let mut m2ts = Vec::new();
        for p in m.out.chunks(188) {
            m2ts.extend_from_slice(&[0, 0, 0, 0]);
            m2ts.extend_from_slice(p);
        }

        let mut d = TsDemuxer::open_reader(Box::new(Cursor::new(m2ts))).unwrap();
        let subs = &d.info().subtitle_tracks;
        assert_eq!(subs.len(), 1);
        assert_eq!(subs[0].codec, SubtitleCodec::Pgs);
        assert_eq!(subs[0].track_id, u32::from(PGS_PID));
        assert_eq!(subs[0].lang, "eng");
        // Not selected: no subtitle packets.
        assert!(collect(&mut d)
            .iter()
            .all(|p| p.kind != TrackKind::Subtitle));

        d.select_subtitle_track(Some(u32::from(PGS_PID))).unwrap();
        d.seek(0.0).unwrap();
        let all = collect(&mut d);
        let sub: Vec<&Packet> = all
            .iter()
            .filter(|p| p.kind == TrackKind::Subtitle)
            .collect();
        assert_eq!(sub.len(), 1);
        assert_eq!(sub[0].data, segment);
        assert!((sub[0].pts_secs - 0.1).abs() < 1e-6, "{}", sub[0].pts_secs);
        assert!(d.select_subtitle_track(Some(7)).is_err());
        d.select_subtitle_track(None).unwrap();

        // Beside the chosen one, which is none.
        let read = |d: &mut TsDemuxer| {
            d.seek(0.0).unwrap();
            let subs = collect(d);
            subs.iter().filter(|p| p.data == segment).count()
        };
        assert_eq!(read(&mut d), 0);
        d.subtitles_beside(Some(u32::from(PGS_PID))).unwrap();
        assert_eq!(read(&mut d), 1);
        d.subtitles_beside(None).unwrap();
        assert_eq!(read(&mut d), 0);
        assert!(d.subtitles_beside(Some(7)).is_err());
    }

    #[test]
    fn dts_and_truehd_stream_types() {
        let pmt_s = pmt(
            VIDEO_PID,
            &[
                (0x06, 0x101, vec![0x7B, 0]),
                (0x06, 0x102, vec![0x05, 4, b'D', b'T', b'S', b'2']),
                (0x82, 0x103, vec![]),
                (0x83, 0x104, vec![]),
                (0x84, 0x105, vec![]),
                (0x86, 0x106, vec![]),
            ],
        );
        let streams = parse_pmt(&pmt_s).unwrap();
        let dts = Some(EsKind::Audio(AudioCodec::Unknown("dts".into())));
        let truehd = Some(EsKind::Audio(AudioCodec::Unknown("truehd".into())));
        let eac3 = Some(EsKind::Audio(AudioCodec::Eac3));
        let bdav: Vec<_> = streams.iter().map(|s| classify(s, true)).collect();
        assert_eq!(
            bdav,
            vec![
                dts.clone(),
                dts.clone(),
                dts.clone(),
                truehd,
                eac3,
                dts.clone()
            ]
        );
        // Outside BDAV the HDMV-only types are not trusted.
        let plain: Vec<_> = streams.iter().map(|s| classify(s, false)).collect();
        assert_eq!(plain, vec![dts.clone(), dts, None, None, None, None]);
        // Every one of them opens a native decoder.
        for kind in bdav.into_iter().flatten() {
            let EsKind::Audio(codec) = kind else {
                unreachable!()
            };
            let track = AudioTrackInfo {
                track_id: 1,
                codec,
                sample_rate: 48_000,
                channels: 6,
                extra_data: Vec::new(),
                duration_secs: 0.0,
                lang: String::new(),
                title: String::new(),
                default: false,
                forced: false,
                pcm_format: None,
            };
            assert!(
                crate::audio::AudioDecoder::new(&track).is_ok(),
                "{:?}",
                track.codec
            );
        }
    }

    /// ffmpeg writes DTS and TrueHD into a plain TS with the Blu-ray stream
    /// types and no descriptor.
    #[test]
    fn ffmpeg_dts_and_truehd_in_plain_ts() {
        for (encoder, codec) in [("dca", "dts"), ("truehd", "truehd")] {
            let args = [
                "-f",
                "lavfi",
                "-i",
                "testsrc=size=160x120:rate=25:duration=2",
                "-f",
                "lavfi",
                "-i",
                "sine=frequency=440:sample_rate=48000:duration=2",
                "-c:v",
                "libx264",
                "-pix_fmt",
                "yuv420p",
                "-c:a",
                encoder,
                "-strict",
                "-2",
                "-ac",
                "2",
                "-f",
                "mpegts",
            ];
            let Some(path) = ffmpeg_sample(&format!("{codec}_plain.ts"), &args) else {
                continue;
            };
            let mut d = TsDemuxer::open(&path).unwrap();
            let tracks = d.info().audio_tracks.clone();
            assert_eq!(tracks.len(), 1, "{codec}");
            assert_eq!(tracks[0].codec, AudioCodec::Unknown(codec.into()));
            assert_eq!((tracks[0].sample_rate, tracks[0].channels), (48_000, 2));
            let mut decoder = crate::audio::AudioDecoder::new(&tracks[0]).unwrap();
            let peak = collect(&mut d)
                .iter()
                .filter(|p| p.kind == TrackKind::Audio)
                .flat_map(|p| decoder.decode(p).unwrap())
                .flat_map(|f| f.samples)
                .fold(0.0f32, |peak, s| peak.max(s.abs()));
            assert!(peak > 0.05, "{codec}: peak {peak}");
            remove(&path);
        }
    }

    /// Other data under the same stream types is no audio track, and its
    /// timestamps do not move the timeline.
    #[test]
    fn unproven_stream_types_without_sound_are_ignored() {
        for stream_type in [0x82, 0x83, 0x85, 0x86] {
            let mut m = Muxer::new();
            m.psi(0, &pat(0x1000));
            m.psi(
                0x1000,
                &pmt(
                    VIDEO_PID,
                    &[
                        (0x1B, VIDEO_PID, vec![]),
                        (stream_type, 0x103, vec![]),
                        (0x0F, AUDIO_PID, vec![]),
                    ],
                ),
            );
            m.data(
                0x103,
                &pes(0xBD, Some(T0 - 90_000), None, &[0x5A; 400], true),
            );
            m.data(VIDEO_PID, &pes(0xE0, Some(T0), None, &idr_au(), false));
            m.data(AUDIO_PID, &pes(0xC0, Some(T0), None, &adts(100), true));
            m.data(VIDEO_PID, &pes(0xE0, Some(T0 + 3600), None, &p_au(), false));
            let mut d = TsDemuxer::open_reader(Box::new(Cursor::new(m.out.clone()))).unwrap();
            let pids: Vec<u32> = d.info().audio_tracks.iter().map(|t| t.track_id).collect();
            assert_eq!(pids, [u32::from(AUDIO_PID)], "{stream_type:#x}");
            assert_eq!(d.info().audio.as_ref().unwrap().codec, AudioCodec::Aac);
            assert_eq!(d.first_timestamp(), Some(T0));
            assert!(collect(&mut d).iter().any(|p| p.kind == TrackKind::Audio));

            // Nothing else in the program: nothing to play.
            let mut m = Muxer::new();
            m.psi(0, &pat(0x1000));
            m.psi(0x1000, &pmt(0x103, &[(stream_type, 0x103, vec![])]));
            m.data(0x103, &pes(0xBD, Some(T0), None, &[0x5A; 400], true));
            let e = TsDemuxer::open_reader(Box::new(Cursor::new(m.out.clone())))
                .err()
                .unwrap();
            assert!(matches!(e, PlayerError::UnsupportedCodec(_)), "{e}");
        }
    }

    #[test]
    fn sections_span_packets() {
        let streams: Vec<(u8, u16, Vec<u8>)> = (0..40).map(|i| (0x0F, 0x200 + i, vec![])).collect();
        let pmt_s = pmt(0x200, &streams);
        assert!(pmt_s.len() > 184);
        let mut m = Muxer::new();
        m.psi(0x1000, &pmt_s);
        let mut sb = SectionBuf::default();
        let mut got = None;
        for p in m.out.chunks(188) {
            let p = parse_ts_packet(p).unwrap();
            got = got.or(sb.feed(p.pusi, p.payload).pop());
        }
        assert_eq!(parse_pmt(&got.unwrap()).unwrap().len(), 40);

        // One ends in the packet that the next begins in, two are in it whole.
        let (small, tiny) = (pat(0x1000), pat(0x1001));
        let rest = &pmt_s[150..];
        let mut last = vec![rest.len() as u8];
        last.extend([rest, &small, &tiny, &[0xFF; 9]].concat());
        let mut sb = SectionBuf::default();
        assert!(sb.feed(true, &[&[0], &pmt_s[..150]].concat()).is_empty());
        assert_eq!(sb.feed(true, &last), [pmt_s.clone(), small.clone(), tiny]);
        assert!(sb.feed(false, &small).is_empty(), "nothing had begun");
        // One that is only announced is not in force.
        let mut next = small;
        let body = next.len() - 4;
        next[5] &= !1;
        let crc = crc32_mpeg2(&next[..body]);
        next.splice(body.., crc.to_be_bytes());
        assert_eq!(parse_pat(&next), None);
    }

    #[test]
    fn pes_header_and_timestamps() {
        let pts = (1u64 << 32) + 0x1234_5678;
        let dts = pts - 3003;
        let p = pes(0xE0, Some(pts), Some(dts), b"abc", false);
        let h = parse_pes_header(&p).unwrap();
        assert_eq!((h.pts, h.dts), (Some(pts), Some(dts)));
        assert_eq!((h.stream_id, h.packet_length), (0xE0, 0));
        assert_eq!(&p[h.payload_offset..], b"abc");
        let p = pes(0xC0, Some(TS_MASK), None, b"x", true);
        let h = parse_pes_header(&p).unwrap();
        assert_eq!((h.pts, h.dts, h.packet_length), (Some(TS_MASK), None, 9));
        assert!(parse_pes_header(&[0, 0, 2, 0xE0, 0, 0]).is_none());
        let (h, payload) = split_pes(pes(0xC0, None, None, b"hello", true)).unwrap();
        assert_eq!((h.pts, payload.as_slice()), (None, &b"hello"[..]));
    }

    /// Feeds payloads as the packets of a stream.
    #[allow(clippy::type_complexity)]
    fn feeder() -> impl FnMut(&mut PesAssembler, u16, bool, &[u8], &mut Vec<(u16, PesPacket)>) {
        let mut count = 0u8;
        move |asm, pid, pusi, payload, out| {
            count = count.wrapping_add(1);
            let packet = TsPacket {
                pid,
                pusi,
                payload,
                pcr: None,
                pcr_ext: 0,
                discontinuity: false,
                counter: count & 0x0F,
            };
            asm.feed(&packet, out);
        }
    }

    #[test]
    fn assembler_strips_the_header_and_sizes_buffers_from_the_last_pes() {
        let mut asm = PesAssembler::default();
        let mut feed = feeder();
        let mut out = Vec::new();
        let big = vec![7u8; 60_000];
        let first = pes(0xE0, Some(9000), Some(9000), &big, false);
        // Cut into transport-sized payloads.
        for (k, chunk) in first.chunks(184).enumerate() {
            feed(&mut asm, 0x100, k == 0, chunk, &mut out);
        }
        assert!(out.is_empty(), "an unbounded PES waits for the next start");
        let second = pes(0xE0, Some(12_000), Some(12_000), b"tiny", false);
        feed(&mut asm, 0x100, true, &second, &mut out);
        let (pid, done) = out.pop().unwrap();
        assert_eq!(pid, 0x100);
        // Parsed from the first packet: no header bytes left in the data.
        let h = done.header.expect("header parsed up front");
        assert_eq!((h.pts, h.dts), (Some(9000), Some(9000)));
        assert_eq!(done.data, big);
        assert!(done.data.capacity() <= big.len() + big.len() / 4 + 4096);
        // The next PES reserves room for a frame like the last one.
        assert!(asm.pending(0x100).unwrap().data.capacity() >= big.len());
        asm.flush(&mut out);
        let (_, tiny) = out.pop().unwrap();
        assert_eq!(tiny.data, b"tiny");
        assert!(tiny.data.capacity() <= 4 + 1 + 4096, "slack is shrunk away");
        let (h, payload) = tiny.into_parts().unwrap();
        assert_eq!((h.pts, payload.as_slice()), (Some(12_000), &b"tiny"[..]));
    }

    #[test]
    fn assembler_bounded_pes_completes_and_header_split_falls_back_to_raw() {
        let mut asm = PesAssembler::default();
        let mut feed = feeder();
        let mut out = Vec::new();
        let p = pes(0xC0, Some(500), None, b"hello world", true);
        feed(&mut asm, 0x101, true, &p, &mut out);
        let (_, done) = out.pop().expect("bounded PES completes by itself");
        assert_eq!(done.into_parts().unwrap().1, b"hello world");
        // A header cut across two payloads is parsed once the PES is whole.
        let p = pes(0xC0, Some(500), None, b"hello world", true);
        feed(&mut asm, 0x101, true, &p[..8], &mut out);
        assert!(out.is_empty());
        feed(&mut asm, 0x101, false, &p[8..], &mut out);
        let (_, done) = out.pop().unwrap();
        assert!(done.header.is_none());
        let (h, payload) = done.into_parts().unwrap();
        assert_eq!(
            (h.pts, payload.as_slice()),
            (Some(500), &b"hello world"[..])
        );
        // A continuation without a start is ignored.
        feed(&mut asm, 0x102, false, b"stray", &mut out);
        assert!(out.is_empty() && asm.pending(0x102).is_none());
    }

    #[test]
    fn keyframe_scan_stops_at_the_first_picture_slice() {
        let sc = [0u8, 0, 0, 1];
        let au = |nals: &[&[u8]]| {
            let mut v = Vec::new();
            for n in nals {
                v.extend_from_slice(&sc);
                v.extend_from_slice(n);
            }
            v
        };
        let junk = [0x65u8; 64];
        // AUD, SPS, then a non-IDR slice followed by (bogus) IDR bytes.
        assert!(!is_keyframe(
            &VideoCodec::H264,
            &au(&[&[0x09, 0xF0], &[0x67, 1, 2], &[0x41, 1], &junk])
        ));
        assert!(is_keyframe(
            &VideoCodec::H264,
            &au(&[&[0x09, 0xF0], &[0x67, 1, 2], &[0x65, 1]])
        ));
        // Recovery point SEI (payload type 6) before a non-IDR slice.
        assert!(is_keyframe(
            &VideoCodec::H264,
            &au(&[&[0x06, 0x06, 1, 0x80], &[0x41, 1]])
        ));
        // The same behind a buffering period (0) and picture timing (1), the
        // first with an emulation prevention byte its size does not count.
        let sei = |last: u8| {
            let mut n = vec![0x06, 0, 4, 0, 0, 3, 1, 9, 1, 2, 6, 6];
            n.extend([last, 1, 0x84, 0x80]);
            n
        };
        assert!(is_keyframe(
            &VideoCodec::H264,
            &au(&[&[0x67, 1, 2], &sei(6), &[0x41, 1]])
        ));
        // The bytes of other messages are not taken for a type.
        assert!(!is_keyframe(
            &VideoCodec::H264,
            &au(&[&[0x67, 1, 2], &sei(5), &[0x41, 1]])
        ));
        // HEVC: IDR_W_RADL (19) is a keyframe, TRAIL_R (1) is not.
        assert!(is_keyframe(
            &VideoCodec::Hevc,
            &au(&[&[0x40, 1], &[19 << 1, 1, 0xAA]])
        ));
        assert!(!is_keyframe(
            &VideoCodec::Hevc,
            &au(&[&[0x40, 1], &[1 << 1, 1, 0xAA]])
        ));
        assert!(!is_keyframe(&VideoCodec::H264, &[]));
        // Three-byte start codes and trailing zeros.
        assert!(is_keyframe(&VideoCodec::H264, &[0, 0, 1, 0x65, 9, 0, 0, 0]));
    }

    #[test]
    fn clock_unwraps_across_the_wrap() {
        let start = TS_MASK - 90_000; // one second before the wrap
        let mut c = TsClock::new(start, 5.0);
        assert_eq!(c.secs(start), 5.0);
        assert!((c.secs(TS_MASK) - 6.0).abs() < 1e-4);
        assert!((c.secs(89_999) - 7.0).abs() < 1e-4, "wrapped");
        assert!((c.secs(180_000) - 8.0).abs() < 1e-4);
        // B-frame-style small step back stays on the same epoch.
        assert!((c.secs(176_400) - 7.96).abs() < 1e-4);
        assert!((c.peek_secs(start - 90_000) - 4.0).abs() < 1e-4 || c.peek_secs(start) > 0.0);
        assert_eq!(wrap_delta(10, TS_MASK), 11);
        assert_eq!(wrap_delta(TS_MASK, 10), -11);
        assert_eq!(
            earliest([5u64, TS_MASK - 5, 7].into_iter()),
            Some(TS_MASK - 5)
        );
        let mut c = TsClock::new(1000, 0.0);
        c.expect_near(3600.0);
        assert!((c.secs(1000 + 3600 * 90_000) - 3600.0).abs() < 1e-6);
    }

    #[test]
    fn adts_and_mpeg_audio_headers() {
        let f = adts(100);
        let h = parse_adts_header(&f).unwrap();
        assert_eq!(
            h,
            AudioFrameHeader {
                object_type: 2,
                sample_rate: 48000,
                channels: 2,
                header_len: 7,
                frame_len: 100,
                samples: 1024,
            }
        );
        assert_eq!(
            super::super::make_aac_config(h.object_type, h.sample_rate, h.channels),
            vec![0x11, 0x90]
        );
        let mut crc = f.clone();
        crc[1] = 0xF0;
        assert_eq!(parse_adts_header(&crc).unwrap().header_len, 9);
        assert!(
            parse_adts_header(&[0xFF, 0xF1, 0x7C, 0x80, 0, 0, 0]).is_none(),
            "bad rate"
        );
        assert!(
            parse_adts_header(&[0xFF, 0xFB, 0x90, 0x64, 0, 0, 0]).is_none(),
            "MP3 sync"
        );

        // MPEG-1 Layer III, 128 kbit/s, 44.1 kHz, joint stereo.
        let h = parse_mpeg_audio_header(&[0xFF, 0xFB, 0x90, 0x64]).unwrap();
        assert_eq!(
            (h.sample_rate, h.channels, h.frame_len, h.samples),
            (44100, 2, 417, 1152)
        );
        // MPEG-2 Layer III, 64 kbit/s, 22.05 kHz, mono.
        let h = parse_mpeg_audio_header(&[0xFF, 0xF3, 0x80, 0xC0]).unwrap();
        assert_eq!(
            (h.sample_rate, h.channels, h.frame_len, h.samples),
            (22050, 1, 208, 576)
        );
        assert!(parse_mpeg_audio_header(&[0xFF, 0xFB, 0xF0, 0x64]).is_none());

        // AC-3 48 kHz 3/2 + LFE: acmod 7 has cmixlev and surmixlev before lfeon.
        let ac3 = [0x0B, 0x77, 0, 0, 0x04, 0x40, 0xE1, 0x00];
        let format = sound::format(Framing::Dolby, &AudioCodec::Ac3, &ac3).unwrap();
        assert_eq!((format.rate, format.channels), (48000, 6));
    }

    #[test]
    fn keyframes_and_sync() {
        assert!(is_keyframe(&VideoCodec::H264, &idr_au()));
        assert!(!is_keyframe(&VideoCodec::H264, &p_au()));
        // Recovery point SEI (payload type 6) marks an open-GOP entry point.
        assert!(is_keyframe(
            &VideoCodec::H264,
            &[0, 0, 1, 0x06, 0x06, 0x01, 0x80, 0, 0, 1, 0x01, 0x80]
        ));
        // HEVC CRA (21) and IDR_W_RADL (19); TRAIL_R (1) is not.
        assert!(is_keyframe(&VideoCodec::Hevc, &[0, 0, 1, 21 << 1, 1, 0xAF]));
        assert!(is_keyframe(&VideoCodec::Hevc, &[0, 0, 1, 19 << 1, 1, 0xAF]));
        assert!(!is_keyframe(&VideoCodec::Hevc, &[0, 0, 1, 1 << 1, 1, 0xAF]));
        // VC-1: an entry point before the picture; MPEG-4: an I-VOP.
        let vc1 = VideoCodec::Unknown("vc1".into());
        assert!(is_keyframe(
            &vc1,
            &[0, 0, 1, 0x0F, 0xC0, 0, 0, 1, 0x0E, 1, 0, 0, 1, 0x0D, 1]
        ));
        assert!(is_keyframe(&vc1, &[0, 0, 1, 0x0E, 1, 0, 0, 1, 0x0D, 1]));
        assert!(!is_keyframe(&vc1, &[0, 0, 1, 0x0D, 0x61, 0, 0, 1, 0x0E, 1]));
        let mpeg4 = VideoCodec::Unknown("mpeg4".into());
        assert!(is_keyframe(
            &mpeg4,
            &[0, 0, 1, 0x20, 8, 0, 0, 1, 0xB6, 0x10, 1]
        ));
        assert!(!is_keyframe(&mpeg4, &[0, 0, 1, 0xB6, 0x50, 1]));

        let s = synthetic_stream();
        assert_eq!(find_sync(&s), Some((100, 188, 0)));
        let mut m2ts = Vec::new();
        for p in s[100..].chunks(188) {
            m2ts.extend_from_slice(&[0x12, 0x34, 0x56, 0x78]);
            m2ts.extend_from_slice(p);
        }
        assert_eq!(find_sync(&m2ts), Some((0, 192, 4)));
        assert_eq!(find_sync(&[0u8; 1000]), None);
    }

    fn check_synthetic(d: &mut TsDemuxer) {
        let info = d.info().clone();
        assert_eq!(info.audio_tracks[0].lang, "ita");
        assert!(info.audio_tracks[0].default);
        let v = info.video.as_ref().unwrap();
        assert_eq!(
            (v.track_id, v.codec.clone(), v.nal_length_size),
            (0x100, VideoCodec::H264, 0)
        );
        let a = info.audio.as_ref().unwrap();
        assert_eq!((a.track_id, a.codec.clone()), (0x101, AudioCodec::Aac));
        assert_eq!(
            (a.sample_rate, a.channels, a.extra_data.clone()),
            (48000, 2, vec![0x11, 0x90])
        );
        assert_eq!(d.first_timestamp(), Some(T0));

        let all = collect(d);
        let video: Vec<&Packet> = all.iter().filter(|p| p.kind == TrackKind::Video).collect();
        let audio: Vec<&Packet> = all.iter().filter(|p| p.kind == TrackKind::Audio).collect();
        assert_eq!(video.len(), 2);
        assert!(video[0].is_keyframe && !video[1].is_keyframe);
        assert_eq!(video[0].data, idr_au());
        assert!((video[0].pts_secs - 0.04).abs() < 1e-9 && video[0].dts_secs == 0.0);
        assert!((video[1].pts_secs - 0.08).abs() < 1e-9);
        assert_eq!(audio.len(), 2);
        assert_eq!(
            audio[0].data,
            adts(100)[7..].to_vec(),
            "ADTS header stripped"
        );
        assert_eq!(audio[1].data.len(), 113);
        assert!((audio[0].pts_secs - 0.01).abs() < 1e-9);
        assert!((audio[1].pts_secs - (0.01 + 1024.0 / 48000.0)).abs() < 1e-9);
        assert!((audio[0].duration_secs - 1024.0 / 48000.0).abs() < 1e-12);
    }

    #[test]
    fn synthetic_stream_demux() {
        let s = synthetic_stream();
        let mut d = TsDemuxer::open_reader(Box::new(Cursor::new(s.clone()))).unwrap();
        check_synthetic(&mut d);
        d.seek(0.0).unwrap();
        check_synthetic(&mut d);

        // BDAV / M2TS packets.
        let mut m2ts = Vec::new();
        for p in s[100..].chunks(188) {
            m2ts.extend_from_slice(&[0, 0, 0, 0]);
            m2ts.extend_from_slice(p);
        }
        check_synthetic(&mut TsDemuxer::open_reader(Box::new(Cursor::new(m2ts))).unwrap());

        // Junk between packets: sync is recovered without losing a packet.
        let cut = s.len() - 188;
        let mut junk = s[..cut].to_vec();
        junk.extend_from_slice(&[1, 2, 3, 4, 5, 6, 7, 8, 9, 10]);
        junk.extend_from_slice(&s[cut..]);
        let mut d = TsDemuxer::open_reader(Box::new(Cursor::new(junk))).unwrap();
        check_synthetic(&mut d);
    }

    #[test]
    fn pcr_and_discontinuity_flags_are_parsed() {
        let pcr = (1u64 << 32) + 12_345;
        let raw = pcr_packet(0x100, true, 0, pcr, true, b"xyz");
        let p = parse_ts_packet(&raw).unwrap();
        assert_eq!(p.pcr, Some(pcr));
        assert_eq!(p.pcr_ext, 0);
        assert!(p.discontinuity);
        assert_eq!(p.payload, b"xyz");
        let raw = pcr_packet(0x100, false, 0, 7, false, &[]);
        let p = parse_ts_packet(&raw).unwrap();
        assert_eq!((p.pcr, p.discontinuity), (Some(7), false));
        let raw = packet(0x100, true, 0, b"abc");
        let plain = parse_ts_packet(&raw).unwrap();
        assert_eq!((plain.pcr, plain.discontinuity), (None, false));

        let pmt_s = pmt_program(7, 0x1234, &[(0x1B, 0x1234, vec![])]);
        let s = parse_pmt_section(&pmt_s).unwrap();
        assert_eq!((s.program_number, s.pcr_pid), (7, Some(0x1234)));
        let s = parse_pmt_section(&pmt(0x1FFF, &[(0x1B, 0x100, vec![])])).unwrap();
        assert_eq!(s.pcr_pid, None, "0x1FFF: no PCR");
    }

    /// Program 1 is unplayable (MPEG-2 video only, or nothing at all); program
    /// 2 holds H.264 + AAC on other PIDs.
    fn two_program_stream(program1: &[(u8, u16, Vec<u8>)], shared_pmt_pid: bool) -> Vec<u8> {
        let pmt2_pid = if shared_pmt_pid { 0x1000 } else { 0x1010 };
        let mut m = Muxer::new();
        m.psi(0, &pat_programs(&[(1, 0x1000), (2, pmt2_pid)]));
        m.psi(0x1000, &pmt_program(1, 0x0200, program1));
        m.psi(
            pmt2_pid,
            &pmt_program(2, 0x300, &[(0x1B, 0x300, vec![]), (0x0F, 0x301, vec![])]),
        );
        // Program 1's MPEG-2 video PID carries junk.
        m.data(0x200, &pes(0xE0, Some(T0), None, &[0u8; 300], false));
        m.data(
            0x300,
            &pes(0xE0, Some(T0 + 3600), Some(T0), &idr_au(), false),
        );
        m.data(0x301, &pes(0xC0, Some(T0 + 900), None, &adts(100), true));
        m.data(
            0x300,
            &pes(0xE0, Some(T0 + 7200), Some(T0 + 3600), &p_au(), false),
        );
        m.out
    }

    #[test]
    fn multi_program_pat_picks_the_playable_program() {
        for (program1, shared) in [
            (vec![(0x01u8, 0x200u16, vec![])], false),
            (vec![], false),
            (vec![(0x01, 0x200, vec![])], true),
        ] {
            let s = two_program_stream(&program1, shared);
            let mut d = TsDemuxer::open_reader(Box::new(Cursor::new(s))).unwrap();
            let info = d.info().clone();
            assert_eq!(info.video.as_ref().unwrap().track_id, 0x300);
            assert_eq!(info.audio.as_ref().unwrap().track_id, 0x301);
            assert_eq!(d.pcr_pid(), Some(0x300));
            let all = collect(&mut d);
            assert_eq!(all.iter().filter(|p| p.kind == TrackKind::Video).count(), 2);
            assert!(all.iter().all(|p| p.track_id != 0x200));
        }

        // Audio-only program 1, video program 2: video wins.
        let s = two_program_stream(&[(0x0F, 0x301, vec![])], false);
        let d = TsDemuxer::open_reader(Box::new(Cursor::new(s))).unwrap();
        assert_eq!(d.info().video.as_ref().unwrap().track_id, 0x300);

        // No program has a video elementary stream: the first with audio.
        let mut m = Muxer::new();
        m.psi(0, &pat_programs(&[(1, 0x1000), (2, 0x1010), (3, 0x1020)]));
        m.psi(0x1000, &pmt_program(1, 0x200, &[]));
        m.psi(0x1010, &pmt_program(2, 0x301, &[(0x0F, 0x301, vec![])]));
        m.psi(0x1020, &pmt_program(3, 0x302, &[(0x0F, 0x302, vec![])]));
        m.data(0x301, &pes(0xC0, Some(T0), None, &adts(100), true));
        m.data(0x302, &pes(0xC0, Some(T0), None, &adts(100), true));
        let d = TsDemuxer::open_reader(Box::new(Cursor::new(m.out))).unwrap();
        assert!(d.info().video.is_none());
        assert_eq!(d.info().audio.as_ref().unwrap().track_id, 0x301);

        // Only unsupported video and audio-only programs: the video program
        // wins and fails clearly rather than playing a radio program.
        let mut m = Muxer::new();
        m.psi(0, &pat_programs(&[(1, 0x1000), (2, 0x1010)]));
        m.psi(0x1000, &pmt_program(1, 0x200, &[(0x01, 0x200, vec![])]));
        m.psi(0x1010, &pmt_program(2, 0x301, &[(0x0F, 0x301, vec![])]));
        m.data(0x301, &pes(0xC0, Some(T0), None, &adts(100), true));
        let e = TsDemuxer::open_reader(Box::new(Cursor::new(m.out))).unwrap_err();
        assert!(matches!(e, PlayerError::UnsupportedCodec(_)), "{e}");
        assert!(e.to_string().contains("0x01"), "{e}");

        // No playable program at all: still the clear error.
        let mut m = Muxer::new();
        m.psi(0, &pat_programs(&[(1, 0x1000), (2, 0x1010)]));
        m.psi(0x1000, &pmt_program(1, 0x200, &[(0x01, 0x200, vec![])]));
        m.psi(0x1010, &pmt_program(2, 0x201, &[]));
        let e = TsDemuxer::open_reader(Box::new(Cursor::new(m.out))).unwrap_err();
        assert!(matches!(e, PlayerError::UnsupportedCodec(_)), "{e}");
        assert!(e.to_string().contains("0x01"), "{e}");
    }

    /// Five H.264 frames at 25 fps from `base`, each PES starting with a PCR
    /// 100 ms behind its DTS; the first PCR optionally flagged as a
    /// discontinuity.
    fn frames_with_pcr(m: &mut Muxer, base: u64, flag_first: bool) {
        for i in 0..5u64 {
            let dts = base + i * 3600;
            let au = if i == 0 { idr_au() } else { p_au() };
            m.data_with_pcr(
                VIDEO_PID,
                &pes(0xE0, Some(dts + 3600), Some(dts), &au, false),
                dts - 9000,
                flag_first && i == 0,
            );
            let pts = dts + 900;
            m.data(AUDIO_PID, &pes(0xC0, Some(pts), None, &adts(100), true));
        }
    }

    #[test]
    fn pcr_discontinuity_keeps_timestamps_continuous() {
        // 10 hours later (and once backwards) on the new time base.
        for (jump_to, flagged) in [
            (T0 + 3_240_000_000, true),
            (T0 + 3_240_000_000, false),
            (90_000, true),
        ] {
            let mut m = Muxer::new();
            m.psi(0, &pat(0x1000));
            m.psi(
                0x1000,
                &pmt(
                    VIDEO_PID,
                    &[(0x1B, VIDEO_PID, vec![]), (0x0F, AUDIO_PID, vec![])],
                ),
            );
            frames_with_pcr(&mut m, T0, false);
            frames_with_pcr(&mut m, jump_to, flagged);
            let s = m.out;
            let mut d = TsDemuxer::open_reader(Box::new(Cursor::new(s))).unwrap();
            let all = collect(&mut d);
            let dts: Vec<f64> = all
                .iter()
                .filter(|p| p.kind == TrackKind::Video)
                .map(|p| p.dts_secs)
                .collect();
            assert_eq!(dts.len(), 10);
            for (i, w) in dts.windows(2).enumerate() {
                assert!(
                    (w[1] - w[0] - 0.04).abs() < 1e-6,
                    "frame {i}: {:?} (jump to {jump_to}, flagged {flagged})",
                    dts
                );
            }
            let audio: Vec<f64> = all
                .iter()
                .filter(|p| p.kind == TrackKind::Audio)
                .map(|p| p.pts_secs)
                .collect();
            assert_eq!(audio.len(), 10);
            assert!(
                audio.windows(2).all(|w| w[1] > w[0] && w[1] - w[0] < 0.1),
                "{audio:?}"
            );
            // Audio stays 10 ms after its video frame across the jump.
            assert!((audio[5] - dts[5] - 0.01).abs() < 1e-6, "{audio:?} {dts:?}");

            // A seek restores the first time base.
            d.seek(0.0).unwrap();
            let again = collect(&mut d);
            assert_eq!(
                again
                    .iter()
                    .filter(|p| p.kind == TrackKind::Video)
                    .map(|p| p.dts_secs)
                    .collect::<Vec<_>>(),
                dts
            );
        }
    }

    #[test]
    fn small_flagged_pcr_step_keeps_the_clock() {
        // A discontinuity flag without a real jump changes nothing.
        let mut m = Muxer::new();
        m.psi(0, &pat(0x1000));
        m.psi(0x1000, &pmt(VIDEO_PID, &[(0x1B, VIDEO_PID, vec![])]));
        frames_with_pcr(&mut m, T0, false);
        frames_with_pcr(&mut m, T0 + 5 * 3600, true);
        let mut d = TsDemuxer::open_reader(Box::new(Cursor::new(m.out))).unwrap();
        let dts: Vec<f64> = collect(&mut d)
            .iter()
            .filter(|p| p.kind == TrackKind::Video)
            .map(|p| p.dts_secs)
            .collect();
        let want: Vec<f64> = (0..10).map(|i| f64::from(i) * 0.04).collect();
        assert_eq!(dts.len(), 10);
        assert!(
            dts.iter().zip(&want).all(|(a, b)| (a - b).abs() < 1e-9),
            "{dts:?}"
        );
    }

    #[test]
    fn rejects_non_ts_and_unsupported() {
        let e = TsDemuxer::open_reader(Box::new(Cursor::new(vec![0u8; 4096]))).unwrap_err();
        assert!(e.to_string().contains("sync"), "{e}");
        let mut m = Muxer::new();
        m.psi(0, &pat(0x1000));
        m.psi(0x1000, &pmt(0x100, &[(0x01, 0x100, vec![])])); // MPEG-1 video
        let e = TsDemuxer::open_reader(Box::new(Cursor::new(m.out))).unwrap_err();
        assert!(matches!(e, PlayerError::UnsupportedCodec(_)), "{e}");
        assert!(e.to_string().contains("0x01"), "{e}");
        let mut m = Muxer::new();
        m.data(0x100, &[0u8; 400]);
        let e = TsDemuxer::open_reader(Box::new(Cursor::new(m.out))).unwrap_err();
        assert!(e.to_string().contains("program association"), "{e}");
    }

    /// Unsupported video (MPEG-1, Dirac, AVS, AV1-in-TS) with AC-3 audio
    /// must not open as an audio-only session: the video codec is unsupported.
    #[test]
    fn unsupported_video_with_ac3_is_unsupported_not_audio_only() {
        for (video_type, reg) in [
            (0x01u8, None),
            (0x42, None),
            (0xD1, None),
            (0x06, Some(*b"AV01")),
        ] {
            let mut desc = Vec::new();
            if let Some(r) = reg {
                desc.extend_from_slice(&[0x05, 4]);
                desc.extend_from_slice(&r);
            }
            let mut m = Muxer::new();
            m.psi(0, &pat(0x1000));
            m.psi(
                0x1000,
                &pmt(0x100, &[(video_type, 0x100, desc), (0x81, 0x101, vec![])]),
            );
            m.data(0x100, &pes(0xE0, Some(T0), None, &[0u8; 300], false));
            m.data(0x101, &pes(0xBD, Some(T0), None, &[0u8; 100], true));
            let e = TsDemuxer::open_reader(Box::new(Cursor::new(m.out))).unwrap_err();
            assert!(matches!(e, PlayerError::UnsupportedCodec(_)), "{e}");
            assert!(e.to_string().contains(&format!("{video_type:#04x}")), "{e}");
        }

        // Supported video beside an unsupported one still plays.
        let mut m = Muxer::new();
        m.psi(0, &pat(0x1000));
        m.psi(
            0x1000,
            &pmt(
                0x100,
                &[
                    (0x01, 0x200, vec![]),
                    (0x1B, 0x100, vec![]),
                    (0x81, 0x101, vec![]),
                ],
            ),
        );
        m.data(
            0x100,
            &pes(0xE0, Some(T0 + 3600), Some(T0), &idr_au(), false),
        );
        let d = TsDemuxer::open_reader(Box::new(Cursor::new(m.out))).unwrap();
        assert_eq!(d.info().video.as_ref().unwrap().track_id, 0x100);
    }

    /// `(pts, data)` of video packets.
    fn video_of(all: &[Packet]) -> Vec<(f64, Vec<u8>)> {
        all.iter()
            .filter(|p| p.kind == TrackKind::Video)
            .map(|p| (p.pts_secs, p.data.clone()))
            .collect()
    }

    pub(crate) fn check_h264_aac(d: &mut dyn Demuxer, secs: f64, frames: usize) -> Vec<Packet> {
        let info = d.info().clone();
        let v = info.video.as_ref().expect("video");
        assert_eq!(v.codec, VideoCodec::H264);
        assert_eq!((v.width, v.height), (160, 120));
        assert_eq!((v.nal_length_size, v.extra_data.len()), (0, 0));
        assert!((v.fps - 25.0).abs() < 0.01, "fps {}", v.fps);
        let a = info.audio.as_ref().expect("audio");
        assert_eq!(
            (a.codec.clone(), a.sample_rate, a.channels),
            (AudioCodec::Aac, 48000, 2)
        );
        assert_eq!(a.extra_data, vec![0x11, 0x90]);
        assert!(
            (info.duration_secs - secs).abs() < 0.1,
            "duration {}",
            info.duration_secs
        );

        let all = collect(d);
        let video: Vec<&Packet> = all.iter().filter(|p| p.kind == TrackKind::Video).collect();
        assert_eq!(video.len(), frames);
        assert!(video[0].is_keyframe);
        assert_eq!(
            video.iter().filter(|p| p.is_keyframe).count(),
            frames / 10,
            "GOP 10"
        );
        assert!(
            video.windows(2).all(|w| w[1].dts_secs > w[0].dts_secs),
            "dts increase"
        );
        let mut pts: Vec<f64> = video.iter().map(|p| p.pts_secs).collect();
        pts.sort_by(f64::total_cmp);
        assert!(pts[0] >= 0.0 && pts[0] < 0.2, "first pts {}", pts[0]);
        for w in pts.windows(2) {
            assert!((w[1] - w[0] - 0.04).abs() < 0.002, "frame spacing {:?}", w);
        }
        let audio: Vec<&Packet> = all.iter().filter(|p| p.kind == TrackKind::Audio).collect();
        let expect = (secs * 48000.0 / 1024.0) as usize;
        assert!(
            audio.len() + 3 >= expect,
            "audio packets {} of ~{expect}",
            audio.len()
        );
        for w in audio.windows(2) {
            assert!((w[1].pts_secs - w[0].pts_secs - 1024.0 / 48000.0).abs() < 1e-3);
        }
        // The audio decoder accepts the raw AAC frames and AudioSpecificConfig.
        let mut dec = crate::audio::AudioDecoder::new(a).unwrap();
        let samples: usize = audio
            .iter()
            .take(20)
            .map(|p| {
                dec.decode(p)
                    .unwrap()
                    .iter()
                    .map(|f| f.samples.len())
                    .sum::<usize>()
            })
            .sum();
        assert!(samples >= 15 * 1024 * 2, "decoded {samples} samples");
        all
    }

    #[test]
    fn ffmpeg_h264_aac_ts_file_and_http() {
        let mut args = h264_aac_args();
        args.extend(["-f", "mpegts"]);
        let Some(path) = ffmpeg_sample("sample.ts", &args) else {
            return;
        };
        let mut d = crate::demux::open_file(&path).expect("open .ts");
        let all = check_h264_aac(&mut *d, 2.0, 50);

        // seek(0) replays the same packets.
        d.seek(0.0).unwrap();
        assert_eq!(collect(&mut *d), all);

        let keys: Vec<f64> = all
            .iter()
            .filter(|p| p.kind == TrackKind::Video && p.is_keyframe)
            .map(|p| p.pts_secs)
            .collect();
        for target in [1.0, 0.5, 1.9, keys[2], 10.0] {
            d.seek(target).unwrap();
            let rest = collect(&mut *d);
            let first = rest.iter().find(|p| p.kind == TrackKind::Video).unwrap();
            let want = keys.iter().rev().find(|&&k| k <= target + 1e-6).unwrap();
            assert!(first.is_keyframe, "seek {target}");
            assert!(
                (first.pts_secs - want).abs() < 1e-6,
                "seek {target}: at {}",
                first.pts_secs
            );
            // Same packets as linear playback from that keyframe on.
            let tail = video_of(&all);
            let at = tail
                .iter()
                .position(|(p, _)| (p - want).abs() < 1e-9)
                .unwrap();
            assert_eq!(video_of(&rest), tail[at..].to_vec());
        }

        // Over HTTP Range requests: identical packets.
        let bytes = std::fs::read(&path).unwrap();
        let server = crate::io::test_server::TestServer::start(
            vec![("/v/clip.ts", bytes)],
            Default::default(),
        );
        let mut http = crate::demux::open_source(&server.url("/v/clip.ts?k=PRIVATE"), &[]).unwrap();
        assert_eq!(http.info(), d.info());
        assert_eq!(collect(&mut *http), all);
        http.seek(1.0).unwrap();
        assert!(http.next_packet().unwrap().is_some());
        remove(&path);
    }

    #[test]
    fn ffmpeg_hevc_mp3_ts() {
        let args = [
            "-f",
            "lavfi",
            "-i",
            "testsrc=size=192x108:rate=25:duration=1",
            "-f",
            "lavfi",
            "-i",
            "sine=frequency=440:sample_rate=44100:duration=1",
            "-c:v",
            "libx265",
            "-x265-params",
            "log-level=none:keyint=10:min-keyint=10",
            "-pix_fmt",
            "yuv420p",
            "-c:a",
            "libmp3lame",
            "-ac",
            "1",
            "-f",
            "mpegts",
        ];
        let Some(path) = ffmpeg_sample("hevc_mp3.ts", &args) else {
            return;
        };
        let mut d = TsDemuxer::open(&path).unwrap();
        let info = d.info().clone();
        let v = info.video.unwrap();
        assert_eq!((v.codec, v.width, v.height), (VideoCodec::Hevc, 192, 108));
        let a = info.audio.unwrap();
        assert_eq!(
            (a.codec, a.sample_rate, a.channels),
            (AudioCodec::Mp3, 44100, 1)
        );
        let all = collect(&mut d);
        let video: Vec<&Packet> = all.iter().filter(|p| p.kind == TrackKind::Video).collect();
        assert_eq!(video.len(), 25);
        assert!(video[0].is_keyframe);
        let audio: Vec<&Packet> = all.iter().filter(|p| p.kind == TrackKind::Audio).collect();
        assert!(audio.len() >= 30, "mp3 frames {}", audio.len());
        assert!(audio
            .iter()
            .all(|p| parse_mpeg_audio_header(&p.data).is_some()));
        remove(&path);
    }

    /// Opening a DVB recording reads a normal stretch of it, not the whole
    /// probe budget, and knows the size of its picture.
    #[test]
    fn ffmpeg_mpeg2_ts_opens_without_the_full_probe() {
        let args = [
            "-f",
            "lavfi",
            "-i",
            "testsrc2=size=704x576:rate=25:duration=12,noise=alls=40:allf=t",
            "-c:v",
            "mpeg2video",
            "-b:v",
            "8M",
            "-minrate",
            "8M",
            "-maxrate",
            "8M",
            "-bufsize",
            "2M",
            "-pix_fmt",
            "yuv420p",
            "-f",
            "mpegts",
        ];
        let Some(path) = ffmpeg_sample("mpeg2_probe.ts", &args) else {
            return;
        };
        let bytes = std::fs::read(&path).unwrap();
        assert!(bytes.len() > 9 << 20, "{} bytes", bytes.len());
        let (reader, read) = counting_reader(bytes);
        let d = TsDemuxer::open_reader(Box::new(reader)).unwrap();
        let v = d.info().video.clone().unwrap();
        assert_eq!((v.width, v.height), (704, 576));
        assert!((v.fps - 25.0).abs() < 0.01, "{}", v.fps);
        let read = read.load(Ordering::Relaxed);
        assert!(read < 3 << 20, "{read} bytes read by open()");
        remove(&path);
    }

    /// Regression: the read buffer was lost with a failed read, and the next
    /// read after a seek panicked.
    #[test]
    fn a_failed_read_is_not_the_end_of_the_stream() {
        let args = [
            "-f",
            "lavfi",
            "-i",
            "testsrc=size=320x180:rate=25:duration=6",
            "-c:v",
            "libx264",
            "-g",
            "25",
            "-b:v",
            "2M",
            "-f",
            "mpegts",
        ];
        let Some(path) = ffmpeg_sample("failed_read.ts", &args) else {
            return;
        };
        let bytes = std::fs::read(&path).unwrap();
        remove(&path);
        crate::demux::test_util::goes_on_after_a_failed_read(&bytes, &[], TsDemuxer::open_reader);
    }

    #[test]
    fn ffmpeg_multi_audio_ts() {
        let args = [
            "-f",
            "lavfi",
            "-i",
            "testsrc=size=160x120:rate=25:duration=1",
            "-f",
            "lavfi",
            "-i",
            "sine=frequency=440:sample_rate=48000:duration=1",
            "-f",
            "lavfi",
            "-i",
            "sine=frequency=880:sample_rate=44100:duration=1",
            "-map",
            "0:v",
            "-map",
            "1:a",
            "-map",
            "2:a",
            "-c:v",
            "libx264",
            "-pix_fmt",
            "yuv420p",
            "-c:a",
            "aac",
            "-ac:a:0",
            "2",
            "-ac:a:1",
            "1",
            "-metadata:s:a:1",
            "language=ita",
            "-f",
            "mpegts",
        ];
        let Some(path) = ffmpeg_sample("multi_audio.ts", &args) else {
            return;
        };
        let mut d = TsDemuxer::open(&path).unwrap();
        let info = d.info().clone();
        assert_eq!(info.audio_tracks.len(), 2);
        let (a0, a1) = (&info.audio_tracks[0], &info.audio_tracks[1]);
        assert_eq!((a0.sample_rate, a0.channels), (48000, 2));
        assert_eq!((a1.sample_rate, a1.channels), (44100, 1));
        assert_eq!(a1.extra_data, super::super::make_aac_config(2, 44100, 1));
        assert_eq!(a1.lang, "ita");
        assert!(a0.default && !a1.default);
        assert!(!a0.forced && !a1.forced);
        let first = collect(&mut d);
        assert!(first
            .iter()
            .filter(|p| p.kind == TrackKind::Audio)
            .all(|p| p.track_id == a0.track_id));
        d.select_audio_track(a1.track_id).unwrap();
        assert_eq!(d.info().audio.as_ref(), Some(a1));
        d.seek(0.0).unwrap();
        let second = collect(&mut d);
        let audio: Vec<&Packet> = second
            .iter()
            .filter(|p| p.kind == TrackKind::Audio)
            .collect();
        assert!(audio.len() > 30);
        assert!(audio.iter().all(|p| p.track_id == a1.track_id));
        assert!(d.select_audio_track(9999).is_err());
        remove(&path);
    }

    #[test]
    fn clock_expect_near_and_sei_payload_type_do_not_overflow() {
        let mut clock = TsClock::new(1000, 0.0);
        clock.expect_near(f64::INFINITY);
        clock.expect_near(f64::NEG_INFINITY);
        clock.expect_near(f64::NAN);

        // A long 0xFF run is one large number, not a wrapped 6 (recovery point SEI).
        let mut sei = vec![0xFFu8; 20_000];
        sei.push(0x00);
        assert!(!sei_has_recovery_point(&sei));
        assert!(sei_has_recovery_point(&[6, 1, 0xC0]));
    }
    #[test]
    fn damaged_streams_do_not_panic_or_balloon() {
        let sample = synthetic_stream();
        crate::robust::hammer_demuxer("mpeg-ts", &sample, |bytes| {
            Ok(Box::new(TsDemuxer::open_reader(Box::new(Cursor::new(
                bytes,
            )))?))
        });
        crate::robust::hammer_demuxer("mpeg-ts segment", &sample, |bytes| {
            Ok(Box::new(TsDemuxer::open_segment(Arc::new(bytes), true)?))
        });
    }

    /// `secs` of 25 pictures (the first of each second a key one) and as many
    /// frames of sound, from the stream's time `base` on. The last byte of a
    /// picture is `mark`.
    fn recording(m: &mut Muxer, [video, audio]: [u16; 2], base: u64, secs: u64, mark: u8) {
        for i in 0..secs * 25 {
            let dts = base + i * 3600;
            let mut au = if i % 25 == 0 { idr_au() } else { p_au() };
            au.push(mark);
            let header = pes(0xE0, Some(dts + 3600), Some(dts), &au, false);
            m.data_with_pcr(video, &header, dts.saturating_sub(9000), i == 0 && mark > 1);
            m.data(audio, &pes(0xC0, Some(dts + 900), None, &adts(100), true));
        }
    }

    fn tables(m: &mut Muxer, streams: &[(u8, u16, Vec<u8>)]) {
        m.psi(0, &pat(0x1000));
        m.psi(0x1000, &pmt(streams[0].1, streams));
    }

    const BOTH: [u16; 2] = [VIDEO_PID, AUDIO_PID];

    fn usual() -> Vec<(u8, u16, Vec<u8>)> {
        vec![(0x1B, VIDEO_PID, vec![]), (0x0F, AUDIO_PID, vec![])]
    }

    fn open(out: Vec<u8>) -> TsDemuxer {
        TsDemuxer::open_reader(Box::new(Cursor::new(out))).unwrap()
    }

    /// The marks of the pictures, and whether both streams go on evenly.
    fn check_even(all: &[Packet]) -> Vec<u8> {
        for kind in [TrackKind::Video, TrackKind::Audio] {
            let of: Vec<f64> = all
                .iter()
                .filter(|p| p.kind == kind)
                .map(|p| p.dts_secs)
                .collect();
            let even = |w: &[f64]| (w[1] - w[0] - 0.04).abs() < 1e-6;
            let odd = of.windows(2).position(|w| !even(w));
            assert_eq!(odd.map(|i| (i, of[i], of[i + 1])), None, "{kind:?}");
        }
        let video = all.iter().filter(|p| p.kind == TrackKind::Video);
        video.map(|p| *p.data.last().unwrap()).collect()
    }

    /// Regression: the clock before a place where it started over was asked
    /// for ever, so half as long after it the times leapt back by all of it.
    #[test]
    fn two_recordings_in_one_file_are_one_film() {
        let mut m = Muxer::new();
        tables(&mut m, &usual());
        recording(&mut m, BOTH, 30 * 90_000, 20, 1);
        tables(&mut m, &usual());
        recording(&mut m, BOTH, 90_000, 25, 2);
        let mut d = open(m.out);
        let marks = check_even(&collect(&mut d));
        assert_eq!(marks, [vec![1; 500], vec![2; 625]].concat());
        // What lies behind the place goes by the clock there.
        assert!(
            (d.info().duration_secs - 45.0).abs() < 0.1,
            "{}",
            d.info().duration_secs
        );
        assert!(d.holes().is_empty());
        for (to, mark, pictures) in [(30.5, 2, 375), (10.5, 1, 875), (44.9, 2, 25)] {
            d.seek(to).unwrap();
            let all = collect(&mut d);
            let first = all.iter().find(|p| p.kind == TrackKind::Video).unwrap();
            assert!(
                (first.dts_secs - to.floor()).abs() < 1e-6,
                "{to}: {}",
                first.dts_secs
            );
            let marks = check_even(&all);
            assert_eq!((marks[0], marks.len()), (mark, pictures), "{to}");
        }
    }

    /// Regression: with a part cut out, seeks and the length went by the
    /// stream's times and playback by its own, so +10 s could go back minutes.
    #[test]
    fn a_part_that_was_cut_out_is_a_hole_in_the_film() {
        let mut m = Muxer::new();
        tables(&mut m, &usual());
        recording(&mut m, BOTH, T0, 20, 1);
        recording(&mut m, BOTH, T0 + 320 * 90_000, 20, 2);
        let mut d = open(m.out);
        assert!((d.info().duration_secs - 340.0).abs() < 0.1);
        assert!(d.holes().is_empty());
        // Played through, nothing is missing; the film is 300 s further on.
        let marks = check_even(&collect(&mut d));
        assert_eq!(marks, [vec![1; 500], vec![2; 500]].concat());
        let holes = d.holes();
        assert_eq!(holes.len(), 1);
        assert!(
            (holes[0].0 - 19.9).abs() < 0.1 && (holes[0].1 - 300.0).abs() < 1e-3,
            "{holes:?}"
        );
        let place = |t: f64| t + holes.iter().filter(|h| h.0 <= t).map(|h| h.1).sum::<f64>();
        // A place told so is found again.
        d.seek(place(30.5)).unwrap();
        assert!(d.holes().is_empty());
        let all = collect(&mut d);
        let first = all.iter().find(|p| p.kind == TrackKind::Video).unwrap();
        assert!((first.dts_secs - 330.0).abs() < 1e-3, "{}", first.dts_secs);
        assert_eq!(first.data.last(), Some(&2));
        d.seek(5.5).unwrap();
        assert_eq!(check_even(&collect(&mut d)).len(), 375 + 500);
        assert_eq!(d.holes().len(), 1);
        assert!((d.info().duration_secs - 340.0).abs() < 0.1);
    }

    /// Regression: the tables were read once; when a stream moved to another
    /// PID, picture or sound ended there.
    #[test]
    fn tracks_follow_the_tables() {
        let lang = |l: &[u8; 3]| [&[0x0A, 4][..], l, &[0]].concat();
        let mut m = Muxer::new();
        let (ita, eng) = (lang(b"ita"), lang(b"eng"));
        let first = [
            (0x1B, 0x100, vec![]),
            (0x0F, 0x101, ita.clone()),
            (0x0F, 0x102, eng.clone()),
        ];
        tables(&mut m, &first);
        recording(&mut m, [0x100, 0x101], T0, 10, 1);
        // The English one comes first now, on the PID the picture had.
        let then = [
            (0x0F, 0x100, eng),
            (0x0F, 0x201, ita),
            (0x1B, 0x200, vec![]),
        ];
        m.psi(0, &pat(0x1000));
        m.psi(0x1000, &pmt(0x200, &then));
        recording(&mut m, [0x200, 0x201], T0 + 10 * 90_000, 10, 1);
        let mut d = open(m.out);
        assert!(
            (d.info().duration_secs - 20.0).abs() < 0.1,
            "{}",
            d.info().duration_secs
        );
        let check = |d: &mut TsDemuxer, pictures: usize| {
            let all = collect(d);
            assert_eq!(check_even(&all).len(), pictures);
            let ids = |kind| {
                all.iter()
                    .filter(move |p| p.kind == kind)
                    .map(|p| p.track_id)
            };
            assert!(ids(TrackKind::Video).all(|id| id == 0x100));
            assert!(ids(TrackKind::Audio).all(|id| id == 0x101));
            assert_eq!(ids(TrackKind::Audio).count(), pictures);
        };
        check(&mut d, 500);
        for (to, pictures) in [(15.5, 125), (3.5, 425), (12.5, 200)] {
            d.seek(to).unwrap();
            check(&mut d, pictures);
        }
        // Another programme altogether, with a table elsewhere.
        let mut m = Muxer::new();
        tables(&mut m, &usual());
        recording(&mut m, BOTH, T0, 4, 1);
        m.psi(0, &pat_programs(&[(7, 0x700)]));
        m.psi(
            0x700,
            &pmt_program(7, 0x300, &[(0x1B, 0x300, vec![]), (0x0F, 0x301, vec![])]),
        );
        recording(&mut m, [0x300, 0x301], T0 + 4 * 90_000, 4, 1);
        assert_eq!(check_even(&collect(&mut open(m.out))).len(), 200);
    }

    /// Regression: sound that does not play here was left out without a word,
    /// so the film was shown silent and no other source was tried.
    #[test]
    fn every_sound_is_listed() {
        let registered = |name: &[u8; 4]| [&[0x05, 4][..], name].concat();
        let named = |codec: &str| AudioCodec::Unknown(codec.into());
        for (stream_type, descriptors, codec) in [
            (0x11, vec![], AudioCodec::Aac),
            (0x06, registered(b"Opus"), named("opus-ts")),
            (0x06, registered(b"AC-4"), named("ac4")),
            (0x06, vec![0x7F, 2, 0x15, 0], named("ac4")),
        ] {
            let mut m = Muxer::new();
            tables(
                &mut m,
                &[
                    (0x1B, VIDEO_PID, vec![]),
                    (stream_type, AUDIO_PID, descriptors),
                ],
            );
            recording(&mut m, BOTH, T0, 2, 1);
            let d = open(m.out);
            assert_eq!(
                d.info().audio.as_ref().map(|a| &a.codec),
                Some(&codec),
                "{stream_type:#x}"
            );
        }
        assert!(crate::audio::AudioDecoder::new(&AudioTrackInfo {
            track_id: 1,
            codec: named("ac4"),
            sample_rate: 48_000,
            channels: 2,
            extra_data: Vec::new(),
            duration_secs: 0.0,
            lang: String::new(),
            title: String::new(),
            default: true,
            forced: false,
            pcm_format: None,
        })
        .is_err());
        // The types of a Blu-ray, in a programme registered as one.
        let mut section = pmt(
            VIDEO_PID,
            &[(0x1B, VIDEO_PID, vec![]), (0x80, 0x101, vec![])],
        );
        section.truncate(section.len() - 4);
        section.splice(12..12, registered(b"HDMV"));
        section[11] = 6;
        section[2] += 6;
        let crc = crc32_mpeg2(&section);
        section.extend(crc.to_be_bytes());
        let mut m = Muxer::new();
        m.psi(0, &pat(0x1000));
        m.psi(0x1000, &section);
        m.data(VIDEO_PID, &pes(0xE0, Some(T0), None, &idr_au(), false));
        // LPCM: stereo, 48 kHz, 16 bits.
        let lpcm = [&[0, 8, 0x31, 0x40][..], &[1, 2, 3, 4, 5, 6, 7, 8]].concat();
        m.data(0x101, &pes(0xBD, Some(T0), None, &lpcm, true));
        m.data(VIDEO_PID, &pes(0xE0, Some(T0 + 3600), None, &p_au(), false));
        let mut d = open(m.out);
        let a = d.info().audio.clone().unwrap();
        assert_eq!(
            (a.codec, a.sample_rate, a.channels),
            (AudioCodec::Pcm, 48_000, 2)
        );
        assert_eq!(a.pcm_format, Some(crate::PcmFormat::S16Be));
        let all = collect(&mut d);
        let sound = all.iter().find(|p| p.kind == TrackKind::Audio).unwrap();
        assert_eq!(sound.data, [1, 2, 3, 4, 5, 6, 7, 8]);
    }

    /// Regression: a sound the tables list and nobody sends was the default,
    /// and the film silent.
    #[test]
    fn the_sound_that_is_on_air_plays() {
        let lang = |kind: u8| vec![0x0A, 4, b'i', b't', b'a', kind];
        let mut m = Muxer::new();
        let described = (0x0F, 0x105, lang(3));
        let streams = [
            (0x1B, VIDEO_PID, vec![]),
            (0x0F, 0x104, lang(0)),
            described,
            (0x0F, AUDIO_PID, lang(0)),
        ];
        tables(&mut m, &streams);
        for i in 0..50 {
            m.data(
                0x105,
                &pes(0xC0, Some(T0 + i * 3600), None, &adts(90), true),
            );
            recording(&mut m, BOTH, T0 + i * 90_000, 1, 1);
        }
        let len = m.out.len() as u64;
        let (reader, read) = counting_reader(m.out);
        let mut d = TsDemuxer::open_reader(Box::new(reader)).unwrap();
        let read = read.load(Ordering::SeqCst);
        assert!(
            read < len / 2 + PROBE_SOFT_LIMIT + 2 * TAIL_SCAN,
            "{read} of {len}"
        );
        let info = d.info().clone();
        assert_eq!(info.audio.unwrap().track_id, u32::from(AUDIO_PID));
        let tracks: Vec<_> = info
            .audio_tracks
            .iter()
            .map(|t| (&*t.title, t.default))
            .collect();
        assert_eq!(
            tracks,
            [("", false), ("Audio description", false), ("", true)]
        );
        assert!(collect(&mut d).iter().any(|p| p.kind == TrackKind::Audio));
        // DVB says it in a descriptor of its own, too.
        assert_eq!(
            MadeFor::supplementary(&[0x06, 1 << 2]),
            Some(MadeFor::VisuallyImpaired)
        );
        assert_eq!(MadeFor::supplementary(&[0x06, 0x80]), None);
    }

    /// Regression: packets sent twice were taken in twice, and the parity
    /// bytes of a DVB capture were taken for packets.
    #[test]
    fn packets_come_twice_and_with_parity() {
        let mut m = Muxer::new();
        tables(&mut m, &usual());
        recording(&mut m, BOTH, T0, 3, 1);
        let want = collect(&mut open(m.out.clone()));
        let twice: Vec<u8> = m.out.chunks(188).flat_map(|p| [p, p].concat()).collect();
        assert_eq!(collect(&mut open(twice)), want);
        let mut dvb = Vec::new();
        for (i, p) in m.out.chunks(188).enumerate() {
            dvb.extend_from_slice(p);
            dvb.extend((0..16u8).map(|k| {
                if (i + usize::from(k)) % 13 == 0 {
                    0x47
                } else {
                    k
                }
            }));
        }
        let format = crate::demux::detect_format(&dvb);
        assert_eq!(format, Some(crate::demux::ContainerFormat::MpegTs));
        assert_eq!(find_sync(&dvb), Some((0, 204, 0)));
        assert_eq!(collect(&mut open(dvb.clone())), want);
        // Some bytes are lost on the way: two packets are, no more.
        let mut cut = dvb;
        cut.drain(204 * 40 + 50..204 * 40 + 90);
        let got = collect(&mut open(cut));
        assert!(
            want.len() - got.len() <= 2,
            "{} of {}",
            got.len(),
            want.len()
        );
    }

    #[test]
    fn the_shape_of_the_pixels_is_told() {
        let mpeg2 = VideoCodec::Unknown("mpeg2".into());
        let shape = |w: u32, h: u32, aspect: u8| {
            let size = w << 12 | h;
            let header = [
                0,
                0,
                1,
                0xB3,
                (size >> 16) as u8,
                (size >> 8) as u8,
                size as u8,
            ];
            video_shape(
                &mpeg2,
                &[&header[..], &[aspect << 4 | 3, 0xFF, 0xFF]].concat(),
            )
            .unwrap()
            .sar
        };
        assert_eq!(shape(720, 576, 3), (64, 45));
        assert_eq!(shape(720, 576, 2), (16, 15));
        assert_eq!(shape(1440, 1080, 3), (4, 3));
        assert_eq!(shape(1920, 1080, 3), (1, 1));
        assert_eq!(shape(1920, 1080, 1), (1, 1));
        let args = [
            "-f",
            "lavfi",
            "-i",
            "testsrc=size=320x240:rate=25:duration=1",
            "-vf",
            "setsar=4/3",
            "-c:v",
            "libx264",
            "-pix_fmt",
            "yuv420p",
            "-f",
            "mpegts",
        ];
        if let Some(path) = ffmpeg_sample("shape.ts", &args) {
            let d = TsDemuxer::open(&path).unwrap();
            assert_eq!(d.info().video.as_ref().unwrap().sar, (4, 3));
            remove(&path);
        }
    }
}
