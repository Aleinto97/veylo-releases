//! Pure-Rust ISO-BMFF (MP4 / MOV / M4A) demuxer for progressive files.
//!
//! The whole `moov` box is read into memory and its sample tables
//! (`stts`/`ctts`/`stss`/`stsc`/`stsz`/`stz2`/`stco`/`co64`) are expanded into
//! a per-sample index for every video, audio and text subtitle (`tx3g`,
//! `wvtt`) track. The active video, audio and (optional) subtitle tracks are
//! merged by DTS on the fly; packets are read straight from the byte source,
//! which may be a local file or an HTTP Range stream ([`crate::ReadSeek`]).
//! Edit lists (`elst`) shift timestamps so the first presented frame lands at
//! its intended time.
//!
//! Fragmented files (`mvex` in `moov`, then `moof` + `mdat` pairs, as in
//! CMAF / DASH / HLS fMP4) are read on demand: `trex` defaults come from
//! `moov`, and each `moof` (`traf` / `tfhd` / `tfdt` / `trun`) is parsed when
//! the active tracks run out of samples, keeping a couple of seconds ahead.
//! Seeks jump through a `sidx` segment index or the `mfra` / `tfra`
//! random-access table when the file has one, and otherwise scan fragment
//! headers forward. [`Mp4Demuxer::open_segment`] plays an init segment
//! followed by one media segment (HLS `#EXT-X-MAP`).
//!
//! Video tracks report `colr` / `pasp` / `mdcv` / `clli`, the `tkhd` display
//! rotation and the Dolby Vision profile (`dvcC` / `dvvC` / `dvwC`; `dvh1` /
//! `dvhe` play as HEVC, `dva1` / `dvav` as H.264, `dav1` as AV1). PCM tracks
//! report their sample layout.

use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom};
use std::path::Path;
use std::sync::Arc;
use veylo_base::log;

use super::keys::{KeyFile, KeyIndex};
use super::{
    aac_config_rate_channels, avcc_nal_length_size, capped_len, chapters_from, dovi_base,
    dovi_profile, flac_streaminfo, h273_matrix, h273_transfer, hvcc_nal_length_size, is_eof,
    reduce_ratio, Access, ENDLESS, FAR_START_SECS,
};
use crate::{
    AudioCodec, AudioTrackInfo, ChapterInfo, ColorRange, ColorSpace, Demuxer, HdrMetadata, Line,
    LineIndex, LinesWanted, MediaInfo, Packet, PcmFormat, PlayerError, ReadSeek, Result, Spoken,
    SubtitleCodec, SubtitleTrackInfo, TrackKind, TransferFunction, VideoCodec, VideoTrackInfo,
};

/// Largest `moov` we are willing to load.
const MAX_MOOV: u64 = 512 << 20;
/// Largest single sample we are willing to read.
const MAX_SAMPLE: u32 = 256 << 20;
/// Upper bound on samples per track (guards against hostile tables).
const MAX_SAMPLES: usize = 50_000_000;
/// Upper bound on the samples one `trun` may declare. A fragment holds a
/// few seconds of media; this is orders of magnitude above any real one.
const MAX_TRUN_SAMPLES: usize = 1 << 20;
/// Size of one read window in front of a stream (two of them, see
/// [`WindowReader`]): 256 KiB of buffer in all, as one `BufReader` had.
const WINDOW: usize = 128 << 10;
/// Fragment samples older than this behind the read position are dropped
/// (seeking back further reloads the fragments).
const FRAG_KEEP_BEHIND_SECS: f64 = 30.0;
/// Samples some track must be able to drop before any are (amortises the
/// shifting of the ones that stay).
const FRAG_TRIM_MIN: usize = 1024;
/// [`Mp4Demuxer::trim_consumed`] runs once per this many packets.
const TRIM_EVERY: u32 = 256;
/// Bytes at the end of a fragmented file without an index searched for its
/// last fragment: a short look first, then a longer one.
const FRAG_TAIL_SCAN: [u64; 2] = [512 << 10, 4 << 20];
/// Largest `moof` (or `mfra`) we are willing to load.
const MAX_MOOF: u64 = 64 << 20;
/// Fragments are loaded until they reach this far past the next packet when
/// the subtitles have run out of samples: their gaps are long.
const FRAG_LOOKAHEAD_SECS: f64 = 2.0;
/// The same for the sound and the picture, past the end of the track's last
/// sample: then it is over. (A program may write 10 s of each at a time.)
const FRAG_SILENT_SECS: f64 = 30.0;
/// A place this close behind a known fragment is reached by reading on.
const FRAG_NEAR_SECS: f64 = 15.0;
const FRAG_NEAR_BYTES: u64 = 4 << 20;
/// Bytes looked at in one go for the next `moof`.
const FRAG_SCAN: usize = 256 << 10;
/// Most guesses for the place of a time in a film without an index.
const FRAG_GUESSES: usize = 24;
/// Frames of uncompressed sound read as one sample, and the most bytes of
/// such a block.
const PCM_BLOCK: u32 = 1024;
const PCM_BLOCK_BYTES: u32 = 256 << 10;
/// Most bytes of a film in front of its index that are gone through where
/// they only come front to back.
const MOST_BEFORE_INDEX: u64 = 64 << 20;

fn err(msg: impl Into<String>) -> PlayerError {
    PlayerError::Demux(msg.into())
}

// ---------------------------------------------------------------------------
// Byte cursor and box iteration
// ---------------------------------------------------------------------------

/// Big-endian reader over a box payload.
struct Cur<'a> {
    b: &'a [u8],
    p: usize,
}

impl<'a> Cur<'a> {
    fn new(b: &'a [u8]) -> Self {
        Self { b, p: 0 }
    }
    fn remaining(&self) -> usize {
        self.b.len() - self.p
    }
    fn bytes(&mut self, n: usize) -> Result<&'a [u8]> {
        if n > self.remaining() {
            return Err(err("truncated box"));
        }
        let s = &self.b[self.p..self.p + n];
        self.p += n;
        Ok(s)
    }
    fn skip(&mut self, n: usize) -> Result<()> {
        self.bytes(n).map(|_| ())
    }
    fn u8(&mut self) -> Result<u8> {
        Ok(self.bytes(1)?[0])
    }
    fn u16(&mut self) -> Result<u16> {
        let b = self.bytes(2)?;
        Ok(u16::from_be_bytes([b[0], b[1]]))
    }
    fn u24(&mut self) -> Result<u32> {
        let b = self.bytes(3)?;
        Ok(u32::from_be_bytes([0, b[0], b[1], b[2]]))
    }
    fn u32(&mut self) -> Result<u32> {
        let b = self.bytes(4)?;
        Ok(u32::from_be_bytes([b[0], b[1], b[2], b[3]]))
    }
    fn u64(&mut self) -> Result<u64> {
        let b = self.bytes(8)?;
        let mut a = [0u8; 8];
        a.copy_from_slice(b);
        Ok(u64::from_be_bytes(a))
    }
    /// Full-box header: (version, flags).
    fn full_box(&mut self) -> Result<(u8, u32)> {
        let v = self.u8()?;
        let f = self.u24()?;
        Ok((v, f))
    }
    /// Entry count for a table of `entry_size`-byte entries, bounded by the payload.
    fn count(&mut self, entry_size: usize) -> Result<usize> {
        let n = self.u32()? as usize;
        if n.saturating_mul(entry_size) > self.remaining() {
            return Err(err("sample table entry count exceeds box size"));
        }
        Ok(n)
    }
}

/// Child boxes of a container payload, one at a time. Stops quietly at
/// trailing junk.
struct Children<'a> {
    b: &'a [u8],
    p: usize,
}

impl<'a> Iterator for Children<'a> {
    type Item = ([u8; 4], &'a [u8]);

    fn next(&mut self) -> Option<Self::Item> {
        let (b, p) = (self.b, self.p);
        if b.len() - p < 8 {
            return None;
        }
        let size32 = u32::from_be_bytes([b[p], b[p + 1], b[p + 2], b[p + 3]]) as u64;
        let mut typ = [0u8; 4];
        typ.copy_from_slice(&b[p + 4..p + 8]);
        let mut header = 8u64;
        let size = match size32 {
            0 => (b.len() - p) as u64,
            1 => {
                if b.len() - p < 16 {
                    self.p = b.len();
                    return None;
                }
                header = 16;
                let mut a = [0u8; 8];
                a.copy_from_slice(&b[p + 8..p + 16]);
                u64::from_be_bytes(a)
            }
            s => s,
        };
        if &typ == b"uuid" {
            header += 16;
        }
        if size < header || size > (b.len() - p) as u64 {
            self.p = b.len();
            return None;
        }
        self.p = p + size as usize;
        Some((typ, &b[p + header as usize..p + size as usize]))
    }
}

fn children(b: &[u8]) -> Children<'_> {
    Children { b, p: 0 }
}

fn find<'a>(b: &'a [u8], typ: &[u8; 4]) -> Option<&'a [u8]> {
    children(b).find(|(t, _)| t == typ).map(|(_, p)| p)
}

fn find_path<'a>(mut b: &'a [u8], path: &[&[u8; 4]]) -> Option<&'a [u8]> {
    for t in path {
        b = find(b, t)?;
    }
    Some(b)
}

// ---------------------------------------------------------------------------
// Sample tables
// ---------------------------------------------------------------------------

/// One sample of a track, packed into 24 bytes (a two-hour film has a few
/// hundred thousand per track, and every one stays in RAM): the file offset
/// and the decode time take 48 bits each (256 TiB, 4.4 years at a
/// 1 GHz timescale: values beyond that saturate), and the sync flag rides in
/// the top bit of the 32-bit size (MP4 samples are far below 2 GiB; larger
/// sizes saturate and are refused when read, like every size over
/// [`MAX_SAMPLE`]).
#[derive(Clone, Copy, Default, PartialEq)]
struct Sample {
    offset_lo: u32,
    /// Low half of the decode timestamp, in track timescale units (before
    /// the edit shift).
    dts_lo: u32,
    /// Bit 31: sync sample. Bits 0..=30: size in bytes.
    size_key: u32,
    duration: u32,
    /// Composition offset (pts - dts) in track timescale units.
    cts: i32,
    offset_hi: u16,
    dts_hi: i16,
}

const _: () = assert!(std::mem::size_of::<Sample>() == 24);

const SYNC_BIT: u32 = 1 << 31;
const MAX_PACKED_SIZE: u32 = SYNC_BIT - 1;
const MAX_PACKED_OFFSET: u64 = (1 << 48) - 1;
const MAX_PACKED_DTS: i64 = (1 << 47) - 1;

impl Sample {
    fn new(offset: u64, size: u32, duration: u32, dts: i64, cts: i32, keyframe: bool) -> Self {
        let mut s = Self {
            offset_lo: 0,
            dts_lo: 0,
            size_key: size.min(MAX_PACKED_SIZE) | if keyframe { SYNC_BIT } else { 0 },
            duration,
            cts,
            offset_hi: 0,
            dts_hi: 0,
        };
        let offset = offset.min(MAX_PACKED_OFFSET);
        s.offset_lo = offset as u32;
        s.offset_hi = (offset >> 32) as u16;
        s.set_dts(dts);
        s
    }

    fn offset(&self) -> u64 {
        u64::from(self.offset_hi) << 32 | u64::from(self.offset_lo)
    }

    fn size(&self) -> u32 {
        self.size_key & MAX_PACKED_SIZE
    }

    fn keyframe(&self) -> bool {
        self.size_key & SYNC_BIT != 0
    }

    fn set_keyframe(&mut self) {
        self.size_key |= SYNC_BIT;
    }

    /// Decode timestamp in track timescale units (before the edit shift).
    fn dts(&self) -> i64 {
        i64::from(self.dts_hi) << 32 | i64::from(self.dts_lo)
    }

    fn set_dts(&mut self, dts: i64) {
        let dts = dts.clamp(-MAX_PACKED_DTS - 1, MAX_PACKED_DTS);
        self.dts_lo = dts as u32;
        self.dts_hi = (dts >> 32) as i16;
    }

    /// Decode time just after the sample.
    fn end(&self) -> i64 {
        self.dts() + i64::from(self.duration)
    }
}

impl std::fmt::Debug for Sample {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Sample")
            .field("offset", &self.offset())
            .field("size", &self.size())
            .field("duration", &self.duration)
            .field("dts", &self.dts())
            .field("cts", &self.cts)
            .field("keyframe", &self.keyframe())
            .finish()
    }
}

/// The compact `stbl` tables of one track (about 4 bytes per sample, against
/// 24 for the expanded index): unselected tracks keep only these until they
/// are played.
#[derive(Debug, Default)]
struct SampleTables {
    stts: Vec<(u32, u32)>,
    ctts: Vec<(u32, i32)>,
    stss: Option<Vec<u32>>,
    stsc: Vec<(u32, u32)>,
    sizes: SizeTable,
    chunk_offsets: Vec<u64>,
    /// Of uncompressed sound: the bytes of one frame (a value per channel).
    frame: Option<u32>,
}

/// How many frames of `frame` bytes are read as one sample.
fn frames_per_block(frame: u32) -> u32 {
    (PCM_BLOCK_BYTES / frame.max(1)).clamp(1, PCM_BLOCK)
}

/// The `stsz` / `stz2` sample sizes. A constant size (`stsz` with a
/// non-zero `sample_size`) is kept as a pair: its count costs no bytes in
/// the file, so a hostile one must not be expanded into a vector.
#[derive(Debug, PartialEq)]
enum SizeTable {
    List(Vec<u32>),
    Constant { size: u32, count: usize },
}

impl Default for SizeTable {
    fn default() -> Self {
        Self::List(Vec::new())
    }
}

impl SizeTable {
    fn len(&self) -> usize {
        match self {
            Self::List(v) => v.len(),
            Self::Constant { count, .. } => *count,
        }
    }
    fn get(&self, i: usize) -> Option<u32> {
        match self {
            Self::List(v) => v.get(i).copied(),
            Self::Constant { size, count } => (i < *count).then_some(*size),
        }
    }
}

impl SampleTables {
    /// Samples the chunk tables can place (`stsc` runs over `stco` chunks).
    fn chunk_samples(&self) -> u64 {
        let chunks = self.chunk_offsets.len() as u64;
        let mut total = 0u64;
        for (i, &(first, per_chunk)) in self.stsc.iter().enumerate() {
            let first = u64::from(first).max(1);
            let end = self
                .stsc
                .get(i + 1)
                .map_or(chunks + 1, |n| u64::from(n.0))
                .min(chunks + 1);
            total = total.saturating_add(
                end.saturating_sub(first)
                    .saturating_mul(u64::from(per_chunk)),
            );
        }
        total
    }

    /// The bytes of a frame where every sample of the tables is one, as in
    /// uncompressed sound: 48,000 a second. (Old QuickTime programs give the
    /// size of all of them as 1.)
    fn counts_frames(&self) -> Option<u32> {
        let constant = matches!(self.sizes, SizeTable::Constant { .. });
        let one_each = !self.stts.is_empty() && self.stts.iter().all(|e| e.1 == 1);
        self.frame.filter(|_| constant && one_each)
    }

    /// Fails for the tables [`build_samples`] would refuse.
    fn validate(&self) -> Result<()> {
        let n = self.sizes.len();
        let samples = self.counts_frames().map_or(n, |frame| {
            n / frames_per_block(frame) as usize + self.chunk_offsets.len()
        });
        if samples > MAX_SAMPLES {
            return Err(err("too many samples"));
        }
        if n > 0 && (self.stsc.is_empty() || self.chunk_offsets.is_empty()) {
            return Err(err("sample table without chunks"));
        }
        Ok(())
    }

    /// Decode time after the last sample (the sum of every sample's
    /// duration), without expanding the tables; what [`build_samples`]'
    /// last sample would report as `dts + duration`.
    fn total_duration(&self) -> i64 {
        let n = self.sizes.len() as u64;
        let mut covered = 0u64;
        let mut total = 0i64;
        let mut last_delta = 0u32;
        for &(count, delta) in &self.stts {
            let take = u64::from(count).min(n - covered);
            total = total.saturating_add(i64::from(delta).saturating_mul(take as i64));
            covered += take;
            last_delta = delta;
        }
        // Samples past the table reuse the last delta.
        total.saturating_add(i64::from(last_delta).saturating_mul((n - covered) as i64))
    }
}

fn be32(b: &[u8]) -> u32 {
    u32::from_be_bytes([b[0], b[1], b[2], b[3]])
}

/// A table of big-endian `u32`s (the caller checked the length).
fn be32_table(data: &[u8]) -> Vec<u32> {
    data.chunks_exact(4).map(be32).collect()
}

fn parse_stts(b: &[u8]) -> Result<Vec<(u32, u32)>> {
    let mut c = Cur::new(b);
    c.full_box()?;
    let n = c.count(8)?;
    let data = c.bytes(n * 8)?;
    Ok(data
        .chunks_exact(8)
        .map(|e| (be32(&e[..4]), be32(&e[4..])))
        .collect())
}

fn parse_ctts(b: &[u8]) -> Result<Vec<(u32, i32)>> {
    let mut c = Cur::new(b);
    c.full_box()?;
    let n = c.count(8)?;
    let data = c.bytes(n * 8)?;
    // Version 1 offsets are signed. Version 0 is unsigned per spec, but
    // several muxers wrote negative offsets there; like FFmpeg we read
    // values >= 2^31 as negative instead of as multi-hour shifts. Both
    // readings are the same two's-complement cast.
    Ok(data
        .chunks_exact(8)
        .map(|e| (be32(&e[..4]), be32(&e[4..]) as i32))
        .collect())
}

fn parse_stss(b: &[u8]) -> Result<Vec<u32>> {
    let mut c = Cur::new(b);
    c.full_box()?;
    let n = c.count(4)?;
    Ok(be32_table(c.bytes(n * 4)?))
}

fn parse_stsc(b: &[u8]) -> Result<Vec<(u32, u32)>> {
    let mut c = Cur::new(b);
    c.full_box()?;
    let n = c.count(12)?;
    (0..n)
        .map(|_| {
            let first_chunk = c.u32()?;
            let per_chunk = c.u32()?;
            c.u32()?; // sample_description_index
            Ok((first_chunk, per_chunk))
        })
        .collect()
}

fn parse_stsz(b: &[u8]) -> Result<SizeTable> {
    let mut c = Cur::new(b);
    c.full_box()?;
    let constant = c.u32()?;
    if constant != 0 {
        let n = c.u32()? as usize;
        return Ok(SizeTable::Constant {
            size: constant,
            count: n,
        });
    }
    let n = c.count(4)?;
    Ok(SizeTable::List(be32_table(c.bytes(n * 4)?)))
}

fn parse_stz2(b: &[u8]) -> Result<SizeTable> {
    let mut c = Cur::new(b);
    c.full_box()?;
    c.skip(3)?;
    let field = c.u8()?;
    let n = c.u32()? as usize;
    let bits = n.saturating_mul(field as usize);
    if bits.div_ceil(8) > c.remaining() {
        return Err(err("stz2 truncated"));
    }
    let list: Result<Vec<u32>> = match field {
        4 => {
            let data = c.bytes(n.div_ceil(2))?;
            Ok((0..n)
                .map(|i| {
                    let byte = data[i / 2];
                    u32::from(if i % 2 == 0 { byte >> 4 } else { byte & 0x0F })
                })
                .collect())
        }
        8 => (0..n).map(|_| c.u8().map(u32::from)).collect(),
        16 => (0..n).map(|_| c.u16().map(u32::from)).collect(),
        _ => Err(err(format!("stz2 field size {field} invalid"))),
    };
    list.map(SizeTable::List)
}

fn parse_stco(b: &[u8], wide: bool) -> Result<Vec<u64>> {
    let mut c = Cur::new(b);
    c.full_box()?;
    let n = c.count(if wide { 8 } else { 4 })?;
    if wide {
        let data = c.bytes(n * 8)?;
        Ok(data
            .chunks_exact(8)
            .map(|e| u64::from_be_bytes([e[0], e[1], e[2], e[3], e[4], e[5], e[6], e[7]]))
            .collect())
    } else {
        let data = c.bytes(n * 4)?;
        Ok(data.chunks_exact(4).map(|e| u64::from(be32(e))).collect())
    }
}

fn parse_tables(stbl: &[u8]) -> Result<SampleTables> {
    let mut t = SampleTables::default();
    for (typ, body) in children(stbl) {
        match &typ {
            b"stts" => t.stts = parse_stts(body)?,
            b"ctts" => t.ctts = parse_ctts(body)?,
            b"stss" => t.stss = Some(parse_stss(body)?),
            b"stsc" => t.stsc = parse_stsc(body)?,
            b"stsz" => t.sizes = parse_stsz(body)?,
            b"stz2" => t.sizes = parse_stz2(body)?,
            b"stco" => t.chunk_offsets = parse_stco(body, false)?,
            b"co64" => t.chunk_offsets = parse_stco(body, true)?,
            _ => {}
        }
    }
    Ok(t)
}

/// The samples of tables that count single frames (see
/// [`SampleTables::counts_frames`]): blocks of them, none across two chunks.
fn build_blocks(t: &SampleTables, frame: u32) -> Vec<Sample> {
    let most = frames_per_block(frame);
    let mut left = t.sizes.len() as u64;
    let mut samples = Vec::new();
    let mut dts = 0i64;
    let mut run = 0usize;
    for (ci, &chunk_offset) in t.chunk_offsets.iter().enumerate() {
        while run + 1 < t.stsc.len() && u64::from(t.stsc[run + 1].0) <= ci as u64 + 1 {
            run += 1;
        }
        let mut here = u64::from(t.stsc[run].1).min(left);
        left -= here;
        let mut offset = chunk_offset;
        while here > 0 {
            let n = here.min(u64::from(most)) as u32;
            samples.push(Sample::new(offset, n * frame, n, dts, 0, true));
            here -= u64::from(n);
            dts += i64::from(n);
            offset = offset.saturating_add(u64::from(n) * u64::from(frame));
        }
        if left == 0 {
            break;
        }
    }
    samples
}

/// Expands the compact sample tables into one entry per sample.
fn build_samples(t: &SampleTables) -> Result<Vec<Sample>> {
    t.validate()?;
    let n = t.sizes.len();
    if n == 0 {
        return Ok(Vec::new());
    }
    if let Some(frame) = t.counts_frames() {
        return Ok(build_blocks(t, frame));
    }
    // The chunk tables place at most `chunk_samples` of the `n` sizes; a
    // hostile `n` must not decide the allocation.
    let placed = usize::try_from(t.chunk_samples()).unwrap_or(usize::MAX);
    let mut samples = Vec::with_capacity(n.min(placed));
    // Without stss every sample is a sync sample.
    let all_sync = t.stss.is_none();

    // stsc + stco/co64 + stsz -> offsets and sizes, with stts (dts /
    // duration) and ctts (composition offsets) merged in as the samples are
    // laid out: one pass over the index instead of three. Samples past the
    // end of stts reuse its last delta; past the end of ctts they have no
    // offset.
    let last_delta = t.stts.last().map_or(0, |e| e.1);
    let (mut stts_at, mut stts_left, mut delta) = (0usize, 0u32, 0u32);
    let (mut ctts_at, mut ctts_left, mut cts_offset) = (0usize, 0u32, 0i32);
    let mut dts = 0i64;
    let mut run = 0usize;
    'chunks: for (ci, &chunk_offset) in t.chunk_offsets.iter().enumerate() {
        let chunk_no = ci as u64 + 1;
        while run + 1 < t.stsc.len() && u64::from(t.stsc[run + 1].0) <= chunk_no {
            run += 1;
        }
        let per_chunk = t.stsc[run].1;
        let mut offset = chunk_offset;
        for _ in 0..per_chunk {
            let Some(size) = t.sizes.get(samples.len()) else {
                break 'chunks;
            };
            while stts_left == 0 && stts_at < t.stts.len() {
                (stts_left, delta) = t.stts[stts_at];
                stts_at += 1;
            }
            let duration = if stts_left > 0 {
                stts_left -= 1;
                delta
            } else {
                last_delta
            };
            while ctts_left == 0 && ctts_at < t.ctts.len() {
                (ctts_left, cts_offset) = t.ctts[ctts_at];
                ctts_at += 1;
            }
            let cts = if ctts_left > 0 {
                ctts_left -= 1;
                cts_offset
            } else {
                0
            };
            samples.push(Sample::new(offset, size, duration, dts, cts, all_sync));
            dts += i64::from(duration);
            offset = offset.saturating_add(u64::from(size));
        }
    }

    // stss -> keyframes; absent means every sample is a sync sample.
    match &t.stss {
        None => {}
        Some(sync) => {
            for &number in sync {
                if let Some(s) = (number as usize)
                    .checked_sub(1)
                    .and_then(|i| samples.get_mut(i))
                {
                    s.set_keyframe();
                }
            }
            if !samples.iter().any(|s| s.keyframe()) {
                if let Some(first) = samples.first_mut() {
                    first.set_keyframe();
                }
            }
        }
    }
    Ok(samples)
}

// ---------------------------------------------------------------------------
// Sample descriptions
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
struct VideoEntry {
    codec: VideoCodec,
    width: u32,
    height: u32,
    extra: Vec<u8>,
    nal_length_size: u8,
    color_space: Option<ColorSpace>,
    color_range: Option<ColorRange>,
    transfer: Option<TransferFunction>,
    hdr: HdrMetadata,
    sar: (u32, u32),
    dolby_vision_profile: Option<u8>,
    dolby_vision_base: Option<u8>,
}

#[derive(Debug, Clone)]
struct AudioEntry {
    codec: AudioCodec,
    sample_rate: u32,
    channels: u16,
    extra: Vec<u8>,
    pcm_format: Option<PcmFormat>,
}

impl AudioEntry {
    /// The bytes of one frame of uncompressed sound.
    fn frame(&self) -> Option<u32> {
        let each = u32::try_from(self.pcm_format?.bytes_per_sample()).ok()?;
        Some(each * u32::from(self.channels)).filter(|f| *f > 0)
    }
}

/// `colr` (`nclx` / QuickTime `nclc`): matrix (else primaries), transfer
/// and, for `nclx`, the full-range flag.
fn parse_colr(b: &[u8], e: &mut VideoEntry) {
    let Some(kind) = b.get(..4) else { return };
    if (kind != b"nclx" && kind != b"nclc") || b.len() < 10 {
        return;
    }
    let primaries = u64::from(u16::from_be_bytes([b[4], b[5]]));
    let transfer = u64::from(u16::from_be_bytes([b[6], b[7]]));
    let matrix = u64::from(u16::from_be_bytes([b[8], b[9]]));
    e.transfer = h273_transfer(transfer);
    e.color_space = h273_matrix(matrix).or(match primaries {
        1 => Some(ColorSpace::Bt709),
        5 | 6 => Some(ColorSpace::Bt601),
        9 => Some(ColorSpace::Bt2020),
        _ => None,
    });
    if kind == b"nclx" {
        e.color_range = b.get(10).map(|f| {
            if f & 0x80 != 0 {
                ColorRange::Full
            } else {
                ColorRange::Limited
            }
        });
    }
}

/// Clockwise display rotation (0/90/180/270) of a `tkhd` matrix `[a b u; c d v; x y w]`.
fn matrix_rotation(a: i32, b: i32) -> u16 {
    if a == 0 && b == 0 {
        return 0;
    }
    let deg = f64::from(b).atan2(f64::from(a)).to_degrees();
    ((deg / 90.0).round() as i64).rem_euclid(4) as u16 * 90
}

/// PCM sample layout of an audio sample entry. `sample_size` is the
/// SoundDescription field, `little_endian` an `enda` box, `lpcm` the
/// version-2 (bits per channel, format flags) and `pcmc` the ISO 23003-5
/// `pcmC` (format flags, sample size).
fn mp4_pcm_format(
    typ: &[u8; 4],
    sample_size: u16,
    little_endian: Option<bool>,
    lpcm: Option<(u32, u32)>,
    pcmc: Option<(u8, u8)>,
) -> Option<PcmFormat> {
    use PcmFormat::*;
    let le = little_endian.unwrap_or(false);
    let pick = |le: bool, l: PcmFormat, b: PcmFormat| if le { l } else { b };
    match typ {
        b"raw " => Some(U8),
        b"sowt" => Some(match sample_size {
            8 => S8,
            24 => S24Le,
            32 => S32Le,
            _ => S16Le,
        }),
        b"twos" => Some(match sample_size {
            8 => S8,
            24 => S24Be,
            32 => S32Be,
            _ => S16Be,
        }),
        b"in24" => Some(pick(le, S24Le, S24Be)),
        b"in32" => Some(pick(le, S32Le, S32Be)),
        b"fl32" => Some(pick(le, F32Le, F32Be)),
        b"fl64" => Some(pick(le, F64Le, F64Be)),
        b"lpcm" => {
            // kAudioFormatFlagIsFloat = 1, IsBigEndian = 2, IsSignedInteger = 4.
            let (bits, flags) = lpcm?;
            let le = flags & 2 == 0;
            match (flags & 1 != 0, bits) {
                (true, 32) => Some(pick(le, F32Le, F32Be)),
                (true, 64) => Some(pick(le, F64Le, F64Be)),
                (false, 8) => Some(if flags & 4 != 0 { S8 } else { U8 }),
                (false, 16) => Some(pick(le, S16Le, S16Be)),
                (false, 24) => Some(pick(le, S24Le, S24Be)),
                (false, 32) => Some(pick(le, S32Le, S32Be)),
                _ => None,
            }
        }
        b"ipcm" | b"fpcm" => {
            let (format_flags, size) = pcmc?;
            let le = format_flags & 1 != 0;
            match (typ == b"fpcm", size) {
                (true, 32) => Some(pick(le, F32Le, F32Be)),
                (true, 64) => Some(pick(le, F64Le, F64Be)),
                (false, 16) => Some(pick(le, S16Le, S16Be)),
                (false, 24) => Some(pick(le, S24Le, S24Be)),
                (false, 32) => Some(pick(le, S32Le, S32Be)),
                _ => None,
            }
        }
        _ => None,
    }
}

fn parse_video_entry(typ: &[u8; 4], body: &[u8]) -> Result<VideoEntry> {
    let mut c = Cur::new(body);
    c.skip(24)?; // reserved, data_reference_index, pre_defined, reserved
    let width = u32::from(c.u16()?);
    let height = u32::from(c.u16()?);
    c.skip(50)?; // resolutions, reserved, frame_count, compressorname, depth, pre_defined
    let boxes = &body[c.p..];
    let (codec, extra): (VideoCodec, Vec<u8>) = match typ {
        // Dolby Vision `dva1`/`dvav` (AVC), `dvh1`/`dvhe` (HEVC) and `dav1`
        // (AV1, profile 10) entries carry the base layer's ordinary
        // configuration record; the profile comes from `dvcC`/`dvvC`/`dvwC`.
        b"avc1" | b"avc3" | b"dva1" | b"dvav" => (
            VideoCodec::H264,
            find(boxes, b"avcC").unwrap_or_default().to_vec(),
        ),
        b"hvc1" | b"hev1" | b"dvh1" | b"dvhe" => (
            VideoCodec::Hevc,
            find(boxes, b"hvcC").unwrap_or_default().to_vec(),
        ),
        b"av01" | b"dav1" => (
            VideoCodec::Av1,
            find(boxes, b"av1C").unwrap_or_default().to_vec(),
        ),
        b"vp09" => (
            VideoCodec::Vp9,
            find(boxes, b"vpcC").unwrap_or_default().to_vec(),
        ),
        b"vp08" => (
            VideoCodec::Unknown("vp8".into()),
            find(boxes, b"vpcC").unwrap_or_default().to_vec(),
        ),
        b"vc-1" => (
            VideoCodec::Unknown("vc1".into()),
            find(boxes, b"dvc1").unwrap_or_default().to_vec(),
        ),
        b"mp4v" => {
            let (oti, dsi) = find(boxes, b"esds")
                .and_then(|e| parse_esds(e).ok())
                .unwrap_or((0, Vec::new()));
            let name = match oti {
                0x60..=0x65 | 0x6A => "mpeg2",
                _ => "mpeg4",
            };
            (VideoCodec::Unknown(name.into()), dsi)
        }
        other => (
            VideoCodec::Unknown(String::from_utf8_lossy(other).into_owned()),
            Vec::new(),
        ),
    };
    let nal_length_size = match codec {
        VideoCodec::H264 => avcc_nal_length_size(&extra),
        VideoCodec::Hevc => hvcc_nal_length_size(&extra),
        _ => 0,
    };
    let mut entry = VideoEntry {
        codec,
        width,
        height,
        extra,
        nal_length_size,
        color_space: None,
        color_range: None,
        transfer: None,
        hdr: HdrMetadata::default(),
        sar: (1, 1),
        dolby_vision_profile: None,
        dolby_vision_base: None,
    };
    for (t, b) in children(boxes) {
        match &t {
            b"colr" => parse_colr(b, &mut entry),
            b"pasp" if b.len() >= 8 => {
                let h = u32::from_be_bytes([b[0], b[1], b[2], b[3]]);
                let v = u32::from_be_bytes([b[4], b[5], b[6], b[7]]);
                entry.sar = reduce_ratio(u64::from(h), u64::from(v));
            }
            b"mdcv" if b.len() >= 24 => {
                let max = u32::from_be_bytes([b[16], b[17], b[18], b[19]]);
                let min = u32::from_be_bytes([b[20], b[21], b[22], b[23]]);
                entry.hdr.mastering_max_luminance = Some(max as f32 / 10000.0);
                entry.hdr.mastering_min_luminance = Some(min as f32 / 10000.0);
                (
                    entry.hdr.mastering_primaries,
                    entry.hdr.mastering_white_point,
                ) = crate::bitstream::mastering_chromaticity_gbr(b);
            }
            // SMPTE ST 2086 box: version/flags, then primaries (red,
            // green, blue) and white point as 0.16 fixed point, the peak as
            // 24.8 and the black level as 18.14.
            b"SmDm" if b.len() >= 28 => {
                let xy = |i: usize| {
                    f32::from(u16::from_be_bytes([b[4 + 2 * i], b[5 + 2 * i]])) / 65536.0
                };
                let lum = |o: usize| u32::from_be_bytes([b[o], b[o + 1], b[o + 2], b[o + 3]]);
                (
                    entry.hdr.mastering_primaries,
                    entry.hdr.mastering_white_point,
                ) = crate::bitstream::mastering_chromaticity(
                    [[xy(0), xy(1)], [xy(2), xy(3)], [xy(4), xy(5)]],
                    [xy(6), xy(7)],
                );
                if lum(20) > 0 {
                    entry.hdr.mastering_max_luminance = Some(lum(20) as f32 / 256.0);
                    entry.hdr.mastering_min_luminance = Some(lum(24) as f32 / 16384.0);
                }
            }
            b"clli" if b.len() >= 4 => {
                // (0 is "unknown" in CTA-861.3.)
                let level = |i: usize| u32::from(u16::from_be_bytes([b[i], b[i + 1]]));
                entry.hdr.max_cll = Some(level(0)).filter(|&v| v > 0);
                entry.hdr.max_fall = Some(level(2)).filter(|&v| v > 0);
            }
            b"amve" => entry.hdr.ambient_viewing = b.first_chunk().copied(),
            b"dvcC" | b"dvvC" | b"dvwC" => {
                if let Some(profile) = dovi_profile(b) {
                    entry.dolby_vision_profile = Some(profile);
                    entry.dolby_vision_base = dovi_base(b);
                }
            }
            _ => {}
        }
    }
    Ok(entry)
}

/// Reads an MPEG-4 descriptor length (7 bits per byte, MSB = continuation).
fn descriptor_len(c: &mut Cur) -> Result<usize> {
    let mut len = 0usize;
    for _ in 0..4 {
        let b = c.u8()?;
        len = (len << 7) | usize::from(b & 0x7F);
        if b & 0x80 == 0 {
            break;
        }
    }
    Ok(len)
}

/// Parses `esds`: returns (objectTypeIndication, DecoderSpecificInfo).
fn parse_esds(body: &[u8]) -> Result<(u8, Vec<u8>)> {
    let mut c = Cur::new(body);
    c.full_box()?;
    let mut object_type = 0u8;
    while c.remaining() >= 2 {
        let tag = c.u8()?;
        let len = descriptor_len(&mut c)?;
        match tag {
            0x03 => {
                c.u16()?; // ES_ID
                let flags = c.u8()?;
                if flags & 0x80 != 0 {
                    c.skip(2)?;
                }
                if flags & 0x40 != 0 {
                    let url_len = c.u8()? as usize;
                    c.skip(url_len)?;
                }
                if flags & 0x20 != 0 {
                    c.skip(2)?;
                }
            }
            0x04 => {
                object_type = c.u8()?;
                c.skip(12)?; // streamType, bufferSize, maxBitrate, avgBitrate
            }
            0x05 => return Ok((object_type, c.bytes(len.min(c.remaining()))?.to_vec())),
            _ => c.skip(len.min(c.remaining()))?,
        }
    }
    Ok((object_type, Vec::new()))
}

/// Channels by the `acmod` of Dolby Digital, the bass (LFE) left out.
const AC3_CHANNELS: [u16; 8] = [2, 1, 2, 3, 3, 4, 4, 5];

/// The channels a `dac3` box tells of.
fn dac3_channels(b: &[u8]) -> Option<u16> {
    // fscod 2, bsid 5, bsmod 3, acmod 3, lfeon 1, ...
    let v = u16::from_be_bytes([*b.get(1)?, *b.get(2)?]);
    Some(AC3_CHANNELS[usize::from(v >> 11 & 7)] + (v >> 10 & 1))
}

/// The channels a `dec3` box tells of: those of the first independent
/// substream, and what the substreams that depend on it add.
fn dec3_channels(b: &[u8]) -> Option<u16> {
    // Data rate 13, substreams 3; then for each: fscod 2, bsid 5, reserved 1,
    // asvc 1, bsmod 3, acmod 3, lfeon 1, reserved 3, dependent ones 4, and
    // with any of those 9 bits for where their channels are.
    let v = u16::from_be_bytes([*b.get(2)?, *b.get(3)?]);
    let mut channels = AC3_CHANNELS[usize::from(v >> 1 & 7)] + (v & 1);
    let more = *b.get(4)?;
    if more >> 1 & 0xF != 0 {
        let places = u16::from(more & 1) << 8 | u16::from(*b.get(5)?);
        // Lc/Rc, Lrs/Rrs, Lsd/Rsd, Lw/Rw and Lvh/Rvh are pairs.
        const PAIRS: u16 = 0b0_0111_0011;
        channels += (places.count_ones() + (places & PAIRS).count_ones()) as u16;
    }
    Some(channels)
}

/// Converts an ISO-BMFF `dOps` box into the `OpusHead` layout used by Ogg/MKV.
fn dops_to_opus_head(dops: &[u8]) -> Option<Vec<u8>> {
    if dops.len() < 11 {
        return None;
    }
    let channels = dops[1];
    let pre_skip = u16::from_be_bytes([dops[2], dops[3]]);
    let rate = u32::from_be_bytes([dops[4], dops[5], dops[6], dops[7]]);
    let gain = i16::from_be_bytes([dops[8], dops[9]]);
    let family = dops[10];
    let mut head = Vec::with_capacity(19 + 2 + channels as usize);
    head.extend_from_slice(b"OpusHead");
    head.push(1);
    head.push(channels);
    head.extend_from_slice(&pre_skip.to_le_bytes());
    head.extend_from_slice(&rate.to_le_bytes());
    head.extend_from_slice(&gain.to_le_bytes());
    head.push(family);
    if family != 0 {
        head.extend_from_slice(dops.get(11..13 + channels as usize)?);
    }
    Some(head)
}

fn parse_audio_entry(typ: &[u8; 4], body: &[u8], media_timescale: u32) -> Result<AudioEntry> {
    let mut c = Cur::new(body);
    c.skip(8)?; // reserved + data_reference_index
    let version = c.u16()?;
    c.skip(6)?; // revision, vendor
    let mut channels = c.u16()?;
    let sample_size = c.u16()?;
    c.skip(4)?; // compression id, packet size
    let mut sample_rate = c.u32()? >> 16;
    let mut lpcm = None;
    match version {
        1 => c.skip(16)?,
        2 => {
            c.skip(4)?; // sizeOfStructOnly
            let rate = f64::from_bits(c.u64()?);
            channels = c.u32()? as u16;
            c.skip(4)?; // always7F000000
            let bits = c.u32()?;
            let flags = c.u32()?;
            c.skip(8)?; // constBytesPerAudioPacket, constLPCMFramesPerAudioPacket
            lpcm = Some((bits, flags));
            if rate.is_finite() && rate > 0.0 {
                sample_rate = rate as u32;
            }
        }
        _ => {}
    }
    if sample_rate == 0 {
        sample_rate = media_timescale;
    }
    let boxes = &body[c.p.min(body.len())..];
    let esds = find(boxes, b"esds").or_else(|| find_path(boxes, &[b"wave", b"esds"]));
    let mut extra = Vec::new();
    let codec = match typ {
        b"mp4a" => {
            let (object_type, dsi) = match esds {
                Some(e) => parse_esds(e)?,
                None => (0x40, Vec::new()),
            };
            match object_type {
                0x40 | 0x66..=0x68 => {
                    if let Some((rate, ch)) = aac_config_rate_channels(&dsi) {
                        // The standards made the field a fixed 2, and ffmpeg
                        // wrote so up to 4.4. (One channel under it may be
                        // two in truth: "parametric stereo".)
                        if ch > 2 || ch != 0 && channels != 2 {
                            channels = ch;
                        }
                        if sample_rate == 0 {
                            sample_rate = rate;
                        }
                    }
                    extra = dsi;
                    AudioCodec::Aac
                }
                0x69 | 0x6B => AudioCodec::Mp3,
                0xA5 => AudioCodec::Ac3,
                0xA6 => AudioCodec::Eac3,
                // (DTS and the kinds of DTS-HD, as ffmpeg writes them.)
                0xA9..=0xAC => AudioCodec::Unknown("dts".into()),
                0xAD => AudioCodec::Opus,
                other => AudioCodec::Unknown(format!("mp4a/0x{other:02x}")),
            }
        }
        b".mp3" => AudioCodec::Mp3,
        b"Opus" => {
            sample_rate = 48000;
            extra = find(boxes, b"dOps")
                .and_then(dops_to_opus_head)
                .unwrap_or_default();
            AudioCodec::Opus
        }
        b"fLaC" => {
            if let Some(info) = find(boxes, b"dfLa").and_then(|d| flac_streaminfo(d.get(4..)?)) {
                sample_rate = info.sample_rate;
                channels = info.channels;
                extra = info.body;
            }
            AudioCodec::Flac
        }
        b"ac-3" => {
            extra = find(boxes, b"dac3").unwrap_or_default().to_vec();
            channels = dac3_channels(&extra).unwrap_or(channels);
            AudioCodec::Ac3
        }
        b"ec-3" => {
            extra = find(boxes, b"dec3").unwrap_or_default().to_vec();
            channels = dec3_channels(&extra).unwrap_or(channels);
            AudioCodec::Eac3
        }
        b"lpcm" | b"sowt" | b"twos" | b"raw " | b"ipcm" | b"fpcm" | b"in24" | b"in32" | b"fl32"
        | b"fl64" => AudioCodec::Pcm,
        other => AudioCodec::Unknown(String::from_utf8_lossy(other).into_owned()),
    };
    let pcm_format = (codec == AudioCodec::Pcm)
        .then(|| {
            let enda = find(boxes, b"enda").or_else(|| find_path(boxes, &[b"wave", b"enda"]));
            let little_endian = enda
                .filter(|e| e.len() >= 2)
                .map(|e| u16::from_be_bytes([e[0], e[1]]) != 0);
            let pcmc = find(boxes, b"pcmC")
                .filter(|p| p.len() >= 6)
                .map(|p| (p[4], p[5]));
            mp4_pcm_format(typ, sample_size, little_endian, lpcm, pcmc)
        })
        .flatten();
    Ok(AudioEntry {
        codec,
        sample_rate,
        channels,
        extra,
        pcm_format,
    })
}

#[derive(Debug, Clone)]
struct SubtitleEntry {
    codec: SubtitleCodec,
    extra: Vec<u8>,
}

/// Text subtitle sample entries; `None` for formats we do not output.
fn parse_subtitle_entry(typ: &[u8; 4], body: &[u8]) -> Option<SubtitleEntry> {
    // SampleEntry: 6 reserved bytes + data_reference_index.
    let rest = body.get(8..).unwrap_or_default();
    match typ {
        // TextSampleEntry body (display flags, justification, colours, box, style, ftab).
        b"tx3g" => Some(SubtitleEntry {
            codec: SubtitleCodec::Tx3g,
            extra: rest.to_vec(),
        }),
        // WVTTSampleEntry: the `vttC` box holds the WebVTT file header.
        b"wvtt" => Some(SubtitleEntry {
            codec: SubtitleCodec::WebVtt,
            extra: find(rest, b"vttC").unwrap_or_default().to_vec(),
        }),
        // XMLSubtitleSampleEntry.
        b"stpp" => Some(SubtitleEntry {
            codec: SubtitleCodec::Unknown(TTML.into()),
            extra: Vec::new(),
        }),
        _ => None,
    }
}

/// How the track of a TTML segment is called: each sample is a document,
/// which [`super::segmented`] reads. (In a whole file it is not listed.)
const TTML: &str = "ttml";

/// Whether a subtitle sample only clears the screen (tx3g with empty text,
/// wvtt with only a `vtte` box); such samples are not emitted.
fn is_empty_subtitle(codec: &SubtitleCodec, data: &[u8]) -> bool {
    match codec {
        SubtitleCodec::Tx3g => data.len() < 2 || u16::from_be_bytes([data[0], data[1]]) == 0,
        SubtitleCodec::WebVtt => !children(data).any(|(t, _)| &t == b"vttc"),
        _ => data.is_empty(),
    }
}

/// Decodes the packed ISO-639-2/T language code of `mdhd`.
fn mdhd_language(packed: u16) -> String {
    let chars = [(packed >> 10) & 0x1F, (packed >> 5) & 0x1F, packed & 0x1F];
    if chars.iter().any(|&c| !(1..=26).contains(&c)) {
        // Zero, or a QuickTime numeric Macintosh language code.
        return String::new();
    }
    chars.iter().map(|&c| char::from(c as u8 + 0x60)).collect()
}

/// Null-terminated (or box-bounded) UTF-8 string.
fn box_string(b: &[u8]) -> String {
    let end = b.iter().position(|&c| c == 0).unwrap_or(b.len());
    String::from_utf8_lossy(&b[..end]).trim().to_string()
}

/// The title of a track in its `hdlr` box: MP4Box and others keep it there.
/// `None` for the name of the program that wrote the file, which most put in
/// that place ("SoundHandler").
pub fn handler_title(hdlr: &[u8]) -> Option<String> {
    let name = hdlr.get(24..)?;
    // QuickTime counts its letters in front, others end it with a zero.
    let name = match name.split_first() {
        Some((&n, rest)) if n < 32 && usize::from(n) <= rest.len() => &rest[..usize::from(n)],
        _ => name,
    };
    let name = box_string(name);
    let low = name.to_ascii_lowercase();
    let program = ["handler", "core media", "produced by", "media file"];
    let kind = [
        "",
        "audio",
        "sound",
        "video",
        "text",
        "subtitle",
        "subtitles",
    ];
    let stock = program.iter().any(|p| low.contains(p)) || kind.contains(&low.as_str());
    (!stock && !name.contains(char::is_control)).then_some(name)
}

// ---------------------------------------------------------------------------
// Tracks
// ---------------------------------------------------------------------------

#[derive(Debug)]
struct Track {
    id: u32,
    kind: TrackKind,
    /// `tkhd` "track enabled" flag (set on the default track of each kind).
    enabled: bool,
    timescale: u32,
    duration: u64,
    /// Added to every dts/pts (track timescale) to apply the edit list.
    shift: i64,
    video: Option<VideoEntry>,
    audio: Option<AudioEntry>,
    subtitle: Option<SubtitleEntry>,
    /// Language (ISO-639-2 from `mdhd`, or BCP-47 from `elng`); may be empty.
    lang: String,
    /// Track title from `udta/name` or `hdlr`; may be empty.
    title: String,
    /// Clockwise display rotation from the `tkhd` matrix.
    rotation_deg: u16,
    /// The expanded sample index (empty while `tables` is still compact).
    samples: Vec<Sample>,
    /// The track's samples in their compact `stbl` form, until the track is
    /// played ([`Track::ensure_samples`]).
    tables: Option<SampleTables>,
    /// Samples that came from `moov` (fragmented files append after them).
    moov_samples: usize,
    /// `trex` defaults for fragments.
    trex: TrexDefaults,
    /// Decode time after the last loaded sample, for fragments without `tfdt`.
    frag_dts: i64,
}

/// Per-track sample defaults (`trex`, overridden by `tfhd`).
#[derive(Debug, Clone, Copy, Default, PartialEq)]
struct TrexDefaults {
    duration: u32,
    size: u32,
    flags: u32,
}

fn parse_trex(b: &[u8]) -> Result<(u32, TrexDefaults)> {
    let mut c = Cur::new(b);
    c.full_box()?;
    let track_id = c.u32()?;
    c.u32()?; // default_sample_description_index
    Ok((
        track_id,
        TrexDefaults {
            duration: c.u32()?,
            size: c.u32()?,
            flags: c.u32()?,
        },
    ))
}

/// `sample_is_non_sync_sample` in ISO-BMFF sample flags.
const NON_SYNC: u32 = 0x1_0000;

/// What the samples of a `traf` are read by.
#[derive(Default)]
struct TrafTrack {
    trex: TrexDefaults,
    /// Its decode time when `tfdt` is absent.
    next_dts: i64,
    /// Non-video samples are always sync samples.
    video: bool,
    /// See [`SampleTables::frame`].
    frame: Option<u32>,
}

/// The samples of one `traf`.
struct TrafSamples {
    track: u32,
    samples: Vec<Sample>,
    /// Decode time after them.
    end: i64,
    /// Their time is written (`tfdt`).
    timed: bool,
}

/// Parses a `moof` payload found at file offset `moof_offset`. `track` tells
/// of each track; one it does not know is left out. `segment_base` is added to explicit `base_data_offset`s (non-zero when an
/// init segment was prepended to a media segment). `file_len` bounds the
/// sample counts a `trun` without per-sample fields may claim.
fn parse_moof(
    body: &[u8],
    moof_offset: u64,
    segment_base: u64,
    file_len: u64,
    track: impl Fn(u32) -> Option<TrafTrack>,
) -> Result<Vec<TrafSamples>> {
    let mut out = Vec::new();
    let mut prev_end = moof_offset;
    for (typ, traf) in children(body) {
        if &typ != b"traf" {
            continue;
        }
        let tfhd = find(traf, b"tfhd").ok_or_else(|| err("traf without tfhd"))?;
        let mut c = Cur::new(tfhd);
        let (_, flags) = c.full_box()?;
        let track_id = c.u32()?;
        let Some(of) = track(track_id) else {
            continue;
        };
        let (trex, video) = (of.trex, of.video);
        let base = if flags & 0x1 != 0 {
            c.u64()?.saturating_add(segment_base)
        } else if flags & 0x2_0000 != 0 {
            moof_offset
        } else {
            prev_end
        };
        if flags & 0x2 != 0 {
            c.u32()?; // sample_description_index
        }
        let def_duration = if flags & 0x8 != 0 {
            c.u32()?
        } else {
            trex.duration
        };
        let def_size = if flags & 0x10 != 0 {
            c.u32()?
        } else {
            trex.size
        };
        let def_flags = if flags & 0x20 != 0 {
            c.u32()?
        } else {
            trex.flags
        };
        let tfdt = find(traf, b"tfdt");
        let mut dts = match tfdt {
            Some(b) => {
                let mut c = Cur::new(b);
                let (version, _) = c.full_box()?;
                if version == 1 {
                    c.u64()? as i64
                } else {
                    i64::from(c.u32()?)
                }
            }
            None => of.next_dts,
        };
        let mut samples = Vec::new();
        let mut data = base;
        for (typ, trun) in children(traf) {
            if &typ != b"trun" {
                continue;
            }
            let mut c = Cur::new(trun);
            let (version, flags) = c.full_box()?;
            let count = c.u32()? as usize;
            if flags & 0x1 != 0 {
                let offset = i64::from(c.u32()? as i32);
                data = base.checked_add_signed(offset).unwrap_or(base);
            }
            let first_flags = if flags & 0x4 != 0 {
                Some(c.u32()?)
            } else {
                None
            };
            let per_sample = 4 * (flags & 0xF00).count_ones() as usize;
            // Uncompressed sound counts its frames, which are taken by the
            // block (see `build_blocks`).
            let block = match of.frame {
                Some(f) if per_sample == 0 && def_size == f && def_duration == 1 => {
                    frames_per_block(f) as usize
                }
                _ => 1,
            };
            let entries = count.div_ceil(block);
            // Samples that carry no per-sample fields cost nothing in the
            // box, so the box size cannot bound them: bound the count and
            // the bytes the constant-size samples would span instead.
            let span = (count as u64).saturating_mul(if flags & 0x200 != 0 {
                0
            } else {
                u64::from(def_size)
            });
            if count.saturating_mul(per_sample) > c.remaining()
                || entries > MAX_TRUN_SAMPLES
                || samples.len().saturating_add(entries) > MAX_SAMPLES
                || span > file_len
            {
                return Err(err("trun sample count exceeds box size"));
            }
            for i in 0..entries {
                let n = block.min(count - i * block) as u32;
                let duration = if flags & 0x100 != 0 {
                    c.u32()?
                } else {
                    def_duration * n
                };
                let size = if flags & 0x200 != 0 {
                    c.u32()?
                } else {
                    def_size * n
                };
                let sample_flags = if flags & 0x400 != 0 {
                    c.u32()?
                } else if i == 0 {
                    first_flags.unwrap_or(def_flags)
                } else {
                    def_flags
                };
                let cts = if flags & 0x800 != 0 {
                    let raw = c.u32()?;
                    if version == 1 {
                        raw as i32
                    } else {
                        i32::try_from(raw).unwrap_or(raw as i32)
                    }
                } else {
                    0
                };
                samples.push(Sample::new(
                    data,
                    size,
                    duration,
                    dts,
                    cts,
                    !video || sample_flags & NON_SYNC == 0,
                ));
                data = data.saturating_add(u64::from(size));
                dts = dts.saturating_add(i64::from(duration));
            }
        }
        prev_end = data;
        out.push(TrafSamples {
            track: track_id,
            samples,
            end: dts,
            timed: tfdt.is_some(),
        });
    }
    Ok(out)
}

/// Random access points: (seconds, fragment offset).
type SeekIndex = Vec<(f64, u64)>;

/// What a `sidx` says.
struct Sidx {
    /// The track its times are of.
    track: u32,
    /// Where each part begins, by the seconds of that track.
    parts: SeekIndex,
    /// The time and the place in the file that all of them end at.
    end: (f64, u64),
}

impl Sidx {
    /// Whether it tells of the whole file (of `file_len` bytes), and not of
    /// the first of many segments that were put one behind the other.
    fn whole(&self, file_len: u64) -> bool {
        if file_len == ENDLESS {
            return self.parts.len() > 1;
        }
        file_len.saturating_sub(self.end.1) <= file_len / 10
    }
}

/// Parses a `sidx` box that ends at `sidx_end`. `None` for indexes of indexes
/// (hierarchical `sidx`), which we do not follow.
fn parse_sidx(b: &[u8], sidx_end: u64) -> Result<Option<Sidx>> {
    let mut c = Cur::new(b);
    let (version, _) = c.full_box()?;
    let track = c.u32()?;
    let timescale = c.u32()?;
    let (mut time, first_offset) = if version == 0 {
        (u64::from(c.u32()?), u64::from(c.u32()?))
    } else {
        (c.u64()?, c.u64()?)
    };
    if timescale == 0 {
        return Ok(None);
    }
    c.u16()?; // reserved
    let count = usize::from(c.u16()?);
    if count * 12 > c.remaining() {
        return Err(err("sidx truncated"));
    }
    let secs = |time: u64| time as f64 / f64::from(timescale);
    let mut offset = sidx_end.saturating_add(first_offset);
    let mut parts = Vec::with_capacity(count);
    for _ in 0..count {
        let reference = c.u32()?;
        let duration = c.u32()?;
        c.u32()?; // SAP flags
        if reference & 0x8000_0000 != 0 {
            return Ok(None);
        }
        parts.push((secs(time), offset));
        offset = offset.saturating_add(u64::from(reference & 0x7FFF_FFFF));
        time = time.saturating_add(u64::from(duration));
    }
    let end = (secs(time), offset);
    Ok((!parts.is_empty()).then_some(Sidx { track, parts, end }))
}

/// `tfra` entries of `mfra`: track ID -> [(time in track units, moof offset)].
fn parse_mfra(b: &[u8]) -> Vec<(u32, Vec<(i64, u64)>)> {
    let parse = |t: &[u8]| -> Result<(u32, Vec<(i64, u64)>)> {
        let mut c = Cur::new(t);
        let (version, _) = c.full_box()?;
        let track_id = c.u32()?;
        let sizes = c.u32()?;
        let n = c.u32()? as usize;
        let skip =
            ((sizes >> 4) & 3) as usize + ((sizes >> 2) & 3) as usize + (sizes & 3) as usize + 3;
        let entry = if version == 1 { 16 } else { 8 } + skip;
        if n.saturating_mul(entry) > c.remaining() {
            return Err(err("tfra truncated"));
        }
        let mut entries = Vec::with_capacity(n);
        for _ in 0..n {
            let (time, offset) = if version == 1 {
                (c.u64()? as i64, c.u64()?)
            } else {
                (i64::from(c.u32()?), u64::from(c.u32()?))
            };
            c.skip(skip)?;
            entries.push((time, offset));
        }
        Ok((track_id, entries))
    };
    children(b)
        .filter(|(t, _)| t == b"tfra")
        .filter_map(|(_, t)| parse(t).ok())
        .collect()
}

impl Track {
    fn secs(&self, t: i64) -> f64 {
        t.saturating_add(self.shift) as f64 / f64::from(self.timescale)
    }
    fn dts_secs(&self, s: &Sample) -> f64 {
        self.secs(s.dts())
    }
    fn pts_secs(&self, s: &Sample) -> f64 {
        self.secs(s.dts().saturating_add(i64::from(s.cts)))
    }
    fn duration_secs(&self) -> f64 {
        if self.duration > 0 {
            return self.duration as f64 / f64::from(self.timescale);
        }
        let end = match &self.tables {
            Some(t) => t.total_duration(),
            None => self.samples.last().map_or(0, Sample::end),
        };
        end as f64 / f64::from(self.timescale)
    }
    /// Samples of the track, expanded or not.
    fn sample_count(&self) -> usize {
        self.tables
            .as_ref()
            .map_or(self.samples.len(), |t| t.sizes.len())
    }
    /// Expands the compact tables into the per-sample index (once; a track
    /// nobody plays never pays for it).
    fn ensure_samples(&mut self) -> Result<()> {
        if let Some(tables) = &self.tables {
            let samples = build_samples(tables)?;
            self.moov_samples = samples.len();
            self.samples = samples;
            self.tables = None;
        }
        Ok(())
    }
    /// First sample whose DTS is at or after `secs`.
    fn first_at(&self, secs: f64) -> usize {
        self.samples.partition_point(|s| self.dts_secs(s) < secs)
    }
    /// First sample still showing at `secs` (end time after it).
    fn first_ending_after(&self, secs: f64) -> usize {
        self.samples.partition_point(|s| self.secs(s.end()) <= secs)
    }
    fn audio_info(&self) -> AudioTrackInfo {
        let a = self.audio.clone().unwrap_or_else(|| AudioEntry {
            codec: AudioCodec::Unknown(String::new()),
            sample_rate: self.timescale,
            channels: 0,
            extra: Vec::new(),
            pcm_format: None,
        });
        AudioTrackInfo {
            track_id: self.id,
            codec: a.codec,
            sample_rate: a.sample_rate,
            channels: a.channels,
            extra_data: a.extra,
            duration_secs: self.duration_secs(),
            lang: self.lang.clone(),
            title: self.title.clone(),
            default: self.enabled,
            forced: false,
            pcm_format: a.pcm_format,
        }
    }
    /// Its lines, of a subtitle track: samples too small for a text only clear the screen.
    fn lines(&self) -> Option<TrackLines> {
        let codec = self.subtitle.as_ref()?.codec.clone();
        let nothing = match codec {
            SubtitleCodec::Tx3g => 2,
            SubtitleCodec::WebVtt => 8,
            _ => 0,
        };
        let built;
        let samples = match &self.tables {
            Some(tables) => {
                built = build_samples(tables).ok()?;
                &built
            }
            None => &self.samples,
        };
        let line = |s: &Sample| {
            let from = self.pts_secs(s);
            let to = from + f64::from(s.duration) / f64::from(self.timescale);
            (Line { from, to }, (s.offset(), s.size()))
        };
        let texts = samples.iter().filter(|s| s.size() > nothing);
        Some(TrackLines {
            track: self.id,
            codec,
            lines: texts.map(line).collect(),
        })
    }
    fn subtitle_info(&self) -> Option<SubtitleTrackInfo> {
        let s = self.subtitle.clone()?;
        Some(SubtitleTrackInfo {
            track_id: self.id,
            codec: s.codec,
            lang: self.lang.clone(),
            title: self.title.clone(),
            default: self.enabled,
            forced: false,
            extra_data: s.extra,
        })
    }
}

/// Nero `chpl` chapters (`moov/udta/chpl`), sorted by start time. Stops
/// quietly at a truncated entry.
fn parse_chpl(b: &[u8]) -> Vec<ChapterInfo> {
    let mut c = Cur::new(b);
    let mut chapters = Vec::new();
    let Ok((version, _)) = c.full_box() else {
        return chapters;
    };
    if version == 1 && c.skip(4).is_err() {
        return chapters;
    }
    let Ok(count) = c.u8() else {
        return chapters;
    };
    for _ in 0..count {
        let Ok(ts) = c.u64() else { break };
        let Ok(len) = c.u8() else { break };
        let Ok(title) = c.bytes(usize::from(len)) else {
            break;
        };
        chapters.push(ChapterInfo {
            start_secs: ts as f64 / 1e7,
            end_secs: None,
            title: String::from_utf8_lossy(title).into_owned(),
        });
    }
    chapters.sort_by(|a, b| a.start_secs.total_cmp(&b.start_secs));
    chapters
}

fn parse_edit_shift(
    edts: Option<&[u8]>,
    movie_timescale: u32,
    track_timescale: u32,
) -> Result<i64> {
    let Some(elst) = edts.and_then(|e| find(e, b"elst")) else {
        return Ok(0);
    };
    let mut c = Cur::new(elst);
    let (version, _) = c.full_box()?;
    let n = c.count(if version == 1 { 20 } else { 12 })?;
    let mut empty = 0i64;
    let mut start = 0i64;
    for _ in 0..n {
        let (seg_dur, media_time) = if version == 1 {
            (c.u64()? as i64, c.u64()? as i64)
        } else {
            (i64::from(c.u32()?), i64::from(c.u32()? as i32))
        };
        c.skip(4)?; // media_rate
        if media_time == -1 {
            empty = empty.saturating_add(seg_dur);
        } else {
            start = media_time;
            break;
        }
    }
    let delay = if movie_timescale > 0 {
        let scaled = i128::from(empty) * i128::from(track_timescale) / i128::from(movie_timescale);
        scaled.clamp(i128::from(i64::MIN), i128::from(i64::MAX)) as i64
    } else {
        0
    };
    Ok(delay.saturating_sub(start))
}

fn parse_trak(trak: &[u8], movie_timescale: u32, file_len: u64) -> Result<Option<Track>> {
    let tkhd = find(trak, b"tkhd").ok_or_else(|| err("trak without tkhd"))?;
    let mut c = Cur::new(tkhd);
    let (version, flags) = c.full_box()?;
    c.skip(if version == 1 { 16 } else { 8 })?;
    let id = c.u32()?;
    // reserved + duration, reserved, layer, alternate group, volume, reserved.
    let rotation_deg = c
        .skip(if version == 1 { 12 } else { 8 } + 16)
        .and_then(|_| {
            let a = c.u32()? as i32;
            let b = c.u32()? as i32;
            Ok(matrix_rotation(a, b))
        })
        .unwrap_or(0);

    let mdia = find(trak, b"mdia").ok_or_else(|| err("trak without mdia"))?;
    let mdhd = find(mdia, b"mdhd").ok_or_else(|| err("mdia without mdhd"))?;
    let mut c = Cur::new(mdhd);
    let (version, _) = c.full_box()?;
    let (timescale, duration) = if version == 1 {
        c.skip(16)?;
        (c.u32()?, c.u64()?)
    } else {
        c.skip(8)?;
        (c.u32()?, u64::from(c.u32()?))
    };
    if timescale == 0 {
        return Err(err(format!("track {id} has a zero timescale")));
    }
    let mut lang = c.u16().map(mdhd_language).unwrap_or_default();
    if let Some(elng) = find(mdia, b"elng").and_then(|e| e.get(4..)) {
        let tag = box_string(elng);
        if !tag.is_empty() {
            lang = tag;
        }
    }

    let hdlr = find(mdia, b"hdlr").ok_or_else(|| err("mdia without hdlr"))?;
    let handler = hdlr.get(8..12).ok_or_else(|| err("short hdlr"))?;
    let kind = match handler {
        b"vide" => TrackKind::Video,
        b"soun" => TrackKind::Audio,
        b"sbtl" | b"text" | b"subt" => TrackKind::Subtitle,
        _ => return Ok(None),
    };

    let stbl = find_path(mdia, &[b"minf", b"stbl"]).ok_or_else(|| err("track without stbl"))?;
    let stsd = find(stbl, b"stsd").ok_or_else(|| err("stbl without stsd"))?;
    let entry = stsd
        .get(8..)
        .map(children)
        .and_then(|e| e.into_iter().next());
    let Some((entry_type, entry_body)) = entry else {
        return Ok(None);
    };
    let (mut video, mut audio, mut subtitle) = (None, None, None);
    match kind {
        TrackKind::Video => video = Some(parse_video_entry(&entry_type, entry_body)?),
        TrackKind::Audio => audio = Some(parse_audio_entry(&entry_type, entry_body, timescale)?),
        TrackKind::Subtitle => match parse_subtitle_entry(&entry_type, entry_body) {
            Some(s) => subtitle = Some(s),
            None => return Ok(None),
        },
    }
    let title = find_path(trak, &[b"udta", b"name"])
        .map(box_string)
        .filter(|t| !t.is_empty())
        .or_else(|| handler_title(hdlr))
        .unwrap_or_default();
    if lang.is_empty() || lang.eq_ignore_ascii_case("und") {
        lang = crate::language_of_name(&title)
            .unwrap_or_default()
            .to_owned();
    }

    // The tables stay compact: only the tracks that get played are expanded
    // (see `Track::ensure_samples`), and a duplicate video track never is.
    let mut tables = parse_tables(stbl)?;
    tables.frame = audio.as_ref().and_then(AudioEntry::frame);
    // Constant-size samples must fit the file; their count costs no bytes.
    if let (SizeTable::Constant { size, count }, None) = (&tables.sizes, tables.counts_frames()) {
        if (*count as u64).saturating_mul(u64::from(*size)) > file_len {
            return Err(err("constant-size sample table exceeds the file"));
        }
    }
    tables.validate()?;
    let shift = parse_edit_shift(find(trak, b"edts"), movie_timescale, timescale)?;
    let frag_dts = tables.total_duration();
    Ok(Some(Track {
        id,
        kind,
        enabled: flags & 1 != 0,
        timescale,
        duration,
        shift,
        video,
        audio,
        subtitle,
        lang,
        title,
        rotation_deg,
        moov_samples: 0,
        samples: Vec::new(),
        tables: Some(tables),
        trex: TrexDefaults::default(),
        frag_dts,
    }))
}

/// What the top-level scan found.
#[derive(Debug, Default)]
struct TopLevel {
    moov: Vec<u8>,
    /// `moov` has `mvex`, or a `moof` was seen.
    fragmented: bool,
    /// Offset of the first `moof`.
    first_moof: Option<u64>,
    /// The first top-level `sidx` and the offset just past it.
    sidx: Option<(Vec<u8>, u64)>,
}

/// Scans top-level boxes and loads the `moov` payload.
fn read_moov<R: Read + Seek>(r: &mut R, file_len: u64, access: Access) -> Result<TopLevel> {
    let mut pos = 0u64;
    let mut top = TopLevel::default();
    let mut moov = None;
    while pos + 8 <= file_len {
        r.seek(SeekFrom::Start(pos))?;
        let mut h = [0u8; 8];
        match r.read_exact(&mut h) {
            // (Its length was not known: this is its end.)
            Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => break,
            read => read?,
        }
        let typ = [h[4], h[5], h[6], h[7]];
        let mut header = 8u64;
        let size = match u32::from_be_bytes([h[0], h[1], h[2], h[3]]) {
            0 => file_len - pos,
            1 => {
                let mut l = [0u8; 8];
                r.read_exact(&mut l)?;
                header = 16;
                u64::from_be_bytes(l)
            }
            s => u64::from(s),
        };
        if size < header {
            break;
        }
        match &typ {
            b"moov" => {
                let len = size.min(file_len - pos) - header;
                if len > MAX_MOOV {
                    return Err(err("moov box too large"));
                }
                let mut buf = vec![0u8; len as usize];
                r.read_exact(&mut buf)?;
                // Only a fragmented file carries `mvex`. Without it (and with
                // no `moof` seen before `moov`) a fast-start file's `mdat` is
                // all that follows: skip the scan past it, which over HTTP is
                // a Range request to EOF on every start.
                let has_mvex = find(&buf, b"mvex").is_some();
                top.fragmented |= has_mvex;
                moov = Some(buf);
                if !top.fragmented {
                    break;
                }
            }
            b"moof" => {
                top.fragmented = true;
                top.first_moof.get_or_insert(pos);
            }
            b"sidx"
                if top.sidx.is_none() && size <= file_len - pos && size - header <= MAX_MOOF =>
            {
                let mut buf = vec![0u8; (size - header) as usize];
                r.read_exact(&mut buf)?;
                top.sidx = Some((buf, pos + size));
            }
            // All of the film would come by, and then once more to be seen.
            b"mdat" if moov.is_none() && access != Access::Anywhere && size > MOST_BEFORE_INDEX => {
                return Err(err(
                    "the index stands behind the film, which only comes front to back",
                ));
            }
            _ => {}
        }
        if moov.is_some() && top.first_moof.is_some() {
            break;
        }
        pos = pos.saturating_add(size);
    }
    top.moov = moov.ok_or_else(|| err("no moov box (not an MP4 file?)"))?;
    Ok(top)
}

// ---------------------------------------------------------------------------
// Byte source
// ---------------------------------------------------------------------------

/// One buffered stretch of the stream.
struct Window {
    /// File offset of `data[0]`.
    start: u64,
    data: Vec<u8>,
    /// When it was last used (LRU).
    stamp: u64,
}

impl Window {
    fn end(&self) -> u64 {
        self.start + self.data.len() as u64
    }

    fn contains(&self, at: u64) -> bool {
        at >= self.start && at < self.end()
    }
}

/// Buffered random access to a stream through two windows. A progressive
/// file interleaves its tracks, and the demuxer reads their samples in DTS
/// order: video, audio, video, ... A single read buffer is thrown away and
/// refilled at every switch; here each track keeps its own window, which
/// keeps rolling forward through its part of the file.
struct WindowReader {
    inner: Box<dyn ReadSeek>,
    /// Where `inner` is positioned (`u64::MAX`: unknown after an error).
    inner_pos: u64,
    len: u64,
    /// Cursor of the `Read` / `Seek` interface (used while opening).
    pos: u64,
    windows: [Window; 2],
    tick: u64,
}

impl WindowReader {
    /// Reads `inner`, which stands at its start and is `len` bytes long.
    fn new(inner: Box<dyn ReadSeek>, len: u64) -> Self {
        let window = || Window {
            start: 0,
            data: Vec::new(),
            stamp: 0,
        };
        Self {
            inner,
            inner_pos: 0,
            len,
            pos: 0,
            windows: [window(), window()],
            tick: 0,
        }
    }

    fn position_inner(&mut self, at: u64) -> io::Result<()> {
        if self.inner_pos != at {
            self.inner_pos = u64::MAX;
            self.inner.seek(SeekFrom::Start(at))?;
            self.inner_pos = at;
        }
        Ok(())
    }

    /// Reads `size` bytes at `at` straight from the stream into `out`,
    /// without touching the windows (requests as large as a window or more
    /// would only flush them).
    fn read_direct(&mut self, at: u64, size: usize, out: &mut Vec<u8>) -> io::Result<()> {
        self.position_inner(at)?;
        let before = out.len();
        self.inner_pos = u64::MAX;
        let got = (&mut self.inner).take(size as u64).read_to_end(out)?;
        self.inner_pos = at + got as u64;
        if got != size {
            out.truncate(before);
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        Ok(())
    }

    /// Replaces the window `slot` with the stream's bytes from `at`: at
    /// least `needed` of them (unless the stream ends first), and no more
    /// than one window. Once `needed` bytes are in, the loop stops: a
    /// stream that can hand over what it already holds (HTTP blocks in the
    /// cache) is not made to wait for the rest of the window.
    fn fill(&mut self, slot: usize, at: u64, needed: usize) -> io::Result<()> {
        let want = capped_len(self.len.saturating_sub(at), WINDOW);
        self.windows[slot].start = at;
        let mut data = std::mem::take(&mut self.windows[slot].data);
        if want == 0 {
            data.clear();
            self.windows[slot].data = data;
            return Ok(());
        }
        let needed = needed.clamp(1, want);
        if let Err(e) = self.position_inner(at) {
            data.clear();
            self.windows[slot].data = data;
            return Err(e);
        }
        self.inner_pos = u64::MAX;
        // The buffer keeps its old bytes (they are overwritten, and cut off
        // below what was read): refilling a full window does not zero it.
        data.resize(want, 0);
        let mut got = 0usize;
        let mut result = Ok(());
        while got < needed {
            match self.inner.read(&mut data[got..]) {
                Ok(0) => break,
                Ok(n) => got += n,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(e) => {
                    result = Err(e);
                    break;
                }
            }
        }
        data.truncate(got);
        if result.is_ok() {
            self.inner_pos = at + got as u64;
        }
        self.windows[slot].data = data;
        result
    }

    /// The window to refill for a miss at `at`: the one that ends closest
    /// before it (the track reading on through its part of the file), else
    /// the least recently used.
    fn victim(&self, at: u64) -> usize {
        let continues = |w: &Window| {
            let end = w.end();
            (at >= end && at - end < 4 * WINDOW as u64).then(|| at - end)
        };
        let next = (0..2)
            .filter_map(|i| continues(&self.windows[i]).map(|gap| (gap, i)))
            .min()
            .map(|(_, i)| i);
        next.unwrap_or_else(|| usize::from(self.windows[1].stamp < self.windows[0].stamp))
    }

    /// The window holding `at`, filling one when none does.
    fn window_at(&mut self, at: u64, needed: usize) -> io::Result<usize> {
        self.tick += 1;
        let slot = match (0..2).find(|&i| self.windows[i].contains(at)) {
            Some(i) => i,
            None => {
                let i = self.victim(at);
                self.fill(i, at, needed)?;
                if !self.windows[i].contains(at) {
                    return Err(io::ErrorKind::UnexpectedEof.into());
                }
                i
            }
        };
        self.windows[slot].stamp = self.tick;
        Ok(slot)
    }

    fn read_at(&mut self, offset: u64, size: usize) -> io::Result<Vec<u8>> {
        if offset.saturating_add(size as u64) > self.len {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        // Filled by copying: no zeroing of bytes about to be overwritten.
        let mut out = Vec::with_capacity(size);
        if size >= WINDOW {
            self.read_direct(offset, size, &mut out)?;
            return Ok(out);
        }
        let mut at = offset;
        while out.len() < size {
            let slot = self.window_at(at, size - out.len())?;
            let w = &self.windows[slot];
            let from = (at - w.start) as usize;
            let n = (size - out.len()).min(w.data.len() - from);
            out.extend_from_slice(&w.data[from..from + n]);
            at += n as u64;
        }
        Ok(out)
    }
}

impl Read for WindowReader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = capped_len(self.len.saturating_sub(self.pos), buf.len());
        if n == 0 {
            return Ok(0);
        }
        let n = if n >= WINDOW {
            self.position_inner(self.pos)?;
            self.inner_pos = u64::MAX;
            let got = self.inner.read(&mut buf[..n])?;
            self.inner_pos = self.pos + got as u64;
            got
        } else {
            let slot = self.window_at(self.pos, n)?;
            let w = &self.windows[slot];
            let from = (self.pos - w.start) as usize;
            let n = n.min(w.data.len() - from);
            buf[..n].copy_from_slice(&w.data[from..from + n]);
            n
        };
        self.pos += n as u64;
        Ok(n)
    }
}

impl Seek for WindowReader {
    fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
        let target = match pos {
            SeekFrom::Start(n) => Some(n),
            SeekFrom::End(d) => self.len.checked_add_signed(d),
            SeekFrom::Current(d) => self.pos.checked_add_signed(d),
        };
        self.pos = target.ok_or_else(|| {
            io::Error::new(io::ErrorKind::InvalidInput, "seek to a negative position")
        })?;
        Ok(self.pos)
    }
}

/// A segment held in memory, as the bytes of its init section and of the
/// media segment that follows it (the caller's own vectors: nothing is
/// joined into a third buffer).
struct MemSource {
    init: Arc<Vec<u8>>,
    segment: Arc<Vec<u8>>,
    pos: u64,
}

impl MemSource {
    fn len(&self) -> u64 {
        (self.init.len() + self.segment.len()) as u64
    }

    /// Copies the `out.len()` bytes at `offset` into `out`.
    fn read_into(&self, offset: u64, out: &mut [u8]) -> io::Result<()> {
        if offset.saturating_add(out.len() as u64) > self.len() {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        let (offset, end) = (offset as usize, offset as usize + out.len());
        let split = self.init.len();
        let mut done = 0;
        if offset < split {
            let n = end.min(split) - offset;
            out[..n].copy_from_slice(&self.init[offset..offset + n]);
            done = n;
        }
        if end > split {
            let from = offset.max(split) - split;
            let rest = out.len() - done;
            out[done..].copy_from_slice(&self.segment[from..from + rest]);
        }
        Ok(())
    }

    fn read_at(&self, offset: u64, size: usize) -> io::Result<Vec<u8>> {
        if offset.saturating_add(size as u64) > self.len() {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        let mut out = vec![0u8; size];
        self.read_into(offset, &mut out)?;
        Ok(out)
    }
}

impl Read for MemSource {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = buf.len().min(self.len().saturating_sub(self.pos) as usize);
        self.read_into(self.pos, &mut buf[..n])?;
        self.pos += n as u64;
        Ok(n)
    }
}

impl Seek for MemSource {
    fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
        let target = match pos {
            SeekFrom::Start(n) => Some(n),
            SeekFrom::End(d) => self.len().checked_add_signed(d),
            SeekFrom::Current(d) => self.pos.checked_add_signed(d),
        };
        self.pos = target.ok_or_else(|| {
            io::Error::new(io::ErrorKind::InvalidInput, "seek to a negative position")
        })?;
        Ok(self.pos)
    }
}

/// Where the demuxer's bytes come from.
enum Source {
    /// A file or an HTTP stream, read through two windows.
    Stream(WindowReader),
    /// A segment in memory (HLS fMP4): sliced, never buffered again.
    Memory(MemSource),
}

impl Source {
    fn len(&self) -> u64 {
        match self {
            Source::Stream(r) => r.len,
            Source::Memory(m) => m.len(),
        }
    }

    /// `size` bytes at `offset`.
    fn read_at(&mut self, offset: u64, size: u32) -> Result<Vec<u8>> {
        Ok(match self {
            Source::Stream(r) => r.read_at(offset, size as usize)?,
            Source::Memory(m) => m.read_at(offset, size as usize)?,
        })
    }
}

impl Read for Source {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        match self {
            Source::Stream(r) => r.read(buf),
            Source::Memory(m) => m.read(buf),
        }
    }
}

impl Seek for Source {
    fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
        match self {
            Source::Stream(r) => r.seek(pos),
            Source::Memory(m) => m.seek(pos),
        }
    }
}

/// On-demand state of a fragmented file.
#[derive(Debug)]
struct Fragments {
    /// File offset of the next top-level box to examine.
    next_box: u64,
    /// Offset of the first `moof`.
    first: u64,
    /// Where the loaded fragment samples start (`first`, or a seek point).
    loaded_from: u64,
    /// Every top-level box has been examined.
    done: bool,
    /// Random access points (seconds, fragment offset), sorted by time.
    index: Vec<(f64, u64)>,
    /// The file says itself where they all are; otherwise these are the ones
    /// found so far (see [`Mp4Demuxer::find_fragment`]).
    whole_index: bool,
    /// Added to explicit `base_data_offset`s (see [`parse_moof`]).
    segment_base: u64,
    /// Consumed samples were dropped from the front of the loaded ones, so
    /// they no longer reach back to where `loaded_from` says.
    trimmed: bool,
}

// ---------------------------------------------------------------------------
// Demuxer
// ---------------------------------------------------------------------------

/// MP4 demuxer: one video track, a selectable audio track and an optional
/// text subtitle track.
pub struct Mp4Demuxer {
    reader: Source,
    file_len: u64,
    info: MediaInfo,
    /// Every usable track, in container order.
    tracks: Vec<Track>,
    /// Active tracks (indices into `tracks`).
    video: Option<usize>,
    audio: Option<usize>,
    subtitle: Option<usize>,
    /// A second subtitle track, see [`Demuxer::subtitles_beside`].
    beside: Option<usize>,
    /// Next sample to deliver, per track.
    next: Vec<usize>,
    /// DTS of the last delivered packet (or the seek point); `None` before
    /// the first packet. Newly selected tracks resume from here.
    position: Option<f64>,
    /// Fragment state of a fragmented file.
    frag: Option<Fragments>,
    /// Any part of it can be read at its own cost, not only front to back.
    searchable: bool,
    /// Packets since the sample index was last trimmed.
    trim_tick: u32,
}

impl Mp4Demuxer {
    /// Opens a local MP4/MOV file.
    pub fn open(path: &Path) -> Result<Self> {
        Self::open_reader(Box::new(File::open(path)?))
    }

    /// Opens MP4/MOV data from any seekable byte source (file, HTTP stream).
    pub fn open_reader(reader: Box<dyn ReadSeek>) -> Result<Self> {
        Self::open_with(reader, Access::Anywhere)
    }

    /// [`Mp4Demuxer::open_reader`] of a source that may not be readable from
    /// everywhere.
    pub(crate) fn open_with(mut reader: Box<dyn ReadSeek>, access: Access) -> Result<Self> {
        let len = access.length(&mut *reader)?;
        Self::open_with_base(Source::Stream(WindowReader::new(reader, len)), 0, access)
    }

    /// Opens an fMP4 / CMAF media segment with the init segment (`ftyp` +
    /// `moov`) it refers to, as HLS `#EXT-X-MAP` and DASH deliver them.
    pub fn open_segment(init: &[u8], segment: &[u8]) -> Result<Self> {
        Self::open_segment_owned(Arc::new(init.to_vec()), Arc::new(segment.to_vec()))
    }

    /// [`Mp4Demuxer::open_segment`] for bytes that others hold too: they are
    /// used where they are, without a copy (and without a joined copy of
    /// `init` and the segment).
    pub fn open_segment_owned(init: Arc<Vec<u8>>, segment: Arc<Vec<u8>>) -> Result<Self> {
        let base = init.len() as u64;
        let source = Source::Memory(MemSource {
            init,
            segment,
            pos: 0,
        });
        Self::open_with_base(source, base, Access::Anywhere)
    }

    /// A segment of subtitles alone: its first track is read.
    pub(crate) fn open_texts(init: Arc<Vec<u8>>, segment: Arc<Vec<u8>>) -> Result<Self> {
        let mut d = Self::open_segment_owned(init, segment)?;
        let first = d.info.subtitle_tracks.first().map(|t| t.track_id);
        d.select_subtitle_track(Some(
            first.ok_or_else(|| err("no subtitles in this segment"))?,
        ))?;
        Ok(d)
    }

    fn open_with_base(mut reader: Source, segment_base: u64, access: Access) -> Result<Self> {
        let file_len = reader.len();
        let segment = matches!(reader, Source::Memory(_));
        let top = read_moov(&mut reader, file_len, access)?;
        let moov = &top.moov;

        let mvhd = find(moov, b"mvhd").ok_or_else(|| err("moov without mvhd"))?;
        let mut c = Cur::new(mvhd);
        let (version, _) = c.full_box()?;
        let (movie_timescale, movie_duration) = if version == 1 {
            c.skip(16)?;
            (c.u32()?, c.u64()?)
        } else {
            c.skip(8)?;
            (c.u32()?, u64::from(c.u32()?))
        };
        let mvex = find(moov, b"mvex");
        let mut trex = std::collections::HashMap::new();
        let mut fragment_duration = 0u64;
        for (typ, body) in children(mvex.unwrap_or_default()) {
            match &typ {
                b"trex" => {
                    if let Ok((id, d)) = parse_trex(body) {
                        trex.insert(id, d);
                    }
                }
                b"mehd" => {
                    let mut c = Cur::new(body);
                    if let Ok((v, _)) = c.full_box() {
                        fragment_duration = if v == 1 {
                            c.u64().unwrap_or(0)
                        } else {
                            u64::from(c.u32().unwrap_or(0))
                        };
                    }
                }
                _ => {}
            }
        }

        let mut tracks: Vec<Track> = Vec::new();
        let mut have_video = false;
        for (typ, body) in children(moov) {
            if &typ != b"trak" {
                continue;
            }
            let mut track = match parse_trak(body, movie_timescale, file_len) {
                Ok(Some(t)) => t,
                Ok(None) => continue,
                Err(e) => {
                    log::warn!("mp4: skipping track: {e}");
                    continue;
                }
            };
            if track.sample_count() == 0 && !top.fragmented {
                continue;
            }
            let document = SubtitleCodec::Unknown(TTML.into());
            if !segment && track.subtitle.as_ref().is_some_and(|s| s.codec == document) {
                continue;
            }
            track.trex = trex.get(&track.id).copied().unwrap_or_default();
            // Only the first video track is ever played.
            if track.kind == TrackKind::Video {
                if have_video {
                    continue;
                }
                have_video = true;
            }
            tracks.push(track);
        }
        let video = tracks.iter().position(|t| t.kind == TrackKind::Video);
        let audio_slots: Vec<usize> = (0..tracks.len())
            .filter(|&i| tracks[i].kind == TrackKind::Audio)
            .collect();
        let texts = segment && tracks.iter().any(|t| t.kind == TrackKind::Subtitle);
        if video.is_none() && audio_slots.is_empty() && !texts {
            return Err(err("no playable audio or video track"));
        }
        // Default audio: the enabled track with a known codec (TrueHD / DTS
        // fourccs count), else any known codec, else the first.
        let known = |i: &&usize| match tracks[**i].audio.as_ref().map(|a| &a.codec) {
            None => false,
            Some(c @ AudioCodec::Unknown(_)) => crate::audio::has_native_decoder(c),
            Some(_) => true,
        };
        let audio = audio_slots
            .iter()
            .filter(known)
            .find(|&&i| tracks[i].enabled)
            .or_else(|| audio_slots.iter().find(known))
            .or(audio_slots.first())
            .copied();
        let chapters = find_path(moov, &[b"udta", b"chpl"])
            .map(parse_chpl)
            .unwrap_or_default();
        // Where the samples in `moov` itself end.
        let in_moov = tracks
            .iter()
            .map(|t| t.secs(t.frag_dts))
            .fold(0.0, f64::max);

        // Expand only what plays: the video track and the default audio
        // track. The other audio and subtitle tracks stay in their compact
        // form until selected (the sample index costs 24 bytes a sample).
        // Fragmented files have no real tables to speak of: expand them all.
        for (i, t) in tracks.iter_mut().enumerate() {
            if top.fragmented || Some(i) == video || Some(i) == audio {
                t.ensure_samples()?;
            }
        }
        let next = vec![0; tracks.len()];
        let mut d = Self {
            reader,
            file_len,
            info: MediaInfo::default(),
            tracks,
            video,
            audio,
            subtitle: None,
            beside: None,
            next,
            position: None,
            frag: None,
            searchable: access == Access::Anywhere && !segment,
            trim_tick: 0,
        };

        // Fragmented: index, then the first fragment (for the frame rate).
        let mut frag_end = None;
        if top.fragmented {
            let first = top.first_moof.unwrap_or(file_len);
            let mut index = Vec::new();
            let sidx = top.sidx.as_ref();
            let sidx = sidx.and_then(|(body, end)| parse_sidx(body, *end).ok().flatten());
            // Segments that were joined to one file have an index each, and
            // the first knows of its own alone.
            if let Some(sidx) = sidx.filter(|s| segment || s.whole(file_len)) {
                let track = d.tracks.iter().find(|t| t.id == sidx.track);
                let shift = track.map_or(0.0, |t| t.shift as f64 / f64::from(t.timescale));
                index = sidx.parts.iter().map(|&(t, o)| (t + shift, o)).collect();
                frag_end = Some(sidx.end.0 + shift);
            }
            if index.is_empty() && access == Access::Anywhere {
                if let Some(slot) = video.or(audio) {
                    index = d.read_mfra_index(slot);
                }
            }
            index.sort_by(|a, b| a.0.total_cmp(&b.0));
            d.frag = Some(Fragments {
                next_box: first,
                first,
                loaded_from: first,
                done: top.first_moof.is_none(),
                whole_index: !index.is_empty(),
                index,
                segment_base,
                trimmed: false,
            });
            if d.tracks.iter().all(|t| t.samples.is_empty()) {
                d.load_fragment()?;
            }
            // (A segment in memory gets its length from the playlist.)
            if frag_end.is_none() && fragment_duration == 0 && access == Access::Anywhere {
                frag_end = d.probe_last_fragment_end();
                if frag_end.is_none() && !segment {
                    frag_end = d.scan_last_fragment_end();
                }
            }
        }
        // (The parts of a stream keep its clock: it is the playlist's.)
        let start = if segment {
            0.0
        } else {
            d.count_from_the_start()
        };

        let mut info = MediaInfo::default();
        if let Some((t, v)) = video.and_then(|i| Some((&d.tracks[i], d.tracks[i].video.clone()?))) {
            let dur = t.duration_secs();
            let span: i64 = t.samples.iter().map(|s| i64::from(s.duration)).sum();
            let fps = if span > 0 {
                t.samples.len() as f64 * f64::from(t.timescale) / span as f64
            } else {
                0.0
            };
            info.video = Some(VideoTrackInfo {
                track_id: t.id,
                codec: v.codec,
                width: v.width,
                height: v.height,
                fps,
                timescale: t.timescale,
                duration_secs: dur,
                extra_data: v.extra,
                nal_length_size: v.nal_length_size,
                color_space: v.color_space,
                color_range: v.color_range,
                transfer: v.transfer,
                hdr_metadata: v.hdr,
                sar: v.sar,
                rotation_deg: t.rotation_deg,
                dolby_vision_profile: v.dolby_vision_profile,
                dolby_vision_base: v.dolby_vision_base,
            });
        }
        info.audio_tracks = audio_slots
            .iter()
            .map(|&i| d.tracks[i].audio_info())
            .collect();
        info.audio = audio.map(|i| d.tracks[i].audio_info());
        info.subtitle_tracks = d.tracks.iter().filter_map(Track::subtitle_info).collect();
        info.chapters = chapters_from(chapters, start);
        let stated = |v: u64| {
            let some = v > 0 && v != u64::from(u32::MAX) && v != u64::MAX;
            (movie_timescale > 0 && some).then(|| v as f64 / f64::from(movie_timescale))
        };
        let movie = stated(movie_duration);
        let longest = [video, audio]
            .into_iter()
            .flatten()
            .map(|i| d.tracks[i].duration_secs())
            .fold(0.0, f64::max);
        info.duration_secs = if d.frag.is_none() {
            movie.map_or(longest, |m| m - start)
        } else if segment {
            movie
                .or(stated(fragment_duration))
                .or(frag_end)
                .unwrap_or(longest)
        } else {
            // `mvhd` need not count more than the samples that `moov` holds
            // itself: of a film as ffmpeg's `frag_keyframe` writes it, that
            // is the first second or so. What nobody tells is unknown, 0:
            // the first fragment says nothing about the others.
            let movie = movie.filter(|m| *m > in_moov + 1.0);
            let ends = [
                movie,
                stated(fragment_duration),
                frag_end.map(|e| e - start),
            ];
            ends.into_iter().flatten().fold(0.0, f64::max)
        };
        if d.frag.is_some() {
            // Track durations of fragmented files are unknown up front.
            if let Some(v) = info.video.as_mut() {
                v.duration_secs = info.duration_secs;
            }
            for a in info.audio_tracks.iter_mut().chain(info.audio.as_mut()) {
                a.duration_secs = info.duration_secs;
            }
        }
        d.info = info;
        Ok(d)
    }

    /// Counts all times from the first one where that is far from 0: of a
    /// part cut out of a film with its old times, or of a recording with the
    /// broadcaster's clock. Returns what was taken off, in seconds.
    fn count_from_the_start(&mut self) -> f64 {
        let first = |t: &Track| match t.samples.first() {
            Some(s) => Some(t.dts_secs(s)),
            None => (t.kind != TrackKind::Subtitle && t.sample_count() > 0).then(|| t.secs(0)),
        };
        let start = self.tracks.iter().filter(|t| t.kind != TrackKind::Subtitle);
        let start = start.filter_map(first).fold(f64::INFINITY, f64::min);
        if !(start.is_finite() && start > FAR_START_SECS) {
            return 0.0;
        }
        for t in &mut self.tracks {
            let ticks = (start * f64::from(t.timescale)).round() as i64;
            t.shift = t.shift.saturating_sub(ticks);
        }
        for (time, _) in self.frag.iter_mut().flat_map(|f| &mut f.index) {
            *time -= start;
        }
        start
    }

    /// Whether the file is fragmented (`moof` boxes).
    pub fn is_fragmented(&self) -> bool {
        self.frag.is_some()
    }

    /// Decode time (seconds) of the first sample of the active video track
    /// (else audio track), as the container stores it.
    pub fn first_dts(&self) -> Option<f64> {
        let slot = self.video.or(self.audio)?;
        let t = &self.tracks[slot];
        t.samples.first().map(|s| t.dts_secs(s))
    }

    fn read_at(&mut self, offset: u64, size: u32) -> Result<Vec<u8>> {
        self.reader.read_at(offset, size)
    }

    /// Box at `at`: (type, header length, total size). `None` past the end.
    fn box_header_at(&mut self, at: u64) -> Result<Option<([u8; 4], u64, u64)>> {
        if at.saturating_add(8) > self.file_len {
            return Ok(None);
        }
        let h = match self.read_at(at, 8) {
            // (Its length was not known: this is its end.)
            Err(e) if self.file_len == ENDLESS && is_eof(&e) => return Ok(None),
            read => read?,
        };
        let typ = [h[4], h[5], h[6], h[7]];
        let (header, size) = match u32::from_be_bytes([h[0], h[1], h[2], h[3]]) {
            0 => (8, self.file_len - at),
            1 => {
                if at.saturating_add(16) > self.file_len {
                    return Ok(None);
                }
                let l = self.read_at(at + 8, 8)?;
                (16, u64::from_be_bytes(l.try_into().expect("8 bytes")))
            }
            s => (8, u64::from(s)),
        };
        if size < header {
            return Ok(None);
        }
        Ok(Some((typ, header, size)))
    }

    /// Parses the `moof` at `at` into per-track samples without storing them.
    fn read_moof(&mut self, at: u64, header: u64, size: u64) -> Result<Vec<TrafSamples>> {
        let len = size - header;
        if len > MAX_MOOF || at.saturating_add(size) > self.file_len {
            return Err(err("moof box too large or truncated"));
        }
        let body = self.read_at(at + header, len as u32)?;
        let segment_base = self.frag.as_ref().map_or(0, |f| f.segment_base);
        let tracks = &self.tracks;
        parse_moof(&body, at, segment_base, self.file_len, |id| {
            let t = tracks.iter().find(|t| t.id == id)?;
            Some(TrafTrack {
                trex: t.trex,
                next_dts: t.frag_dts,
                video: t.kind == TrackKind::Video,
                frame: t.audio.as_ref().and_then(AudioEntry::frame),
            })
        })
    }

    /// Loads the next `moof` into the sample lists. `false` at the end.
    fn load_fragment(&mut self) -> Result<bool> {
        loop {
            let Some(f) = self.frag.as_ref() else {
                return Ok(false);
            };
            if f.done {
                return Ok(false);
            }
            let at = f.next_box;
            let Some((typ, header, size)) = self.box_header_at(at)? else {
                self.frag.as_mut().expect("fragmented").done = true;
                return Ok(false);
            };
            self.frag.as_mut().expect("fragmented").next_box = at.saturating_add(size);
            if &typ != b"moof" {
                continue;
            }
            let trafs = match self.read_moof(at, header, size) {
                Ok(t) => t,
                Err(PlayerError::Demux(m)) => {
                    log::warn!("mp4: unreadable fragment at {at}: {m}");
                    continue;
                }
                Err(e) if self.file_len == ENDLESS && is_eof(&e) => {
                    self.frag.as_mut().expect("fragmented").done = true;
                    return Ok(false);
                }
                Err(e) => {
                    // A read cut short: the fragment is still to come.
                    self.frag.as_mut().expect("fragmented").next_box = at;
                    return Err(e);
                }
            };
            for traf in trafs {
                if let Some(t) = self.tracks.iter_mut().find(|t| t.id == traf.track) {
                    if t.samples.len().saturating_add(traf.samples.len()) > MAX_SAMPLES {
                        return Err(err("too many samples"));
                    }
                    t.samples.extend(traf.samples);
                    t.frag_dts = traf.end;
                }
            }
            return Ok(true);
        }
    }

    /// Loads fragments while an active track has run out of samples. The sound
    /// and the picture may come in fragments of their own, one after the
    /// other: theirs are looked for until the track counts as ended
    /// ([`FRAG_SILENT_SECS`]), those of subtitles no further than
    /// [`FRAG_LOOKAHEAD_SECS`] past the next packet.
    fn fill_fragments(&mut self) -> Result<()> {
        while self.frag.as_ref().is_some_and(|f| !f.done) {
            let last = |t: &Track| t.samples.last().map(|s| t.dts_secs(s));
            let loaded = self
                .tracks
                .iter()
                .filter_map(last)
                .fold(f64::NEG_INFINITY, f64::max);
            let (mut next_dts, mut out) = (f64::INFINITY, Vec::new());
            for slot in self.active().into_iter().flatten() {
                let t = &self.tracks[slot];
                match t.samples.get(self.next[slot]) {
                    Some(s) => next_dts = next_dts.min(t.dts_secs(s)),
                    None => out.push(slot),
                }
            }
            let wanted = |slot: &usize| {
                let t = &self.tracks[*slot];
                let upto = match t.kind {
                    TrackKind::Subtitle => next_dts + FRAG_LOOKAHEAD_SECS,
                    // (Nothing of it is known here after a jump.)
                    _ if t.samples.is_empty() => next_dts + FRAG_SILENT_SECS,
                    _ => t.secs(t.frag_dts) + FRAG_SILENT_SECS,
                };
                next_dts.is_infinite() || loaded <= upto
            };
            if !out.iter().any(wanted) || !self.load_fragment()? {
                break;
            }
        }
        Ok(())
    }

    /// Drops the loaded fragment samples and continues from the fragment at `at`.
    fn restart_fragments_at(&mut self, at: u64) {
        let Some(f) = self.frag.as_mut() else { return };
        let from_start = at == f.first;
        f.next_box = at;
        f.loaded_from = at;
        f.done = false;
        f.trimmed = false;
        for (t, next) in self.tracks.iter_mut().zip(self.next.iter_mut()) {
            let keep = if from_start { t.moov_samples } else { 0 };
            t.samples.truncate(keep);
            t.frag_dts = t.samples.last().map_or(0, Sample::end);
            *next = 0;
        }
    }

    /// The first fragment with samples of the track `slot` that begins in
    /// `from..until`: the time of its first picture, and its place. `None`
    /// too where the fragments carry no times.
    fn next_fragment(&mut self, slot: usize, from: u64, until: u64) -> Result<Option<(f64, u64)>> {
        let mut at = from;
        let first = loop {
            let left = until.min(self.file_len).saturating_sub(at);
            let n = capped_len(left, FRAG_SCAN);
            // "moof", and the "mfhd" it begins with: both are no accident.
            if n < 12 {
                return Ok(None);
            }
            let part = self.read_at(at, n as u32)?;
            let names = |w: &[u8]| &w[..4] == b"moof" && &w[8..] == b"mfhd";
            match part.windows(12).position(names) {
                Some(i) => break (at + i as u64).saturating_sub(4),
                None => at += n as u64 - 11,
            }
        };
        // From one box to the next, to one with that track in it.
        let track = self.tracks[slot].id;
        let mut at = first;
        while at < until {
            let Some((typ, header, size)) = self.box_header_at(at)? else {
                break;
            };
            if &typ == b"moof" {
                let trafs = match self.read_moof(at, header, size) {
                    Err(PlayerError::Demux(_)) => break,
                    trafs => trafs?,
                };
                let ours = |t: &&TrafSamples| t.track == track && t.timed;
                if let Some(s) = trafs.iter().find(ours).and_then(|t| t.samples.first()) {
                    return Ok(Some((self.tracks[slot].pts_secs(s), at)));
                }
            }
            at = at.saturating_add(size);
        }
        Ok(None)
    }

    /// Finds the fragment to read on from for `target` (seconds) in a film
    /// without an index: going from one to the next would bring all that lies
    /// between here and there. Its place is guessed by the bytes a second
    /// takes and narrowed down; what is found on the way is kept as index.
    fn find_fragment(&mut self, slot: usize, target: f64) -> Result<()> {
        let Some(f) = self.frag.as_ref() else {
            return Ok(());
        };
        // The nearest ones known, as (seconds, place): before it and after.
        let upto = f.index.partition_point(|e| e.0 <= target);
        let known = upto.checked_sub(1).map(|i| f.index[i]);
        let mut before = known.unwrap_or((0.0, f.first));
        let end = (self.info.duration_secs, self.file_len);
        let mut after = f.index.get(upto).copied().unwrap_or(end);
        let read_to = self.tracks[slot].samples.last();
        let read_to = read_to.map(|s| self.tracks[slot].dts_secs(s));
        if let Some(time) = read_to.filter(|t| *t <= target && *t > before.0) {
            before = (time, f.next_box);
        }
        for guess in 1..=FRAG_GUESSES {
            let room = after.1.saturating_sub(before.1);
            if target - before.0 < FRAG_NEAR_SECS || room < FRAG_NEAR_BYTES {
                break;
            }
            let share = (target - before.0 - FRAG_NEAR_SECS / 2.0) / (after.0 - before.0);
            // Every third guess halves what is left: the bytes of a second
            // are not the same everywhere.
            let share = match share {
                s if s.is_finite() && s > 0.0 && guess % 3 != 0 => s.clamp(0.02, 0.98),
                _ => 0.5,
            };
            let at = before.1 + ((room as f64 * share) as u64).max(1);
            match self.next_fragment(slot, at, after.1)? {
                Some(found) if found.1 > before.1 => {
                    if let Some(f) = self.frag.as_mut() {
                        let i = f.index.partition_point(|e| e.0 < found.0);
                        if f.index.get(i).is_none_or(|e| e.1 != found.1) {
                            f.index.insert(i, found);
                        }
                    }
                    if found.0 <= target {
                        before = found;
                    } else {
                        after = (found.0, at);
                    }
                }
                _ => after.1 = at,
            }
        }
        Ok(())
    }

    /// Makes the fragments around `target` (seconds) available on the
    /// seek track `slot`, jumping through the index when it helps.
    fn load_fragments_for_seek(&mut self, slot: usize, target: f64) -> Result<()> {
        let Some(f) = self.frag.as_ref() else {
            return Ok(());
        };
        let t = &self.tracks[slot];
        let first_key = t.samples.iter().find(|s| s.keyframe());
        let first_key = first_key.map(|s| t.pts_secs(s));
        let last_dts = t.samples.last().map(|s| t.dts_secs(s));
        let before =
            (f.loaded_from != f.first || f.trimmed) && first_key.is_none_or(|k| k > target + 1e-6);
        let after = last_dts.is_none_or(|d| d < target);
        if (before || after) && self.searchable && !f.whole_index {
            self.find_fragment(slot, target)?;
        }
        if let Some(f) = self.frag.as_ref() {
            // The index is sorted by time: the last entry at or before the
            // target.
            let entry = f.index.partition_point(|e| e.0 <= target + 1e-6);
            let entry = entry.checked_sub(1).map_or(f.first, |i| f.index[i].1);
            // Jump when the target lies past what is loaded and the index
            // reaches further than the next unread fragment.
            if before || after && entry > f.next_box && !f.done {
                self.restart_fragments_at(entry);
            }
        }
        self.load_past(slot, target)?;
        // In fragments of their own the sound may stand before the picture:
        // that of this place was passed over then.
        let first = |slot: usize| {
            let t = &self.tracks[slot];
            t.samples.first().map(|s| t.dts_secs(s))
        };
        let sound = self.audio.filter(|a| *a != slot).map(first);
        let Some((picture, sound)) = first(slot).zip(sound) else {
            return Ok(());
        };
        let from = self.frag.as_ref().map(|f| (f.loaded_from, f.first));
        if sound.is_some_and(|s| s < picture + 0.5) || from.is_none_or(|(at, first)| at == first) {
            return Ok(());
        }
        if self.searchable && !self.frag.as_ref().is_some_and(|f| f.whole_index) {
            self.find_fragment(slot, picture - 1.0)?;
        }
        if let Some(f) = self.frag.as_ref() {
            let earlier = f.index.iter().rev().find(|e| e.1 < f.loaded_from);
            self.restart_fragments_at(earlier.map_or(f.first, |e| e.1));
        }
        self.load_past(slot, target)
    }

    /// Loads fragments until those of the track `slot` reach past `target`,
    /// and the next one, so that the key picture that follows is known.
    fn load_past(&mut self, slot: usize, target: f64) -> Result<()> {
        let there = |t: &Track| t.samples.last().is_some_and(|s| t.dts_secs(s) > target);
        while !there(&self.tracks[slot]) {
            if !self.load_fragment()? {
                break;
            }
        }
        self.load_fragment()?;
        Ok(())
    }

    /// Random-access table from a trailing `mfra` (`mfro` in the last 16
    /// bytes) for the seek track; empty when absent.
    fn read_mfra_index(&mut self, slot: usize) -> Vec<(f64, u64)> {
        let mut read = || -> Result<Vec<(f64, u64)>> {
            if self.file_len < 16 {
                return Ok(Vec::new());
            }
            let mfro = self.read_at(self.file_len - 16, 16)?;
            if &mfro[4..8] != b"mfro" {
                return Ok(Vec::new());
            }
            let size = u64::from(u32::from_be_bytes([mfro[12], mfro[13], mfro[14], mfro[15]]));
            if size < 16 || size > self.file_len || size > MAX_MOOF {
                return Ok(Vec::new());
            }
            let at = self.file_len - size;
            match self.box_header_at(at)? {
                Some((t, header, s)) if &t == b"mfra" && s == size => {
                    let body = self.read_at(at + header, (size - header) as u32)?;
                    let track = &self.tracks[slot];
                    Ok(parse_mfra(&body)
                        .into_iter()
                        .find(|(id, _)| *id == track.id)
                        .map(|(_, e)| e.into_iter().map(|(t, o)| (track.secs(t), o)).collect())
                        .unwrap_or_default())
                }
                _ => Ok(Vec::new()),
            }
        };
        read().unwrap_or_default()
    }

    /// End time of the seek track's last fragment, found through the index
    /// (its last entry) without loading anything else.
    fn probe_last_fragment_end(&mut self) -> Option<f64> {
        let at = self.frag.as_ref()?.index.last()?.1;
        self.fragment_end(at)
    }

    /// End time of the seek track's last fragment in a file without an
    /// index (a recording cut off before its trailer), looked for near the
    /// end of the file.
    fn scan_last_fragment_end(&mut self) -> Option<f64> {
        let first = self.frag.as_ref()?.first;
        for scan in FRAG_TAIL_SCAN {
            let from = self.file_len.saturating_sub(scan).max(first);
            let tail = self.read_at(from, (self.file_len - from) as u32).ok()?;
            let mut upto = tail.len();
            while let Some(i) = tail[..upto].windows(4).rposition(|w| w == b"moof") {
                upto = i + 3;
                let timed = tail[i..].windows(4).any(|w| w == b"tfdt");
                if i >= 4 && timed {
                    if let Some(end) = self.fragment_end(from + i as u64 - 4) {
                        return Some(end);
                    }
                }
            }
            if from == first {
                break;
            }
        }
        None
    }

    /// End time of the seek track in the `moof` at `at`.
    fn fragment_end(&mut self, at: u64) -> Option<f64> {
        let slot = self.video.or(self.audio)?;
        let (typ, header, size) = self.box_header_at(at).ok()??;
        if &typ != b"moof" {
            return None;
        }
        let track = self.tracks[slot].id;
        let trafs = self.read_moof(at, header, size).ok()?;
        let ours = |t: &TrafSamples| t.track == track && !t.samples.is_empty();
        let end = trafs.into_iter().find(ours)?.end;
        Some(self.tracks[slot].secs(end))
    }

    /// Drops fragment samples that lie more than [`FRAG_KEEP_BEHIND_SECS`]
    /// behind the read position, so a multi-hour fragmented stream keeps a
    /// bounded sample index. Never drops what an active track has yet to
    /// deliver. Seeking back past what is kept reloads the fragments. All
    /// tracks are cut at the same time: a seek back that still finds its
    /// picture loaded must find the sound there too.
    fn trim_consumed(&mut self) {
        let active = self.active();
        let (Some(position), Some(f)) = (self.position, self.frag.as_mut()) else {
            return;
        };
        // Trimming only has to keep the index bounded (it drops no less
        // than `FRAG_TRIM_MIN` samples at a time), not run for every packet.
        self.trim_tick = self.trim_tick.wrapping_add(1);
        if !self.trim_tick.is_multiple_of(TRIM_EVERY) {
            return;
        }
        let cutoff = position - FRAG_KEEP_BEHIND_SECS;
        let next = &self.next;
        let old_samples = |slot: usize, t: &Track| {
            // Samples from a `moov` that also has fragments stay (a restart
            // from the start keeps them).
            if t.moov_samples > 0 {
                return 0;
            }
            let old = t.samples.partition_point(|s| t.secs(s.end()) < cutoff);
            if active.contains(&Some(slot)) {
                old.min(next[slot])
            } else {
                old
            }
        };
        let old: Vec<usize> = (self.tracks.iter().enumerate())
            .map(|(slot, t)| old_samples(slot, t))
            .collect();
        if old.iter().all(|&n| n < FRAG_TRIM_MIN) {
            return;
        }
        for ((slot, t), old) in self.tracks.iter_mut().enumerate().zip(old) {
            t.samples.drain(..old);
            self.next[slot] = self.next[slot].saturating_sub(old);
            f.trimmed = true;
        }
    }

    /// The tracks being delivered.
    fn active(&self) -> [Option<usize>; 4] {
        [self.video, self.audio, self.subtitle, self.beside]
    }

    /// The active track whose next sample has the smallest DTS (ties go to
    /// video, then audio, then subtitles).
    fn next_slot(&self) -> Option<usize> {
        let mut best: Option<(usize, f64)> = None;
        for slot in self.active().into_iter().flatten() {
            let t = &self.tracks[slot];
            if let Some(s) = t.samples.get(self.next[slot]) {
                let d = t.dts_secs(s);
                if best.is_none_or(|(_, bd)| d < bd) {
                    best = Some((slot, d));
                }
            }
        }
        best.map(|(slot, _)| slot)
    }

    /// The subtitle track with this id, ready to be delivered from where the others are.
    fn subtitle_slot(&mut self, track_id: Option<u32>) -> Result<Option<usize>> {
        let Some(id) = track_id else { return Ok(None) };
        let slot = self
            .slot_of(TrackKind::Subtitle, id)
            .ok_or_else(|| err(format!("no subtitle track with id {id}")))?;
        if self.subtitle != Some(slot) && self.beside != Some(slot) {
            self.tracks[slot].ensure_samples()?;
            self.next[slot] = self
                .position
                .map_or(0, |p| self.tracks[slot].first_ending_after(p));
        }
        Ok(Some(slot))
    }

    fn slot_of(&self, kind: TrackKind, track_id: u32) -> Option<usize> {
        self.tracks
            .iter()
            .position(|t| t.kind == kind && t.id == track_id)
    }
}

/// The lines of a subtitle track, and where in the file each is.
struct TrackLines {
    track: u32,
    codec: SubtitleCodec,
    lines: Vec<(Line, (u64, u32))>,
}

/// See [`LineIndex`].
struct FileLines(Vec<TrackLines>);

impl LineIndex for FileLines {
    fn knows(&self, track_id: u32) -> bool {
        self.0.iter().any(|t| t.track == track_id)
    }

    fn read(
        &self,
        mut reader: Box<dyn ReadSeek>,
        track_id: u32,
        wanted: LinesWanted,
    ) -> Result<Vec<Packet>> {
        // (A seek brings the line that is on by itself: the sample tables tell which it is.)
        let LinesWanted::Ahead {
            after,
            until,
            first,
        } = wanted
        else {
            return Ok(Vec::new());
        };
        let track = self.0.iter().find(|t| t.track == track_id);
        let track = track.ok_or_else(|| err(format!("no subtitle track with id {track_id}")))?;
        let mut packets = Vec::new();
        for (line, place) in &track.lines {
            let on = first && line.from <= after && line.to > after;
            if !on && !(line.from > after && line.from <= until) {
                continue;
            }
            let data = read_key(&mut reader, Some(place))?;
            if is_empty_subtitle(&track.codec, &data) {
                continue;
            }
            packets.push(Packet {
                track_id,
                kind: TrackKind::Subtitle,
                pts_secs: line.from,
                dts_secs: line.from,
                duration_secs: line.to - line.from,
                is_keyframe: true,
                data,
            });
        }
        Ok(packets)
    }
}

/// The sample at `place` of a file, for [`super::keys::KeyReader`].
pub(super) fn read_key(
    reader: &mut Box<dyn ReadSeek>,
    place: Option<&(u64, u32)>,
) -> Result<Vec<u8>> {
    let &(at, size) = place.ok_or_else(|| err("no such key picture"))?;
    if size > MAX_SAMPLE {
        return Err(err("sample too large"));
    }
    reader.seek(SeekFrom::Start(at))?;
    let mut data = Vec::with_capacity(size as usize);
    reader.take(u64::from(size)).read_to_end(&mut data)?;
    if data.len() != size as usize {
        return Err(io::Error::from(io::ErrorKind::UnexpectedEof).into());
    }
    Ok(data)
}

impl Demuxer for Mp4Demuxer {
    fn info(&self) -> &MediaInfo {
        &self.info
    }

    fn key_index(&self) -> Option<KeyIndex> {
        if self.frag.is_some() {
            return None;
        }
        let track = &self.tracks[self.video?];
        let keys = track.samples.iter().filter(|s| s.keyframe());
        let mut keys: Vec<(f64, (u64, u32))> = keys
            .map(|s| (track.pts_secs(s), (s.offset(), s.size())))
            .collect();
        keys.sort_by(|a, b| a.0.total_cmp(&b.0));
        let (times, places) = keys.into_iter().unzip();
        Some(KeyIndex {
            times,
            file: KeyFile::Mp4(places),
        })
    }

    fn spoken(&self) -> Option<Spoken> {
        if self.frag.is_some() {
            return None;
        }
        let tracks: Vec<TrackLines> = self.tracks.iter().filter_map(Track::lines).collect();
        (!tracks.is_empty()).then(|| {
            Arc::new(move |id| {
                let it = tracks.iter().find(|t| t.track == id);
                it.map_or_else(Vec::new, |t| t.lines.iter().map(|l| l.0).collect())
            }) as Spoken
        })
    }

    fn line_index(&self) -> Option<Arc<dyn LineIndex>> {
        if self.frag.is_some() {
            return None;
        }
        let tracks: Vec<TrackLines> = self.tracks.iter().filter_map(Track::lines).collect();
        (!tracks.is_empty()).then(|| Arc::new(FileLines(tracks)) as Arc<dyn LineIndex>)
    }

    fn next_packet(&mut self) -> Result<Option<Packet>> {
        loop {
            self.fill_fragments()?;
            self.trim_consumed();
            let Some(slot) = self.next_slot() else {
                return Ok(None);
            };
            let idx = self.next[slot];
            self.next[slot] += 1;
            let track = &self.tracks[slot];
            let sample = track.samples[idx];
            if sample.size() > MAX_SAMPLE {
                return Err(err(format!(
                    "sample of {} bytes is too large",
                    sample.size()
                )));
            }
            if sample.offset().saturating_add(u64::from(sample.size())) > self.file_len {
                log::warn!("mp4: sample beyond end of file (truncated download?)");
                for (n, t) in self.next.iter_mut().zip(&self.tracks) {
                    *n = t.samples.len();
                }
                if let Some(f) = self.frag.as_mut() {
                    f.done = true;
                }
                return Ok(None);
            }
            let packet = Packet {
                track_id: track.id,
                kind: track.kind,
                pts_secs: track.pts_secs(&sample),
                dts_secs: track.dts_secs(&sample),
                duration_secs: f64::from(sample.duration) / f64::from(track.timescale),
                is_keyframe: sample.keyframe(),
                data: Vec::new(),
            };
            let codec = track.subtitle.as_ref().map(|s| s.codec.clone());
            let data = match self.read_at(sample.offset(), sample.size()) {
                // (Its length was not known: this is its end.)
                Err(e) if self.file_len == ENDLESS && is_eof(&e) => {
                    if let Some(f) = self.frag.as_mut() {
                        f.done = true;
                    }
                    self.next[slot] = self.tracks[slot].samples.len();
                    continue;
                }
                data => data?,
            };
            self.position = Some(packet.dts_secs);
            if codec.is_some_and(|c| is_empty_subtitle(&c, &data)) {
                continue;
            }
            return Ok(Some(Packet { data, ..packet }));
        }
    }

    fn seek(&mut self, time_secs: f64) -> Result<()> {
        // Seek on the video track when present, else on audio.
        let Some(slot) = self.video.or(self.audio) else {
            return Ok(());
        };
        let target = if time_secs.is_finite() {
            time_secs
        } else {
            0.0
        };
        self.load_fragments_for_seek(slot, target)?;
        let track = &self.tracks[slot];
        // The keyframe a seek lands on: the last one presented at or before
        // the target, else the first. Binary search to the target's place in
        // decode order, then a short walk over the keyframes around it.
        let reaches = |s: &Sample| track.pts_secs(s) <= target + 1e-6;
        let upto = track
            .samples
            .partition_point(|s| track.dts_secs(s) <= target);
        let mut chosen = track.samples[..upto]
            .iter()
            .rposition(|s| s.keyframe() && reaches(s));
        // Keyframes decoded after the target but presented before it
        // (negative composition offsets) still count, up to the first one
        // that is not.
        for (i, s) in track.samples.iter().enumerate().skip(upto) {
            if !s.keyframe() {
                continue;
            }
            if !reaches(s) {
                break;
            }
            chosen = Some(i);
        }
        if chosen.is_none() {
            chosen = track.samples.iter().position(Sample::keyframe);
        }
        let Some(i) = chosen else { return Ok(()) };
        let start = track.dts_secs(&track.samples[i]);
        self.next[slot] = i;
        // Other tracks resume at the same DTS; subtitles still on screen at
        // that point are delivered too.
        if let Some(a) = self.audio.filter(|&a| a != slot) {
            self.next[a] = self.tracks[a].first_at(start);
        }
        for s in [self.subtitle, self.beside].into_iter().flatten() {
            self.next[s] = self.tracks[s].first_ending_after(start);
        }
        self.position = Some(start);
        Ok(())
    }

    fn select_audio_track(&mut self, track_id: u32) -> Result<()> {
        let slot = self
            .slot_of(TrackKind::Audio, track_id)
            .ok_or_else(|| err(format!("no audio track with id {track_id}")))?;
        if self.audio == Some(slot) {
            return Ok(());
        }
        self.tracks[slot].ensure_samples()?;
        self.next[slot] = self.position.map_or(0, |p| self.tracks[slot].first_at(p));
        self.audio = Some(slot);
        self.info.audio = Some(self.tracks[slot].audio_info());
        Ok(())
    }

    fn select_subtitle_track(&mut self, track_id: Option<u32>) -> Result<()> {
        self.subtitle = self.subtitle_slot(track_id)?;
        Ok(())
    }

    fn subtitles_beside(&mut self, track_id: Option<u32>) -> Result<()> {
        self.beside = self.subtitle_slot(track_id)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::demux::test_util::{
        ffmpeg_sample, goes_on_after_a_failed_read, h264_aac_args, remove,
    };
    use crate::{ColorRange, ColorSpace, PcmFormat, TransferFunction};

    #[test]
    fn expands_sample_tables() {
        let t = SampleTables {
            stts: vec![(3, 100), (1, 50)],
            ctts: vec![(1, 200), (1, -100), (2, 0)],
            stss: Some(vec![1, 4]),
            stsc: vec![(1, 2), (2, 1)],
            sizes: SizeTable::List(vec![10, 20, 30, 40]),
            chunk_offsets: vec![1000, 2000, 3000],
            frame: None,
        };
        let s = build_samples(&t).unwrap();
        assert_eq!(s.len(), 4);
        assert_eq!(
            s.iter().map(Sample::offset).collect::<Vec<_>>(),
            vec![1000, 1010, 2000, 3000]
        );
        assert_eq!(
            s.iter().map(Sample::dts).collect::<Vec<_>>(),
            vec![0, 100, 200, 300]
        );
        assert_eq!(
            s.iter().map(|s| s.duration).collect::<Vec<_>>(),
            vec![100, 100, 100, 50]
        );
        assert_eq!(
            s.iter().map(|s| s.cts).collect::<Vec<_>>(),
            vec![200, -100, 0, 0]
        );
        assert_eq!(
            s.iter().map(Sample::keyframe).collect::<Vec<_>>(),
            vec![true, false, false, true]
        );
    }

    #[test]
    fn missing_stss_means_all_sync() {
        let t = SampleTables {
            stts: vec![(2, 1024)],
            stsc: vec![(1, 2)],
            sizes: SizeTable::List(vec![5, 6]),
            chunk_offsets: vec![8],
            ..SampleTables::default()
        };
        assert!(build_samples(&t).unwrap().iter().all(Sample::keyframe));
    }

    #[test]
    fn ctts_versions() {
        // version 1, one entry: count 2, offset -5
        let v1 = [1, 0, 0, 0, 0, 0, 0, 1, 0, 0, 0, 2, 0xFF, 0xFF, 0xFF, 0xFB];
        assert_eq!(parse_ctts(&v1).unwrap(), vec![(2, -5)]);
        // version 0, unsigned offset 3000
        let v0 = [0, 0, 0, 0, 0, 0, 0, 1, 0, 0, 0, 1, 0, 0, 0x0B, 0xB8];
        assert_eq!(parse_ctts(&v0).unwrap(), vec![(1, 3000)]);
    }

    #[test]
    fn hostile_trun_count_is_refused() {
        fn box_bytes(typ: &[u8; 4], body: &[u8]) -> Vec<u8> {
            let mut v = ((body.len() + 8) as u32).to_be_bytes().to_vec();
            v.extend_from_slice(typ);
            v.extend_from_slice(body);
            v
        }
        // A 20-byte trun without per-sample fields claiming 50M samples.
        let mut tfhd = vec![0, 0, 0, 0];
        tfhd.extend_from_slice(&1u32.to_be_bytes());
        let mut trun = vec![0, 0, 0, 0];
        trun.extend_from_slice(&50_000_000u32.to_be_bytes());
        let mut traf = Vec::new();
        traf.extend(box_bytes(b"tfhd", &tfhd));
        traf.extend(box_bytes(b"trun", &trun));
        let moof = box_bytes(b"traf", &traf);
        let res = parse_moof(&moof, 0, 0, 1 << 20, |_| Some(TrafTrack::default()));
        assert!(res.is_err());
    }

    #[test]
    fn constant_stsz_is_not_expanded() {
        let mut b = vec![0, 0, 0, 0];
        b.extend_from_slice(&1000u32.to_be_bytes());
        b.extend_from_slice(&40_000_000u32.to_be_bytes());
        let table = parse_stsz(&b).unwrap();
        assert_eq!(table.len(), 40_000_000);
        assert_eq!(table.get(39_999_999), Some(1000));
        assert_eq!(table.get(40_000_000), None);
        // One chunk of three samples places only three of them.
        let t = SampleTables {
            stsc: vec![(1, 3)],
            sizes: table,
            chunk_offsets: vec![0],
            ..SampleTables::default()
        };
        assert_eq!(t.chunk_samples(), 3);
        assert_eq!(build_samples(&t).unwrap().len(), 3);
    }

    #[test]
    fn stz2_nibbles() {
        let b = [0, 0, 0, 0, 0, 0, 0, 4, 0, 0, 0, 3, 0x12, 0x30];
        assert_eq!(parse_stz2(&b).unwrap(), SizeTable::List(vec![1, 2, 3]));
    }

    #[test]
    fn dops_converts_to_opus_head() {
        let dops = [0, 2, 0x01, 0x38, 0, 0, 0xBB, 0x80, 0, 0, 0];
        let head = dops_to_opus_head(&dops).unwrap();
        assert_eq!(&head[..8], b"OpusHead");
        assert_eq!(head[9], 2);
        assert_eq!(u16::from_le_bytes([head[10], head[11]]), 312);
        assert_eq!(head.len(), 19);
    }

    /// Seekable reader that records the furthest byte it was asked for.
    struct Probe {
        inner: std::io::Cursor<Vec<u8>>,
        furthest: std::rc::Rc<std::cell::Cell<u64>>,
    }

    impl Read for Probe {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            let n = self.inner.read(buf)?;
            let end = self.inner.position();
            self.furthest.set(self.furthest.get().max(end));
            Ok(n)
        }
    }

    impl Seek for Probe {
        fn seek(&mut self, to: SeekFrom) -> std::io::Result<u64> {
            let p = self.inner.seek(to)?;
            // Seeking to EOF only measures the length; it fetches nothing.
            if !matches!(to, SeekFrom::End(0)) {
                self.furthest.set(self.furthest.get().max(p));
            }
            Ok(p)
        }
    }

    fn mp4_box(typ: &[u8; 4], body: &[u8]) -> Vec<u8> {
        let mut b = ((body.len() + 8) as u32).to_be_bytes().to_vec();
        b.extend_from_slice(typ);
        b.extend_from_slice(body);
        b
    }

    /// `ftyp` + `moov` + 1 MiB `mdat` + `free`, with `moov_extra` inside moov.
    /// Returns the file, the end offset of moov and the furthest-read cell.
    fn probe_file(
        moov_extra: &[u8],
        tail: &[u8],
    ) -> (Probe, u64, std::rc::Rc<std::cell::Cell<u64>>) {
        let mut file = mp4_box(b"ftyp", b"isom\0\0\0\0isom");
        let mut moov_body = mp4_box(b"mvhd", &[0u8; 100]);
        moov_body.extend_from_slice(moov_extra);
        file.extend(mp4_box(b"moov", &moov_body));
        let moov_end = file.len() as u64;
        file.extend(mp4_box(b"mdat", &vec![0u8; 1 << 20]));
        file.extend_from_slice(tail);
        let furthest = std::rc::Rc::new(std::cell::Cell::new(0));
        let probe = Probe {
            inner: std::io::Cursor::new(file),
            furthest: furthest.clone(),
        };
        (probe, moov_end, furthest)
    }

    #[test]
    fn chpl_chapters_parse() {
        let entry = |ts: u64, title: &str| {
            let mut e = ts.to_be_bytes().to_vec();
            e.push(title.len() as u8);
            e.extend_from_slice(title.as_bytes());
            e
        };
        // Version 1: 4 reserved bytes before the count; out of order on disk.
        let mut v1 = vec![1, 0, 0, 0, 0, 0, 0, 0, 3];
        v1.extend(entry(0, "Intro"));
        v1.extend(entry(900_000_000, "Credits"));
        v1.extend(entry(50_000_000, "Episode"));
        let chapters = parse_chpl(&v1);
        let got: Vec<(f64, &str)> = chapters
            .iter()
            .map(|c| (c.start_secs, c.title.as_str()))
            .collect();
        assert_eq!(got, [(0.0, "Intro"), (5.0, "Episode"), (90.0, "Credits")]);
        assert!(chapters.iter().all(|c| c.end_secs.is_none()));

        // Version 0: the count follows the flags; a truncated tail is dropped.
        let mut v0 = vec![0, 0, 0, 0, 2];
        v0.extend(entry(12_345_678, "One"));
        v0.extend(&entry(20_000_000, "Two")[..6]);
        let chapters = parse_chpl(&v0);
        assert_eq!(chapters.len(), 1);
        assert!((chapters[0].start_secs - 1.2345678).abs() < 1e-9);
        assert!(parse_chpl(&[]).is_empty());
    }

    #[test]
    fn fast_start_mp4_stops_after_moov() {
        let free = mp4_box(b"free", &[0u8; 16]);
        let (mut r, moov_end, furthest) = probe_file(&[], &free);
        let len = r.seek(SeekFrom::End(0)).unwrap();
        let top = read_moov(&mut r, len, Access::Anywhere).unwrap();
        assert!(!top.fragmented);
        assert!(find(&top.moov, b"mvhd").is_some());
        assert!(
            furthest.get() <= moov_end,
            "read up to {} past moov end {moov_end}",
            furthest.get()
        );
    }

    #[test]
    fn mvex_keeps_scanning_for_moof() {
        let mvex = mp4_box(b"mvex", &mp4_box(b"trex", &[0u8; 24]));
        let moof = mp4_box(b"moof", &[0u8; 16]);
        let (mut r, moov_end, furthest) = probe_file(&mvex, &moof);
        let len = r.seek(SeekFrom::End(0)).unwrap();
        let top = read_moov(&mut r, len, Access::Anywhere).unwrap();
        assert!(top.fragmented);
        assert_eq!(top.first_moof, Some(moov_end + (1 << 20) + 8));
        assert!(furthest.get() > moov_end);
    }

    // -- synthetic ISO-BMFF ---------------------------------------------------

    fn full_box(typ: &[u8; 4], version: u8, flags: u32, body: &[u8]) -> Vec<u8> {
        let mut b = vec![version];
        b.extend_from_slice(&flags.to_be_bytes()[1..]);
        b.extend_from_slice(body);
        mp4_box(typ, &b)
    }

    fn be32(v: &[u32]) -> Vec<u8> {
        v.iter().flat_map(|x| x.to_be_bytes()).collect()
    }

    /// `tkhd` v0 with matrix `[a b 0; c d 0; 0 0 1]` (16.16 fixed point).
    fn tkhd(id: u32, a: i32, b: i32, c: i32, d: i32) -> Vec<u8> {
        let mut body = be32(&[0, 0, id, 0, 0, 0, 0, 0, 0]);
        let m = [a, b, 0, c, d, 0, 0, 0, 0x4000_0000];
        body.extend(m.iter().flat_map(|x| x.to_be_bytes()));
        body.extend(be32(&[0, 0]));
        full_box(b"tkhd", 0, 3, &body)
    }

    fn video_sample_entry(typ: &[u8; 4], w: u16, h: u16, boxes: &[Vec<u8>]) -> Vec<u8> {
        let mut b = vec![0u8; 6];
        b.extend([0, 1]);
        b.extend([0u8; 16]);
        b.extend(w.to_be_bytes());
        b.extend(h.to_be_bytes());
        b.extend(be32(&[0x48_0000, 0x48_0000, 0]));
        b.extend([0, 1]);
        b.extend([0u8; 32]);
        b.extend([0, 24, 0xFF, 0xFF]);
        b.extend(boxes.concat());
        mp4_box(typ, &b)
    }

    fn audio_sample_entry(
        typ: &[u8; 4],
        channels: u16,
        sample_size: u16,
        rate: u32,
        boxes: &[Vec<u8>],
    ) -> Vec<u8> {
        let mut b = vec![0u8; 6];
        b.extend([0, 1]);
        b.extend([0u8; 8]); // version 0, revision, vendor
        b.extend(channels.to_be_bytes());
        b.extend(sample_size.to_be_bytes());
        b.extend([0u8; 4]);
        b.extend((rate << 16).to_be_bytes());
        b.extend(boxes.concat());
        mp4_box(typ, &b)
    }

    /// One `trak`: `entry` is the sample entry, `stbl_extra` the sample tables.
    fn trak(
        tkhd: Vec<u8>,
        handler: &[u8; 4],
        timescale: u32,
        entry: Vec<u8>,
        stbl_extra: &[u8],
    ) -> Vec<u8> {
        let mdhd = full_box(
            b"mdhd",
            0,
            0,
            &[be32(&[0, 0, timescale, 0]), vec![0x55, 0xC4, 0, 0]].concat(),
        );
        let mut hdlr = be32(&[0]);
        hdlr.extend_from_slice(handler);
        hdlr.extend([0u8; 13]);
        let hdlr = full_box(b"hdlr", 0, 0, &hdlr);
        let stsd = full_box(b"stsd", 0, 0, &[be32(&[1]), entry].concat());
        let stbl = mp4_box(b"stbl", &[stsd, stbl_extra.to_vec()].concat());
        let minf = mp4_box(b"minf", &stbl);
        let mdia = mp4_box(b"mdia", &[mdhd, hdlr, minf].concat());
        mp4_box(b"trak", &[tkhd, mdia].concat())
    }

    /// Empty sample tables (fragmented files).
    fn empty_tables() -> Vec<u8> {
        [
            full_box(b"stts", 0, 0, &be32(&[0])),
            full_box(b"stsc", 0, 0, &be32(&[0])),
            full_box(b"stsz", 0, 0, &be32(&[0, 0])),
            full_box(b"stco", 0, 0, &be32(&[0])),
        ]
        .concat()
    }

    fn mvhd(timescale: u32, duration: u32) -> Vec<u8> {
        let mut body = be32(&[0, 0, timescale, duration]);
        body.extend([0u8; 80]);
        full_box(b"mvhd", 0, 0, &body)
    }

    fn hdr_hevc_entry(typ: &[u8; 4]) -> Vec<u8> {
        let mut hvcc = vec![1u8; 23];
        hvcc[21] = 0x0F;
        hvcc[22] = 0;
        let mut colr = b"nclx".to_vec();
        colr.extend([0, 9, 0, 16, 0, 9, 0x80]);
        // BT.2020 primaries (G, B, R) and D65 in 0.00002 units.
        let mut mdcv = Vec::new();
        for v in [8500u16, 39850, 6550, 2300, 35400, 14600, 15635, 16450] {
            mdcv.extend(v.to_be_bytes());
        }
        mdcv.extend(be32(&[10_000_000, 50]));
        let clli = [0x03, 0xE8, 0x01, 0x90].to_vec();
        // dv_version 1.0, profile 5, level 6, rpu + bl.
        let dvcc = vec![1u8, 0, 5 << 1, (6 << 3) | 0b101, 0];
        video_sample_entry(
            typ,
            1440,
            1080,
            &[
                mp4_box(b"hvcC", &hvcc),
                mp4_box(b"colr", &colr),
                mp4_box(b"pasp", &be32(&[4, 3])),
                mp4_box(b"mdcv", &mdcv),
                mp4_box(b"clli", &clli),
                mp4_box(b"amve", &[0, 0x2f, 0xe9, 0xa0, 0x3d, 0x13, 0x40, 0x42]),
                mp4_box(b"dvcC", &dvcc),
            ],
        )
    }

    #[test]
    fn pcm_formats_from_sample_entries() {
        use PcmFormat::*;
        let f = |t: &[u8; 4], size, le, lpcm, pcmc| mp4_pcm_format(t, size, le, lpcm, pcmc);
        assert_eq!(f(b"sowt", 16, None, None, None), Some(S16Le));
        assert_eq!(f(b"sowt", 24, None, None, None), Some(S24Le));
        assert_eq!(f(b"twos", 16, None, None, None), Some(S16Be));
        assert_eq!(f(b"twos", 8, None, None, None), Some(S8));
        assert_eq!(f(b"raw ", 8, None, None, None), Some(U8));
        assert_eq!(f(b"in24", 16, None, None, None), Some(S24Be));
        assert_eq!(f(b"in24", 16, Some(true), None, None), Some(S24Le));
        assert_eq!(f(b"in32", 16, None, None, None), Some(S32Be));
        assert_eq!(f(b"in32", 16, Some(true), None, None), Some(S32Le));
        assert_eq!(f(b"fl32", 16, None, None, None), Some(F32Be));
        assert_eq!(f(b"fl32", 16, Some(true), None, None), Some(F32Le));
        assert_eq!(f(b"fl64", 16, Some(false), None, None), Some(F64Be));
        assert_eq!(f(b"fl64", 16, Some(true), None, None), Some(F64Le));
        // lpcm: float = 1, big endian = 2, signed integer = 4.
        assert_eq!(f(b"lpcm", 16, None, Some((32, 1)), None), Some(F32Le));
        assert_eq!(f(b"lpcm", 16, None, Some((64, 3)), None), Some(F64Be));
        assert_eq!(f(b"lpcm", 16, None, Some((24, 4)), None), Some(S24Le));
        assert_eq!(f(b"lpcm", 16, None, Some((16, 6)), None), Some(S16Be));
        assert_eq!(f(b"lpcm", 16, None, Some((8, 0)), None), Some(U8));
        assert_eq!(f(b"lpcm", 16, None, None, None), None);
        // ipcm / fpcm: pcmC format_flags bit 0 = little endian.
        assert_eq!(f(b"ipcm", 16, None, None, Some((1, 24))), Some(S24Le));
        assert_eq!(f(b"ipcm", 16, None, None, Some((0, 16))), Some(S16Be));
        assert_eq!(f(b"fpcm", 16, None, None, Some((1, 64))), Some(F64Le));
        assert_eq!(f(b"fpcm", 16, None, None, Some((0, 32))), Some(F32Be));
        assert_eq!(f(b"mp4a", 16, None, None, None), None);

        // Through the sample entry parser: `wave/enda`, `pcmC`, v2 lpcm.
        let enda = mp4_box(b"wave", &mp4_box(b"enda", &[0, 1]));
        let e = parse_audio_entry(
            b"in24",
            &audio_sample_entry(b"in24", 2, 16, 48000, &[enda])[8..],
            48000,
        )
        .unwrap();
        assert_eq!((e.codec, e.pcm_format), (AudioCodec::Pcm, Some(S24Le)));
        let pcmc = full_box(b"pcmC", 0, 0, &[1, 32]);
        let e = parse_audio_entry(
            b"ipcm",
            &audio_sample_entry(b"ipcm", 2, 32, 48000, &[pcmc])[8..],
            48000,
        )
        .unwrap();
        assert_eq!(e.pcm_format, Some(S32Le));
        let e = parse_audio_entry(
            b"twos",
            &audio_sample_entry(b"twos", 1, 16, 44100, &[])[8..],
            44100,
        )
        .unwrap();
        assert_eq!(
            (e.pcm_format, e.sample_rate, e.channels),
            (Some(S16Be), 44100, 1)
        );
        // QuickTime SoundDescription v2: 96 kHz, 6 channels, 32-bit big-endian float.
        let mut v2 = vec![0u8; 6];
        v2.extend([0, 1, 0, 2]);
        v2.extend([0u8; 6]);
        v2.extend([0, 3, 0, 16, 0xFF, 0xFE, 0, 0, 0, 1, 0, 0]);
        v2.extend(be32(&[72]));
        v2.extend(96000f64.to_bits().to_be_bytes());
        v2.extend(be32(&[6, 0x7F00_0000, 32, 1 | 2, 24, 1]));
        let e = parse_audio_entry(b"lpcm", &v2, 96000).unwrap();
        assert_eq!(
            (e.sample_rate, e.channels, e.pcm_format),
            (96000, 6, Some(F32Be))
        );
    }

    #[test]
    fn tkhd_matrix_rotation() {
        let one = 0x1_0000;
        assert_eq!(matrix_rotation(one, 0), 0);
        assert_eq!(matrix_rotation(0, one), 90);
        assert_eq!(matrix_rotation(-one, 0), 180);
        assert_eq!(matrix_rotation(0, -one), 270);
        assert_eq!(matrix_rotation(0, 0), 0);
    }

    /// Progressive file: one HDR Dolby Vision HEVC track rotated 90°, and
    /// one `sowt` PCM track, two samples each.
    #[test]
    fn colour_sar_rotation_and_dolby_vision() {
        let one = 0x1_0000;
        for (typ, codec) in [
            (b"dvh1", VideoCodec::Hevc),
            (b"dvhe", VideoCodec::Hevc),
            (b"hvc1", VideoCodec::Hevc),
        ] {
            let mut file = mp4_box(b"ftyp", b"isom\0\0\0\0isom");
            let mdat_at = file.len() as u32 + 8;
            file.extend(mp4_box(b"mdat", &[1, 2, 3, 4, 5, 6, 7, 8]));
            let tables = |offset: u32| {
                [
                    full_box(b"stts", 0, 0, &be32(&[1, 2, 10])),
                    full_box(b"stsc", 0, 0, &be32(&[1, 1, 2, 1])),
                    full_box(b"stsz", 0, 0, &be32(&[0, 2, 2, 2])),
                    full_box(b"stco", 0, 0, &be32(&[1, offset])),
                ]
                .concat()
            };
            let video = trak(
                tkhd(1, 0, one, -one, 0),
                b"vide",
                25,
                hdr_hevc_entry(typ),
                &tables(mdat_at),
            );
            let audio = trak(
                tkhd(2, one, 0, 0, one),
                b"soun",
                48000,
                audio_sample_entry(b"sowt", 2, 16, 48000, &[]),
                &tables(mdat_at + 4),
            );
            file.extend(mp4_box(b"moov", &[mvhd(1000, 800), video, audio].concat()));
            let mut d = Mp4Demuxer::open_reader(Box::new(std::io::Cursor::new(file))).unwrap();
            assert!(!d.is_fragmented());
            let v = d.info().video.clone().unwrap();
            assert_eq!(v.codec, codec);
            assert_eq!((v.width, v.height), (1440, 1080));
            assert_eq!(v.color_space, Some(ColorSpace::Bt2020));
            assert_eq!(v.transfer, Some(TransferFunction::Pq));
            assert_eq!(v.color_range, Some(ColorRange::Full));
            assert_eq!(v.sar, (4, 3));
            assert_eq!(v.rotation_deg, 90);
            assert_eq!(v.hdr_metadata.max_cll, Some(1000));
            assert_eq!(v.hdr_metadata.max_fall, Some(400));
            let room = [0, 0x2f, 0xe9, 0xa0, 0x3d, 0x13, 0x40, 0x42];
            assert_eq!(v.hdr_metadata.ambient_viewing, Some(room));
            assert_eq!(v.hdr_metadata.mastering_max_luminance, Some(1000.0));
            assert_eq!(v.hdr_metadata.mastering_min_luminance, Some(0.005));
            let [r, _, _] = v.hdr_metadata.mastering_primaries.expect("primaries");
            assert!((r[0] - 0.708).abs() < 1e-4 && (r[1] - 0.292).abs() < 1e-4);
            assert!(v.hdr_metadata.mastering_white_point.is_some());
            assert_eq!(v.dolby_vision_profile, Some(5));
            assert_eq!(v.nal_length_size, 4);
            let a = d.info().audio.clone().unwrap();
            assert_eq!(
                (a.codec, a.pcm_format),
                (AudioCodec::Pcm, Some(PcmFormat::S16Le))
            );
            let p = d.next_packet().unwrap().unwrap();
            assert_eq!(
                (p.kind, p.data.as_slice()),
                (TrackKind::Video, &[1u8, 2][..])
            );
        }
        // `nclc` (QuickTime) has no range flag; unknown matrix falls back to primaries.
        let mut e =
            parse_video_entry(b"avc1", &video_sample_entry(b"avc1", 8, 8, &[])[8..]).unwrap();
        assert_eq!((e.color_space, e.color_range, e.sar), (None, None, (1, 1)));
        parse_colr(&[b"nclc".as_slice(), &[0, 1, 0, 1, 0, 2]].concat(), &mut e);
        assert_eq!(
            (e.color_space, e.transfer, e.color_range),
            (Some(ColorSpace::Bt709), Some(TransferFunction::Sdr), None)
        );
        let e = parse_video_entry(
            b"dva1",
            &video_sample_entry(
                b"dva1",
                8,
                8,
                &[mp4_box(b"avcC", &[1, 0x64, 0, 0x1F, 0xFD])],
            )[8..],
        )
        .unwrap();
        assert_eq!((e.codec, e.nal_length_size), (VideoCodec::H264, 2));
    }

    /// `dav1` (Dolby Vision profile 10 on AV1) plays as AV1 with its `av1C`;
    /// the profile comes from whichever of `dvcC` / `dvvC` / `dvwC` it carries.
    #[test]
    fn dolby_vision_av1_and_avc_entries() {
        let av1c = [0x81u8, 0x08, 0x0C, 0x00];
        // dv_version 1.0, profile 10, level 9, rpu + bl, compatibility id 1.
        let dv10 = [1u8, 0, 10 << 1, (9 << 3) | 0b101, 1 << 4];
        for record in [b"dvcC", b"dvvC", b"dvwC"] {
            let e = parse_video_entry(
                b"dav1",
                &video_sample_entry(
                    b"dav1",
                    3840,
                    2160,
                    &[mp4_box(b"av1C", &av1c), mp4_box(record, &dv10)],
                )[8..],
            )
            .unwrap();
            assert_eq!(e.codec, VideoCodec::Av1);
            assert_eq!(e.extra, av1c);
            assert_eq!(e.dolby_vision_profile, Some(10));
        }
        // Profile 9 (AVC base layer) in `dvav` with a `dvvC`.
        let e = parse_video_entry(
            b"dvav",
            &video_sample_entry(
                b"dvav",
                1920,
                1080,
                &[
                    mp4_box(b"avcC", &[1, 0x64, 0, 0x28, 0xFF]),
                    mp4_box(b"dvvC", &[1, 0, 9 << 1, 5 << 3, 2 << 4]),
                ],
            )[8..],
        )
        .unwrap();
        assert_eq!(
            (e.codec, e.nal_length_size, e.dolby_vision_profile),
            (VideoCodec::H264, 4, Some(9))
        );
    }

    /// A synthetic fragmented file: `ftyp`, `moov` (+`mvex`), optional
    /// `sidx`, then `frags` fragments of 10 video frames (40 ms, keyframe
    /// first) and 10 PCM audio samples each. Payloads are
    /// `[track, fragment, sample]`.
    fn fmp4_file(frags: u8, sidx: bool, explicit_base: bool) -> (Vec<u8>, Vec<u8>, Vec<Vec<u8>>) {
        fmp4_file_with(u16::from(frags), sidx, explicit_base, 10)
    }

    /// [`fmp4_file`] with `sounds` audio samples per fragment.
    fn fmp4_file_with(
        frags: u16,
        sidx: bool,
        explicit_base: bool,
        sounds: u8,
    ) -> (Vec<u8>, Vec<u8>, Vec<Vec<u8>>) {
        let sound_ticks = 19200 / u32::from(sounds);
        let one = 0x1_0000;
        let mut init = mp4_box(b"ftyp", b"iso6\0\0\0\0iso6dash");
        let trex = |id: u32| full_box(b"trex", 0, 0, &be32(&[id, 1, 0, 0, 0]));
        let video = trak(
            tkhd(1, one, 0, 0, one),
            b"vide",
            1000,
            hdr_hevc_entry(b"dvh1"),
            &empty_tables(),
        );
        let audio = trak(
            tkhd(2, one, 0, 0, one),
            b"soun",
            48000,
            audio_sample_entry(b"twos", 1, 16, 48000, &[]),
            &empty_tables(),
        );
        let mvex = mp4_box(b"mvex", &[trex(1), trex(2)].concat());
        init.extend(mp4_box(
            b"moov",
            &[mvhd(1000, 0), video, audio, mvex].concat(),
        ));

        let fragment = |f: u16, base: u64| -> Vec<u8> {
            let payload = |t: u8, i: u8| vec![t, f as u8, i];
            let traf = |track: u32, data_offset: u32, video: bool| {
                let mut tfhd_flags = 0x2_0000 | 0x8 | 0x10;
                let mut tfhd = be32(&[track]);
                if explicit_base {
                    tfhd_flags = 0x1 | 0x8 | 0x10;
                    tfhd.extend(base.to_be_bytes());
                }
                tfhd.extend(be32(&[if video { 40 } else { sound_ticks }, 3]));
                let tfhd = full_box(b"tfhd", 0, tfhd_flags, &tfhd);
                let start = u64::from(f) * if video { 400 } else { 19200 };
                let tfdt = full_box(b"tfdt", 1, 0, &start.to_be_bytes());
                let count = if video { 10 } else { u32::from(sounds) };
                let mut trun = be32(&[count, data_offset]);
                let flags = if video {
                    trun.extend(be32(&[0x0200_0000]));
                    for i in 0..10u32 {
                        // Composition offset: one frame of reorder delay.
                        trun.extend(be32(&[
                            if i == 0 { 0 } else { 0x0101_0000 },
                            if i == 0 { 0 } else { 40 },
                        ]));
                    }
                    0x1 | 0x4 | 0x400 | 0x800
                } else {
                    0x1
                };
                let trun = full_box(b"trun", 0, flags, &trun);
                mp4_box(b"traf", &[tfhd, tfdt, trun].concat())
            };
            let mfhd = full_box(b"mfhd", 0, 0, &be32(&[u32::from(f) + 1]));
            let build = |vo: u32, ao: u32| {
                mp4_box(
                    b"moof",
                    &[mfhd.clone(), traf(1, vo, true), traf(2, ao, false)].concat(),
                )
            };
            let moof_len = build(0, 0).len() as u32;
            let moof = build(moof_len + 8, moof_len + 8 + 30);
            let mut data = Vec::new();
            for i in 0..10 {
                data.extend(payload(1, i));
            }
            for i in 0..sounds {
                data.extend(payload(2, i));
            }
            [moof, mp4_box(b"mdat", &data)].concat()
        };
        let mut segments = Vec::new();
        for f in 0..frags {
            // With explicit base offsets, each segment is addressed from its own start.
            segments.push(fragment(f, 0));
        }
        let mut file = init.clone();
        if sidx {
            let mut body = be32(&[1, 1000, 0, 0]);
            body.extend([0, 0]);
            body.extend(frags.to_be_bytes());
            for seg in &segments {
                body.extend(be32(&[seg.len() as u32, 400, 0x9000_0000]));
            }
            file.extend(full_box(b"sidx", 0, 0, &body));
        }
        for seg in &segments {
            file.extend(seg);
        }
        (file, init, segments)
    }

    fn collect_all(d: &mut Mp4Demuxer) -> Vec<Packet> {
        let mut out = Vec::new();
        while let Some(p) = d.next_packet().unwrap() {
            out.push(p);
        }
        out
    }

    #[test]
    fn fragmented_mp4_demuxes_and_seeks() {
        for sidx in [false, true] {
            let (file, _, _) = fmp4_file(5, sidx, false);
            let mut d = Mp4Demuxer::open_reader(Box::new(std::io::Cursor::new(file))).unwrap();
            assert!(d.is_fragmented());
            let v = d.info().video.clone().unwrap();
            assert_eq!(v.codec, VideoCodec::Hevc);
            assert_eq!(v.dolby_vision_profile, Some(5));
            assert!((v.fps - 25.0).abs() < 1e-9, "fps {}", v.fps);
            let a = d.info().audio.clone().unwrap();
            assert_eq!(a.pcm_format, Some(PcmFormat::S16Be));
            assert!(
                (d.info().duration_secs - 2.0).abs() < 1e-9,
                "sidx {sidx}: {}",
                d.info().duration_secs
            );
            // Only the first fragment is read up front.
            assert_eq!(d.tracks.iter().map(|t| t.samples.len()).sum::<usize>(), 20);

            let all = collect_all(&mut d);
            assert_eq!(all.len(), 100);
            let video: Vec<&Packet> = all.iter().filter(|p| p.kind == TrackKind::Video).collect();
            assert_eq!(video.len(), 50);
            for (n, p) in video.iter().enumerate() {
                let (f, i) = ((n / 10) as u8, (n % 10) as u8);
                assert_eq!(p.data, [1, f, i]);
                assert!((p.dts_secs - n as f64 * 0.04).abs() < 1e-9);
                let cts = if i == 0 { 0.0 } else { 0.04 };
                assert!((p.pts_secs - p.dts_secs - cts).abs() < 1e-9);
                assert_eq!(p.is_keyframe, i == 0, "{n}");
            }
            let audio: Vec<&Packet> = all.iter().filter(|p| p.kind == TrackKind::Audio).collect();
            assert_eq!(audio.len(), 50);
            assert!(audio.iter().all(|p| p.is_keyframe && p.data[0] == 2));
            assert!(
                all.windows(2)
                    .all(|w| w[1].dts_secs >= w[0].dts_secs - 1e-9),
                "dts order"
            );

            for (target, key) in [(1.3, 1.2), (0.5, 0.4), (1.99, 1.6), (0.0, 0.0), (9.0, 1.6)] {
                d.seek(target).unwrap();
                let p = d.next_packet().unwrap().unwrap();
                assert_eq!(p.kind, TrackKind::Video);
                assert!(
                    p.is_keyframe && (p.pts_secs - key).abs() < 1e-9,
                    "seek {target} -> {}",
                    p.pts_secs
                );
                let a = std::iter::from_fn(|| d.next_packet().unwrap())
                    .find(|p| p.kind == TrackKind::Audio)
                    .unwrap();
                assert!(
                    (a.dts_secs - key).abs() < 1e-9,
                    "audio after seek {target}: {}",
                    a.dts_secs
                );
                let rest = 1 + std::iter::from_fn(|| d.next_packet().unwrap()).count() + 1;
                assert_eq!(
                    rest,
                    ((2.0 - key) / 0.04).round() as usize * 2,
                    "seek {target}"
                );
            }
            // With an index, a forward seek jumps over unread fragments.
            if sidx {
                let (file, _, _) = fmp4_file(5, true, false);
                let mut d = Mp4Demuxer::open_reader(Box::new(std::io::Cursor::new(file))).unwrap();
                d.seek(1.7).unwrap();
                let f = d.frag.as_ref().unwrap();
                assert_ne!(f.loaded_from, f.first, "jumped through sidx");
                assert_eq!(
                    d.tracks[0].samples.len(),
                    10,
                    "only the last fragment loaded"
                );
                assert_eq!(d.next_packet().unwrap().unwrap().data, [1, 4, 0]);
                d.seek(0.1).unwrap();
                assert_eq!(d.next_packet().unwrap().unwrap().data, [1, 0, 0]);
            }
        }
    }

    /// After minutes of playback the oldest samples are dropped. A skip back
    /// lands on a picture that has its sound, wherever the cut is.
    #[test]
    fn seek_back_in_a_long_fragmented_file_keeps_the_sound() {
        // 0.4 s per fragment, 200 s in all.
        let (file, _, _) = fmp4_file_with(500, false, false, 32);
        for back in 1..=16 {
            let mut d =
                Mp4Demuxer::open_reader(Box::new(std::io::Cursor::new(file.clone()))).unwrap();
            while d.next_packet().unwrap().unwrap().dts_secs < 150.0 {}
            assert!(d.frag.as_ref().unwrap().trimmed);
            let target = 150.0 - 5.0 * f64::from(back);
            d.seek(target).unwrap();
            let mut first = |kind| loop {
                let p = d.next_packet().unwrap().unwrap();
                if p.kind == kind {
                    break p.dts_secs;
                }
            };
            let video = first(TrackKind::Video);
            let audio = first(TrackKind::Audio);
            assert!((target - video).abs() < 0.5, "seek {target} -> {video}");
            assert!(
                (audio - video).abs() < 1.0,
                "seek {target}: video from {video}, audio from {audio}"
            );
        }
    }

    /// No index and no last fragment within reach: the length is unknown
    /// (0), not that of the first fragment.
    #[test]
    fn unindexed_fragmented_file_does_not_claim_the_first_fragments_length() {
        let (mut file, _, _) = fmp4_file(5, false, false);
        file.extend(mp4_box(b"free", &vec![0; 5 << 20]));
        let d = Mp4Demuxer::open_reader(Box::new(std::io::Cursor::new(file))).unwrap();
        assert_eq!(d.info().duration_secs, 0.0);
    }

    #[test]
    fn init_and_media_segment_pairs() {
        for explicit_base in [false, true] {
            let (_, init, segments) = fmp4_file(3, false, explicit_base);
            for (f, seg) in segments.iter().enumerate() {
                let mut d = Mp4Demuxer::open_segment(&init, seg).unwrap();
                assert!((d.first_dts().unwrap() - f as f64 * 0.4).abs() < 1e-9);
                let all = collect_all(&mut d);
                assert_eq!(all.len(), 20);
                assert_eq!(all[0].data, [1, f as u8, 0]);
                assert!(all.iter().all(|p| p.data[1] == f as u8));
                d.seek(f as f64 * 0.4 + 0.2).unwrap();
                assert_eq!(d.next_packet().unwrap().unwrap().data, [1, f as u8, 0]);
            }
        }
        // An init segment alone has tracks but no samples.
        let (_, init, _) = fmp4_file(1, false, false);
        let mut d = Mp4Demuxer::open_reader(Box::new(std::io::Cursor::new(init))).unwrap();
        assert!(d.info().video.is_some());
        assert!(d.next_packet().unwrap().is_none());
    }

    #[test]
    fn mfra_random_access_index() {
        let (mut file, init, segments) = fmp4_file(4, false, false);
        // tfra v0 for track 1: (time, moof offset), 1-byte traf/trun/sample numbers.
        let mut body = be32(&[1, 0, 4]);
        let mut at = init.len() as u32;
        for (f, seg) in segments.iter().enumerate() {
            body.extend(be32(&[f as u32 * 400, at]));
            body.extend([1, 1, 1]);
            at += seg.len() as u32;
        }
        let tfra = full_box(b"tfra", 0, 0, &body);
        let mfro_len = 16u32;
        let mfra_len = 8 + tfra.len() as u32 + mfro_len;
        let mfro = full_box(b"mfro", 0, 0, &be32(&[mfra_len]));
        file.extend(mp4_box(b"mfra", &[tfra, mfro].concat()));
        let mut d = Mp4Demuxer::open_reader(Box::new(std::io::Cursor::new(file))).unwrap();
        assert_eq!(d.frag.as_ref().unwrap().index.len(), 4);
        assert!(
            (d.info().duration_secs - 1.6).abs() < 1e-9,
            "{}",
            d.info().duration_secs
        );
        d.seek(1.25).unwrap();
        assert_eq!(d.tracks[0].samples.len(), 10, "jumped through tfra");
        assert_eq!(d.next_packet().unwrap().unwrap().data, [1, 3, 0]);
    }

    /// Regression: a read cut short inside a `moof` lost that fragment.
    #[test]
    fn a_failed_read_loses_no_fragment() {
        for name in ["frag.mp4", "plain.mp4"] {
            let mut args = h264_aac_args();
            if name.starts_with("frag") {
                args.extend([
                    "-g",
                    "10",
                    "-movflags",
                    "frag_keyframe+empty_moov+default_base_moof",
                ]);
            }
            let Some(path) = ffmpeg_sample(&format!("failed_read_{name}"), &args) else {
                return;
            };
            let bytes = std::fs::read(&path).unwrap();
            std::fs::remove_file(&path).ok();
            // Past the box's header, which is read on its own.
            let moofs: Vec<u64> = bytes
                .windows(4)
                .enumerate()
                .filter(|(_, w)| w == b"moof")
                .map(|(i, _)| i as u64 + 40)
                .collect();
            assert_eq!(moofs.len() > 1, name == "frag.mp4");
            goes_on_after_a_failed_read(&bytes, &moofs, Mp4Demuxer::open_reader);
        }
    }

    #[test]
    fn ffmpeg_fragmented_mp4_matches_progressive() {
        let mut args = h264_aac_args();
        args.extend(["-movflags", "+faststart"]);
        let Some(plain) = ffmpeg_sample("frag_ref.mp4", &args) else {
            return;
        };
        for (name, flags) in [
            (
                "frag_empty_moov.mp4",
                "frag_keyframe+empty_moov+default_base_moof",
            ),
            // (`global_sidx` with explicit tfhd base offsets writes stale
            // offsets that FFmpeg cannot read back either.)
            (
                "frag_sidx.mp4",
                "frag_keyframe+empty_moov+default_base_moof+global_sidx",
            ),
            ("frag_first_in_moov.mp4", "frag_keyframe"),
        ] {
            let mut args = h264_aac_args();
            args.extend(["-movflags", flags]);
            let Some(path) = ffmpeg_sample(name, &args) else {
                continue;
            };
            let mut reference = Mp4Demuxer::open(&plain).unwrap();
            let mut d = Mp4Demuxer::open(&path).unwrap();
            assert!(d.is_fragmented(), "{name}");
            let (a, b) = (collect_all(&mut reference), collect_all(&mut d));
            let key = |p: &Packet| (p.kind, p.is_keyframe, p.data.clone());
            let ka: Vec<_> = a
                .iter()
                .filter(|p| p.kind == TrackKind::Video)
                .map(key)
                .collect();
            let kb: Vec<_> = b
                .iter()
                .filter(|p| p.kind == TrackKind::Video)
                .map(key)
                .collect();
            assert_eq!(ka, kb, "{name}: same video samples");
            let aa: Vec<_> = a
                .iter()
                .filter(|p| p.kind == TrackKind::Audio)
                .map(|p| p.data.clone())
                .collect();
            let ab: Vec<_> = b
                .iter()
                .filter(|p| p.kind == TrackKind::Audio)
                .map(|p| p.data.clone())
                .collect();
            assert_eq!(aa, ab, "{name}: same audio samples");
            let pts = |v: &[Packet]| -> Vec<f64> {
                let mut p: Vec<f64> = v
                    .iter()
                    .filter(|p| p.kind == TrackKind::Video)
                    .map(|p| p.pts_secs)
                    .collect();
                p.sort_by(f64::total_cmp);
                p
            };
            for (x, y) in pts(&a).iter().zip(pts(&b)) {
                assert!((x - y).abs() < 0.1, "{name}: pts {x} vs {y}");
            }
            d.seek(1.0).unwrap();
            let p = d.next_packet().unwrap().unwrap();
            assert!(
                p.is_keyframe && (p.pts_secs - 0.8).abs() < 0.1,
                "{name}: seek -> {}",
                p.pts_secs
            );
            remove(&path);
        }
        remove(&plain);
    }

    #[test]
    fn ffmpeg_h264_aac_mp4() {
        let mut args = h264_aac_args();
        args.extend(["-movflags", "+faststart"]);
        let Some(path) = ffmpeg_sample("h264_aac.mp4", &args) else {
            return;
        };
        let mut demux = crate::demux::open_file(&path).expect("open mp4");

        let info = demux.info().clone();
        assert!(
            (info.duration_secs - 2.0).abs() < 0.1,
            "duration {}",
            info.duration_secs
        );
        let v = info.video.as_ref().expect("video track");
        assert_eq!(v.codec, VideoCodec::H264);
        assert_eq!((v.width, v.height), (160, 120));
        assert_eq!(v.nal_length_size, 4);
        assert_eq!(v.extra_data[0], 1, "avcC configurationVersion");
        assert!((v.fps - 25.0).abs() < 0.01, "fps {}", v.fps);
        let a = info.audio.as_ref().expect("audio track");
        assert_eq!(a.codec, AudioCodec::Aac);
        assert_eq!((a.sample_rate, a.channels), (48000, 2));
        assert!(!a.extra_data.is_empty());

        let mut video = Vec::new();
        let mut audio = 0;
        let mut last_dts = f64::NEG_INFINITY;
        while let Some(p) = demux.next_packet().unwrap() {
            assert!(!p.data.is_empty());
            assert!(p.dts_secs + 1e-9 >= last_dts - 0.05, "decode order");
            last_dts = last_dts.max(p.dts_secs);
            match p.kind {
                TrackKind::Video => {
                    assert!(p.pts_secs + 1e-9 >= p.dts_secs, "pts >= dts");
                    // Length-prefixed NALs must tile the packet exactly.
                    let mut off = 0usize;
                    while off < p.data.len() {
                        let len =
                            u32::from_be_bytes(p.data[off..off + 4].try_into().unwrap()) as usize;
                        off += 4 + len;
                    }
                    assert_eq!(off, p.data.len());
                    video.push(p);
                }
                TrackKind::Audio => audio += 1,
                TrackKind::Subtitle => {}
            }
        }
        assert_eq!(video.len(), 50);
        assert!(audio > 80, "audio packets {audio}");
        assert!(video[0].is_keyframe);
        assert!(
            video[0].pts_secs.abs() < 1e-6,
            "first pts {}",
            video[0].pts_secs
        );
        let keys: Vec<f64> = video
            .iter()
            .filter(|p| p.is_keyframe)
            .map(|p| p.pts_secs)
            .collect();
        assert_eq!(keys.len(), 5, "GOP 10 over 50 frames");
        let mut pts: Vec<f64> = video.iter().map(|p| p.pts_secs).collect();
        pts.sort_by(f64::total_cmp);
        assert!(
            pts.windows(2).all(|w| (w[1] - w[0] - 0.04).abs() < 1e-6),
            "pts cadence"
        );

        demux.seek(1.0).unwrap();
        let p = demux.next_packet().unwrap().unwrap();
        assert_eq!(p.kind, TrackKind::Video);
        assert!(p.is_keyframe);
        assert!(
            (p.pts_secs - 0.8).abs() < 1e-6,
            "seek landed at {}",
            p.pts_secs
        );
        let mut saw_audio = false;
        while let Some(p) = demux.next_packet().unwrap() {
            if p.kind == TrackKind::Audio {
                assert!(p.pts_secs > 0.7, "audio realigned, got {}", p.pts_secs);
                saw_audio = true;
                break;
            }
        }
        assert!(saw_audio);

        demux.seek(0.0).unwrap();
        let p = demux.next_packet().unwrap().unwrap();
        assert!(p.is_keyframe && p.pts_secs.abs() < 1e-6);
        remove(&path);
    }

    #[test]
    fn ffmpeg_multi_audio_metadata_and_chapters() {
        let meta =
            std::env::temp_dir().join(format!("veylo-mp4-chapters-{}.txt", std::process::id()));
        std::fs::write(
            &meta,
            ";FFMETADATA1\n[CHAPTER]\nTIMEBASE=1/1000\nSTART=0\nEND=500\ntitle=Intro\n\
             [CHAPTER]\nTIMEBASE=1/1000\nSTART=500\nEND=1000\ntitle=Credits\n",
        )
        .unwrap();
        let meta_arg = meta.to_string_lossy().into_owned();
        let args = [
            "-f",
            "lavfi",
            "-i",
            "sine=frequency=440:sample_rate=48000:duration=1",
            "-f",
            "lavfi",
            "-i",
            "sine=frequency=880:sample_rate=48000:duration=1",
            "-i",
            &meta_arg,
            "-map",
            "0:a",
            "-map",
            "1:a",
            "-map_chapters",
            "2",
            "-c:a",
            "aac",
            "-metadata:s:a:0",
            "language=ita",
            "-metadata:s:a:0",
            "title=Italian 5.1",
            "-metadata:s:a:1",
            "language=eng",
            "-metadata:s:a:1",
            "title=English Original",
        ];
        let path = ffmpeg_sample("multi_audio_chapters.mp4", &args);
        std::fs::remove_file(&meta).ok();
        let Some(path) = path else {
            return;
        };
        let demux = Mp4Demuxer::open(&path).expect("open mp4");
        let info = demux.info();
        let tracks: Vec<(&str, &str)> = info
            .audio_tracks
            .iter()
            .map(|a| (a.lang.as_str(), a.title.as_str()))
            .collect();
        assert_eq!(
            tracks,
            [("ita", "Italian 5.1"), ("eng", "English Original")]
        );
        assert!(info.audio_tracks[0].default);
        assert!(info.audio_tracks.iter().all(|a| !a.forced));
        let chapters: Vec<(f64, &str)> = info
            .chapters
            .iter()
            .map(|c| (c.start_secs, c.title.as_str()))
            .collect();
        assert_eq!(chapters, [(0.0, "Intro"), (0.5, "Credits")]);
        remove(&path);
    }

    #[test]
    fn ffmpeg_moov_at_end_audio_only() {
        let args = [
            "-f",
            "lavfi",
            "-i",
            "sine=frequency=440:sample_rate=44100:duration=1",
            "-c:a",
            "aac",
            "-ac",
            "1",
        ];
        let Some(path) = ffmpeg_sample("aac_only.m4a", &args) else {
            return;
        };
        let mut demux = Mp4Demuxer::open(&path).expect("open m4a");
        assert!(demux.info().video.is_none());
        let a = demux.info().audio.clone().unwrap();
        assert_eq!((a.sample_rate, a.channels), (44100, 1));
        demux.seek(0.5).unwrap();
        let p = demux.next_packet().unwrap().unwrap();
        assert!(
            p.pts_secs <= 0.5 && p.pts_secs > 0.45,
            "audio seek {}",
            p.pts_secs
        );
        remove(&path);
    }

    #[test]
    fn malformed_extreme_timestamps_and_sidx_do_not_panic() {
        let box_bytes = |typ: &[u8; 4], payload: &[u8]| -> Vec<u8> {
            let mut b = Vec::with_capacity(8 + payload.len());
            b.extend_from_slice(&((8 + payload.len()) as u32).to_be_bytes());
            b.extend_from_slice(typ);
            b.extend_from_slice(payload);
            b
        };

        // elst v1 with media_time = i64::MIN and empty = 0 must saturate instead of panicking.
        let mut elst = vec![1, 0, 0, 0]; // version 1
        elst.extend_from_slice(&1u32.to_be_bytes()); // entry count
        elst.extend_from_slice(&0u64.to_be_bytes()); // segment_duration
        elst.extend_from_slice(&(i64::MIN as u64).to_be_bytes()); // media_time
        elst.extend_from_slice(&0x0001_0000u32.to_be_bytes()); // media_rate
        let edts = box_bytes(b"elst", &elst);
        assert_eq!(parse_edit_shift(Some(&edts), 1000, 1000).unwrap(), i64::MAX);

        // moof with tfdt v1 baseMediaDecodeTime = i64::MAX and a non-zero sample duration.
        let mut tfhd = vec![0, 0, 0, 0];
        tfhd.extend_from_slice(&1u32.to_be_bytes()); // track_id
        let mut tfdt = vec![1, 0, 0, 0]; // version 1
        tfdt.extend_from_slice(&(i64::MAX as u64).to_be_bytes());
        let mut trun = vec![0, 0, 0x01, 0x00]; // flags: sample_duration present
        trun.extend_from_slice(&1u32.to_be_bytes()); // sample count
        trun.extend_from_slice(&100u32.to_be_bytes()); // duration
        let mut traf = Vec::new();
        traf.extend(box_bytes(b"tfhd", &tfhd));
        traf.extend(box_bytes(b"tfdt", &tfdt));
        traf.extend(box_bytes(b"trun", &trun));
        let moof = box_bytes(b"traf", &traf);
        let res = parse_moof(&moof, 0, 0, u64::MAX, |_| Some(TrafTrack::default())).unwrap();
        assert_eq!(res[0].end, i64::MAX);

        // Truncated sidx claiming a large size below MAX_MOOF must not allocate or panic.
        let mut truncated_sidx = Vec::new();
        truncated_sidx.extend_from_slice(&(64u32 * 1024 * 1024).to_be_bytes());
        truncated_sidx.extend_from_slice(b"sidx");
        truncated_sidx.extend_from_slice(&[0u8; 24]);
        let mut cur = io::Cursor::new(truncated_sidx);
        let len = cur.get_ref().len() as u64;
        assert!(read_moov(&mut cur, len, Access::Anywhere).is_err());

        // Track::secs / Track::pts_secs with extreme shift and cts must not overflow.
        let track = Track {
            id: 1,
            kind: TrackKind::Video,
            enabled: true,
            timescale: 1000,
            duration: 0,
            shift: i64::MAX,
            video: None,
            audio: None,
            subtitle: None,
            lang: String::new(),
            title: String::new(),
            rotation_deg: 0,
            samples: Vec::new(),
            tables: None,
            moov_samples: 0,
            trex: TrexDefaults::default(),
            frag_dts: 0,
        };
        assert!(track.secs(i64::MAX).is_finite());
        let s = Sample::new(0, 10, 1, MAX_PACKED_DTS, i32::MAX, true);
        assert!(track.pts_secs(&s).is_finite());
    }
    /// A progressive file with sync, composition and edit-list tables, two
    /// tracks of twelve samples each.
    fn progressive_file() -> Vec<u8> {
        let one = 0x1_0000;
        let mut file = mp4_box(b"ftyp", b"isom\0\0\0\0isom");
        let mdat_at = file.len() as u32 + 8;
        file.extend(mp4_box(b"mdat", &(0..48u8).collect::<Vec<_>>()));
        let tables = |offset: u32, video: bool| {
            let mut t = vec![
                full_box(b"stts", 0, 0, &be32(&[1, 12, 10])),
                full_box(b"stsc", 0, 0, &be32(&[1, 1, 3, 1])),
                full_box(
                    b"stsz",
                    0,
                    0,
                    &be32(&[0, 12, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2]),
                ),
                full_box(
                    b"stco",
                    0,
                    0,
                    &be32(&[4, offset, offset + 6, offset + 12, offset + 18]),
                ),
            ];
            if video {
                t.push(full_box(b"stss", 0, 0, &be32(&[3, 1, 5, 9])));
                t.push(full_box(b"ctts", 0, 0, &be32(&[2, 6, 10, 6, 0])));
            }
            t.concat()
        };
        let with_edits = |trak: Vec<u8>| {
            let elst = full_box(
                b"elst",
                0,
                0,
                &be32(&[2, 100, u32::MAX, 0x1_0000, 800, 5, 0x1_0000]),
            );
            mp4_box(
                b"trak",
                &[trak[8..].to_vec(), mp4_box(b"edts", &elst)].concat(),
            )
        };
        let video = with_edits(trak(
            tkhd(1, one, 0, 0, one),
            b"vide",
            25,
            hdr_hevc_entry(b"hvc1"),
            &tables(mdat_at, true),
        ));
        let audio = trak(
            tkhd(2, one, 0, 0, one),
            b"soun",
            48000,
            audio_sample_entry(b"sowt", 2, 16, 48000, &[]),
            &tables(mdat_at + 24, false),
        );
        file.extend(mp4_box(b"moov", &[mvhd(1000, 800), video, audio].concat()));
        file
    }

    #[test]
    fn damaged_files_do_not_panic_or_balloon() {
        let open = |bytes: Vec<u8>| -> crate::Result<Box<dyn crate::Demuxer>> {
            Ok(Box::new(Mp4Demuxer::open_reader(Box::new(
                std::io::Cursor::new(bytes),
            ))?))
        };
        crate::robust::hammer_demuxer("progressive mp4", &progressive_file(), open);
        for sidx in [false, true] {
            let (file, _, _) = fmp4_file(3, sidx, false);
            crate::robust::hammer_demuxer("fragmented mp4", &file, open);
        }
        let (file, _, _) = fmp4_file(2, false, true);
        crate::robust::hammer_demuxer("fragmented mp4, explicit base", &file, open);
    }

    /// Uncompressed sound, as cameras write it: the tables count single frames
    /// of a few bytes, 48,000 a second.
    #[test]
    fn uncompressed_sound_is_read_by_the_block() {
        let minute = 48_000 * 60;
        let mut t = SampleTables {
            stts: vec![(minute, 1)],
            stsc: vec![(1, 24_000)],
            sizes: SizeTable::Constant {
                size: 4,
                count: minute as usize,
            },
            chunk_offsets: (0..120).map(|c| 1000 + c * 200_000).collect(),
            frame: Some(4),
            ..SampleTables::default()
        };
        let s = build_samples(&t).unwrap();
        assert!(s.len() < 3000, "{}", s.len());
        assert_eq!(
            s.iter().map(|s| u64::from(s.duration)).sum::<u64>(),
            u64::from(minute)
        );
        assert!(s.windows(2).all(|w| w[1].dts() == w[0].end()));
        // None goes from one chunk into the next.
        let ends = |s: &Sample| (s.offset() - 1000) % 200_000 + u64::from(s.size());
        assert!(s.iter().all(|s| ends(s) <= 96_000));
        assert_eq!(
            s.iter().map(|s| u64::from(s.size())).sum::<u64>(),
            4 * u64::from(minute)
        );
        // More than twenty minutes are a track like any other.
        t.sizes = SizeTable::Constant {
            size: 4,
            count: 60_000_000,
        };
        assert!(t.validate().is_ok() && build_samples(&t).is_ok());
        // Old QuickTime programs give the size of all of them as 1.
        t.sizes = SizeTable::Constant {
            size: 1,
            count: 1500,
        };
        let s = build_samples(&t).unwrap();
        assert_eq!((s.len(), s[0].size(), s[1].size()), (2, 4096, 476 * 4));
        // Whole packets of a constant size are none of that.
        t.stts = vec![(3, 1024)];
        t.sizes = SizeTable::Constant {
            size: 4096,
            count: 3,
        };
        assert_eq!(build_samples(&t).unwrap()[2].size(), 4096);
    }

    #[test]
    fn ffmpeg_uncompressed_sound() {
        let sine = "sine=frequency=440:sample_rate=48000:duration=2";
        for (name, codec) in [
            ("pcm.mov", "pcm_s16le"),
            ("pcm24.mov", "pcm_s24be"),
            ("pcm.mp4", "pcm_s16le"),
            ("pcm_frag.mp4", "pcm_s16le"),
        ] {
            let mut args = vec!["-f", "lavfi", "-i", sine, "-c:a", codec, "-ac", "2"];
            if name.contains("frag") {
                args.extend([
                    "-movflags",
                    "frag_keyframe+empty_moov",
                    "-frag_duration",
                    "500000",
                ]);
            }
            let Some(path) = ffmpeg_sample(name, &args) else {
                return;
            };
            let mut d = Mp4Demuxer::open(&path).unwrap();
            let a = d.info().audio.clone().unwrap();
            let each = a.pcm_format.expect("a known layout").bytes_per_sample() * 2;
            let packets = collect_all(&mut d);
            assert!(packets.len() < 200, "{name}: {}", packets.len());
            let bytes: usize = packets.iter().map(|p| p.data.len()).sum();
            assert_eq!(bytes, 96_000 * each, "{name}");
            assert!(packets.iter().all(|p| p.data.len() % each == 0));
            d.seek(1.0).unwrap();
            let p = d.next_packet().unwrap().unwrap();
            assert!((p.pts_secs - 1.0).abs() < 0.03, "{name}: {}", p.pts_secs);
            assert!((d.info().duration_secs - 2.0).abs() < 0.05, "{name}");
            remove(&path);
        }
    }

    /// The field in the entry was a fixed 2 by the standards, whatever the
    /// stream holds; the codec's own record knows.
    #[test]
    fn channels_come_from_the_codecs_own_record() {
        let entry = |kind: &[u8; 4], boxes: &[Vec<u8>]| {
            let e = audio_sample_entry(kind, 2, 16, 48000, boxes);
            parse_audio_entry(kind, &e[8..], 48000).unwrap()
        };
        let esds = |object: u8, config: &[u8]| {
            let mut own = vec![object, 0x15];
            own.extend([0; 11]);
            own.push(0x05);
            own.push(config.len() as u8);
            own.extend(config);
            let mut es = vec![0, 1, 0, 0x04, own.len() as u8];
            es.extend(own);
            let mut b = vec![0x03, es.len() as u8];
            b.extend(es);
            full_box(b"esds", 0, 0, &b)
        };
        let aac = |config: u8| entry(b"mp4a", &[esds(0x40, &make_config(config))]).channels;
        fn make_config(channels: u8) -> [u8; 2] {
            // LC, 48 kHz.
            (0x1180 | u16::from(channels) << 3).to_be_bytes()
        }
        assert_eq!((aac(6), aac(7), aac(2)), (6, 8, 2));
        assert_eq!(aac(0), 2, "left to the stream: the field counts");
        // acmod 7 with the bass, and 2 without.
        let dac3 = |acmod: u32, lfe: u32| {
            let v: u32 = 8 << 17 | acmod << 11 | lfe << 10 | 15 << 5;
            mp4_box(b"dac3", &v.to_be_bytes()[1..])
        };
        assert_eq!(entry(b"ac-3", &[dac3(7, 1)]).channels, 6);
        assert_eq!(entry(b"ac-3", &[dac3(2, 0)]).channels, 2);
        assert_eq!(entry(b"ac-3", &[]).channels, 2);
        let dec3 = |more: &[u8]| {
            let mut b = vec![0x14, 0x00, 16 << 1, 7 << 1 | 1];
            b.extend(more);
            mp4_box(b"dec3", &b)
        };
        assert_eq!(entry(b"ec-3", &[dec3(&[0])]).channels, 6);
        // With a substream for the pair at the back (Lrs/Rrs): 7.1.
        assert_eq!(entry(b"ec-3", &[dec3(&[1 << 1, 0b10])]).channels, 8);
        // DTS, as ffmpeg puts it into an MP4.
        let dts = entry(b"mp4a", &[esds(0xA9, &[])]);
        assert!(
            crate::audio::has_native_decoder(&dts.codec),
            "{:?}",
            dts.codec
        );
    }

    #[test]
    fn a_track_is_named_by_its_handler_unless_that_names_the_program() {
        let hdlr = |kind: &[u8; 4], name: &[u8]| {
            let mut b = be32(&[0]);
            b.extend(kind);
            b.extend(b"soun");
            b.extend([0; 12]);
            b.extend(name);
            b
        };
        let title = |name: &[u8]| handler_title(&hdlr(&[0; 4], name));
        assert_eq!(title(b"Commentary\0").as_deref(), Some("Commentary"));
        assert_eq!(title(b"Italian 5.1").as_deref(), Some("Italian 5.1"));
        assert_eq!(
            handler_title(&hdlr(b"mhlr", b"\x07Deutsch")).as_deref(),
            Some("Deutsch")
        );
        for stock in [
            &b"SoundHandler\0"[..],
            b"\0",
            b"",
            b"Core Media Audio\0",
            b"GPAC ISO Audio Handler\0",
            b"ISO Media file produced by Google Inc. Created on: 01/02/2020.\0",
            b"\x19Apple Sound Media Handler",
        ] {
            assert_eq!(title(stock), None, "{stock:?}");
        }
        // In a whole track: `udta` goes first.
        let one = 0x1_0000;
        let sound = trak(
            tkhd(2, one, 0, 0, one),
            b"soun",
            48000,
            audio_sample_entry(b"sowt", 2, 16, 48000, &[]),
            &empty_tables(),
        );
        let mut named = sound.clone();
        let at = named.windows(4).position(|w| w == b"soun").unwrap() + 16;
        assert_eq!(named[at..at + 1], [0]);
        named.splice(at..at + 1, *b"Commentary\0");
        for kind in [b"hdlr", b"mdia", b"trak"] {
            let at = named.windows(4).position(|w| w == kind).unwrap() - 4;
            let size = u32::from_be_bytes(named[at..at + 4].try_into().unwrap()) + 10;
            named[at..at + 4].copy_from_slice(&size.to_be_bytes());
        }
        let track = |b: &[u8]| parse_trak(&b[8..], 1000, 1 << 20).unwrap().unwrap();
        assert_eq!(track(&named).title, "Commentary");
        assert_eq!(track(&sound).title, "");
        let udta = mp4_box(b"udta", &mp4_box(b"name", b"Italian"));
        let both = mp4_box(b"trak", &[named[8..].to_vec(), udta].concat());
        assert_eq!(track(&both).title, "Italian");
    }

    /// One fragment of a film written by [`one_each`]: `track`, its first
    /// decode time in the track's ticks, `count` samples of `ticks` each and
    /// `size` bytes, the first of them a key picture.
    fn one_moof(track: u32, at: u64, count: u32, ticks: u32, size: u32) -> Vec<u8> {
        let flags = 0x2_0000 | 0x8 | 0x10 | 0x20;
        let tfhd = full_box(b"tfhd", 0, flags, &be32(&[track, ticks, size, 0x101_0000]));
        let tfdt = full_box(b"tfdt", 1, 0, &at.to_be_bytes());
        let build = |offset: u32| {
            let trun = full_box(b"trun", 0, 0x5, &be32(&[count, offset, 0x200_0000]));
            let traf = mp4_box(b"traf", &[tfhd.clone(), tfdt.clone(), trun].concat());
            let mfhd = full_box(b"mfhd", 0, 0, &be32(&[1]));
            mp4_box(b"moof", &[mfhd, traf].concat())
        };
        let moof = build(build(0).len() as u32 + 8);
        let secs = (at / 1000) as u8;
        [moof, mp4_box(b"mdat", &vec![secs; (count * size) as usize])].concat()
    }

    /// `parts` fragments of `secs` seconds from `from` seconds on, 25 pictures
    /// and sounds a second (1 ms ticks), each track in `moof`s of its own.
    fn one_each(from: u64, parts: u64, secs: u64, size: u32, sound_first: bool) -> Vec<u8> {
        let (_, init, _) = fmp4_file(1, false, false);
        // (Both tracks of that header, with the sound at 1000 ticks a second.)
        let at = init.windows(4).position(|w| w == b"soun").unwrap();
        let mut file = init;
        let mdhd = file[..at].windows(4).rposition(|w| w == b"mdhd").unwrap();
        file[mdhd + 16..mdhd + 20].copy_from_slice(&1000u32.to_be_bytes());
        for n in 0..parts {
            let at = (from + n * secs) * 1000;
            let count = secs as u32 * 25;
            let video = one_moof(1, at, count, 40, size);
            let sound = one_moof(2, at, count, 40, 10);
            let both = if sound_first {
                [sound, video]
            } else {
                [video, sound]
            };
            file.extend(both.concat());
        }
        file
    }

    fn opened(bytes: &[u8]) -> Mp4Demuxer {
        Mp4Demuxer::open_reader(Box::new(std::io::Cursor::new(bytes.to_vec()))).unwrap()
    }

    /// The sound of a program that writes ten seconds of each at a time: it
    /// comes with its pictures, not after ten seconds of them.
    #[test]
    fn sound_in_fragments_of_its_own_keeps_up() {
        for sound_first in [false, true] {
            let mut d = opened(&one_each(0, 6, 10, 100, sound_first));
            let all = collect_all(&mut d);
            assert_eq!(all.len(), 2 * 60 * 25);
            assert!(all
                .windows(2)
                .all(|w| w[1].dts_secs >= w[0].dts_secs - 1e-9));
            for target in [33.0, 5.0, 41.0] {
                d.seek(target).unwrap();
                let mut first = |kind| loop {
                    let p = d.next_packet().unwrap().unwrap();
                    if p.kind == kind {
                        break p.dts_secs;
                    }
                };
                let key = (target / 10.0_f64).floor() * 10.0;
                assert_eq!(first(TrackKind::Video), key, "{sound_first} {target}");
                assert!(
                    (first(TrackKind::Audio) - key).abs() < 0.1,
                    "{sound_first} {target}"
                );
            }
        }
        // Sound that ends before the film does not hold up its pictures, and
        // no more of the film is looked at than half a minute.
        let mut file = one_each(0, 1, 10, 100, false);
        for n in 1..12 {
            file.extend(one_moof(1, n * 10_000, 250, 40, 100));
        }
        let mut d = opened(&file);
        while d.next_packet().unwrap().unwrap().dts_secs < 11.0 {}
        let loaded = d.tracks[0]
            .samples
            .last()
            .map(|s| d.tracks[0].dts_secs(s))
            .unwrap();
        assert!((40.0..=60.0).contains(&loaded), "{loaded}");
        assert_eq!(d.next_packet().unwrap().unwrap().kind, TrackKind::Video);
    }

    /// The length of a film in fragments: neither the header of its first one
    /// nor the index in front of it tell of all.
    #[test]
    fn a_fragmented_film_is_as_long_as_its_last_fragment() {
        // Segments joined to one file, each with an index of its own.
        let (_, init, segments) = fmp4_file(5, false, false);
        let mut file = init.clone();
        for s in &segments {
            let index = be32(&[1, 1000, 0, 0, 1, s.len() as u32, 400, 0x9000_0000]);
            file.extend(full_box(b"sidx", 0, 0, &index));
            file.extend(s);
        }
        let mut d = opened(&file);
        assert!(
            (d.info().duration_secs - 2.0).abs() < 1e-9,
            "{}",
            d.info().duration_secs
        );
        d.seek(1.7).unwrap();
        assert_eq!(d.next_packet().unwrap().unwrap().data, [1, 4, 0]);
        // A header that counts no more than what stands in it.
        let mut short = init;
        let at = short.windows(4).position(|w| w == b"mvhd").unwrap();
        short[at + 20..at + 24].copy_from_slice(&400u32.to_be_bytes());
        short.extend(segments.concat());
        assert!((opened(&short).info().duration_secs - 2.0).abs() < 1e-9);
    }

    #[test]
    fn ffmpeg_fragmented_films_know_their_length() {
        let mut args = h264_aac_args();
        args.extend(["-g", "10", "-movflags", "frag_keyframe"]);
        let Some(path) = ffmpeg_sample("frag_first_in_moov.mp4", &args) else {
            return;
        };
        let d = Mp4Demuxer::open(&path).unwrap();
        assert!(d.is_fragmented());
        assert!(
            (d.info().duration_secs - 2.0).abs() < 0.1,
            "{}",
            d.info().duration_secs
        );
        remove(&path);
    }

    /// A recording with the broadcaster's clock: hours, or years.
    #[test]
    fn a_recording_counts_from_its_own_beginning() {
        for from in [3600, 1_700_000_000] {
            let mut d = opened(&one_each(from, 6, 10, 100, false));
            assert!(
                (d.info().duration_secs - 60.0).abs() < 1e-3,
                "{}",
                d.info().duration_secs
            );
            let p = d.next_packet().unwrap().unwrap();
            assert_eq!((p.kind, p.pts_secs.abs() < 1e-3), (TrackKind::Video, true));
            d.seek(35.0).unwrap();
            let p = d.next_packet().unwrap().unwrap();
            assert!((p.pts_secs - 30.0).abs() < 1e-3, "{}", p.pts_secs);
        }
        // The segments of a stream keep that clock: their playlist counts.
        let (_, init, segments) = fmp4_file(30, false, false);
        let d = Mp4Demuxer::open_segment(&init, &segments[29]).unwrap();
        assert!((d.first_dts().unwrap() - 11.6).abs() < 1e-9);
    }

    /// Without an index the place is guessed: what lies between is not read.
    #[test]
    fn a_jump_without_an_index_reads_little() {
        // Ten minutes in fragments of 2 s, 200 KB each.
        for sound_first in [false, true] {
            let file = one_each(0, 300, 2, 4000, sound_first);
            let (reader, read) = crate::demux::test_util::counting_reader(file.clone());
            let mut d = Mp4Demuxer::open_reader(Box::new(reader)).unwrap();
            assert!((d.info().duration_secs - 600.0).abs() < 1e-6);
            for (n, target) in [401.0, 120.5, 599.9, 402.0, 3.0].into_iter().enumerate() {
                let before = read.load(std::sync::atomic::Ordering::Relaxed);
                d.seek(target).unwrap();
                let p = d.next_packet().unwrap().unwrap();
                let key = (target / 2.0_f64).floor() * 2.0;
                assert_eq!((p.kind, p.pts_secs), (TrackKind::Video, key), "{target}");
                let sound = std::iter::from_fn(|| d.next_packet().unwrap());
                let sound = sound.take(20).find(|p| p.kind == TrackKind::Audio).unwrap();
                assert!(
                    (sound.dts_secs - key).abs() < 0.1,
                    "{target}: {}",
                    sound.dts_secs
                );
                let took = read.load(std::sync::atomic::Ordering::Relaxed) - before;
                assert!(took < file.len() as u64 / 10, "{n}: {target} took {took}");
            }
        }
    }
}
