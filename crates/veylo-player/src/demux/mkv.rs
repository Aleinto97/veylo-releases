//! Pure-Rust Matroska / WebM demuxer.
//!
//! Header elements (`Info`, `Tracks`, `Cues`, located directly or through
//! `SeekHead`) are parsed up front; clusters are then streamed element by
//! element. The cluster walk is "flat": a `Cluster` header is entered rather
//! than skipped, and its children (`Timestamp`, `SimpleBlock`, `BlockGroup`)
//! never share IDs with top-level elements, so unknown-size clusters (live
//! muxers) need no special handling.
//!
//! Matroska stores presentation timestamps only, so `dts_secs` equals
//! `pts_secs`; packets are still delivered in file (decode) order.
//! Content compression is undone per frame: header stripping and zlib
//! (each inflated frame capped at [`MAX_INFLATED_FRAME`]); a zlib-compressed
//! `CodecPrivate` is inflated too. Tracks using bzlib, LZO or encryption
//! are not selected.
//!
//! Video tracks report the `Colour` element (matrix, range, transfer,
//! MaxCLL/MaxFALL, mastering luminance), the sample aspect ratio implied by
//! `DisplayWidth`/`DisplayHeight`, and the Dolby Vision profile of a
//! `dvcC`/`dvvC` `BlockAdditionMapping`. PCM audio reports its sample
//! layout from the codec ID and `BitDepth`.
//!
//! Every audio track, every text subtitle track (`S_TEXT/UTF8`,
//! `S_TEXT/ASS`/`SSA`, `S_TEXT/WEBVTT`), every Blu-ray PGS track
//! (`S_HDMV/PGS`, including mkvmerge's zlib-compressed ones) and every DVD
//! VobSub track (`S_VOBSUB`, `.idx` header as CodecPrivate) is listed in
//! [`MediaInfo`]; one audio
//! track and optionally one subtitle track are active at a time. The byte
//! source is any [`crate::ReadSeek`] (local file or HTTP Range stream).

use std::collections::VecDeque;
use std::fs::File;
use std::io::{BufReader, ErrorKind, Read, Seek, SeekFrom};
use std::path::Path;
use std::sync::Arc;
use veylo_base::{inflate, log};

mod index;
pub(crate) use index::Beside;
use index::{Cues, Later, Told};

use super::keys::KeyIndex;
use super::{
    avcc_nal_length_size, capped_len, chapters_from, dovi_base, dovi_profile, flac_streaminfo,
    h273_matrix, h273_transfer, hvcc_nal_length_size, is_eof, make_aac_config, reduce_ratio,
    Access, FAR_START_SECS,
};
use crate::swdec::vc1;
use crate::{
    AudioCodec, AudioTrackInfo, ChapterInfo, ColorRange, Demuxer, HdrMetadata, IndexLater,
    LineIndex, LinesWanted, MediaInfo, Packet, PcmFormat, PlayerError, ReadSeek, Result, Spoken,
    SubtitleCodec, SubtitleTrackInfo, TrackKind, VideoCodec, VideoTrackInfo,
};

// Element IDs (with their length marker bits, as written in the file).
const EBML: u32 = 0x1A45_DFA3;
const DOC_TYPE: u32 = 0x4282;
const SEGMENT: u32 = 0x1853_8067;
const SEEK_HEAD: u32 = 0x114D_9B74;
const SEEK: u32 = 0x4DBB;
const SEEK_ID: u32 = 0x53AB;
const SEEK_POSITION: u32 = 0x53AC;
const INFO: u32 = 0x1549_A966;
const TIMESTAMP_SCALE: u32 = 0x2A_D7B1;
const DURATION: u32 = 0x4489;
const SEGMENT_UUID: u32 = 0x73A4;
const TRACKS: u32 = 0x1654_AE6B;
const TRACK_ENTRY: u32 = 0xAE;
const TRACK_NUMBER: u32 = 0xD7;
const TRACK_TYPE: u32 = 0x83;
const FLAG_ENABLED: u32 = 0xB9;
const FLAG_DEFAULT: u32 = 0x88;
const FLAG_FORCED: u32 = 0x55AA;
const DEFAULT_DURATION: u32 = 0x23_E383;
/// What the codec puts before the first sample, counted in the timestamps.
const CODEC_DELAY: u32 = 0x56AA;
const CODEC_ID: u32 = 0x86;
const CODEC_PRIVATE: u32 = 0x63A2;
const NAME: u32 = 0x536E;
const LANGUAGE: u32 = 0x22_B59C;
const LANGUAGE_BCP47: u32 = 0x22_B59D;
const VIDEO: u32 = 0xE0;
const PIXEL_WIDTH: u32 = 0xB0;
const PIXEL_HEIGHT: u32 = 0xBA;
/// Lines and columns that are not to be shown: bottom, top, left, right.
const PIXEL_CROP: [u32; 4] = [0x54AA, 0x54BB, 0x54CC, 0x54DD];
const DISPLAY_WIDTH: u32 = 0x54B0;
const DISPLAY_HEIGHT: u32 = 0x54BA;
const DISPLAY_UNIT: u32 = 0x54B2;
const COLOUR: u32 = 0x55B0;
const MATRIX_COEFFICIENTS: u32 = 0x55B1;
const COLOUR_RANGE: u32 = 0x55B9;
const TRANSFER_CHARACTERISTICS: u32 = 0x55BA;
const MAX_CLL: u32 = 0x55BC;
const MAX_FALL: u32 = 0x55BD;
const MASTERING_METADATA: u32 = 0x55D0;
const LUMINANCE_MAX: u32 = 0x55D9;
const LUMINANCE_MIN: u32 = 0x55DA;
const PRIMARY_R_X: u32 = 0x55D1;
const PRIMARY_R_Y: u32 = 0x55D2;
const PRIMARY_G_X: u32 = 0x55D3;
const PRIMARY_G_Y: u32 = 0x55D4;
const PRIMARY_B_X: u32 = 0x55D5;
const PRIMARY_B_Y: u32 = 0x55D6;
const WHITE_POINT_X: u32 = 0x55D7;
const WHITE_POINT_Y: u32 = 0x55D8;
const BLOCK_ADDITION_MAPPING: u32 = 0x41E4;
const BLOCK_ADD_ID_TYPE: u32 = 0x41E7;
const BLOCK_ADD_ID_EXTRA_DATA: u32 = 0x41ED;
const BLOCK_ADD_ID_NAME: u32 = 0x41A4;
/// `BlockAddIDType` FourCCs of Dolby Vision configuration records: `dvcC`
/// (profiles up to 7), `dvvC` (8 to 10) and `dvwC` (11 and later).
const DVCC: u64 = 0x6476_6343;
const DVVC: u64 = 0x6476_7643;
const DVWC: u64 = 0x6476_7743;
const AUDIO: u32 = 0xE1;
const SAMPLING_FREQUENCY: u32 = 0xB5;
const OUTPUT_SAMPLING_FREQUENCY: u32 = 0x78B5;
const CHANNELS: u32 = 0x9F;
const BIT_DEPTH: u32 = 0x6264;
const CONTENT_ENCODINGS: u32 = 0x6D80;
const CONTENT_ENCODING: u32 = 0x6240;
const CONTENT_ENCODING_ORDER: u32 = 0x5031;
const CONTENT_ENCODING_SCOPE: u32 = 0x5032;
const CONTENT_ENCODING_TYPE: u32 = 0x5033;
const CONTENT_COMPRESSION: u32 = 0x5034;
const CONTENT_COMP_ALGO: u32 = 0x4254;
const CONTENT_COMP_SETTINGS: u32 = 0x4255;
const CUES: u32 = 0x1C53_BB6B;
const CUE_POINT: u32 = 0xBB;
const CUE_TIME: u32 = 0xB3;
const CUE_TRACK_POSITIONS: u32 = 0xB7;
const CUE_TRACK: u32 = 0xF7;
const CUE_CLUSTER_POSITION: u32 = 0xF1;
const CUE_RELATIVE_POSITION: u32 = 0xF0;
const CUE_DURATION: u32 = 0xB2;
const CHAPTERS: u32 = 0x1043_A770;
const EDITION_ENTRY: u32 = 0x45B9;
const EDITION_FLAG_DEFAULT: u32 = 0x45DB;
const CHAPTER_ATOM: u32 = 0xB6;
const CHAPTER_TIME_START: u32 = 0x91;
const CHAPTER_TIME_END: u32 = 0x92;
const CHAPTER_FLAG_HIDDEN: u32 = 0x98;
const CHAPTER_FLAG_ENABLED: u32 = 0x4598;
/// The file a chapter is in, where that is another one.
const CHAPTER_SEGMENT_UUID: u32 = 0x6E67;
const CHAPTER_DISPLAY: u32 = 0x80;
const CHAP_STRING: u32 = 0x85;
const CLUSTER: u32 = 0x1F43_B675;
const CLUSTER_TIMESTAMP: u32 = 0xE7;
const SIMPLE_BLOCK: u32 = 0xA3;
const BLOCK_GROUP: u32 = 0xA0;
const BLOCK: u32 = 0xA1;
const BLOCK_DURATION: u32 = 0x9B;
const REFERENCE_BLOCK: u32 = 0xFB;

/// Largest header element (Info/Tracks/Cues/SeekHead) loaded into memory.
const MAX_HEADER_ELEMENT: u64 = 64 << 20;
/// Upper bound on a Chapters element; real ones are a few KiB.
const MAX_CHAPTERS: u64 = 4 << 20;
/// Largest block we are willing to read.
const MAX_BLOCK: u64 = 256 << 20;
/// Largest zlib-inflated frame (or CodecPrivate): guards against zip bombs.
const MAX_INFLATED_FRAME: usize = 16 << 20;
/// Tolerance when comparing seek floors.
const EPS: f64 = 1e-6;
/// Read buffer in front of the byte source: one `HttpRangeReader` block,
/// so remote reads map 1:1 onto its cache blocks.
const READ_BUFFER: usize = 256 << 10;
/// Bytes [`Reader::find_cluster`] searches at a time.
const FIND_CLUSTER_BUFFER: usize = 64 << 10;
/// Uncued files up to this size are indexed exactly (every block header)
/// for seeking. Larger ones are bisected on cluster timestamps instead, so
/// a remote file is never walked end to end.
const EXACT_SCAN_MAX: u64 = 64 << 20;
/// Bytes at the end of a file without a stated length searched for its last
/// cluster: a short look first, then a longer one.
const TAIL_SCAN: [u64; 2] = [1 << 20, 16 << 20];
/// Bisection stops once the cluster window is this small.
const BISECT_WINDOW: u64 = 256 << 10;
/// Bytes of blocks walked near the target looking for a video keyframe.
const LOCAL_SCAN_BYTES: u64 = 64 << 20;
/// Earlier clusters tried when no keyframe precedes the target in one.
const LOCAL_SCAN_ROUNDS: usize = 8;
const CRC32: u32 = 0xBF;
const VOID: u32 = 0xEC;
/// Matroska TrackType values.
const TRACK_TYPE_VIDEO: u64 = 1;
const TRACK_TYPE_AUDIO: u64 = 2;
const TRACK_TYPE_SUBTITLE: u64 = 0x11;

fn err(msg: impl Into<String>) -> PlayerError {
    PlayerError::Demux(msg.into())
}

// ---------------------------------------------------------------------------
// EBML primitives
// ---------------------------------------------------------------------------

/// Decodes a data-size style VINT from `b`: (value without marker, length).
/// `None` for an invalid first byte or truncated input.
fn vint(b: &[u8]) -> Option<(u64, usize)> {
    let first = *b.first()?;
    let len = first.leading_zeros() as usize + 1;
    if len > 8 || b.len() < len {
        return None;
    }
    let mut v = u64::from(first) & (0xFF >> len);
    for &byte in &b[1..len] {
        v = (v << 8) | u64::from(byte);
    }
    Some((v, len))
}

/// Decodes an element ID (marker bits kept): (id, length).
fn element_id(b: &[u8]) -> Option<(u32, usize)> {
    let first = *b.first()?;
    let len = first.leading_zeros() as usize + 1;
    if len > 4 || b.len() < len {
        return None;
    }
    Some((
        b[..len].iter().fold(0u32, |a, &x| (a << 8) | u32::from(x)),
        len,
    ))
}

/// Whether a size VINT of `len` bytes with value `v` means "unknown size".
fn is_unknown_size(v: u64, len: usize) -> bool {
    v == (1u64 << (7 * len)) - 1
}

fn read_uint(b: &[u8]) -> u64 {
    b.iter().take(8).fold(0u64, |a, &x| (a << 8) | u64::from(x))
}

fn read_float(b: &[u8]) -> f64 {
    match b.len() {
        4 => f64::from(f32::from_be_bytes([b[0], b[1], b[2], b[3]])),
        8 => f64::from_be_bytes([b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7]]),
        _ => 0.0,
    }
}

fn read_string(b: &[u8]) -> String {
    let end = b.iter().position(|&c| c == 0).unwrap_or(b.len());
    String::from_utf8_lossy(&b[..end]).into_owned()
}

/// Iterator over the child elements of an in-memory master element.
struct Elements<'a> {
    b: &'a [u8],
    p: usize,
}

impl<'a> Iterator for Elements<'a> {
    type Item = (u32, &'a [u8]);

    fn next(&mut self) -> Option<Self::Item> {
        let b = self.b;
        let p = self.p;
        if p >= b.len() {
            return None;
        }
        let (id, id_len) = element_id(&b[p..])?;
        let (size, size_len) = vint(&b[p + id_len..])?;
        let start = p + id_len + size_len;
        let end = if is_unknown_size(size, size_len) {
            b.len()
        } else {
            match usize::try_from(size)
                .ok()
                .and_then(|s| start.checked_add(s))
            {
                Some(e) if e <= b.len() => e,
                _ => {
                    // Truncated trailing data ends the walk.
                    self.p = b.len();
                    return None;
                }
            }
        };
        self.p = end;
        Some((id, &b[start..end]))
    }
}

/// Child elements of an in-memory master element, without collecting them.
/// An unknown size takes the rest of the buffer; truncated trailing data is
/// ignored.
fn element_iter(b: &[u8]) -> Elements<'_> {
    Elements { b, p: 0 }
}

/// [`element_iter`], collected.
fn elements(b: &[u8]) -> Vec<(u32, &[u8])> {
    element_iter(b).collect()
}

/// The frames of a block payload.
#[derive(Debug, PartialEq)]
enum Lacing<'a> {
    /// No lacing (nearly every block): the payload is the one frame.
    Single(&'a [u8]),
    Laced(Vec<&'a [u8]>),
}

impl<'a> Lacing<'a> {
    #[cfg(test)]
    fn frames(&self) -> Vec<&'a [u8]> {
        match self {
            Lacing::Single(f) => vec![f],
            Lacing::Laced(v) => v.clone(),
        }
    }
}

/// Lacing mode bits of a block's flags (0: none).
fn lacing_mode(flags: u8) -> u8 {
    (flags >> 1) & 0x03
}

/// Splits a block payload (after track/timestamp/flags) into laced frames.
/// The unlaced case allocates nothing.
fn split_lacing(flags: u8, data: &[u8]) -> Option<Lacing<'_>> {
    let lacing = lacing_mode(flags);
    if lacing == 0 {
        return Some(Lacing::Single(data));
    }
    let count = usize::from(*data.first()?) + 1;
    let mut p = 1usize;
    let mut sizes = Vec::with_capacity(count);
    match lacing {
        1 => {
            // Xiph: each size is a run of 255s plus a final byte.
            for _ in 0..count - 1 {
                let mut size = 0usize;
                loop {
                    let byte = *data.get(p)?;
                    p += 1;
                    size = size.checked_add(usize::from(byte))?;
                    if byte != 255 {
                        break;
                    }
                }
                sizes.push(size);
            }
        }
        3 => {
            // EBML: first size unsigned, then signed differences. A single
            // frame has no size field: the whole remainder is the frame.
            if count > 1 {
                let (first, len) = vint(data.get(p..)?)?;
                p += len;
                let mut size = i64::try_from(first).ok()?;
                sizes.push(usize::try_from(size).ok()?);
                for _ in 1..count - 1 {
                    let (raw, len) = vint(data.get(p..)?)?;
                    p += len;
                    let bias = (1i64 << (7 * len - 1)) - 1;
                    size = size.checked_add((raw as i64).checked_sub(bias)?)?;
                    sizes.push(usize::try_from(size).ok()?);
                }
            }
        }
        _ => {
            // Fixed: equal sizes.
            let rest = data.len() - p;
            let each = rest / count;
            if each * count != rest {
                return None;
            }
            sizes = vec![each; count - 1];
        }
    }
    let mut used = 0usize;
    for &size in &sizes {
        used = used.checked_add(size)?;
    }
    let last = (data.len() - p).checked_sub(used)?;
    sizes.push(last);
    let mut frames = Vec::with_capacity(count);
    for size in sizes {
        let end = p.checked_add(size)?;
        frames.push(data.get(p..end)?);
        p = end;
    }
    Some(Lacing::Laced(frames))
}

// ---------------------------------------------------------------------------
// File reader
// ---------------------------------------------------------------------------

struct Reader {
    r: BufReader<Box<dyn ReadSeek>>,
    pos: u64,
    len: u64,
    /// Search buffer of [`Reader::find_cluster`], allocated once.
    scratch: Vec<u8>,
}

/// An element header read from the file.
#[derive(Debug, Clone, Copy)]
struct Header {
    id: u32,
    /// `None` for unknown size.
    size: Option<u64>,
    /// File offset of the element's payload.
    data: u64,
}

impl Reader {
    fn seek(&mut self, pos: u64) -> Result<()> {
        if pos != self.pos {
            // seek_relative keeps the buffer when the target is inside it.
            self.r.seek_relative(pos as i64 - self.pos as i64)?;
            self.pos = pos;
        }
        Ok(())
    }

    fn read_exact(&mut self, buf: &mut [u8]) -> Result<()> {
        match self.r.read_exact(buf) {
            Ok(()) => {
                self.pos += buf.len() as u64;
                Ok(())
            }
            Err(e) => Err(self.failed(e)),
        }
    }

    /// A read that failed part way leaves the source somewhere further on:
    /// the position has to follow, or the next relative seek lands off.
    fn failed(&mut self, e: std::io::Error) -> PlayerError {
        self.pos = self.r.stream_position().unwrap_or(self.pos);
        e.into()
    }

    fn read_vec(&mut self, n: u64) -> Result<Vec<u8>> {
        if n > self.len.saturating_sub(self.pos) {
            return Err(PlayerError::Io(ErrorKind::UnexpectedEof.into()));
        }
        // Read into spare capacity: no zero-filling of bytes about to be
        // overwritten. A short read is still an error.
        let mut buf = Vec::with_capacity(n as usize);
        let got = match (&mut self.r).take(n).read_to_end(&mut buf) {
            Ok(got) => got,
            Err(e) => return Err(self.failed(e)),
        };
        self.pos += got as u64;
        if got as u64 != n {
            return Err(PlayerError::Io(ErrorKind::UnexpectedEof.into()));
        }
        Ok(buf)
    }

    fn read_u8(&mut self) -> Result<u8> {
        let mut b = [0u8; 1];
        self.read_exact(&mut b)?;
        Ok(b[0])
    }

    /// Reads a VINT; `id` keeps the marker bits and limits length to 4.
    fn read_vint(&mut self, id: bool) -> Result<(u64, usize)> {
        let first = self.read_u8()?;
        let len = first.leading_zeros() as usize + 1;
        if len > if id { 4 } else { 8 } {
            return Err(err("invalid EBML variable-length integer"));
        }
        let mut v = if id {
            u64::from(first)
        } else {
            u64::from(first) & (0xFF >> len)
        };
        for _ in 1..len {
            v = (v << 8) | u64::from(self.read_u8()?);
        }
        Ok((v, len))
    }

    fn read_header(&mut self) -> Result<Header> {
        let (id, _) = self.read_vint(true)?;
        let (size, len) = self.read_vint(false)?;
        let size = (!is_unknown_size(size, len)).then_some(size);
        Ok(Header {
            id: id as u32,
            size,
            data: self.pos,
        })
    }

    /// Finds the next Cluster ID at or after `from`.
    fn find_cluster(&mut self, from: u64) -> Result<Option<u64>> {
        let magic = CLUSTER.to_be_bytes();
        let mut pos = from;
        let mut buf = std::mem::take(&mut self.scratch);
        if buf.len() < FIND_CLUSTER_BUFFER {
            buf.resize(FIND_CLUSTER_BUFFER, 0);
        }
        let found = (|| {
            while pos + 4 <= self.len {
                self.seek(pos)?;
                let n = capped_len(self.len - pos, buf.len());
                match self.read_exact(&mut buf[..n]) {
                    // (Its length was not known: this is it.)
                    Err(e) if is_eof(&e) => return Ok(None),
                    read => read?,
                }
                if let Some(i) = buf[..n].windows(4).position(|w| w == magic) {
                    return Ok(Some(pos + i as u64));
                }
                pos += (n as u64).saturating_sub(3).max(1);
            }
            Ok(None)
        })();
        self.scratch = buf;
        found
    }
}

/// I/O failures (other than EOF) are reported, not treated as corrupt data:
/// resyncing past a network error would silently drop media.
fn is_io(e: &PlayerError) -> bool {
    matches!(e, PlayerError::Io(_)) && !is_eof(e)
}

/// `None` for an element that cannot be read (damage, the end of the file);
/// I/O failures stay errors.
fn readable<T>(r: Result<T>) -> Result<Option<T>> {
    match r {
        Ok(v) => Ok(Some(v)),
        Err(e) if is_io(&e) => Err(e),
        Err(_) => Ok(None),
    }
}

// ---------------------------------------------------------------------------
// Header parsing
// ---------------------------------------------------------------------------

#[derive(Debug, Default, Clone)]
struct TrackEntry {
    number: u64,
    kind: u64,
    enabled: bool,
    default: bool,
    forced: bool,
    codec_id: String,
    private: Vec<u8>,
    name: String,
    language: Option<String>,
    language_bcp47: Option<String>,
    default_duration_ns: u64,
    codec_delay_ns: u64,
    width: u64,
    height: u64,
    sample_rate: f64,
    output_sample_rate: Option<f64>,
    channels: u64,
    bit_depth: u64,
    display_width: Option<u64>,
    display_height: Option<u64>,
    display_unit: u64,
    /// See [`PIXEL_CROP`].
    crop: [u64; 4],
    colour: Colour,
    dolby_vision_profile: Option<u8>,
    dolby_vision_base: Option<u8>,
    /// Frame content encodings, in decoding order.
    encodings: Vec<Encoding>,
    unsupported_encoding: bool,
}

/// One frame content encoding, undone when a frame is read.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Encoding {
    /// Header stripping: these bytes were removed from every frame.
    Strip(Vec<u8>),
    /// zlib (`ContentCompAlgo` 0).
    Zlib,
}

/// Matroska `Colour` values (raw ITU-T H.273 code points).
#[derive(Debug, Default, Clone, Copy, PartialEq)]
struct Colour {
    matrix: Option<u64>,
    range: Option<u64>,
    transfer: Option<u64>,
    hdr: HdrMetadata,
}

fn parse_colour(b: &[u8]) -> Colour {
    let mut c = Colour::default();
    for (id, body) in elements(b) {
        match id {
            MATRIX_COEFFICIENTS => c.matrix = Some(read_uint(body)),
            COLOUR_RANGE => c.range = Some(read_uint(body)),
            TRANSFER_CHARACTERISTICS => c.transfer = Some(read_uint(body)),
            MAX_CLL => c.hdr.max_cll = u32::try_from(read_uint(body)).ok(),
            MAX_FALL => c.hdr.max_fall = u32::try_from(read_uint(body)).ok(),
            MASTERING_METADATA => {
                // r, g, b, white point: x then y; NaN until read.
                let mut xy = [f32::NAN; 8];
                for (id, body) in elements(body) {
                    let v = read_float(body) as f32;
                    let v = (v.is_finite() && v >= 0.0).then_some(v);
                    match id {
                        LUMINANCE_MAX => c.hdr.mastering_max_luminance = v,
                        LUMINANCE_MIN => c.hdr.mastering_min_luminance = v,
                        PRIMARY_R_X | PRIMARY_R_Y | PRIMARY_G_X | PRIMARY_G_Y | PRIMARY_B_X
                        | PRIMARY_B_Y | WHITE_POINT_X | WHITE_POINT_Y => {
                            let slot = (id - PRIMARY_R_X) as usize;
                            xy[slot] = v.unwrap_or(f32::NAN);
                        }
                        _ => {}
                    }
                }
                (c.hdr.mastering_primaries, c.hdr.mastering_white_point) =
                    crate::bitstream::mastering_chromaticity(
                        [[xy[0], xy[1]], [xy[2], xy[3]], [xy[4], xy[5]]],
                        [xy[6], xy[7]],
                    );
            }
            _ => {}
        }
    }
    c
}

/// Whether a `BlockAddIDName` names a Dolby Vision configuration record
/// (`dvcC` / `dvvC` / `dvwC`, or a spelled-out "Dolby Vision" label).
fn dovi_mapping_name(name: &[u8]) -> bool {
    let name = String::from_utf8_lossy(name)
        .trim_end_matches('\0')
        .to_ascii_lowercase();
    matches!(name.as_str(), "dvcc" | "dvvc" | "dvwc") || name.contains("dolby vision")
}

/// Sample aspect ratio from the pixel and display sizes (any `DisplayUnit`
/// but "unknown" describes the display aspect ratio).
fn track_sar(t: &TrackEntry) -> (u32, u32) {
    if t.display_unit > 3 || t.width == 0 || t.height == 0 {
        return (1, 1);
    }
    let dw = t.display_width.filter(|&w| w > 0).unwrap_or(t.width);
    let dh = t.display_height.filter(|&h| h > 0).unwrap_or(t.height);
    // The display size is that of the picture without its cropped lines, by
    // the standard; mkvmerge leaves it at that of the whole one. (They are
    // drawn either way.)
    let [bottom, top, left, right] = t.crop;
    let shown = |all: u64, a: u64, b: u64| all.saturating_sub(a.saturating_add(b));
    let (w, h) = (shown(t.width, left, right), shown(t.height, top, bottom));
    if t.crop != [0; 4] && u128::from(dw) * u128::from(h) == u128::from(dh) * u128::from(w) {
        return (1, 1);
    }
    // SAR = DAR / PAR = (dw / dh) / (pw / ph).
    let num = u128::from(dw) * u128::from(t.height);
    let den = u128::from(dh) * u128::from(t.width);
    if num == den {
        return (1, 1);
    }
    let (mut num, mut den) = (num, den);
    while num > u128::from(u64::MAX) || den > u128::from(u64::MAX) {
        num >>= 1;
        den >>= 1;
    }
    reduce_ratio(num as u64, den as u64)
}

/// Undoes the content encodings of one frame; `None` on corrupt data. A
/// frame without encodings (nearly all) is passed through as it is.
fn decode_frame(encodings: &[Encoding], frame: Vec<u8>) -> Option<Vec<u8>> {
    let mut data = frame;
    for e in encodings {
        match e {
            Encoding::Strip(prefix) => {
                let mut v = Vec::with_capacity(prefix.len() + data.len());
                v.extend_from_slice(prefix);
                v.extend_from_slice(&data);
                data = v;
            }
            Encoding::Zlib => data = inflate::zlib(&data, MAX_INFLATED_FRAME)?,
        }
    }
    Some(data)
}

/// Sample layout of an `A_PCM/...` track.
fn pcm_format(codec_id: &str, bit_depth: u64) -> Option<PcmFormat> {
    use PcmFormat::*;
    match (codec_id, bit_depth) {
        // 8-bit Matroska PCM is unsigned (as written by mkvmerge, read by FFmpeg).
        ("A_PCM/INT/LIT" | "A_PCM/INT/BIG", 8) => Some(U8),
        ("A_PCM/INT/LIT", 16) => Some(S16Le),
        ("A_PCM/INT/LIT", 24) => Some(S24Le),
        ("A_PCM/INT/LIT", 32) => Some(S32Le),
        ("A_PCM/INT/BIG", 16) => Some(S16Be),
        ("A_PCM/INT/BIG", 24) => Some(S24Be),
        ("A_PCM/INT/BIG", 32) => Some(S32Be),
        ("A_PCM/FLOAT/IEEE", 32) => Some(F32Le),
        ("A_PCM/FLOAT/IEEE", 64) => Some(F64Le),
        _ => None,
    }
}

fn parse_track_entry(b: &[u8]) -> TrackEntry {
    let mut t = TrackEntry {
        enabled: true,
        default: true,
        sample_rate: 8000.0,
        channels: 1,
        ..TrackEntry::default()
    };
    let mut encodings: Vec<(u64, u64, Encoding)> = Vec::new();
    for (id, body) in elements(b) {
        match id {
            TRACK_NUMBER => t.number = read_uint(body),
            TRACK_TYPE => t.kind = read_uint(body),
            FLAG_ENABLED => t.enabled = read_uint(body) != 0,
            FLAG_DEFAULT => t.default = read_uint(body) != 0,
            FLAG_FORCED => t.forced = read_uint(body) != 0,
            DEFAULT_DURATION => t.default_duration_ns = read_uint(body),
            CODEC_DELAY => t.codec_delay_ns = read_uint(body),
            CODEC_ID => t.codec_id = read_string(body),
            CODEC_PRIVATE => t.private = body.to_vec(),
            NAME => t.name = read_string(body),
            LANGUAGE => t.language = Some(read_string(body)),
            LANGUAGE_BCP47 => t.language_bcp47 = Some(read_string(body)),
            VIDEO => {
                for (id, body) in elements(body) {
                    match id {
                        PIXEL_WIDTH => t.width = read_uint(body),
                        PIXEL_HEIGHT => t.height = read_uint(body),
                        DISPLAY_WIDTH => t.display_width = Some(read_uint(body)),
                        DISPLAY_HEIGHT => t.display_height = Some(read_uint(body)),
                        DISPLAY_UNIT => t.display_unit = read_uint(body),
                        COLOUR => t.colour = parse_colour(body),
                        _ => {
                            if let Some(side) = PIXEL_CROP.iter().position(|c| *c == id) {
                                t.crop[side] = read_uint(body);
                            }
                        }
                    }
                }
            }
            AUDIO => {
                for (id, body) in elements(body) {
                    match id {
                        SAMPLING_FREQUENCY => t.sample_rate = read_float(body),
                        OUTPUT_SAMPLING_FREQUENCY => t.output_sample_rate = Some(read_float(body)),
                        CHANNELS => t.channels = read_uint(body),
                        BIT_DEPTH => t.bit_depth = read_uint(body),
                        _ => {}
                    }
                }
            }
            BLOCK_ADDITION_MAPPING => {
                let mut kind = 0;
                let mut name: &[u8] = &[];
                let mut extra: &[u8] = &[];
                for (id, body) in elements(body) {
                    match id {
                        BLOCK_ADD_ID_TYPE => kind = read_uint(body),
                        BLOCK_ADD_ID_NAME => name = body,
                        BLOCK_ADD_ID_EXTRA_DATA => extra = body,
                        _ => {}
                    }
                }
                // Early muxers named the mapping without a `BlockAddIDType`.
                let named_dovi = kind == 0 && dovi_mapping_name(name);
                if kind == DVCC || kind == DVVC || kind == DVWC || named_dovi {
                    if let Some(profile) = dovi_profile(extra) {
                        t.dolby_vision_profile = Some(profile);
                        t.dolby_vision_base = dovi_base(extra);
                    }
                }
            }
            CONTENT_ENCODINGS => {
                for (id, enc) in elements(body) {
                    if id != CONTENT_ENCODING {
                        continue;
                    }
                    let mut kind = 0;
                    let mut order = 0;
                    let mut scope = 1;
                    let mut algo = 0;
                    let mut settings = Vec::new();
                    for (id, body) in elements(enc) {
                        match id {
                            CONTENT_ENCODING_TYPE => kind = read_uint(body),
                            CONTENT_ENCODING_ORDER => order = read_uint(body),
                            CONTENT_ENCODING_SCOPE => scope = read_uint(body),
                            CONTENT_COMPRESSION => {
                                for (id, body) in elements(body) {
                                    match id {
                                        CONTENT_COMP_ALGO => algo = read_uint(body),
                                        CONTENT_COMP_SETTINGS => settings = body.to_vec(),
                                        _ => {}
                                    }
                                }
                            }
                            _ => {}
                        }
                    }
                    let encoding = match (kind, algo) {
                        (0, 0) => Encoding::Zlib,
                        (0, 3) => Encoding::Strip(settings),
                        _ => {
                            // bzlib, LZO or encryption.
                            t.unsupported_encoding = true;
                            continue;
                        }
                    };
                    encodings.push((order, scope, encoding));
                }
            }
            _ => {}
        }
    }
    // Decoding starts from the highest ContentEncodingOrder.
    encodings.sort_by_key(|e| std::cmp::Reverse(e.0));
    for (_, scope, encoding) in encodings {
        if scope & 2 != 0 && encoding == Encoding::Zlib && !t.private.is_empty() {
            match inflate::zlib(&t.private, MAX_INFLATED_FRAME) {
                Some(p) => t.private = p,
                None => t.unsupported_encoding = true,
            }
        }
        if scope & 1 != 0 {
            t.encodings.push(encoding);
        }
    }
    t
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct CueEntry {
    /// Timestamp in TimestampScale ticks.
    time: u64,
    track: u32,
    /// Absolute file offset of the cluster.
    cluster: u64,
    /// How long what is there is shown, in the same ticks (0: not said). Only of subtitles.
    lasts: u32,
    /// Where in the cluster its block begins, counted from the first element in there (0: not
    /// said).
    within: u32,
}

/// The language of a track: as its `LanguageBCP47` says, else the older
/// `Language`. With neither it is English by the letter of the standard; but
/// programs leave it out where they do not know it too, so a name that speaks
/// of another ([`LanguageOfName`](crate::LanguageOfName)) is believed, as it is
/// where "und" is written.
pub fn track_language(
    bcp47: Option<&str>,
    language: Option<&str>,
    name: &str,
    of_name: impl Fn(&str) -> Option<&'static str>,
) -> String {
    let some = |l: &&str| !l.is_empty();
    match bcp47.filter(some).or(language.filter(some)) {
        Some(l) if !l.eq_ignore_ascii_case("und") => l.to_owned(),
        Some(_) => of_name(name).unwrap_or_default().to_owned(),
        None => of_name(name).unwrap_or("eng").to_owned(),
    }
}

fn track_lang(t: &TrackEntry) -> String {
    let (bcp47, language) = (t.language_bcp47.as_deref(), t.language.as_deref());
    track_language(bcp47, language, &t.name, crate::language_of_name)
}

/// Visible chapters of the default (else first) edition, sorted by start.
/// `own` is the UUID of the file: one that lies in another file (the opening
/// of a series, kept once for all its episodes) is no place in this one.
fn parse_chapters(b: &[u8], own: Option<&[u8]>) -> Vec<ChapterInfo> {
    let editions: Vec<&[u8]> = elements(b)
        .into_iter()
        .filter(|(id, _)| *id == EDITION_ENTRY)
        .map(|(_, body)| body)
        .collect();
    let edition = editions
        .iter()
        .find(|e| {
            elements(e)
                .into_iter()
                .any(|(id, body)| id == EDITION_FLAG_DEFAULT && read_uint(body) != 0)
        })
        .or(editions.first());
    let Some(edition) = edition else {
        return Vec::new();
    };
    let mut chapters = Vec::new();
    for (id, atom) in elements(edition) {
        if id != CHAPTER_ATOM {
            continue;
        }
        let mut start = None;
        let mut end = None;
        let mut hidden = false;
        let mut title = String::new();
        for (id, body) in elements(atom) {
            match id {
                CHAPTER_TIME_START => start = Some(read_uint(body) as f64 / 1e9),
                CHAPTER_TIME_END => end = Some(read_uint(body) as f64 / 1e9),
                CHAPTER_FLAG_HIDDEN => hidden |= read_uint(body) != 0,
                CHAPTER_FLAG_ENABLED => hidden |= read_uint(body) == 0,
                CHAPTER_SEGMENT_UUID => hidden |= Some(body) != own,
                CHAPTER_DISPLAY if title.is_empty() => {
                    if let Some((_, s)) = elements(body)
                        .into_iter()
                        .find(|(id, _)| *id == CHAP_STRING)
                    {
                        title = read_string(s);
                    }
                }
                _ => {}
            }
        }
        if let (Some(start_secs), false) = (start, hidden) {
            chapters.push(ChapterInfo {
                start_secs,
                end_secs: end.filter(|e| *e > start_secs),
                title,
            });
        }
    }
    chapters.sort_by(|a, b| a.start_secs.total_cmp(&b.start_secs));
    chapters
}

fn parse_cues(b: &[u8], segment_start: u64) -> Vec<CueEntry> {
    let mut cues = Vec::new();
    // Reused by every cue point.
    let mut positions: Vec<(u32, u64, u32, u32)> = Vec::new();
    for (id, point) in element_iter(b) {
        if id != CUE_POINT {
            continue;
        }
        let mut time = None;
        positions.clear();
        for (id, body) in element_iter(point) {
            match id {
                CUE_TIME => time = Some(read_uint(body)),
                CUE_TRACK_POSITIONS => {
                    let mut track = 0;
                    let mut cluster = None;
                    let (mut lasts, mut within) = (0, 0);
                    for (id, body) in element_iter(body) {
                        match id {
                            CUE_TRACK => track = u32::try_from(read_uint(body)).unwrap_or(0),
                            CUE_CLUSTER_POSITION => cluster = Some(read_uint(body)),
                            CUE_DURATION => lasts = u32::try_from(read_uint(body)).unwrap_or(0),
                            CUE_RELATIVE_POSITION => {
                                within = u32::try_from(read_uint(body)).unwrap_or(0);
                            }
                            _ => {}
                        }
                    }
                    if let Some(c) = cluster {
                        positions.push((track, segment_start.saturating_add(c), lasts, within));
                    }
                }
                _ => {}
            }
        }
        if let Some(time) = time {
            cues.extend(
                positions
                    .iter()
                    .map(|&(track, cluster, lasts, within)| CueEntry {
                        time,
                        track,
                        cluster,
                        lasts,
                        within,
                    }),
            );
        }
    }
    cues.sort_by_key(|c| (c.time, c.cluster));
    cues
}

/// A film's codec by Matroska's name for it: "avc", "hevc", "vp9", "av1", or
/// one of the old ones, as [`VideoCodec::Unknown`] names them ("vp8", "mpeg2",
/// "mpeg4", "vc1"). A film that was an AVI has Windows' name for it, in the
/// BITMAPINFOHEADER of its `private` data: "wmv" and "msmpeg4" are decoded by
/// nothing here, "wmv3" (Windows Media Video 9 as the standard of VC-1 has it)
/// is.
pub fn codec_name(id: &str, private: &[u8]) -> Option<&'static str> {
    Some(match id {
        "V_MPEG4/ISO/AVC" => "avc",
        "V_MPEGH/ISO/HEVC" => "hevc",
        "V_VP9" => "vp9",
        "V_AV1" => "av1",
        "V_VP8" => "vp8",
        // (The decoder of the later one takes both.)
        "V_MPEG1" | "V_MPEG2" => "mpeg2",
        "V_MPEG4/ISO/ASP" | "V_MPEG4/ISO/SP" | "V_MPEG4/ISO/AP" => "mpeg4",
        "V_MPEG4/MS/V3" => "msmpeg4",
        VFW => match &private.get(16..20)?.to_ascii_uppercase()[..] {
            b"WVC1" | b"WMVA" => "vc1",
            // (What was made before there was a standard is another format.)
            b"WMV3" if private.get(VFW_HEADER..).is_some_and(vc1::is_standard) => "wmv3",
            b"WMV1" | b"WMV2" | b"WMV3" => "wmv",
            // (Nearly every encoder had a name of its own for it.)
            b"XVID" | b"DIVX" | b"DX50" | b"MP4V" | b"FMP4" | b"3IV2" | b"3IVX" | b"RMP4"
            | b"MP4S" | b"M4S2" | b"BLZ0" | b"DXGM" | b"FFDS" | b"FVFW" | b"SMP4" | b"SEDG"
            | b"UMP4" | b"WV1F" | b"XVIX" | b"HDX4" | b"DM4V" => "mpeg4",
            b"DIV3" | b"DIV4" | b"MP43" | b"MP42" => "msmpeg4",
            b"H264" | b"AVC1" | b"X264" => "avc",
            _ => return None,
        },
        _ => return None,
    })
}

/// "Video for Windows": the codec is told by a FourCC.
const VFW: &str = "V_MS/VFW/FOURCC";
/// The bytes of the BITMAPINFOHEADER in front of such a track's own data.
const VFW_HEADER: usize = 40;

/// The codec of a track, and what its decoder is told before the first packet.
fn video_codec(id: &str, private: &[u8]) -> (VideoCodec, Vec<u8>) {
    let codec = match codec_name(id, private) {
        Some("avc") => VideoCodec::H264,
        Some("hevc") => VideoCodec::Hevc,
        Some("vp9") => VideoCodec::Vp9,
        Some("av1") => VideoCodec::Av1,
        Some(old) => VideoCodec::Unknown(old.into()),
        None => VideoCodec::Unknown(id.to_owned()),
    };
    let own = if id == VFW {
        private.get(VFW_HEADER..).unwrap_or_default()
    } else {
        private
    };
    (codec, own.to_vec())
}

fn audio_codec(id: &str) -> AudioCodec {
    match id {
        _ if id.starts_with("A_AAC") => AudioCodec::Aac,
        "A_OPUS" => AudioCodec::Opus,
        "A_FLAC" => AudioCodec::Flac,
        "A_MPEG/L3" | "A_MPEG/L2" | "A_MPEG/L1" => AudioCodec::Mp3,
        "A_VORBIS" => AudioCodec::Vorbis,
        "A_EAC3" => AudioCodec::Eac3,
        _ if id.starts_with("A_AC3") => AudioCodec::Ac3,
        _ if id.starts_with("A_PCM/") => AudioCodec::Pcm,
        other => AudioCodec::Unknown(other.to_string()),
    }
}

/// Text subtitle codecs, Blu-ray PGS and DVD VobSub; `None` for other
/// bitmap or unknown formats.
fn subtitle_codec(id: &str) -> Option<SubtitleCodec> {
    match id {
        "S_TEXT/UTF8" => Some(SubtitleCodec::Srt),
        "S_HDMV/PGS" => Some(SubtitleCodec::Pgs),
        "S_VOBSUB" => Some(SubtitleCodec::VobSub),
        "S_TEXT/ASS" | "S_TEXT/SSA" | "S_ASS" | "S_SSA" => Some(SubtitleCodec::Ass),
        "S_TEXT/WEBVTT" => Some(SubtitleCodec::WebVtt),
        // (What a program or a voice for the blind reads is not for the screen.)
        "D_WEBVTT/SUBTITLES" | "D_WEBVTT/CAPTIONS" => Some(SubtitleCodec::WebVtt),
        _ => None,
    }
}

/// A block of WebVTT as WebM keeps it: the name of the cue, a line end, its
/// settings, a line end, and the text.
fn webm_cue(data: &[u8]) -> Vec<u8> {
    let line = |d: &mut &[u8]| -> Vec<u8> {
        let end = d.iter().position(|&b| b == b'\n').unwrap_or(d.len());
        let line = d[..end].strip_suffix(b"\r").unwrap_or(&d[..end]).to_vec();
        *d = d.get(end + 1..).unwrap_or_default();
        line
    };
    let mut rest = data;
    line(&mut rest);
    let settings = line(&mut rest);
    crate::subs::wvtt_cue(&settings, rest)
}

/// Builds the public info and the packet-routing state for an audio track.
fn audio_track(t: &TrackEntry, duration_secs: f64) -> (AudioTrackInfo, Selected) {
    let codec = audio_codec(&t.codec_id);
    let mut sample_rate = t.output_sample_rate.unwrap_or(t.sample_rate).round() as u32;
    let mut channels = t.channels as u16;
    let mut extra = t.private.clone();
    match codec {
        AudioCodec::Aac if extra.is_empty() => {
            let object_type = legacy_aac_object_type(&t.codec_id);
            extra = make_aac_config(object_type, t.sample_rate.round() as u32, channels);
        }
        AudioCodec::Flac => {
            if let Some(si) = flac_streaminfo(&t.private) {
                sample_rate = si.sample_rate;
                channels = si.channels;
                extra = si.body;
            }
        }
        AudioCodec::Opus => sample_rate = 48000,
        _ => {}
    }
    let core_rate = t.sample_rate.max(1.0);
    let frame_secs = if t.default_duration_ns > 0 {
        t.default_duration_ns as f64 / 1e9
    } else {
        f64::from(frames_per_packet(&codec)) / core_rate
    };
    let info = AudioTrackInfo {
        track_id: t.number as u32,
        codec,
        sample_rate,
        channels,
        extra_data: extra,
        duration_secs,
        lang: track_lang(t),
        title: t.name.clone(),
        default: t.default,
        forced: t.forced,
        pcm_format: pcm_format(&t.codec_id, t.bit_depth),
    };
    let sel = Selected {
        number: t.number,
        kind: TrackKind::Audio,
        encodings: t.encodings.clone(),
        frame_secs,
        delay_secs: codec_delay(t),
        webm_cues: false,
    };
    (info, sel)
}

/// The track's `CodecDelay` in seconds: "must be subtracted from each block
/// timestamp". Muxers that write it had pushed the blocks back by as much, so
/// that the first one starts at 0.
fn codec_delay(t: &TrackEntry) -> f64 {
    let secs = t.codec_delay_ns as f64 / 1e9;
    if secs <= 1.0 {
        secs
    } else {
        0.0
    }
}

/// AudioSpecificConfig object type for legacy `A_AAC/MPEGx/PROFILE` IDs.
fn legacy_aac_object_type(id: &str) -> u8 {
    if id.ends_with("/MAIN") {
        1
    } else if id.ends_with("/SSR") {
        3
    } else if id.ends_with("/LTP") {
        4
    } else {
        2
    }
}

/// Samples per frame for codecs with a fixed frame size (fallback durations).
fn frames_per_packet(codec: &AudioCodec) -> u32 {
    match codec {
        AudioCodec::Aac => 1024,
        AudioCodec::Mp3 => 1152,
        AudioCodec::Ac3 | AudioCodec::Eac3 => 1536,
        _ => 0,
    }
}

// ---------------------------------------------------------------------------
// Demuxer
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
struct Selected {
    number: u64,
    kind: TrackKind,
    /// Content encodings undone on every frame.
    encodings: Vec<Encoding>,
    /// Per-frame duration fallback in seconds (0 when unknown).
    frame_secs: f64,
    /// How much later than its time the timestamps put a frame.
    delay_secs: f64,
    /// Its blocks are WebVTT cues in WebM's form (see [`webm_cue`]).
    webm_cues: bool,
}

/// Cluster-scan fallback index for files without Cues.
#[derive(Debug, Default)]
struct ScanIndex {
    /// (cluster timestamp ticks, cluster offset)
    clusters: Vec<(i64, u64)>,
    /// (video keyframe timestamp ticks, offset of its cluster)
    video_keys: Vec<(i64, u64)>,
    /// The latest timestamp there is, in ticks.
    last: i64,
}

/// What it takes to read the blocks of a file once its header was read.
#[derive(Debug, Clone, Copy)]
struct Body {
    /// Nanoseconds per timestamp tick.
    scale: u64,
    /// What timestamps are counted from, in ticks: 0, but for a film that
    /// begins far from it. All others in this file have it taken off.
    origin: i64,
    segment_start: u64,
    segment_end: u64,
    first_cluster: u64,
}

impl Body {
    /// The time of a cluster by its Timestamp element.
    fn cluster_ticks(&self, element: &[u8]) -> i64 {
        let ticks = i64::try_from(read_uint(element)).unwrap_or(i64::MAX);
        ticks.saturating_sub(self.origin)
    }
}

/// Seek gate: drops packets that precede the seek point.
#[derive(Debug, Clone, Copy)]
struct Gate {
    floor: f64,
    video_open: bool,
    audio_open: bool,
}

/// Matroska / WebM demuxer: one video track, a selectable audio track and
/// an optional text subtitle track.
pub struct MkvDemuxer {
    rd: Reader,
    info: MediaInfo,
    body: Body,
    video: Option<Selected>,
    audio: Option<Selected>,
    subtitle: Option<Selected>,
    /// A second subtitle track, see [`Demuxer::subtitles_beside`].
    beside: Option<Selected>,
    /// Every audio track, in `info.audio_tracks` order.
    audio_choices: Vec<Selected>,
    /// Every text subtitle track, in `info.subtitle_tracks` order.
    subtitle_choices: Vec<Selected>,
    cues: Cues,
    /// That index is still on its way, and where it stands in the file.
    later: Option<(Arc<Later>, u64)>,
    scan: Option<ScanIndex>,
    /// Size above which an uncued file is bisected rather than indexed.
    exact_scan_max: u64,
    /// Offset of the next element header to read.
    pos: u64,
    cluster_ts: i64,
    /// End of the cluster being read (of the segment outside one, or when
    /// its size is unknown): no element in it can reach further.
    parent_end: u64,
    pending: VecDeque<Packet>,
    gate: Option<Gate>,
}

/// What it takes to read the key pictures of a file whose header was read already.
pub(super) struct Keys {
    video: Selected,
    body: Body,
    cues: Vec<CueEntry>,
}

impl Keys {
    /// How far picture `i` can reach from the start of its cluster: to the cluster of the next.
    pub fn reach(&self, i: usize) -> u64 {
        let Some(cue) = self.cues.get(i) else {
            return 0;
        };
        let next = self.cues[i..].iter().find(|c| c.cluster > cue.cluster);
        next.map_or(self.body.segment_end, |c| c.cluster)
            .saturating_sub(cue.cluster)
    }

    /// Where the cluster of picture `i` begins.
    pub fn place(&self, i: usize) -> u64 {
        self.cues
            .get(i)
            .map_or(self.body.segment_end, |c| c.cluster)
    }
}

/// Where the lines of a file's subtitle tracks are (see [`LineIndex`]).
struct Lines {
    tracks: Vec<(Selected, SubtitleCodec)>,
    /// The track the file is sought by.
    video: Option<u32>,
    body: Body,
    cues: Arc<Vec<CueEntry>>,
}

/// Blu-ray display sets looked at, going back, for the one a place builds on.
const SETS_BACK: usize = 8;
/// Clusters with lines left out that are looked into, the nearest first: a sign that has stood for
/// minutes is not worth the wait.
const LINE_CLUSTERS: usize = 4;

impl Lines {
    fn ticks(&self, secs: f64) -> u64 {
        // (Whole ticks come back as those: see `seek`.)
        (secs.max(0.0) * 1e9 / self.body.scale.max(1) as f64 + 1e-3) as u64
    }

    /// Where a file sought to `ticks` is read from.
    fn read_from(&self, ticks: u64) -> u64 {
        let ours = |c: &&CueEntry| Some(c.track) == self.video;
        let upto = self.cues.partition_point(|c| c.time <= ticks);
        let key = self.cues[..upto].iter().rev().find(ours);
        key.map_or(self.body.first_cluster, |c| c.cluster)
    }

    /// The lines wanted: pictures that may be on already with the newest first (each may build on
    /// the ones before), and the others in their order.
    fn find(&self, track: u32, pictures: bool, wanted: LinesWanted) -> [Vec<CueEntry>; 2] {
        let (on_at, until, before) = match wanted {
            LinesWanted::LeftOut { on_at, sought } => {
                (on_at, u64::MAX, self.read_from(self.ticks(sought)))
            }
            LinesWanted::Ahead { after, until, .. } => (after, self.ticks(until), u64::MAX),
        };
        let on_at = self.ticks(on_at);
        let first = !matches!(wanted, LinesWanted::Ahead { first: false, .. });
        let from = self.cues.partition_point(|c| c.time <= on_at);
        let to = self.cues.partition_point(|c| c.time <= until).max(from);
        let ours = |c: &&CueEntry| c.track == track && c.within > 0;
        let here = |c: &&CueEntry| c.cluster < before;
        let earlier = self.cues[..from].iter().filter(ours);
        let mut standing: Vec<CueEntry> = match pictures {
            _ if !first => Vec::new(),
            // One the film brings by itself replaces all before it.
            true => match earlier.clone().next_back() {
                Some(c) if here(&c) => earlier.rev().take(SETS_BACK).copied().collect(),
                _ => Vec::new(),
            },
            false => {
                let on = |c: &&CueEntry| c.time.saturating_add(c.lasts.into()) > on_at;
                earlier.filter(on).filter(here).copied().collect()
            }
        };
        if !pictures {
            let mut clusters: Vec<u64> = standing.iter().map(|c| c.cluster).collect();
            clusters.dedup();
            if let Some(far) = clusters.len().checked_sub(LINE_CLUSTERS) {
                standing.retain(|c| c.cluster >= clusters[far]);
            }
        }
        let follow = self.cues[from..to].iter().filter(ours).filter(here);
        [standing, follow.copied().collect()]
    }
}

impl LineIndex for Lines {
    fn knows(&self, track_id: u32) -> bool {
        self.cues
            .iter()
            .any(|c| c.track == track_id && c.within > 0)
    }

    fn read(
        &self,
        reader: Box<dyn ReadSeek>,
        track_id: u32,
        wanted: LinesWanted,
    ) -> Result<Vec<Packet>> {
        let track = (self.tracks.iter()).find(|t| t.0.number == u64::from(track_id));
        let (track, codec) = track.ok_or_else(|| err(format!("no subtitle track {track_id}")))?;
        let pictures = matches!(codec, SubtitleCodec::Pgs | SubtitleCodec::VobSub);
        let [standing, follow] = self.find(track_id, pictures, wanted);
        if standing.is_empty() && follow.is_empty() {
            return Ok(Vec::new());
        }
        let mut file = MkvDemuxer::beside(reader, self.body, Arc::default())?;
        file.subtitle = Some(track.clone());
        let mut lines = Vec::new();
        for cue in &standing {
            let packets = file.line_at(cue)?;
            match codec {
                // It says itself how long it stays; no other is on with it.
                SubtitleCodec::VobSub => {
                    lines = packets;
                    break;
                }
                SubtitleCodec::Pgs => {
                    let set = packets.first().map(|p| p.data.as_slice());
                    let builds = set.and_then(crate::subs::pgs::stands_on_earlier);
                    if builds.is_none() && lines.is_empty() {
                        break; // Nothing is on.
                    }
                    lines.splice(..0, packets);
                    if builds == Some(false) {
                        break;
                    }
                }
                _ => lines.extend(packets),
            }
        }
        for cue in &follow {
            lines.extend(file.line_at(cue)?);
        }
        Ok(lines)
    }
}

/// A raw block before lacing and timestamp resolution.
struct RawBlock {
    track: u64,
    rel_ts: i16,
    flags: u8,
    /// Payload after the block header (may be laced).
    payload: Vec<u8>,
}

impl MkvDemuxer {
    /// Opens a local Matroska / WebM file.
    pub fn open(path: &Path) -> Result<Self> {
        Self::open_reader(Box::new(File::open(path)?))
    }

    /// Opens Matroska / WebM data from any seekable byte source (file, HTTP stream).
    pub fn open_reader(reader: Box<dyn ReadSeek>) -> Result<Self> {
        Self::open_with(reader, Access::Anywhere)
    }

    /// [`MkvDemuxer::open_reader`] of a source that may not be readable from
    /// everywhere.
    pub(crate) fn open_with(reader: Box<dyn ReadSeek>, access: Access) -> Result<Self> {
        Self::open_from_the_start(reader, access, None)
    }

    /// [`MkvDemuxer::open_with`] of a film that will be played from its
    /// beginning: what may be read `beside` it (its index, from its end) is
    /// not waited for.
    pub(crate) fn open_from_the_start(
        mut reader: Box<dyn ReadSeek>,
        access: Access,
        beside: Option<Beside>,
    ) -> Result<Self> {
        let len = access.length(&mut *reader)?;
        let mut rd = Reader {
            r: BufReader::with_capacity(READ_BUFFER, reader),
            pos: 0,
            len,
            scratch: Vec::new(),
        };

        let ebml = rd.read_header()?;
        if ebml.id != EBML {
            return Err(err("not an EBML file"));
        }
        let ebml_size = ebml
            .size
            .ok_or_else(|| err("EBML header of unknown size"))?;
        if ebml_size > MAX_HEADER_ELEMENT {
            return Err(err("EBML header too large"));
        }
        let ebml_body = rd.read_vec(ebml_size)?;
        if let Some((_, doc)) = elements(&ebml_body)
            .into_iter()
            .find(|(id, _)| *id == DOC_TYPE)
        {
            let doc = read_string(doc);
            if doc != "matroska" && doc != "webm" {
                return Err(err(format!("unsupported EBML DocType {doc:?}")));
            }
        }

        // Find the Segment (skipping Void or other top-level junk).
        let segment = loop {
            let h = rd.read_header()?;
            if h.id == SEGMENT {
                break h;
            }
            let size = h.size.ok_or_else(|| err("no Segment element"))?;
            rd.seek(h.data + size)?;
        };
        let segment_start = segment.data;
        let segment_end = segment
            .size
            .map_or(len, |s| segment_start.saturating_add(s).min(len));

        let mut info_body: Option<Vec<u8>> = None;
        let mut tracks_body: Option<Vec<u8>> = None;
        let mut cues_body: Option<Vec<u8>> = None;
        let mut chapters_body: Option<Vec<u8>> = None;
        let mut seeks: Vec<(u32, u64)> = Vec::new();
        let mut first_cluster = None;

        let mut pos = segment_start;
        while pos < segment_end {
            rd.seek(pos)?;
            let h = match rd.read_header() {
                Ok(h) => h,
                Err(e) if is_eof(&e) => break,
                Err(e) => return Err(e),
            };
            if h.id == CLUSTER {
                first_cluster = Some(pos);
                break;
            }
            let Some(size) = h.size else { break };
            let slot = match h.id {
                INFO => Some(&mut info_body),
                TRACKS => Some(&mut tracks_body),
                CUES => Some(&mut cues_body),
                CHAPTERS => Some(&mut chapters_body),
                _ => None,
            };
            let limit = match h.id {
                CHAPTERS => MAX_CHAPTERS,
                _ => MAX_HEADER_ELEMENT,
            };
            if let Some(slot) = slot {
                if size <= limit && slot.is_none() {
                    *slot = Some(rd.read_vec(size)?);
                }
            } else if h.id == SEEK_HEAD && size <= MAX_HEADER_ELEMENT {
                seeks.extend(parse_seek_head(&rd.read_vec(size)?, segment_start));
            }
            pos = h.data.saturating_add(size);
        }

        // Follow SeekHead for elements stored after the first cluster.
        let mut cues_later = None;
        for (id, at) in seeks {
            let slot = match id {
                INFO => &mut info_body,
                TRACKS => &mut tracks_body,
                CUES => &mut cues_body,
                CHAPTERS => &mut chapters_body,
                _ => continue,
            };
            let limit = match id {
                CHAPTERS => MAX_CHAPTERS,
                _ => MAX_HEADER_ELEMENT,
            };
            // (From a source that only comes front to back the whole film
            // would be loaded for what stands behind it.)
            let behind = access != Access::Anywhere && first_cluster.is_some_and(|c| at > c);
            if slot.is_some() || at >= segment_end || behind {
                continue;
            }
            if id == CUES && beside.is_some() && first_cluster.is_some_and(|c| at > c) {
                cues_later.get_or_insert(at);
                continue;
            }
            rd.seek(at)?;
            match rd.read_header() {
                Ok(h) if h.id == id => {
                    if let Some(size) = h.size.filter(|&s| s <= limit) {
                        *slot = rd.read_vec(size).ok();
                    }
                }
                _ => log::warn!("mkv: SeekHead entry {id:#x} does not point at its element"),
            }
        }

        let mut scale = 1_000_000u64;
        let mut stated = 0.0;
        let mut uuid = None;
        for (id, body) in info_body.as_deref().map(elements).unwrap_or_default() {
            match id {
                TIMESTAMP_SCALE => scale = read_uint(body).max(1),
                DURATION => stated = read_float(body),
                SEGMENT_UUID => uuid = Some(body),
                _ => {}
            }
        }
        let tracks_body = tracks_body.ok_or_else(|| err("no Tracks element"))?;
        let entries: Vec<TrackEntry> = elements(&tracks_body)
            .into_iter()
            .filter(|(id, _)| *id == TRACK_ENTRY)
            .map(|(_, b)| parse_track_entry(b))
            .filter(|t| t.enabled && !t.unsupported_encoding && t.number != 0)
            .collect();
        let video_entry = entries.iter().find(|t| t.kind == TRACK_TYPE_VIDEO).cloned();
        let audio_entries: Vec<&TrackEntry> = entries
            .iter()
            .filter(|t| t.kind == TRACK_TYPE_AUDIO)
            .collect();
        if video_entry.is_none() && audio_entries.is_empty() {
            return Err(err("no playable audio or video track"));
        }

        // (The length follows below.)
        let duration_secs = 0.0;
        let mut info = MediaInfo::default();
        let mut video = None;
        if let Some(t) = video_entry {
            let (codec, extra_data) = video_codec(&t.codec_id, &t.private);
            let nal_length_size = match codec {
                VideoCodec::H264 => avcc_nal_length_size(&extra_data),
                VideoCodec::Hevc => hvcc_nal_length_size(&extra_data),
                _ => 0,
            };
            let frame_secs = t.default_duration_ns as f64 / 1e9;
            let colour = t.colour;
            info.video = Some(VideoTrackInfo {
                track_id: t.number as u32,
                codec,
                width: t.width as u32,
                height: t.height as u32,
                fps: if frame_secs > 0.0 {
                    1.0 / frame_secs
                } else {
                    0.0
                },
                timescale: (1_000_000_000 / scale).max(1) as u32,
                duration_secs,
                extra_data,
                nal_length_size,
                color_space: colour.matrix.and_then(h273_matrix),
                color_range: match colour.range {
                    Some(1) => Some(ColorRange::Limited),
                    Some(2) => Some(ColorRange::Full),
                    _ => None,
                },
                transfer: colour.transfer.and_then(h273_transfer),
                hdr_metadata: colour.hdr,
                sar: track_sar(&t),
                rotation_deg: 0,
                dolby_vision_profile: t.dolby_vision_profile,
                dolby_vision_base: t.dolby_vision_base,
            });
            video = Some(Selected {
                number: t.number,
                kind: TrackKind::Video,
                encodings: t.encodings.clone(),
                frame_secs,
                delay_secs: codec_delay(&t),
                webm_cues: false,
            });
        }

        // Every audio track; the default-flagged one (else the first) is active.
        let (audio_infos, audio_choices): (Vec<_>, Vec<_>) = audio_entries
            .iter()
            .map(|t| audio_track(t, duration_secs))
            .unzip();
        let active = audio_entries
            .iter()
            .position(|t| t.default)
            .or((!audio_entries.is_empty()).then_some(0));
        info.audio = active.map(|i| audio_infos[i].clone());
        let audio = active.map(|i| audio_choices[i].clone());
        info.audio_tracks = audio_infos;

        let mut subtitle_choices = Vec::new();
        for t in entries.iter().filter(|t| t.kind == TRACK_TYPE_SUBTITLE) {
            let Some(codec) = subtitle_codec(&t.codec_id) else {
                log::debug!("mkv: skipping {} subtitle track {}", t.codec_id, t.number);
                continue;
            };
            info.subtitle_tracks.push(SubtitleTrackInfo {
                track_id: t.number as u32,
                codec,
                lang: track_lang(t),
                title: t.name.clone(),
                default: t.default,
                forced: t.forced,
                extra_data: t.private.clone(),
            });
            subtitle_choices.push(Selected {
                number: t.number,
                kind: TrackKind::Subtitle,
                encodings: t.encodings.clone(),
                frame_secs: t.default_duration_ns as f64 / 1e9,
                delay_secs: codec_delay(t),
                webm_cues: t.codec_id.starts_with("D_WEBVTT/"),
            });
        }

        let chapters = chapters_body
            .map(|b| parse_chapters(&b, uuid))
            .unwrap_or_default();
        let mut cues = cues_body
            .map(|b| parse_cues(&b, segment_start))
            .unwrap_or_default();
        let first_cluster = first_cluster.unwrap_or(segment_end);
        let mut d = Self {
            rd,
            info,
            body: Body {
                scale,
                origin: 0,
                segment_start,
                segment_end,
                first_cluster,
            },
            video,
            audio,
            subtitle: None,
            beside: None,
            audio_choices,
            subtitle_choices,
            cues: Arc::default(),
            later: None,
            scan: None,
            exact_scan_max: EXACT_SCAN_MAX,
            pos: first_cluster,
            cluster_ts: 0,
            parent_end: segment_end,
            pending: VecDeque::new(),
            gate: None,
        };
        if first_cluster < segment_end {
            let first = readable(d.cluster_at(first_cluster))?
                .flatten()
                .unwrap_or(0);
            if d.ticks_to_secs(first) > FAR_START_SECS {
                d.body.origin = first;
            }
        }
        if let Some(at) = cues_later {
            // (A film that begins far from nought, or does not say how long
            // it is, needs its index to be told of.)
            let plain = d.body.origin == 0 && stated.is_finite() && stated > 0.0;
            match beside.filter(|_| plain) {
                Some(beside) => d.later = Some((Later::read(beside, at, len, d.body), at)),
                None => cues = index::cues_at(&mut d.rd, at, segment_start).unwrap_or_default(),
            }
        }
        for c in &mut cues {
            c.time = c.time.saturating_sub(d.body.origin as u64);
        }
        d.cues = Arc::new(cues);
        let start = d.ticks_to_secs(d.body.origin);
        d.info.chapters = chapters_from(chapters, start);
        let length = d.length(stated, access) * scale as f64 / 1e9;
        let info = &mut d.info;
        info.duration_secs = length;
        if let Some(v) = info.video.as_mut() {
            v.duration_secs = length;
        }
        for a in info.audio_tracks.iter_mut().chain(info.audio.as_mut()) {
            a.duration_secs = length;
        }
        Ok(d)
    }

    /// How long the film is, in ticks: as it is `stated`, else up to the last
    /// block there is; 0 when nothing tells.
    fn length(&mut self, stated: f64, access: Access) -> f64 {
        let stated = if stated.is_finite() {
            stated.max(0.0)
        } else {
            0.0
        };
        let last_cue = self.cues.last().and_then(|c| i64::try_from(c.time).ok());
        if stated > 0.0 && self.body.origin == 0 {
            return stated;
        }
        // Of a part with its old times some programs state the length
        // (mkvmerge), others the time it ends at (ffmpeg).
        let as_end = stated - self.body.origin as f64;
        if stated > 0.0 && as_end <= 0.0 {
            return stated;
        }
        let last = match last_cue {
            Some(cue) if stated > 0.0 => Some(cue),
            _ if access != Access::Anywhere => last_cue,
            _ => match self.last_ticks() {
                Ok(last) => last.max(last_cue),
                Err(e) => {
                    log::debug!("mkv: no look at the end: {e}");
                    last_cue
                }
            },
        };
        match last {
            Some(last) if stated > 0.0 && as_end < last as f64 => stated,
            _ if stated > 0.0 => as_end,
            last => last.map_or(0.0, |l| l.max(0) as f64),
        }
    }

    /// The latest time (ticks) in the file, looked for in its last clusters.
    fn last_ticks(&mut self) -> Result<Option<i64>> {
        let (first, end) = (self.body.first_cluster, self.body.segment_end);
        for back in TAIL_SCAN {
            let from = end.saturating_sub(back).max(first);
            let (mut at, mut last) = (from, None);
            while let Some(found) = self.next_cluster(at, end)? {
                at = found.0 + 4;
                last = Some(found);
            }
            if let Some((at, time)) = last {
                let blocks = self.scan_blocks(at, end, i64::MAX)?;
                return Ok(Some(blocks.last.max(time)));
            }
            if from == first {
                break;
            }
        }
        Ok(None)
    }

    /// Whether the file says where its pictures are.
    pub(crate) fn has_index(&self) -> bool {
        !self.cues.is_empty() || self.later.is_some()
    }

    /// Waits for the index, if it is still on its way. One that did not come
    /// is looked for where it stands, as if nobody had.
    fn settle_index(&mut self) {
        let Some((later, at)) = self.later.take() else {
            return;
        };
        let start = self.body.segment_start;
        self.cues = later.wait().unwrap_or_else(|| {
            let cues = index::cues_at(&mut self.rd, at, start);
            Arc::new(cues.unwrap_or_default())
        });
    }

    /// What the file's header says, for what is made of its index.
    fn told(&self) -> Told {
        Told {
            body: self.body,
            video: self.video.clone(),
            subtitle_tracks: self.info.subtitle_tracks.clone(),
            subtitle_choices: self.subtitle_choices.clone(),
        }
    }

    /// Reads the pictures of [`Keys`] alone, its header left unread.
    pub(super) fn of_keys(keys: &Keys, reader: Box<dyn ReadSeek>) -> Result<Self> {
        let cues = Arc::new(keys.cues.clone());
        let mut file = Self::beside(reader, keys.body, cues)?;
        file.video = Some(keys.video.clone());
        Ok(file)
    }

    /// Reads single blocks of a file whose header was read already.
    fn beside(mut reader: Box<dyn ReadSeek>, body: Body, cues: Arc<Vec<CueEntry>>) -> Result<Self> {
        let len = reader.seek(SeekFrom::End(0))?;
        reader.seek(SeekFrom::Start(0))?;
        Ok(Self {
            rd: Reader {
                r: BufReader::with_capacity(READ_BUFFER, reader),
                pos: 0,
                len,
                scratch: Vec::new(),
            },
            info: MediaInfo::default(),
            body,
            video: None,
            audio: None,
            subtitle: None,
            beside: None,
            audio_choices: Vec::new(),
            subtitle_choices: Vec::new(),
            cues,
            later: None,
            scan: None,
            exact_scan_max: 0,
            pos: body.first_cluster,
            cluster_ts: 0,
            parent_end: body.segment_end,
            pending: VecDeque::new(),
            gate: None,
        })
    }

    /// The packet of the key picture cue `i` stands for.
    pub(super) fn key_packet(&mut self, i: usize) -> Result<Vec<u8>> {
        let missing = || err("no key picture where the index says");
        let cue = *self.cues.get(i).ok_or_else(missing)?;
        let next = self.cues[i..].iter().find(|c| c.cluster > cue.cluster);
        let end = next.map_or(self.body.segment_end, |c| c.cluster);
        self.pending.clear();
        self.pos = cue.cluster;
        self.cluster_ts = 0;
        self.parent_end = self.body.segment_end;
        // Pictures before it are skipped unread.
        self.gate = Some(Gate {
            floor: 0.0,
            video_open: false,
            audio_open: true,
        });
        let time = self.ticks_to_secs(cue.time as i64) - EPS;
        while self.pos < end && self.step()? {
            while let Some(p) = self.pending.pop_front() {
                let ours = p.kind == TrackKind::Video && p.is_keyframe;
                if ours && p.pts_secs >= time {
                    return Ok(p.data);
                }
            }
        }
        Err(missing())
    }

    /// What the block `cue` points at holds of the selected tracks.
    fn line_at(&mut self, cue: &CueEntry) -> Result<Vec<Packet>> {
        let astray = || err("no line where the index says");
        self.rd.seek(cue.cluster)?;
        let cluster = self.rd.read_header()?;
        if cluster.id != CLUSTER {
            return Err(astray());
        }
        // The cluster's time stands before its blocks.
        let mut pos = cluster.data;
        loop {
            self.rd.seek(pos)?;
            let h = self.rd.read_header()?;
            let size = h.size.ok_or_else(astray)?;
            match h.id {
                CLUSTER_TIMESTAMP if size <= 8 => {
                    self.cluster_ts = self.body.cluster_ticks(&self.rd.read_vec(size)?);
                    break;
                }
                SIMPLE_BLOCK | BLOCK_GROUP => return Err(astray()),
                _ => pos = h.data.saturating_add(size),
            }
        }
        self.pending.clear();
        self.gate = None;
        self.parent_end = self.body.segment_end;
        self.pos = cluster.data + u64::from(cue.within);
        self.step()?;
        Ok(self.pending.drain(..).collect())
    }

    fn selected(&self, track: u64) -> Option<&Selected> {
        let subtitles = [&self.subtitle, &self.beside];
        Self::pick(&self.video, &self.audio, subtitles, track)
    }

    /// [`MkvDemuxer::selected`] on the fields themselves, so the result can
    /// be held while other fields (the packet queue) are written.
    fn pick<'a>(
        video: &'a Option<Selected>,
        audio: &'a Option<Selected>,
        [subtitle, beside]: [&'a Option<Selected>; 2],
        track: u64,
    ) -> Option<&'a Selected> {
        ([video, audio, subtitle, beside].into_iter().flatten()).find(|s| s.number == track)
    }

    /// The subtitle track with this id, to be emitted.
    fn subtitle_choice(&self, track_id: Option<u32>) -> Result<Option<Selected>> {
        let Some(id) = track_id else { return Ok(None) };
        let found = (self.subtitle_choices.iter()).find(|s| s.number == u64::from(id));
        let found = found.ok_or_else(|| err(format!("no subtitle track with id {id}")))?;
        Ok(Some(found.clone()))
    }

    fn ticks_to_secs(&self, ticks: i64) -> f64 {
        Self::ticks_to_secs_with(self.body.scale, ticks)
    }

    /// [`MkvDemuxer::ticks_to_secs`] without borrowing the demuxer.
    fn ticks_to_secs_with(scale: u64, ticks: i64) -> f64 {
        ticks as f64 * scale as f64 / 1e9
    }

    /// Reads a block payload, skipping data of unselected tracks.
    /// Returns `None` when the block belongs to a track we do not output.
    fn read_simple_block(&mut self, h: Header, size: u64) -> Result<Option<RawBlock>> {
        let (track, track_len) = self.rd.read_vint(false)?;
        let header_len = track_len as u64 + 3;
        if size < header_len || size > MAX_BLOCK {
            return Err(err("malformed SimpleBlock"));
        }
        let Some(kind) = self.selected(track).map(|s| s.kind) else {
            self.pos = h.data + size;
            return Ok(None);
        };
        let mut hdr = [0u8; 3];
        self.rd.read_exact(&mut hdr)?;
        // After a seek, video before the first usable keyframe is dropped
        // by the gate whatever it holds: skip its payload unread.
        if kind == TrackKind::Video
            && hdr[2] & 0x80 == 0
            && self.gate.is_some_and(|g| !g.video_open)
        {
            self.pos = h.data + size;
            return Ok(None);
        }
        let payload = self.rd.read_vec(size - header_len)?;
        self.pos = h.data + size;
        Ok(Some(RawBlock {
            track,
            rel_ts: i16::from_be_bytes([hdr[0], hdr[1]]),
            flags: hdr[2],
            payload,
        }))
    }

    /// Turns a raw block into packets on the pending queue.
    fn emit(&mut self, block: RawBlock, keyframe: bool, duration_ticks: Option<u64>) {
        let start = self.ticks_to_secs(self.cluster_ts.saturating_add(i64::from(block.rel_ts)));
        let subtitles = [&self.subtitle, &self.beside];
        let Some(sel) = Self::pick(&self.video, &self.audio, subtitles, block.track) else {
            return;
        };
        let start = start - sel.delay_secs;
        let drop_frame = |sel: &Selected| {
            log::warn!(
                "mkv: dropping a frame of track {} that does not decompress",
                sel.number
            );
        };
        if lacing_mode(block.flags) == 0 {
            // One frame (nearly every block): its payload moves into the
            // packet as it is, with no copy and no lacing vector.
            let frame_secs = match duration_ticks {
                Some(d) => Self::ticks_to_secs_with(self.body.scale, d as i64),
                None => sel.frame_secs,
            };
            let Some(data) = decode_frame(&sel.encodings, block.payload) else {
                drop_frame(sel);
                return;
            };
            let data = if sel.webm_cues { webm_cue(&data) } else { data };
            self.pending.push_back(Packet {
                track_id: sel.number as u32,
                kind: sel.kind,
                pts_secs: start,
                dts_secs: start,
                duration_secs: frame_secs,
                is_keyframe: keyframe,
                data,
            });
            return;
        }
        let Some(Lacing::Laced(frames)) = split_lacing(block.flags, &block.payload) else {
            // Damage inside this block: the elements after it are intact.
            log::warn!("mkv: dropping a block with malformed lacing");
            return;
        };
        let n = frames.len() as f64;
        let frame_secs = match duration_ticks {
            Some(d) => Self::ticks_to_secs_with(self.body.scale, d as i64) / n,
            None => sel.frame_secs,
        };
        for (i, frame) in frames.into_iter().enumerate() {
            let pts = start + i as f64 * frame_secs;
            let Some(data) = decode_frame(&sel.encodings, frame.to_vec()) else {
                drop_frame(sel);
                continue;
            };
            self.pending.push_back(Packet {
                track_id: sel.number as u32,
                kind: sel.kind,
                pts_secs: pts,
                dts_secs: pts,
                duration_secs: frame_secs,
                is_keyframe: keyframe || (i > 0 && sel.kind == TrackKind::Audio),
                data,
            });
        }
    }

    /// Walks the children of a BlockGroup one by one, so what is not wanted
    /// is never read: the payload of an unselected track is skipped, and a
    /// selected one is read once, straight into its own buffer (no copy of
    /// the whole group, no second copy of the block). With `payload ==
    /// false` (index building) no payload is read at all.
    ///
    /// Returns the last valid Block of a selected track with whether it is a
    /// keyframe (no ReferenceBlock) and its BlockDuration. Malformed or
    /// truncated children end the walk, as they do in [`element_iter`].
    fn walk_group(
        &mut self,
        h: Header,
        size: u64,
        payload: bool,
    ) -> Result<Option<(RawBlock, bool, Option<u64>)>> {
        let end = h.data + size;
        let mut block: Option<RawBlock> = None;
        let mut keyframe = true;
        let mut duration = None;
        let mut pos = h.data;
        while pos < end {
            self.rd.seek(pos)?;
            let c = match self.rd.read_header() {
                Ok(c) => c,
                Err(e) if is_io(&e) || is_eof(&e) => return Err(e),
                Err(_) => break,
            };
            let csize = c.size.unwrap_or_else(|| end.saturating_sub(c.data));
            if c.data.saturating_add(csize) > end {
                break;
            }
            match c.id {
                BLOCK => {
                    block = None;
                    let (track, track_len) = match self.rd.read_vint(false) {
                        Ok(v) => v,
                        Err(e) if is_io(&e) || is_eof(&e) => return Err(e),
                        Err(_) => break,
                    };
                    let header_len = track_len as u64 + 3;
                    if csize >= header_len && self.selected(track).is_some() {
                        let mut hdr = [0u8; 3];
                        self.rd.read_exact(&mut hdr)?;
                        block = Some(RawBlock {
                            track,
                            rel_ts: i16::from_be_bytes([hdr[0], hdr[1]]),
                            flags: hdr[2],
                            payload: if payload {
                                self.rd.read_vec(csize - header_len)?
                            } else {
                                Vec::new()
                            },
                        });
                    }
                }
                BLOCK_DURATION if csize <= 8 => {
                    duration = Some(read_uint(&self.rd.read_vec(csize)?));
                }
                REFERENCE_BLOCK => keyframe = false,
                _ => {}
            }
            pos = c.data + csize;
        }
        Ok(block.map(|b| (b, keyframe, duration)))
    }

    /// Reads the next element at `self.pos`, queueing any packets it holds.
    /// Returns `false` at end of stream.
    fn step(&mut self) -> Result<bool> {
        if self.pos >= self.body.segment_end {
            return Ok(false);
        }
        if self.pos >= self.parent_end {
            self.parent_end = self.body.segment_end;
        }
        self.rd.seek(self.pos)?;
        let h = match self.rd.read_header() {
            Ok(h) => h,
            Err(e) if is_eof(&e) => return Ok(false),
            Err(e) if is_io(&e) => return Err(e),
            Err(_) => return self.resync(),
        };
        let end = h.size.map(|size| h.data.saturating_add(size));
        match (h.id, h.size) {
            (CLUSTER | SEGMENT, _) => {
                if h.id == CLUSTER {
                    self.cluster_ts = 0;
                    self.parent_end =
                        end.map_or(self.body.segment_end, |e| e.min(self.body.segment_end));
                }
                self.pos = h.data;
            }
            // A damaged size: following it would skip good media, or all of
            // the rest. (The last element of a cut-off file ends here too;
            // with no cluster after it that is a clean end.)
            _ if end.is_some_and(|e| e > self.parent_end) => return self.resync(),
            (CLUSTER_TIMESTAMP, Some(size)) if size <= 8 => {
                self.cluster_ts = self.body.cluster_ticks(&self.rd.read_vec(size)?);
                self.pos = h.data + size;
            }
            (SIMPLE_BLOCK, Some(size)) => match self.read_simple_block(h, size) {
                Ok(Some(block)) => {
                    let keyframe = block.flags & 0x80 != 0;
                    self.emit(block, keyframe, None);
                }
                Ok(None) => {}
                Err(e) if is_eof(&e) => return Ok(false),
                Err(e) if is_io(&e) => return Err(e),
                Err(_) => return self.resync(),
            },
            (BLOCK_GROUP, Some(size)) if size <= MAX_BLOCK => {
                let group = match self.walk_group(h, size, true) {
                    Ok(g) => g,
                    Err(e) if is_eof(&e) => return Ok(false),
                    Err(e) => return Err(e),
                };
                self.pos = h.data + size;
                if let Some((block, keyframe, duration)) = group {
                    self.emit(block, keyframe, duration);
                }
            }
            (_, Some(size)) if h.id != SIMPLE_BLOCK && h.id != BLOCK_GROUP => {
                self.pos = h.data.saturating_add(size);
            }
            _ => return self.resync(),
        }
        Ok(true)
    }

    /// Recovers from corrupt data by jumping to the next Cluster.
    fn resync(&mut self) -> Result<bool> {
        log::warn!("mkv: corrupt data at offset {}, resyncing", self.pos);
        match self.rd.find_cluster(self.pos + 1)? {
            Some(p) => {
                self.pos = p;
                Ok(true)
            }
            None => {
                self.pos = self.body.segment_end;
                Ok(false)
            }
        }
    }

    fn passes_gate(&mut self, p: &Packet) -> bool {
        let Some(mut g) = self.gate else { return true };
        let pass = match p.kind {
            TrackKind::Video => {
                if !g.video_open && p.is_keyframe && p.pts_secs >= g.floor - EPS {
                    g.video_open = true;
                }
                g.video_open
            }
            TrackKind::Audio => {
                if !g.audio_open && p.pts_secs + p.duration_secs > g.floor + EPS {
                    g.audio_open = true;
                }
                g.audio_open
            }
            // Cues still on screen at the seek point are kept.
            TrackKind::Subtitle => p.pts_secs + p.duration_secs >= g.floor - EPS,
        };
        self.gate = (!(g.video_open && g.audio_open)).then_some(g);
        pass
    }

    /// Builds the cluster/keyframe index by walking block headers.
    fn build_scan_index(&mut self) -> Result<ScanIndex> {
        self.scan_blocks(self.body.first_cluster, self.body.segment_end, i64::MAX)
    }

    /// Walks block headers from the cluster at `start` up to byte `end`,
    /// stopping at the first cluster timestamped after `max_ts` ticks. An
    /// I/O failure is an error: an index that ends where the connection
    /// dropped would send every later seek there.
    fn scan_blocks(&mut self, start: u64, end: u64, max_ts: i64) -> Result<ScanIndex> {
        let video_track = self.video.as_ref().map(|v| v.number);
        let mut index = ScanIndex::default();
        let mut pos = start;
        let mut cluster = (0i64, start);
        while pos < end.min(self.body.segment_end) {
            self.rd.seek(pos)?;
            let Some(h) = readable(self.rd.read_header())? else {
                break;
            };
            match (h.id, h.size) {
                (CLUSTER, _) => {
                    cluster = (0, pos);
                    index.clusters.push(cluster);
                    pos = h.data;
                }
                (CLUSTER_TIMESTAMP, Some(size)) if size <= 8 => {
                    cluster.0 = self.body.cluster_ticks(&self.rd.read_vec(size)?);
                    if cluster.0 > max_ts {
                        index.clusters.pop();
                        break;
                    }
                    if let Some(last) = index.clusters.last_mut() {
                        *last = cluster;
                    }
                    pos = h.data + size;
                }
                (SIMPLE_BLOCK, Some(size)) => {
                    let Some((track, _)) = readable(self.rd.read_vint(false))? else {
                        break;
                    };
                    let mut hdr = [0u8; 3];
                    if readable(self.rd.read_exact(&mut hdr))?.is_none() {
                        break;
                    }
                    let rel = i64::from(i16::from_be_bytes([hdr[0], hdr[1]]));
                    let ts = cluster.0.saturating_add(rel);
                    index.last = index.last.max(ts);
                    if Some(track) == video_track && hdr[2] & 0x80 != 0 {
                        index.video_keys.push((ts, cluster.1));
                    }
                    pos = h.data + size;
                }
                (BLOCK_GROUP, Some(size)) if size <= MAX_BLOCK => {
                    let Some(group) = readable(self.walk_group(h, size, false))? else {
                        break;
                    };
                    if let Some((block, key, _)) = group {
                        let ts = cluster.0.saturating_add(i64::from(block.rel_ts));
                        index.last = index.last.max(ts);
                        if key && Some(block.track) == video_track {
                            index.video_keys.push((ts, cluster.1));
                        }
                    }
                    pos = h.data + size;
                }
                (SEGMENT, _) => pos = h.data,
                (_, Some(size)) => pos = h.data.saturating_add(size),
                (_, None) => break,
            }
        }
        index.video_keys.sort_by_key(|k| k.0);
        Ok(index)
    }

    /// Timestamp (ticks) of a plausible Cluster starting at `pos`.
    fn cluster_at(&mut self, pos: u64) -> Result<Option<i64>> {
        self.rd.seek(pos)?;
        let h = self.rd.read_header()?;
        if h.id != CLUSTER
            || h.size
                .is_some_and(|n| h.data.saturating_add(n) > self.body.segment_end)
        {
            return Ok(None);
        }
        // The Timestamp comes first, after an optional CRC-32 / Void.
        for _ in 0..3 {
            let c = self.rd.read_header()?;
            match (c.id, c.size) {
                (CLUSTER_TIMESTAMP, Some(n)) if n <= 8 => {
                    return Ok(Some(self.body.cluster_ticks(&self.rd.read_vec(n)?)));
                }
                (CRC32 | VOID, Some(n)) if n <= 1 << 20 => {
                    self.rd.seek(c.data + n)?;
                }
                _ => return Ok(None),
            }
        }
        Ok(None)
    }

    /// First valid cluster (offset, timestamp) starting in `[from, limit)`.
    fn next_cluster(&mut self, from: u64, limit: u64) -> Result<Option<(u64, i64)>> {
        let mut from = from;
        while from < limit {
            let Some(pos) = self.rd.find_cluster(from)? else {
                return Ok(None);
            };
            if pos >= limit {
                return Ok(None);
            }
            if let Some(ts) = readable(self.cluster_at(pos))?.flatten() {
                return Ok(Some((pos, ts)));
            }
            from = pos + 1;
        }
        Ok(None)
    }

    /// Last cluster in `[first_cluster, end)` timestamped at or before
    /// `target` (or the first one, when all are later); cluster timestamps
    /// grow with the offset. `end_ts` is the timestamp of the cluster at
    /// `end`, when known (else the file's duration stands in for the end of
    /// the file).
    ///
    /// The window is narrowed by interpolating between the known
    /// `(offset, timestamp)` ends (a few probes a quarter window either
    /// side of the estimate, where bisection of a large remote file needs
    /// ten or more round trips), then by bisection if that does not close
    /// in. Every probe is the same test as plain bisection, so the answer is
    /// the same cluster.
    fn bisect_cluster(
        &mut self,
        target: i64,
        end: u64,
        end_ts: Option<i64>,
    ) -> Result<Option<(u64, i64)>> {
        let Some(mut best) = self.next_cluster(self.body.first_cluster, end)? else {
            return Ok(None);
        };
        if best.1 > target {
            return Ok(Some(best));
        }
        let (mut lo, mut hi) = (best.0, end);
        let mut t_lo = best.1 as f64;
        let mut t_hi = match end_ts {
            Some(t) => t as f64,
            None if end >= self.body.segment_end && self.info.duration_secs > 0.0 => {
                self.info.duration_secs * 1e9 / self.body.scale.max(1) as f64
            }
            None => f64::NAN,
        };
        let mut interpolated = 0;
        let mut last_left = false;
        while hi - lo > BISECT_WINDOW {
            let mut mid = lo + (hi - lo) / 2;
            if interpolated < 4 && t_hi > t_lo + 1.0 && target as f64 >= t_lo {
                let frac = ((target as f64 - t_lo) / (t_hi - t_lo)).clamp(0.0, 1.0);
                let estimate = lo as f64 + frac * (hi - lo) as f64;
                let side = (BISECT_WINDOW / 4) as f64;
                let probe = if last_left {
                    estimate + side
                } else {
                    estimate - side
                };
                let probe = probe.clamp(lo as f64 + 1.0, hi as f64 - 1.0) as u64;
                if probe > lo && probe < hi {
                    mid = probe;
                }
                interpolated += 1;
            }
            match self.next_cluster(mid, hi)? {
                Some(c) if c.1 <= target => {
                    best = c;
                    lo = c.0;
                    t_lo = c.1 as f64;
                    last_left = true;
                }
                found => {
                    if let Some(c) = found {
                        t_hi = c.1 as f64;
                    }
                    hi = mid;
                    last_left = false;
                }
            }
        }
        // Clusters left inside the final window.
        while let Some(c) = self.next_cluster(best.0 + 4, hi)? {
            if c.1 > target {
                break;
            }
            best = c;
        }
        Ok(Some(best))
    }

    /// Seek point of a large uncued file without reading all of it:
    /// bisect to the cluster holding `target`, then walk a bounded run of
    /// block headers for the last video keyframe at or before it, stepping
    /// back a cluster at a time. Returns (cluster offset, floor ticks).
    fn bounded_seek_point(&mut self, target: i64) -> Result<Option<(u64, i64)>> {
        let mut end = self.body.segment_end;
        let mut round_target = target;
        let mut budget = LOCAL_SCAN_BYTES;
        let mut fallback = None;
        let mut end_ts = None;
        for _ in 0..LOCAL_SCAN_ROUNDS {
            let Some(c) = self.bisect_cluster(round_target, end, end_ts)? else {
                break;
            };
            if self.video.is_none() {
                return Ok(Some(c));
            }
            fallback.get_or_insert(c);
            let stop = end.min(c.0.saturating_add(budget));
            let index = self.scan_blocks(c.0, stop, target)?;
            if let Some(&(ts, cluster)) = index.video_keys.iter().rev().find(|k| k.0 <= target) {
                return Ok(Some((cluster, ts)));
            }
            budget = budget.saturating_sub(stop - c.0);
            if c.0 <= self.body.first_cluster || c.1 <= 0 || budget == 0 {
                break;
            }
            end = c.0;
            end_ts = Some(c.1);
            round_target = c.1 - 1;
        }
        Ok(fallback)
    }

    /// Picks (cluster offset, floor seconds) for a seek target in ticks.
    fn seek_point(&mut self, target: i64, target_secs: f64) -> Result<(u64, f64)> {
        let seek_track = self
            .video
            .as_ref()
            .or(self.audio.as_ref())
            .and_then(|s| u32::try_from(s.number).ok());
        let has_video = self.video.is_some();
        if !self.cues.is_empty() {
            let any_for_track = self.cues.iter().any(|c| Some(c.track) == seek_track);
            let usable = |c: &&CueEntry| !any_for_track || Some(c.track) == seek_track;
            // Cues are sorted by time: binary-search the last one at or
            // before the target, then step back to the nearest usable one.
            let upto = self
                .cues
                .partition_point(|c| i64::try_from(c.time).is_ok_and(|t| t <= target));
            let cue = self.cues[..upto]
                .iter()
                .rev()
                .find(usable)
                .or_else(|| self.cues.iter().find(usable))
                .copied();
            if let Some(c) = cue {
                let floor = if has_video {
                    self.ticks_to_secs(c.time as i64)
                } else {
                    target_secs
                };
                return Ok((c.cluster, floor));
            }
        }
        if self.scan.is_none() && self.rd.len > self.exact_scan_max {
            let (cluster, ts) = self
                .bounded_seek_point(target)?
                .unwrap_or((self.body.first_cluster, target));
            let floor = if has_video {
                self.ticks_to_secs(ts)
            } else {
                target_secs
            };
            return Ok((cluster, floor));
        }
        if self.scan.is_none() {
            let index = self.build_scan_index()?;
            self.scan = Some(index);
        }
        let scan = self.scan.as_ref().expect("scan index built above");
        if has_video && !scan.video_keys.is_empty() {
            let i = scan
                .video_keys
                .partition_point(|k| k.0 <= target)
                .saturating_sub(1);
            let (ts, cluster) = scan.video_keys[i];
            return Ok((cluster, self.ticks_to_secs(ts)));
        }
        let i = scan
            .clusters
            .partition_point(|c| c.0 <= target)
            .saturating_sub(1);
        let cluster = scan
            .clusters
            .get(i)
            .map_or(self.body.first_cluster, |c| c.1);
        Ok((cluster, target_secs))
    }
}

fn parse_seek_head(b: &[u8], segment_start: u64) -> Vec<(u32, u64)> {
    elements(b)
        .into_iter()
        .filter(|(id, _)| *id == SEEK)
        .filter_map(|(_, seek)| {
            let mut id = None;
            let mut pos = None;
            for (eid, body) in elements(seek) {
                match eid {
                    SEEK_ID => id = Some(read_uint(body) as u32),
                    SEEK_POSITION => pos = Some(read_uint(body)),
                    _ => {}
                }
            }
            Some((id?, segment_start.saturating_add(pos?)))
        })
        .collect()
}

impl Demuxer for MkvDemuxer {
    fn info(&self) -> &MediaInfo {
        &self.info
    }

    fn key_index(&self) -> Option<KeyIndex> {
        let is_here = self.later.is_none();
        is_here.then(|| self.told().keys(&self.cues)).flatten()
    }

    fn spoken(&self) -> Option<Spoken> {
        self.told().spoken(&self.cues)
    }

    fn line_index(&self) -> Option<Arc<dyn LineIndex>> {
        self.told().lines(&self.cues)
    }

    fn index_later(&self) -> Option<IndexLater> {
        let (later, told) = (Arc::clone(&self.later.as_ref()?.0), self.told());
        Some(Box::new(move || {
            Some(told.of(&later.now()?.unwrap_or_default()))
        }))
    }

    fn next_packet(&mut self) -> Result<Option<Packet>> {
        loop {
            if let Some(p) = self.pending.pop_front() {
                if self.passes_gate(&p) {
                    return Ok(Some(p));
                }
                continue;
            }
            if !self.step()? {
                return Ok(None);
            }
        }
    }

    fn seek(&mut self, time_secs: f64) -> Result<()> {
        let target_secs = if time_secs.is_finite() {
            time_secs.max(0.0)
        } else {
            0.0
        };
        // A time made of whole ticks comes back as those, never as the one before.
        let target = (target_secs * 1e9 / self.body.scale as f64 + 1e-3).floor() as i64;
        let (cluster, floor) = if target <= 0 && self.cues.is_empty() {
            // (No need to look for the beginning.)
            (self.body.first_cluster, 0.0)
        } else {
            self.settle_index();
            self.seek_point(target, target_secs)?
        };
        let cluster = if (self.body.segment_start..self.body.segment_end).contains(&cluster) {
            cluster
        } else {
            self.body.first_cluster
        };
        self.pending.clear();
        self.pos = cluster;
        self.cluster_ts = 0;
        self.parent_end = self.body.segment_end;
        self.gate = Some(Gate {
            floor,
            video_open: self.video.is_none(),
            // At the very start there is nothing to leave out: what comes
            // before it gets the codec going.
            audio_open: self.audio.is_none() || floor <= EPS,
        });
        Ok(())
    }

    fn select_audio_track(&mut self, track_id: u32) -> Result<()> {
        let i = self
            .audio_choices
            .iter()
            .position(|s| s.number == u64::from(track_id))
            .ok_or_else(|| err(format!("no audio track with id {track_id}")))?;
        if self.audio.as_ref().map(|a| a.number) == Some(u64::from(track_id)) {
            return Ok(());
        }
        // The new track continues from the next block in the file.
        self.pending.retain(|p| p.kind != TrackKind::Audio);
        self.audio = Some(self.audio_choices[i].clone());
        self.info.audio = self.info.audio_tracks.get(i).cloned();
        Ok(())
    }

    fn select_subtitle_track(&mut self, track_id: Option<u32>) -> Result<()> {
        let sel = self.subtitle_choice(track_id)?;
        if sel.as_ref().map(|s| s.number) != self.subtitle.as_ref().map(|s| s.number) {
            self.pending.retain(|p| p.kind != TrackKind::Subtitle);
            self.subtitle = sel;
        }
        Ok(())
    }

    fn subtitles_beside(&mut self, track_id: Option<u32>) -> Result<()> {
        self.beside = self.subtitle_choice(track_id)?;
        Ok(())
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::demux::test_util::{counting_reader, ffmpeg_sample, h264_aac_args, remove};
    use crate::{ColorSpace, TransferFunction};
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::Arc;

    #[test]
    fn subtitle_codec_ids() {
        assert_eq!(subtitle_codec("S_HDMV/PGS"), Some(SubtitleCodec::Pgs));
        assert_eq!(subtitle_codec("S_TEXT/UTF8"), Some(SubtitleCodec::Srt));
        assert_eq!(subtitle_codec("S_TEXT/ASS"), Some(SubtitleCodec::Ass));
        assert_eq!(
            subtitle_codec("D_WEBVTT/SUBTITLES"),
            Some(SubtitleCodec::WebVtt)
        );
        assert_eq!(subtitle_codec("S_VOBSUB"), Some(SubtitleCodec::VobSub));
        assert_eq!(subtitle_codec("S_KATE"), None);
    }

    #[test]
    fn vint_decoding() {
        assert_eq!(vint(&[0x81]), Some((1, 1)));
        assert_eq!(vint(&[0x40, 0x02]), Some((2, 2)));
        assert_eq!(vint(&[0x10, 0x00, 0x00, 0x05]), Some((5, 4)));
        assert_eq!(vint(&[0x01, 0, 0, 0, 0, 0, 0, 0x07]), Some((7, 8)));
        assert_eq!(vint(&[0x00]), None);
        assert_eq!(vint(&[0x40]), None);
        let (v, l) = vint(&[0xFF]).unwrap();
        assert!(is_unknown_size(v, l));
        let (v, l) = vint(&[0x01, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF]).unwrap();
        assert!(is_unknown_size(v, l));
        assert!(!is_unknown_size(5, 1));
        assert_eq!(element_id(&[0x1A, 0x45, 0xDF, 0xA3]), Some((EBML, 4)));
        assert_eq!(element_id(&[0xA3]), Some((SIMPLE_BLOCK, 1)));
        assert_eq!(element_id(&[0x2A, 0xD7, 0xB1]), Some((TIMESTAMP_SCALE, 3)));
        assert_eq!(element_id(&[0x08, 0, 0, 0, 0]), None);
    }

    #[test]
    fn element_walk_handles_unknown_size() {
        // TrackNumber=1, then a Video master of unknown size holding PixelWidth=320.
        let b = [0xD7, 0x81, 0x01, 0xE0, 0xFF, 0xB0, 0x82, 0x01, 0x40];
        let els = elements(&b);
        assert_eq!(els.len(), 2);
        assert_eq!(els[1].0, VIDEO);
        assert_eq!(read_uint(elements(els[1].1)[0].1), 320);
    }

    #[test]
    fn lacing_modes() {
        // No lacing.
        assert_eq!(
            split_lacing(0x80, &[1, 2, 3]).unwrap(),
            Lacing::Single(&[1u8, 2, 3][..])
        );
        // Xiph: 3 frames of sizes 2, 256, rest(1).
        let mut x = vec![2u8, 2, 255, 1];
        x.extend([7, 7]);
        x.extend(std::iter::repeat_n(8, 256));
        x.push(9);
        let f = split_lacing(0x02, &x).unwrap().frames();
        assert_eq!(
            f.iter().map(|f| f.len()).collect::<Vec<_>>(),
            vec![2, 256, 1]
        );
        assert_eq!(f[2], &[9]);
        // Fixed: 2 frames of 2 bytes.
        let f = split_lacing(0x04, &[1, 1, 2, 3, 4]).unwrap().frames();
        assert_eq!(f, vec![&[1u8, 2][..], &[3, 4][..]]);
        // EBML: 3 frames: 3, 3 + (-1) = 2, rest.
        // First size 3 = 0x83; delta -1 as 1-byte signed VINT: raw = 63 - 1 = 62 -> 0x80|62.
        let mut e = vec![2u8, 0x83, 0x80 | 62];
        e.extend([1, 1, 1, 2, 2, 3, 3, 3, 3]);
        let f = split_lacing(0x06, &e).unwrap().frames();
        assert_eq!(f.iter().map(|f| f.len()).collect::<Vec<_>>(), vec![3, 2, 4]);
        // Inconsistent sizes are rejected.
        assert!(split_lacing(0x02, &[1, 10, 0]).is_none());
        // A single laced frame (count 1) has no size field in any mode.
        for flags in [0x02, 0x04, 0x06] {
            let f = split_lacing(flags, &[0, 7, 8, 9]).unwrap().frames();
            assert_eq!(f, vec![&[7u8, 8, 9][..]], "mode {flags:#x}");
        }
        // Huge EBML size deltas do not overflow.
        let mut e = vec![200u8, 0xFF];
        e.extend(
            [0x01u8, 0x7F, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF]
                .iter()
                .cycle()
                .take(8 * 199),
        );
        assert!(split_lacing(0x06, &e).is_none());
    }

    #[test]
    fn legacy_aac_ids() {
        assert_eq!(audio_codec("A_AAC/MPEG4/LC/SBR"), AudioCodec::Aac);
        assert_eq!(legacy_aac_object_type("A_AAC/MPEG2/MAIN"), 1);
        assert_eq!(legacy_aac_object_type("A_AAC/MPEG4/LC"), 2);
        assert_eq!(audio_codec("A_AC3/BSID9"), AudioCodec::Ac3);
    }

    // -- synthetic Matroska -------------------------------------------------

    fn el(id: u32, body: &[u8]) -> Vec<u8> {
        let id_bytes = id.to_be_bytes();
        let skip = id_bytes.iter().take_while(|&&b| b == 0).count();
        let mut out = id_bytes[skip..].to_vec();
        // Eight-byte size: 0x01 marker then 7 bytes.
        out.push(0x01);
        out.extend_from_slice(&(body.len() as u64).to_be_bytes()[1..]);
        out.extend_from_slice(body);
        out
    }

    fn uint(id: u32, v: u64) -> Vec<u8> {
        el(id, &v.to_be_bytes())
    }

    fn text(id: u32, v: &str) -> Vec<u8> {
        el(id, v.as_bytes())
    }

    fn cat(parts: &[Vec<u8>]) -> Vec<u8> {
        parts.concat()
    }

    fn chapter(start_ms: u64, end_ms: Option<u64>, title: &str, hidden: bool) -> Vec<u8> {
        let mut atom = uint(CHAPTER_TIME_START, start_ms * 1_000_000);
        if let Some(end) = end_ms {
            atom.extend(uint(CHAPTER_TIME_END, end * 1_000_000));
        }
        if hidden {
            atom.extend(uint(CHAPTER_FLAG_HIDDEN, 1));
        }
        atom.extend(el(CHAPTER_DISPLAY, &text(CHAP_STRING, title)));
        el(CHAPTER_ATOM, &atom)
    }

    /// Two audio tracks (ita default, eng), a forced ita subtitle track,
    /// 10 blocks per track 100 ms apart and chapters, stored either before
    /// the first cluster or after it behind a SeekHead.
    fn multi_audio_mkv(chapters_at_end: bool) -> Vec<u8> {
        let ebml = el(EBML, &text(DOC_TYPE, "matroska"));
        let mut duration = 1000.0f64.to_be_bytes().to_vec();
        duration = el(DURATION, &duration);
        let info = el(INFO, &cat(&[uint(TIMESTAMP_SCALE, 1_000_000), duration]));
        let audio = |n: u64, lang: &str, name: &str, default: u64, forced: Option<u64>| {
            let mut t = cat(&[
                uint(TRACK_NUMBER, n),
                uint(TRACK_TYPE, TRACK_TYPE_AUDIO),
                text(CODEC_ID, "A_AC3"),
                text(LANGUAGE, lang),
                text(NAME, name),
                uint(FLAG_DEFAULT, default),
                el(AUDIO, &cat(&[uint(CHANNELS, 6)])),
            ]);
            if let Some(f) = forced {
                t.extend(uint(FLAG_FORCED, f));
            }
            el(TRACK_ENTRY, &t)
        };
        let sub = el(
            TRACK_ENTRY,
            &cat(&[
                uint(TRACK_NUMBER, 3),
                uint(TRACK_TYPE, TRACK_TYPE_SUBTITLE),
                text(CODEC_ID, "S_TEXT/UTF8"),
                text(LANGUAGE, "ita"),
                text(NAME, "Forced"),
                uint(FLAG_DEFAULT, 0),
                uint(FLAG_FORCED, 1),
            ]),
        );
        let tracks = el(
            TRACKS,
            &cat(&[
                audio(1, "ita", "Italian 5.1", 1, None),
                audio(2, "eng", "English Original", 0, Some(0)),
                sub,
            ]),
        );
        // A non-default edition first: the default one must win.
        let other = el(EDITION_ENTRY, &chapter(0, None, "Wrong edition", false));
        let default = el(
            EDITION_ENTRY,
            &cat(&[
                uint(EDITION_FLAG_DEFAULT, 1),
                chapter(900, None, "Credits", false),
                chapter(0, Some(100), "Intro", false),
                chapter(500, None, "Hidden", true),
                chapter(100, Some(900), "Episode", false),
            ]),
        );
        let chapters = el(CHAPTERS, &cat(&[other, default]));

        let mut cluster = uint(CLUSTER_TIMESTAMP, 0);
        for i in 0..10u8 {
            for track in 1..=3u8 {
                let mut block = vec![0x80 | track];
                block.extend_from_slice(&(i16::from(i) * 100).to_be_bytes());
                block.push(0x80);
                block.extend_from_slice(&[track, i, 0xAA]);
                cluster.extend(el(SIMPLE_BLOCK, &block));
            }
        }
        let cluster = el(CLUSTER, &cluster);

        let body = if chapters_at_end {
            // SeekHead (fixed size) + Info + Tracks + Cluster + Chapters.
            let seek = |pos: u64| {
                el(
                    SEEK,
                    &cat(&[
                        el(SEEK_ID, &CHAPTERS.to_be_bytes()),
                        uint(SEEK_POSITION, pos),
                    ]),
                )
            };
            let head_len = el(SEEK_HEAD, &seek(0)).len();
            let at = (head_len + info.len() + tracks.len() + cluster.len()) as u64;
            cat(&[el(SEEK_HEAD, &seek(at)), info, tracks, cluster, chapters])
        } else {
            cat(&[info, tracks, chapters, cluster])
        };
        cat(&[ebml, el(SEGMENT, &body)])
    }

    fn open_bytes(bytes: Vec<u8>) -> MkvDemuxer {
        MkvDemuxer::open_reader(Box::new(std::io::Cursor::new(bytes))).expect("open")
    }

    fn audio_ids(demux: &mut MkvDemuxer, n: usize) -> Vec<(u32, u8)> {
        let mut out = Vec::new();
        while out.len() < n {
            let Some(p) = demux.next_packet().unwrap() else {
                break;
            };
            if p.kind == TrackKind::Audio {
                assert_eq!(p.data[0] as u32, p.track_id, "payload of its track");
                out.push((p.track_id, p.data[1]));
            }
        }
        out
    }

    #[test]
    fn synthetic_multi_audio_metadata_and_chapters() {
        for at_end in [false, true] {
            let demux = open_bytes(multi_audio_mkv(at_end));
            let info = demux.info();
            let a = &info.audio_tracks;
            assert_eq!(a.len(), 2);
            assert_eq!(
                (
                    a[0].lang.as_str(),
                    a[0].title.as_str(),
                    a[0].default,
                    a[0].forced
                ),
                ("ita", "Italian 5.1", true, false)
            );
            assert_eq!(
                (
                    a[1].lang.as_str(),
                    a[1].title.as_str(),
                    a[1].default,
                    a[1].forced
                ),
                ("eng", "English Original", false, false)
            );
            assert_eq!(info.audio.as_ref().map(|a| a.track_id), Some(1));
            let s = &info.subtitle_tracks[0];
            assert_eq!(
                (s.lang.as_str(), s.title.as_str(), s.default, s.forced),
                ("ita", "Forced", false, true)
            );
            let chapters: Vec<(f64, Option<f64>, &str)> = info
                .chapters
                .iter()
                .map(|c| (c.start_secs, c.end_secs, c.title.as_str()))
                .collect();
            assert_eq!(
                chapters,
                [
                    (0.0, Some(0.1), "Intro"),
                    (0.1, Some(0.9), "Episode"),
                    (0.9, None, "Credits"),
                ],
                "chapters at end: {at_end}"
            );
        }
    }

    #[test]
    fn synthetic_audio_track_switching() {
        let mut demux = open_bytes(multi_audio_mkv(true));
        assert_eq!(audio_ids(&mut demux, 3), [(1, 0), (1, 1), (1, 2)]);
        demux.select_audio_track(2).unwrap();
        assert_eq!(demux.info().audio.as_ref().map(|a| a.track_id), Some(2));
        // Continues from the next block, only the new track.
        assert_eq!(audio_ids(&mut demux, 3), [(2, 2), (2, 3), (2, 4)]);
        demux.select_audio_track(1).unwrap();
        assert_eq!(audio_ids(&mut demux, 2), [(1, 5), (1, 6)]);
        demux.select_audio_track(2).unwrap();
        demux.seek(0.0).unwrap();
        let all = audio_ids(&mut demux, 100);
        assert_eq!(all.len(), 10);
        assert!(all.iter().all(|&(id, _)| id == 2), "{all:?}");
        assert!(demux.select_audio_track(9).is_err());
        // The subtitle track is never delivered unless selected.
        demux.select_subtitle_track(Some(3)).unwrap();
        demux.seek(0.0).unwrap();
        let mut subs = 0;
        while let Some(p) = demux.next_packet().unwrap() {
            subs += usize::from(p.kind == TrackKind::Subtitle);
        }
        assert_eq!(subs, 10);
    }

    #[test]
    fn chapters_skip_hidden_and_pick_first_edition_without_default() {
        let edition = el(
            EDITION_ENTRY,
            &cat(&[
                chapter(2000, None, "B", false),
                chapter(1000, Some(2000), "A", false),
            ]),
        );
        let second = el(EDITION_ENTRY, &chapter(0, None, "Other", false));
        let chapters = parse_chapters(&cat(&[edition, second]), None);
        let titles: Vec<&str> = chapters.iter().map(|c| c.title.as_str()).collect();
        assert_eq!(titles, ["A", "B"]);
        assert_eq!(chapters[0].end_secs, Some(2.0));
        assert!(parse_chapters(&[], None).is_empty());
    }

    /// EBML header + Segment { Info, Tracks(`tracks`), Cluster(`blocks`) }.
    fn mkv_file(tracks: &[Vec<u8>], blocks: &[Vec<u8>]) -> Vec<u8> {
        let ebml = el(EBML, &text(DOC_TYPE, "matroska"));
        let info = el(INFO, &uint(TIMESTAMP_SCALE, 1_000_000));
        let tracks = el(TRACKS, &tracks.concat());
        let mut cluster = uint(CLUSTER_TIMESTAMP, 0);
        for b in blocks {
            cluster.extend(el(SIMPLE_BLOCK, b));
        }
        cat(&[
            ebml,
            el(SEGMENT, &cat(&[info, tracks, el(CLUSTER, &cluster)])),
        ])
    }

    /// A keyframe SimpleBlock of `track` at `ms` holding `payload`.
    fn simple_block(track: u8, ms: i16, payload: &[u8]) -> Vec<u8> {
        let mut b = vec![0x80 | track];
        b.extend_from_slice(&ms.to_be_bytes());
        b.push(0x80);
        b.extend_from_slice(payload);
        b
    }

    fn zlib(data: &[u8]) -> Vec<u8> {
        inflate::to_zlib(data)
    }

    fn content_encoding(algo: u64, scope: Option<u64>, kind: u64) -> Vec<u8> {
        let mut enc = cat(&[
            uint(CONTENT_ENCODING_TYPE, kind),
            el(CONTENT_COMPRESSION, &uint(CONTENT_COMP_ALGO, algo)),
        ]);
        if let Some(scope) = scope {
            enc.extend(uint(CONTENT_ENCODING_SCOPE, scope));
        }
        el(CONTENT_ENCODINGS, &el(CONTENT_ENCODING, &enc))
    }

    fn pcm_track(n: u64, codec: &str, depth: u64) -> Vec<u8> {
        pcm_track_with(n, codec, depth, &[])
    }

    fn pcm_track_with(n: u64, codec: &str, depth: u64, extra: &[u8]) -> Vec<u8> {
        el(
            TRACK_ENTRY,
            &cat(&[
                extra.to_vec(),
                uint(TRACK_NUMBER, n),
                uint(TRACK_TYPE, TRACK_TYPE_AUDIO),
                text(CODEC_ID, codec),
                el(
                    AUDIO,
                    &cat(&[
                        el(SAMPLING_FREQUENCY, &48000f64.to_be_bytes()),
                        uint(CHANNELS, 2),
                        uint(BIT_DEPTH, depth),
                    ]),
                ),
            ]),
        )
    }

    /// A PGS display set: PCS, PDS, ODS-like payload and END segments.
    fn pgs_display_set() -> Vec<u8> {
        let mut seg = Vec::new();
        for (kind, len) in [(0x16u8, 19usize), (0x14, 7), (0x15, 300), (0x80, 0)] {
            seg.push(kind);
            seg.extend_from_slice(&(len as u16).to_be_bytes());
            seg.extend((0..len).map(|i| (i % 7) as u8));
        }
        seg
    }

    #[test]
    fn video_without_default_duration_at_1ms_scale_yields_exact_rate() {
        // 23.976 fps content at a 1 ms timestamp scale and no DefaultDuration:
        // the demuxer reports no rate rather than a guess, and the packet
        // timestamps (rounded to whole ms, deltas of 41 or 42) give the exact
        // rate through the estimator.
        let video = el(
            TRACK_ENTRY,
            &cat(&[
                uint(TRACK_NUMBER, 1),
                uint(TRACK_TYPE, TRACK_TYPE_VIDEO),
                text(CODEC_ID, "V_MPEG4/ISO/AVC"),
            ]),
        );
        let blocks: Vec<Vec<u8>> = (0..100)
            .map(|i| {
                let ms = (f64::from(i) * 1001.0 / 24.0).round() as i16;
                simple_block(1, ms, &[1, 2, 3])
            })
            .collect();
        let mut demux = open_bytes(mkv_file(&[video], &blocks));
        assert_eq!(demux.info().video.as_ref().unwrap().fps, 0.0);
        let mut est = crate::framerate::PtsEstimator::default();
        let mut rate = None;
        while let Some(p) = demux.next_packet().unwrap() {
            rate = rate.or(est.push(p.pts_secs));
        }
        assert_eq!(rate, Some(24000.0 / 1001.0));
    }

    #[test]
    fn default_duration_of_23_976_content_snaps_to_the_exact_rate() {
        let video = el(
            TRACK_ENTRY,
            &cat(&[
                uint(TRACK_NUMBER, 1),
                uint(TRACK_TYPE, TRACK_TYPE_VIDEO),
                text(CODEC_ID, "V_MPEG4/ISO/AVC"),
                uint(DEFAULT_DURATION, 41_708_333),
            ]),
        );
        let demux = open_bytes(mkv_file(&[video], &[simple_block(1, 0, &[1])]));
        let mut t = demux.info().video.clone().unwrap();
        crate::framerate::complete_track(&mut t);
        assert_eq!(t.fps, 24000.0 / 1001.0);
    }

    #[test]
    fn zlib_compressed_pgs_track_is_inflated() {
        let raw = pgs_display_set();
        let private = b"codec private bytes".to_vec();
        let pgs = el(
            TRACK_ENTRY,
            &cat(&[
                uint(TRACK_NUMBER, 2),
                uint(TRACK_TYPE, TRACK_TYPE_SUBTITLE),
                text(CODEC_ID, "S_HDMV/PGS"),
                // Scope 3: frames and CodecPrivate are both compressed.
                el(CODEC_PRIVATE, &zlib(&private)),
                content_encoding(0, Some(3), 0),
            ]),
        );
        // bzlib (1) and encrypted tracks stay unsupported.
        let bzlib = el(
            TRACK_ENTRY,
            &cat(&[
                uint(TRACK_NUMBER, 3),
                uint(TRACK_TYPE, TRACK_TYPE_SUBTITLE),
                text(CODEC_ID, "S_HDMV/PGS"),
                content_encoding(1, None, 0),
            ]),
        );
        let encrypted = el(
            TRACK_ENTRY,
            &cat(&[
                uint(TRACK_NUMBER, 4),
                uint(TRACK_TYPE, TRACK_TYPE_SUBTITLE),
                text(CODEC_ID, "S_TEXT/UTF8"),
                content_encoding(0, None, 1),
            ]),
        );
        // A zlib-compressed audio track is playable too.
        let audio = pcm_track_with(1, "A_PCM/INT/LIT", 16, &content_encoding(0, None, 0));
        let pcm = vec![0x11u8; 4000];
        let bytes = mkv_file(
            &[audio, pgs, bzlib, encrypted],
            &[
                simple_block(1, 0, &zlib(&pcm)),
                simple_block(2, 0, &zlib(&raw)),
                simple_block(2, 500, b"not zlib"),
                simple_block(2, 900, &zlib(&raw[..10])),
            ],
        );
        let mut demux = open_bytes(bytes);
        let subs = &demux.info().subtitle_tracks;
        assert_eq!(subs.len(), 1, "{subs:?}");
        assert_eq!(subs[0].codec, SubtitleCodec::Pgs);
        assert_eq!(subs[0].extra_data, private, "CodecPrivate inflated");
        demux.select_subtitle_track(Some(2)).unwrap();
        let mut got = Vec::new();
        while let Some(p) = demux.next_packet().unwrap() {
            got.push((p.kind, p.pts_secs, p.data));
        }
        assert_eq!(got.len(), 3, "the corrupt frame is dropped");
        assert_eq!(got[0], (TrackKind::Audio, 0.0, pcm));
        assert_eq!(got[1], (TrackKind::Subtitle, 0.0, raw.clone()));
        assert_eq!(got[2], (TrackKind::Subtitle, 0.9, raw[..10].to_vec()));
    }

    /// Regression: the sound of files that say how long their codec takes to
    /// get going came late by that much (21 ms with AAC).
    #[test]
    fn the_codec_delay_is_taken_off_the_timestamps() {
        let first = |delay_ns: u64| {
            let audio = pcm_track_with(1, "A_PCM/INT/LIT", 16, &uint(CODEC_DELAY, delay_ns));
            let pcm = vec![0x11u8; 400];
            let bytes = mkv_file(
                &[audio],
                &[simple_block(1, 0, &pcm), simple_block(1, 100, &pcm)],
            );
            let mut demux = open_bytes(bytes);
            let times: Vec<f64> = std::iter::from_fn(|| demux.next_packet().unwrap())
                .map(|p| p.pts_secs)
                .collect();
            assert_eq!(times.len(), 2);
            assert!((times[1] - times[0] - 0.1).abs() < 1e-9);
            times[0]
        };
        assert_eq!(first(0), 0.0);
        assert!((first(21_333_333) + 0.021_333_333).abs() < 1e-9);
        assert_eq!(first(5_000_000_000), 0.0, "nonsense");
    }

    fn vobsub_track(n: u64, private: &[u8], compressed: bool) -> Vec<u8> {
        let mut parts = vec![
            uint(TRACK_NUMBER, n),
            uint(TRACK_TYPE, TRACK_TYPE_SUBTITLE),
            text(CODEC_ID, "S_VOBSUB"),
            text(LANGUAGE, "eng"),
            el(CODEC_PRIVATE, private),
        ];
        if compressed {
            // Scope 3: frames and CodecPrivate are both compressed.
            parts.push(content_encoding(0, Some(3), 0));
        }
        el(TRACK_ENTRY, &cat(&parts))
    }

    fn check_vobsub(bytes: Vec<u8>, idx: &str, spu: &[u8]) {
        let mut demux = open_bytes(bytes);
        let subs = demux.info().subtitle_tracks.clone();
        assert_eq!(subs.len(), 1, "{subs:?}");
        assert_eq!(subs[0].codec, SubtitleCodec::VobSub);
        assert_eq!(subs[0].lang, "eng");
        assert_eq!(subs[0].extra_data, idx.as_bytes(), "idx header");
        demux.select_subtitle_track(Some(subs[0].track_id)).unwrap();
        let mut engine = crate::subs::SubtitleEngine::new();
        engine.set_track_header(&subs[0].codec, &subs[0].extra_data);
        let mut n = 0;
        while let Some(p) = demux.next_packet().unwrap() {
            if p.kind == TrackKind::Subtitle {
                assert_eq!(p.data, spu, "SPU inflated");
                engine.push_packet(&subs[0].codec, &p);
                n += 1;
            }
        }
        assert_eq!(n, 2);
        let b = engine.active_bitmap_at(1.5).expect("decoded VobSub bitmap");
        assert_eq!((b.video_width, b.video_height), (720, 480));
        assert_eq!(&b.rgba[..4], &[255, 255, 255, 255], "palette applied");
        assert!(engine.active_bitmap_at(5.5).is_some());
    }

    #[test]
    fn vobsub_tracks_plain_and_zlib() {
        use crate::subs::vobsub::tests::{sample_spu, IDX_HEADER};
        let spu = sample_spu();
        let audio = pcm_track(1, "A_PCM/INT/LIT", 16);
        let plain = mkv_file(
            &[audio.clone(), vobsub_track(2, IDX_HEADER.as_bytes(), false)],
            &[
                simple_block(1, 0, &[0u8; 400]),
                simple_block(2, 1000, &spu),
                simple_block(2, 5000, &spu),
            ],
        );
        check_vobsub(plain, IDX_HEADER, &spu);
        let compressed = mkv_file(
            &[audio, vobsub_track(2, &zlib(IDX_HEADER.as_bytes()), true)],
            &[
                simple_block(1, 0, &[0u8; 400]),
                simple_block(2, 1000, &zlib(&spu)),
                simple_block(2, 5000, &zlib(&spu)),
            ],
        );
        check_vobsub(compressed, IDX_HEADER, &spu);
    }

    #[test]
    fn zip_bombs_are_refused() {
        let bomb = zlib(&vec![0u8; MAX_INFLATED_FRAME + 1]);
        assert!(inflate::zlib(&bomb, MAX_INFLATED_FRAME).is_none());
        assert_eq!(
            inflate::zlib(&zlib(b"abc"), 3).as_deref(),
            Some(&b"abc"[..])
        );
        assert_eq!(
            decode_frame(
                &[Encoding::Zlib, Encoding::Strip(vec![9, 9])],
                zlib(&[1, 2])
            ),
            Some(vec![9, 9, 1, 2])
        );
    }

    #[test]
    fn pcm_formats_from_codec_and_bit_depth() {
        use PcmFormat::*;
        let cases = [
            ("A_PCM/INT/LIT", 8, Some(U8)),
            ("A_PCM/INT/LIT", 16, Some(S16Le)),
            ("A_PCM/INT/LIT", 24, Some(S24Le)),
            ("A_PCM/INT/LIT", 32, Some(S32Le)),
            ("A_PCM/INT/BIG", 8, Some(U8)),
            ("A_PCM/INT/BIG", 16, Some(S16Be)),
            ("A_PCM/INT/BIG", 24, Some(S24Be)),
            ("A_PCM/INT/BIG", 32, Some(S32Be)),
            ("A_PCM/FLOAT/IEEE", 32, Some(F32Le)),
            ("A_PCM/FLOAT/IEEE", 64, Some(F64Le)),
            ("A_PCM/FLOAT/IEEE", 16, None),
            ("A_AAC", 16, None),
        ];
        for (codec, depth, want) in cases {
            assert_eq!(pcm_format(codec, depth), want, "{codec} {depth}");
        }
        let demux = open_bytes(mkv_file(
            &[
                pcm_track(1, "A_PCM/INT/BIG", 24),
                pcm_track(2, "A_PCM/FLOAT/IEEE", 64),
            ],
            &[simple_block(1, 0, &[0; 6])],
        ));
        let a = &demux.info().audio_tracks;
        assert_eq!(a[0].codec, AudioCodec::Pcm);
        assert_eq!(a[0].pcm_format, Some(S24Be));
        assert_eq!(a[1].pcm_format, Some(F64Le));
    }

    fn hdr_video_track(display: Option<(u64, u64, u64)>, dv: Option<u64>) -> Vec<u8> {
        // dv_version 1.0, profile 8, level 6, rpu + bl present.
        let record = [1u8, 0, 8 << 1, (6 << 3) | 0b101, 0x10];
        let mapping = dv.map(|kind| {
            el(
                BLOCK_ADDITION_MAPPING,
                &cat(&[
                    uint(BLOCK_ADD_ID_TYPE, kind),
                    el(BLOCK_ADD_ID_EXTRA_DATA, &record),
                ]),
            )
        });
        hdr_video_track_with(display, mapping)
    }

    fn hdr_video_track_with(display: Option<(u64, u64, u64)>, mapping: Option<Vec<u8>>) -> Vec<u8> {
        let mastering = el(
            MASTERING_METADATA,
            &cat(&[
                el(LUMINANCE_MAX, &1000f64.to_be_bytes()),
                el(LUMINANCE_MIN, &0.005f32.to_be_bytes()),
                el(PRIMARY_R_X, &0.708f64.to_be_bytes()),
                el(PRIMARY_R_Y, &0.292f64.to_be_bytes()),
                el(PRIMARY_G_X, &0.170f64.to_be_bytes()),
                el(PRIMARY_G_Y, &0.797f64.to_be_bytes()),
                el(PRIMARY_B_X, &0.131f64.to_be_bytes()),
                el(PRIMARY_B_Y, &0.046f64.to_be_bytes()),
                el(WHITE_POINT_X, &0.3127f64.to_be_bytes()),
                el(WHITE_POINT_Y, &0.329f64.to_be_bytes()),
            ]),
        );
        let colour = el(
            COLOUR,
            &cat(&[
                uint(MATRIX_COEFFICIENTS, 9),
                uint(COLOUR_RANGE, 2),
                uint(TRANSFER_CHARACTERISTICS, 16),
                uint(MAX_CLL, 1000),
                uint(MAX_FALL, 400),
                mastering,
            ]),
        );
        let mut video = cat(&[uint(PIXEL_WIDTH, 1440), uint(PIXEL_HEIGHT, 1080), colour]);
        if let Some((w, h, unit)) = display {
            video.extend(cat(&[
                uint(DISPLAY_WIDTH, w),
                uint(DISPLAY_HEIGHT, h),
                uint(DISPLAY_UNIT, unit),
            ]));
        }
        let mut t = cat(&[
            uint(TRACK_NUMBER, 1),
            uint(TRACK_TYPE, TRACK_TYPE_VIDEO),
            text(CODEC_ID, "V_MPEGH/ISO/HEVC"),
            el(VIDEO, &video),
        ]);
        t.extend(mapping.unwrap_or_default());
        el(TRACK_ENTRY, &t)
    }

    #[test]
    fn colour_hdr_sar_and_dolby_vision() {
        let demux = open_bytes(mkv_file(
            &[hdr_video_track(Some((1920, 1080, 0)), Some(DVCC))],
            &[simple_block(1, 0, &[0, 0, 0, 1, 0x40])],
        ));
        let v = demux.info().video.clone().expect("video");
        assert_eq!(v.codec, VideoCodec::Hevc);
        assert_eq!(v.color_space, Some(ColorSpace::Bt2020));
        assert_eq!(v.color_range, Some(ColorRange::Full));
        assert_eq!(v.transfer, Some(TransferFunction::Pq));
        assert_eq!(v.hdr_metadata.max_cll, Some(1000));
        assert_eq!(v.hdr_metadata.max_fall, Some(400));
        assert_eq!(v.hdr_metadata.mastering_max_luminance, Some(1000.0));
        let [r, g, b] = v.hdr_metadata.mastering_primaries.expect("primaries");
        assert!((r[0] - 0.708).abs() < 1e-6 && (g[1] - 0.797).abs() < 1e-6);
        assert!((b[0] - 0.131).abs() < 1e-6);
        assert!((v.hdr_metadata.mastering_white_point.unwrap()[0] - 0.3127).abs() < 1e-6);
        assert!((v.hdr_metadata.mastering_min_luminance.unwrap() - 0.005).abs() < 1e-6);
        assert_eq!(v.sar, (4, 3), "1440x1080 shown at 16:9");
        assert_eq!(v.dolby_vision_profile, Some(8));

        // dvvC too; DisplayUnit 3 (aspect ratio) and square pixels.
        let demux = open_bytes(mkv_file(
            &[hdr_video_track(Some((4, 3, 3)), Some(DVVC))],
            &[],
        ));
        let v = demux.info().video.clone().unwrap();
        assert_eq!((v.sar, v.dolby_vision_profile), ((1, 1), Some(8)));
        // dvwC (profile 11 onwards) and a type-less mapping named `dvcC`.
        let demux = open_bytes(mkv_file(&[hdr_video_track(None, Some(DVWC))], &[]));
        assert_eq!(
            demux.info().video.clone().unwrap().dolby_vision_profile,
            Some(8)
        );
        let record = [1u8, 0, 7 << 1, (6 << 3) | 0b111, 0];
        let t = hdr_video_track_with(
            None,
            Some(el(
                BLOCK_ADDITION_MAPPING,
                &cat(&[
                    text(BLOCK_ADD_ID_NAME, "dvcC"),
                    el(BLOCK_ADD_ID_EXTRA_DATA, &record),
                ]),
            )),
        );
        let demux = open_bytes(mkv_file(&[t], &[]));
        assert_eq!(
            demux.info().video.clone().unwrap().dolby_vision_profile,
            Some(7)
        );
        assert!(dovi_mapping_name(b"Dolby Vision configuration\0"));
        assert!(!dovi_mapping_name(b"hdr10plus"));
        // No display size: square; unknown unit: square; other mappings: no DV.
        for (display, dv) in [(None, Some(0x1234)), (Some((1, 1, 4)), None)] {
            let demux = open_bytes(mkv_file(&[hdr_video_track(display, dv)], &[]));
            let v = demux.info().video.clone().unwrap();
            assert_eq!((v.sar, v.dolby_vision_profile), ((1, 1), None));
        }
        assert_eq!(
            track_sar(&TrackEntry {
                width: 720,
                height: 576,
                display_width: Some(1024),
                display_height: Some(576),
                ..TrackEntry::default()
            }),
            (64, 45)
        );
    }

    fn check_h264_aac(demux: &mut MkvDemuxer) {
        let info = demux.info().clone();
        assert!(
            (info.duration_secs - 2.0).abs() < 0.1,
            "duration {}",
            info.duration_secs
        );
        let v = info.video.as_ref().expect("video");
        assert_eq!(v.codec, VideoCodec::H264);
        assert_eq!((v.width, v.height), (160, 120));
        assert_eq!(v.nal_length_size, 4);
        assert_eq!(v.extra_data[0], 1);
        let a = info.audio.as_ref().expect("audio");
        assert_eq!(a.codec, AudioCodec::Aac);
        assert_eq!((a.sample_rate, a.channels), (48000, 2));
        assert_eq!(
            crate::demux::aac_config_rate_channels(&a.extra_data),
            Some((48000, 2))
        );

        let mut video = Vec::new();
        let mut audio = 0;
        while let Some(p) = demux.next_packet().unwrap() {
            assert!(!p.data.is_empty());
            match p.kind {
                TrackKind::Video => {
                    let mut off = 0usize;
                    while off < p.data.len() {
                        let len =
                            u32::from_be_bytes(p.data[off..off + 4].try_into().unwrap()) as usize;
                        off += 4 + len;
                    }
                    assert_eq!(off, p.data.len(), "NAL framing");
                    video.push(p);
                }
                TrackKind::Audio => {
                    assert!(p.duration_secs > 0.0);
                    audio += 1;
                }
                TrackKind::Subtitle => {}
            }
        }
        assert_eq!(video.len(), 50);
        assert!(audio > 80, "audio packets {audio}");
        assert!(video[0].is_keyframe && video[0].pts_secs.abs() < 1e-6);
        assert_eq!(video.iter().filter(|p| p.is_keyframe).count(), 5);
        let mut pts: Vec<f64> = video.iter().map(|p| p.pts_secs).collect();
        pts.sort_by(f64::total_cmp);
        assert!(
            pts.windows(2).all(|w| (w[1] - w[0] - 0.04).abs() < 1e-3),
            "pts cadence"
        );

        for (target, expect) in [(1.0, 0.8), (1.25, 1.2), (0.1, 0.0), (5.0, 1.6)] {
            demux.seek(target).unwrap();
            let p = demux.next_packet().unwrap().unwrap();
            let (first_video, first_audio) = if p.kind == TrackKind::Video {
                let mut q = demux.next_packet().unwrap().unwrap();
                while q.kind != TrackKind::Audio {
                    q = demux.next_packet().unwrap().unwrap();
                }
                (p, q)
            } else {
                let mut q = demux.next_packet().unwrap().unwrap();
                while q.kind != TrackKind::Video {
                    q = demux.next_packet().unwrap().unwrap();
                }
                (q, p)
            };
            assert!(first_video.is_keyframe);
            assert!(
                (first_video.pts_secs - expect).abs() < 1e-3,
                "seek {target} -> {}",
                first_video.pts_secs
            );
            assert!(
                first_audio.pts_secs + first_audio.duration_secs > expect - 1e-3,
                "audio after seek at {}",
                first_audio.pts_secs
            );
        }
    }

    #[test]
    fn ffmpeg_h264_aac_mkv_with_cues() {
        let mut args = h264_aac_args();
        args.extend(["-cluster_time_limit", "300"]);
        let Some(path) = ffmpeg_sample("h264_aac_cues.mkv", &args) else {
            return;
        };
        let mut demux = MkvDemuxer::open(&path).expect("open mkv");
        assert!(!demux.cues.is_empty(), "ffmpeg writes Cues");
        check_h264_aac(&mut demux);
        // Also reachable through the generic entry point.
        let generic = crate::demux::open_file(&path).expect("open_file");
        assert_eq!(generic.info().video.as_ref().map(|v| v.width), Some(160));
        remove(&path);
    }

    #[test]
    fn ffmpeg_h264_aac_mkv_cluster_scan() {
        let mut args = h264_aac_args();
        args.extend(["-cluster_time_limit", "300"]);
        let Some(path) = ffmpeg_sample("h264_aac_scan.mkv", &args) else {
            return;
        };
        let mut demux = MkvDemuxer::open(&path).expect("open mkv");
        demux.cues = Arc::default();
        check_h264_aac(&mut demux);
        let scan = demux.scan.as_ref().expect("scan index used");
        assert!(scan.clusters.len() > 1, "multiple clusters");
        assert_eq!(scan.video_keys.len(), 5);
        remove(&path);
    }

    /// Large uncued files are bisected instead of indexed (forced here on
    /// a small file); seeks land on the same keyframes as the exact scan,
    /// including keyframes that are not at a cluster start.
    #[test]
    fn ffmpeg_h264_aac_mkv_bounded_seek() {
        let mut args = h264_aac_args();
        args.extend(["-cluster_time_limit", "300"]);
        let Some(path) = ffmpeg_sample("h264_aac_bisect.mkv", &args) else {
            return;
        };
        let mut demux = MkvDemuxer::open(&path).expect("open mkv");
        demux.cues = Arc::default();
        demux.exact_scan_max = 0;
        check_h264_aac(&mut demux);
        assert!(demux.scan.is_none(), "no full index for a large file");
        let ticks = |d: &MkvDemuxer, s: f64| (s * 1e9 / d.body.scale as f64) as i64;
        for (target, key) in [(0.39, 0.0), (0.4, 0.4), (1.99, 1.6), (0.0, 0.0)] {
            let t = ticks(&demux, target);
            let (cluster, ts) = demux.bounded_seek_point(t).unwrap().expect("seek point");
            assert!(
                (demux.ticks_to_secs(ts) - key).abs() < 1e-3,
                "{target} -> {ts}"
            );
            assert!(demux.cluster_at(cluster).unwrap().is_some_and(|c| c <= ts));
        }
        remove(&path);
    }

    #[test]
    fn ffmpeg_webm_opus() {
        let args = [
            "-f",
            "lavfi",
            "-i",
            "sine=frequency=440:sample_rate=48000:duration=1",
            "-c:a",
            "libopus",
            "-ac",
            "2",
        ];
        let Some(path) = ffmpeg_sample("opus.webm", &args) else {
            return;
        };
        let mut demux = crate::demux::open_file(&path).expect("open webm");
        let a = demux.info().audio.clone().expect("audio");
        assert_eq!(a.codec, AudioCodec::Opus);
        assert_eq!((a.sample_rate, a.channels), (48000, 2));
        assert!(a.extra_data.starts_with(b"OpusHead"));
        let mut n = 0;
        while let Some(p) = demux.next_packet().unwrap() {
            assert_eq!(p.kind, TrackKind::Audio);
            n += 1;
        }
        assert!(n >= 50, "opus packets {n}");
        demux.seek(0.5).unwrap();
        let p = demux.next_packet().unwrap().unwrap();
        assert!(
            // Within one Opus frame (20 ms): FFmpeg 6.1's WebM muxer puts the
            // cluster and cue a millisecond past the target.
            p.pts_secs <= 0.5 + 0.021 && p.pts_secs > 0.4,
            "audio seek {}",
            p.pts_secs
        );
        remove(&path);
    }

    #[test]
    fn ffmpeg_mka_flac() {
        let args = [
            "-f",
            "lavfi",
            "-i",
            "sine=frequency=440:sample_rate=44100:duration=1",
            "-c:a",
            "flac",
            "-ac",
            "1",
        ];
        let Some(path) = ffmpeg_sample("flac.mka", &args) else {
            return;
        };
        let mut demux = crate::demux::open_file(&path).expect("open mka");
        let a = demux.info().audio.clone().expect("audio");
        assert_eq!(a.codec, AudioCodec::Flac);
        assert_eq!(a.extra_data.len(), 34);
        assert_eq!((a.sample_rate, a.channels), (44100, 1));
        let p = demux.next_packet().unwrap().unwrap();
        assert_eq!(&p.data[..2], &[0xFF, 0xF8], "FLAC frame sync");
        remove(&path);
    }

    /// Damaged files play on to their end, as they do in other players: a
    /// destroyed element costs its cluster at most, never the rest.
    #[test]
    fn damage_does_not_end_playback_early() {
        const SECS: u8 = 60;
        let tracks = el(TRACKS, &pcm_track(1, "A_PCM/INT/LIT", 16));
        let mut head = cat(&[el(INFO, &uint(TIMESTAMP_SCALE, 1_000_000)), tracks]);
        let intact = head.len();
        for s in 0..SECS {
            let mut c = uint(CLUSTER_TIMESTAMP, u64::from(s) * 1000);
            for i in 0..20i16 {
                // Every other block is laced (Xiph, two frames).
                let mut b = simple_block(1, i * 50, &[1, 60]);
                b.extend([s; 200]);
                b[3] |= if i % 2 == 0 { 0 } else { 0x02 };
                c.extend(el(SIMPLE_BLOCK, &b));
            }
            head.extend(el(CLUSTER, &c));
        }
        let ebml = el(EBML, &text(DOC_TYPE, "matroska"));
        let segment = el(SEGMENT, &head);
        let from = ebml.len() + (segment.len() - head.len()) + intact;
        let file = cat(&[ebml, segment]);

        let mut rng = crate::robust::Rng(0x5EED);
        let mut short = Vec::new();
        for trial in 0..300 {
            let mut bytes = file.clone();
            for _ in 0..64 {
                let at = from + rng.below(bytes.len() - from);
                bytes[at] = rng.next() as u8;
            }
            let mut demux = open_bytes(bytes);
            let mut last = 0u8;
            let end = loop {
                match demux.next_packet() {
                    // The payload says which second it belongs to.
                    Ok(Some(p)) => {
                        if let [.., a, b] = p.data[..] {
                            last = if a == b && a < SECS { a } else { last };
                        }
                    }
                    Ok(None) => break None,
                    Err(e) => break Some(e.to_string()),
                }
            };
            if end.is_some() || last < SECS - 5 {
                short.push((trial, last, end));
            }
        }
        assert!(short.is_empty(), "{} of 300: {short:?}", short.len());
    }

    /// Half a minute of pictures (one a second, a key picture every ten), with a text track (3)
    /// and a Blu-ray track (4), as mkvmerge writes it: the cues say where each line lies.
    /// `lines` and `sets`: when they begin (ms), how long they last, what they are.
    pub(crate) fn talking_file(lines: &[(u64, u64, &str)], sets: &[(u64, Vec<u8>)]) -> Vec<u8> {
        let subtitles = |n: u64, codec: &str| {
            el(
                TRACK_ENTRY,
                &cat(&[
                    uint(TRACK_NUMBER, n),
                    uint(TRACK_TYPE, TRACK_TYPE_SUBTITLE),
                    text(CODEC_ID, codec),
                ]),
            )
        };
        let length = el(DURATION, &30_000.0f64.to_be_bytes());
        let info = el(INFO, &cat(&[uint(TIMESTAMP_SCALE, 1_000_000), length]));
        let tracks = [
            hdr_video_track(None, None),
            subtitles(3, "S_TEXT/UTF8"),
            subtitles(4, "S_HDMV/PGS"),
        ];
        let tracks = el(TRACKS, &cat(&tracks));
        // (time, track, cluster, within, lasts) with each cluster counted from the first.
        let mut points: Vec<[u64; 5]> = Vec::new();
        let mut clusters = Vec::new();
        for sec in 0..30u64 {
            let (from, here) = (sec * 1000, clusters.len() as u64);
            let mut c = uint(CLUSTER_TIMESTAMP, from);
            let mut picture = simple_block(1, 0, &[0x55; 300]);
            picture[3] = if sec % 10 == 0 { 0x80 } else { 0 };
            if sec % 10 == 0 {
                points.push([from, 1, here, 0, 0]);
            }
            c.extend(el(SIMPLE_BLOCK, &picture));
            let said = lines.iter().map(|l| (3, l.0, l.1, l.2.as_bytes().to_vec()));
            let drawn = sets.iter().map(|s| (4, s.0, 0, s.1.clone()));
            for (track, at, lasts, data) in said.chain(drawn) {
                if !(from..from + 1000).contains(&at) {
                    continue;
                }
                points.push([at, track, here, c.len() as u64, lasts]);
                let block = simple_block(track as u8, (at - from) as i16, &data);
                let mut group = el(BLOCK, &block);
                if lasts > 0 {
                    group.extend(uint(BLOCK_DURATION, lasts));
                }
                c.extend(el(BLOCK_GROUP, &group));
            }
            clusters.extend(el(CLUSTER, &c));
        }
        points.sort();
        let cues = |first: u64| {
            let point = |&[time, track, cluster, within, lasts]: &[u64; 5]| {
                let place = cat(&[
                    uint(CUE_TRACK, track),
                    uint(CUE_CLUSTER_POSITION, first + cluster),
                    uint(CUE_RELATIVE_POSITION, within),
                    uint(CUE_DURATION, lasts),
                ]);
                let place = el(CUE_TRACK_POSITIONS, &place);
                el(CUE_POINT, &cat(&[uint(CUE_TIME, time), place]))
            };
            el(CUES, &cat(&points.iter().map(point).collect::<Vec<_>>()))
        };
        let first = (info.len() + tracks.len() + cues(0).len()) as u64;
        cat(&[
            el(EBML, &text(DOC_TYPE, "matroska")),
            el(SEGMENT, &cat(&[info, tracks, cues(first), clusters])),
        ])
    }

    /// Regression: after a seek the line being said was not there when it began before the key
    /// picture: in Matroska it lies in an earlier place of the file.
    #[test]
    fn lines_a_seek_leaves_out_are_found_by_the_index() {
        use crate::subs::pgs::tests::{clear_display_set, white_display_set};
        let lines = [
            (1_000, 25_000, "A sign for long"),
            (8_500, 3_000, "Being said"),
            (12_000, 1_000, "Later"),
            (13_500, 400, "Over by then"),
            (14_200, 3_000, "In the same ten seconds"),
            (18_000, 1_000, "Ahead"),
        ];
        // The second one goes on from the first, the fourth clears the screen.
        let mut goes_on = white_display_set();
        goes_on[3 + 7] = 0;
        let sets = [
            (2_000, white_display_set()),
            (8_000, goes_on.clone()),
            (15_000, white_display_set()),
            (17_000, clear_display_set()),
        ];
        let file = talking_file(&lines, &sets);
        let demux = open_bytes(file.clone());
        let index = demux.line_index().expect("the cues say so");
        assert!(index.knows(3) && index.knows(4) && !index.knows(1) && !index.knows(9));
        let read = |track: u32, wanted: LinesWanted| -> Vec<(u64, Vec<u8>)> {
            let reader = Box::new(std::io::Cursor::new(file.clone()));
            let packets = index.read(reader, track, wanted).unwrap();
            let time = |p: Packet| ((p.pts_secs * 1000.0).round() as u64, p.data);
            packets.into_iter().map(time).collect()
        };
        let texts = |wanted| -> Vec<String> {
            let lines = read(3, wanted).into_iter();
            lines.map(|l| String::from_utf8(l.1).unwrap()).collect()
        };
        let sought = |secs: f64| LinesWanted::LeftOut {
            on_at: secs,
            sought: secs,
        };
        assert_eq!(texts(sought(11.0)), ["A sign for long", "Being said"]);
        // What lies behind the key picture comes with the film.
        assert_eq!(texts(sought(14.5)), ["A sign for long"]);
        assert_eq!(texts(sought(9.0)), Vec::<String>::new());
        // Subtitles set to come two seconds later: those said since then as well.
        let late = LinesWanted::LeftOut {
            on_at: 8.0,
            sought: 10.5,
        };
        assert_eq!(texts(late), ["A sign for long", "Being said"]);
        let ahead = |after: f64, until: f64, first: bool| LinesWanted::Ahead {
            after,
            until,
            first,
        };
        assert_eq!(
            texts(ahead(14.5, 20.0, true)),
            ["A sign for long", "In the same ten seconds", "Ahead"]
        );
        assert_eq!(texts(ahead(14.5, 20.0, false)), ["Ahead"]);
        // Pictures: the one on the screen, with what it builds on.
        assert_eq!(
            read(4, sought(11.0)),
            [(2_000, white_display_set()), (8_000, goes_on.clone())]
        );
        assert_eq!(read(4, sought(4.0)), []);
        assert_eq!(
            read(4, sought(16.0)),
            [],
            "the film brings the next one, which is on by then"
        );
        assert_eq!(read(4, sought(21.0)), [], "nothing is on");
        let four: Vec<u64> = read(4, ahead(9.0, 20.0, true))
            .iter()
            .map(|s| s.0)
            .collect();
        assert_eq!(four, [2_000, 8_000, 15_000, 17_000]);
        assert!(index
            .read(Box::new(std::io::Cursor::new(vec![0; 90])), 3, sought(11.0))
            .is_err());
    }

    /// `secs` one-second clusters of a keyframe and a PCM packet, no Cues.
    /// Every video payload is its second, then `size` filler bytes.
    fn uncued_file(secs: u8, size: usize) -> Vec<u8> {
        film(secs, size, 0, Some(u64::from(secs)))
    }

    /// [`uncued_file`] whose times count from `from` seconds, and that states
    /// `length` as its duration.
    fn film(secs: u8, size: usize, from: u64, length: Option<u64>) -> Vec<u8> {
        let mut info = uint(TIMESTAMP_SCALE, 1_000_000);
        if let Some(length) = length {
            info.extend(el(DURATION, &(length as f64 * 1000.0).to_be_bytes()));
        }
        let info = el(INFO, &info);
        let tracks = el(
            TRACKS,
            &cat(&[
                hdr_video_track(None, None),
                pcm_track(2, "A_PCM/INT/LIT", 16),
            ]),
        );
        let mut segment = cat(&[info, tracks]);
        for s in 0..secs {
            let mut c = uint(CLUSTER_TIMESTAMP, (from + u64::from(s)) * 1000);
            let mut payload = vec![0x55; size];
            payload[0] = s;
            c.extend(el(SIMPLE_BLOCK, &simple_block(1, 0, &payload)));
            c.extend(el(SIMPLE_BLOCK, &simple_block(2, 0, &[7; 64])));
            segment.extend(el(CLUSTER, &c));
        }
        cat(&[el(EBML, &text(DOC_TYPE, "matroska")), el(SEGMENT, &segment)])
    }

    /// The connection drops while the first seek indexes an uncued file:
    /// that seek fails, and the next one still reaches the end.
    #[test]
    fn index_cut_short_by_a_network_error_is_not_kept() {
        let at = Arc::new(AtomicU64::new(u64::MAX));
        let reader = crate::demux::test_util::FailsOnce::new(uncued_file(40, 100_000), at.clone());
        let mut demux = MkvDemuxer::open_reader(Box::new(reader)).unwrap();
        assert!(demux.cues.is_empty());
        at.store(2_000_000, Ordering::Relaxed);
        let e = demux.seek(38.0).expect_err("the network error is reported");
        assert!(is_io(&e), "{e}");
        demux.seek(38.0).unwrap();
        let p = demux.next_packet().unwrap().unwrap();
        assert_eq!((p.kind, p.data[0]), (TrackKind::Video, 38));
    }

    /// [`uncued_file`] with its index behind everything else, as most
    /// programs write it, and where that begins.
    fn index_last(secs: u8, size: usize) -> (Vec<u8>, u64) {
        let plain = uncued_file(secs, size);
        let head = el(EBML, &text(DOC_TYPE, "matroska"));
        let segment = elements(&plain).into_iter().find(|(id, _)| *id == SEGMENT);
        let segment = segment.expect("a segment").1;
        let seek_head = |at: u64| {
            let seek = [
                el(SEEK_ID, &CUES.to_be_bytes()),
                el(SEEK_POSITION, &at.to_be_bytes()),
            ];
            el(SEEK_HEAD, &el(SEEK, &cat(&seek)))
        };
        let before = seek_head(0).len() as u64;
        let (mut points, mut at, mut time) = (Vec::new(), before, 0);
        for (id, body) in elements(segment) {
            if id == CLUSTER {
                let track = cat(&[uint(CUE_TRACK, 1), uint(CUE_CLUSTER_POSITION, at)]);
                let point = [uint(CUE_TIME, time), el(CUE_TRACK_POSITIONS, &track)];
                points.extend(el(CUE_POINT, &cat(&point)));
                time += 1000;
            }
            at += el(id, body).len() as u64;
        }
        let cues = el(CUES, &points);
        let body = cat(&[seek_head(at), segment.to_vec(), cues.clone()]);
        let file = cat(&[head, el(SEGMENT, &body)]);
        let begins = (file.len() - cues.len()) as u64;
        (file, begins)
    }

    /// Who plays a film from its beginning does not wait for an index at its
    /// end: that comes beside it, and a jump waits for it.
    #[test]
    fn a_film_is_played_while_its_index_is_on_its_way() {
        use std::io::Cursor;
        use std::sync::mpsc;
        /// A server that says nothing until it is let, or fails then.
        struct Slow(Cursor<Vec<u8>>, mpsc::Receiver<()>, bool);
        impl Read for Slow {
            fn read(&mut self, into: &mut [u8]) -> std::io::Result<usize> {
                let _ = self.1.recv();
                match self.2 {
                    true => Err(ErrorKind::ConnectionReset.into()),
                    false => self.0.read(into),
                }
            }
        }
        impl Seek for Slow {
            fn seek(&mut self, to: SeekFrom) -> std::io::Result<u64> {
                self.0.seek(to)
            }
        }
        let (file, index_at) = index_last(40, 30_000);
        let plain = open_bytes(file.clone()).key_index().expect("an index");
        assert_eq!(plain.times.len(), 40);
        for fails in [false, true] {
            let (let_it, is_let) = mpsc::channel();
            let (told, expected) = mpsc::channel();
            let slow = Slow(Cursor::new(file.clone()), is_let, fails);
            let expect = Box::new(move |bytes| told.send(bytes).unwrap());
            let (film, read) = counting_reader(file.clone());
            let beside: Beside = (Box::new(slow), expect);
            let mut demux =
                MkvDemuxer::open_from_the_start(Box::new(film), Access::Anywhere, Some(beside))
                    .unwrap();
            assert!(
                read.load(Ordering::Relaxed) < index_at,
                "only its beginning"
            );
            assert!(demux.has_index() && (demux.info().duration_secs - 40.0).abs() < 1e-9);
            assert_eq!(expected.recv().unwrap(), file.len() as u64 - index_at);
            let later = demux.index_later().expect("it is on its way");
            assert!(later().is_none() && demux.key_index().is_none());
            // (The beginning is known.)
            demux.seek(0.0).unwrap();
            assert_eq!(demux.next_packet().unwrap().unwrap().data[0], 0);
            drop(let_it);
            demux.seek(30.0).unwrap();
            assert_eq!(demux.next_packet().unwrap().unwrap().data[0], 30);
            assert_eq!(demux.key_index().unwrap().times, plain.times);
            assert!(demux.index_later().is_none());
            let told = later().expect("it came, or it did not").keys;
            let times = told.expect("there is a picture track").times;
            assert_eq!(times.len(), if fails { 0 } else { 40 });
        }
        // Without a stated length the index says how long it is: then it is waited for.
        let (silent, is_let) = mpsc::channel::<()>();
        drop(silent);
        let mut untold = file.clone();
        let at = file
            .windows(2)
            .position(|w| *w == DURATION.to_be_bytes()[2..]);
        untold[at.unwrap()] = 0x42;
        let slow = Slow(Cursor::new(untold.clone()), is_let, false);
        let beside: Beside = (Box::new(slow), Box::new(|_| {}));
        let demux = MkvDemuxer::open_from_the_start(
            Box::new(Cursor::new(untold)),
            Access::Anywhere,
            Some(beside),
        );
        let demux = demux.unwrap();
        assert!(demux.index_later().is_none() && demux.info().duration_secs >= 39.0);
    }

    /// Embedded fonts and cover art are of no use to the player: opening
    /// must not fetch them, wherever the file keeps them.
    #[test]
    fn attachments_are_not_read_on_open() {
        const ATTACHMENTS: u32 = 0x1941_A469;
        const ATTACHED_FILE: u32 = 0x61A7;
        const FILE_DATA: u32 = 0x465C;
        let attachments = el(
            ATTACHMENTS,
            &el(ATTACHED_FILE, &el(FILE_DATA, &vec![7; 20 << 20])),
        );
        let info = el(
            INFO,
            &cat(&[
                uint(TIMESTAMP_SCALE, 1_000_000),
                el(DURATION, &1000f64.to_be_bytes()),
            ]),
        );
        let tracks = el(TRACKS, &pcm_track(1, "A_PCM/INT/LIT", 16));
        let mut cluster = uint(CLUSTER_TIMESTAMP, 0);
        cluster.extend(el(SIMPLE_BLOCK, &simple_block(1, 0, &[1; 64])));
        let cluster = el(CLUSTER, &cluster);
        let seek_head = |at: usize| {
            el(
                SEEK_HEAD,
                &el(
                    SEEK,
                    &cat(&[
                        el(SEEK_ID, &ATTACHMENTS.to_be_bytes()),
                        el(SEEK_POSITION, &(at as u64).to_be_bytes()),
                    ]),
                ),
            )
        };
        let at = seek_head(0).len() + info.len() + tracks.len() + cluster.len();
        for body in [
            cat(&[
                info.clone(),
                tracks.clone(),
                attachments.clone(),
                cluster.clone(),
            ]),
            cat(&[seek_head(at), info, tracks, cluster, attachments]),
        ] {
            let bytes = cat(&[el(EBML, &text(DOC_TYPE, "matroska")), el(SEGMENT, &body)]);
            let (reader, read) = counting_reader(bytes);
            let mut demux = MkvDemuxer::open_reader(Box::new(reader)).unwrap();
            let opened = read.load(Ordering::Relaxed);
            assert!(opened < 1 << 20, "{opened} bytes read by open()");
            assert_eq!(demux.next_packet().unwrap().unwrap().data, [1; 64]);
        }
    }

    /// Video, PCM audio (some frames laced) and a PGS track, in two
    /// clusters with a cue index.
    fn rich_file() -> Vec<u8> {
        let tracks = el(
            TRACKS,
            &cat(&[
                hdr_video_track(Some((1920, 1080, 0)), Some(DVCC)),
                pcm_track(2, "A_PCM/INT/LIT", 16),
                el(
                    TRACK_ENTRY,
                    &cat(&[
                        uint(TRACK_NUMBER, 3),
                        uint(TRACK_TYPE, TRACK_TYPE_SUBTITLE),
                        text(CODEC_ID, "S_HDMV/PGS"),
                    ]),
                ),
            ]),
        );
        let info = el(
            INFO,
            &cat(&[
                uint(TIMESTAMP_SCALE, 1_000_000),
                el(DURATION, &2000f64.to_be_bytes()),
            ]),
        );
        let laced = |track: u8, flags: u8, payload: &[u8]| {
            let mut b = vec![0x80 | track, 0, 0, flags];
            b.extend_from_slice(payload);
            b
        };
        let cluster = |ts: u64| {
            let mut c = uint(CLUSTER_TIMESTAMP, ts);
            c.extend(el(
                SIMPLE_BLOCK,
                &simple_block(1, 0, &[0, 0, 0, 1, 0x40, 1, 2]),
            ));
            c.extend(el(SIMPLE_BLOCK, &simple_block(2, 10, &[7; 64])));
            // Xiph lacing: three frames, sizes 2 and 3 then the rest.
            c.extend(el(
                SIMPLE_BLOCK,
                &laced(2, 0x02, &[2, 2, 3, 1, 1, 2, 2, 2, 3, 3, 3, 4]),
            ));
            // EBML lacing: three frames, 2 bytes then a signed delta.
            c.extend(el(
                SIMPLE_BLOCK,
                &laced(2, 0x06, &[2, 0x82, 0xBF, 1, 1, 2, 2, 2, 3, 3, 3, 4]),
            ));
            // Fixed-size lacing.
            c.extend(el(SIMPLE_BLOCK, &laced(2, 0x04, &[1, 5, 5, 6, 6])));
            c.extend(el(
                BLOCK_GROUP,
                &cat(&[
                    el(BLOCK, &simple_block(3, 20, &[0x16, 0, 3, 1, 2, 3])),
                    uint(BLOCK_DURATION, 500),
                ]),
            ));
            el(CLUSTER, &c)
        };
        let (first, second) = (cluster(0), cluster(1000));
        let cues = |at: [u64; 2]| {
            let point = |time: u64, pos: u64| {
                el(
                    CUE_POINT,
                    &cat(&[
                        uint(CUE_TIME, time),
                        el(
                            CUE_TRACK_POSITIONS,
                            &cat(&[uint(CUE_TRACK, 1), uint(CUE_CLUSTER_POSITION, pos)]),
                        ),
                    ]),
                )
            };
            el(CUES, &cat(&[point(0, at[0]), point(1000, at[1])]))
        };
        let cues_len = cues([0, 0]).len() as u64;
        let first_at = (info.len() + tracks.len()) as u64 + cues_len;
        let cues = cues([first_at, first_at + first.len() as u64]);
        cat(&[
            el(EBML, &text(DOC_TYPE, "matroska")),
            el(SEGMENT, &cat(&[info, tracks, cues, first, second])),
        ])
    }

    #[test]
    fn damaged_files_do_not_panic_or_balloon() {
        let sample = rich_file();
        let mut d = open_bytes(sample.clone());
        assert!(d.info().video.is_some() && d.info().audio.is_some());
        let mut packets = 0;
        while d.next_packet().unwrap().is_some() {
            packets += 1;
        }
        assert!(packets >= 4, "{packets}");
        crate::robust::hammer_demuxer("matroska", &sample, |bytes| {
            Ok(Box::new(MkvDemuxer::open_reader(Box::new(
                std::io::Cursor::new(bytes),
            ))?))
        });
    }

    /// The check before Play reads the same names, so the two agree.
    #[test]
    fn films_that_were_avis_are_named_by_their_fourcc() {
        let private = |fourcc: &[u8; 4]| {
            let mut p = vec![0u8; 40];
            p[16..20].copy_from_slice(fourcc);
            p.extend([0, 0, 1, 0x20, 7]);
            p
        };
        for (fourcc, name) in [
            (b"XVID", "mpeg4"),
            (b"divx", "mpeg4"),
            (b"DX50", "mpeg4"),
            (b"3iv2", "mpeg4"),
            (b"WVC1", "vc1"),
            (b"WMV3", "wmv"),
            (b"WMV2", "wmv"),
            (b"DIV3", "msmpeg4"),
        ] {
            let (codec, own) = video_codec(VFW, &private(fourcc));
            assert_eq!(codec, VideoCodec::Unknown(name.into()));
            assert_eq!(own, [0, 0, 1, 0x20, 7], "{name}: the header is not its own");
        }
        // (The four bytes Windows Media Video 9 has say whether the standard has it.)
        let mut standard = private(b"WMV3");
        standard.truncate(40);
        standard.extend([0x4F, 0x79, 0x38, 0x01]);
        assert_eq!(codec_name(VFW, &standard), Some("wmv3"));
        assert_eq!(codec_name(VFW, &private(b"MJPG")), None);
        assert_eq!(codec_name(VFW, &[0; 10]), None);
        assert_eq!(
            video_codec("V_MPEG1", &[]).0,
            VideoCodec::Unknown("mpeg2".into())
        );
        assert_eq!(
            video_codec("V_MPEG4/ISO/AVC", &[1, 100]),
            (VideoCodec::H264, vec![1, 100])
        );
        let (codec, _) = video_codec("V_THEORA", &[]);
        assert_eq!(codec, VideoCodec::Unknown("V_THEORA".into()));
    }

    /// A part cut out of a film with its times kept: the bar, the jumps and
    /// the length count from its own beginning.
    #[test]
    fn a_part_with_its_old_times_begins_at_zero() {
        // As ffmpeg states the length (the time of the end), and as mkvmerge does.
        for length in [Some(3640), Some(40), None] {
            let mut d = open_bytes(film(40, 100, 3600, length));
            let got = d.info().duration_secs;
            assert!((got - 40.0).abs() <= 1.0, "{length:?}: {got}");
            assert_eq!(d.info().video.as_ref().unwrap().duration_secs, got);
            let p = d.next_packet().unwrap().unwrap();
            assert_eq!((p.pts_secs, p.data[0]), (0.0, 0));
            for exact in [EXACT_SCAN_MAX, 0] {
                (d.exact_scan_max, d.scan) = (exact, None);
                d.seek(5.0).unwrap();
                let p = d.next_packet().unwrap().unwrap();
                assert_eq!((p.pts_secs, p.data[0]), (5.0, 5));
            }
        }
        // A two-hour part that begins an hour in: by its clusters it cannot
        // end before them.
        let mut d = open_bytes(film(200, 10, 100, Some(200)));
        assert_eq!(d.info().duration_secs, 200.0);
        // A film that begins a little late is left as it is.
        d = open_bytes(film(10, 10, 3, Some(13)));
        assert_eq!(d.next_packet().unwrap().unwrap().pts_secs, 3.0);
        assert_eq!(d.info().duration_secs, 13.0);
    }

    /// With its index, its key pictures and its lines.
    #[test]
    fn an_index_with_old_times_is_moved_too() {
        const FROM: u64 = 7200;
        let tracks = el(
            TRACKS,
            &cat(&[
                hdr_video_track(None, None),
                el(
                    TRACK_ENTRY,
                    &cat(&[
                        uint(TRACK_NUMBER, 3),
                        uint(TRACK_TYPE, TRACK_TYPE_SUBTITLE),
                        text(CODEC_ID, "S_TEXT/UTF8"),
                    ]),
                ),
            ]),
        );
        let info = el(INFO, &uint(TIMESTAMP_SCALE, 1_000_000));
        let chapters = el(
            CHAPTERS,
            &el(
                EDITION_ENTRY,
                &cat(&[
                    chapter(0, Some(7_000_000), "Before", false),
                    chapter(7_100_000, None, "Into it", false),
                    chapter((FROM + 20) * 1000, None, "Later", false),
                ]),
            ),
        );
        let line_at = |n: u64| el(SIMPLE_BLOCK, &simple_block(1, 0, &[n as u8; 50]));
        let cluster = |n: u64| {
            let line = cat(&[
                el(BLOCK, &simple_block(3, 500, b"a line")),
                uint(BLOCK_DURATION, 400),
            ]);
            let time = uint(CLUSTER_TIMESTAMP, (FROM + n * 10) * 1000);
            el(CLUSTER, &cat(&[time, line_at(n), el(BLOCK_GROUP, &line)]))
        };
        let clusters: Vec<Vec<u8>> = (0..4).map(cluster).collect();
        let point = |n: usize, first: u64| {
            let at = first + clusters[..n].iter().map(|c| c.len() as u64).sum::<u64>();
            let time = (FROM + n as u64 * 10) * 1000;
            let place = |track: u64, more: Vec<u8>| {
                let both = cat(&[uint(CUE_TRACK, track), uint(CUE_CLUSTER_POSITION, at), more]);
                el(CUE_TRACK_POSITIONS, &both)
            };
            let within = uint(CLUSTER_TIMESTAMP, 0).len() + line_at(0).len();
            let line = cat(&[
                uint(CUE_RELATIVE_POSITION, within as u64),
                uint(CUE_DURATION, 400),
            ]);
            cat(&[
                el(
                    CUE_POINT,
                    &cat(&[uint(CUE_TIME, time), place(1, Vec::new())]),
                ),
                el(
                    CUE_POINT,
                    &cat(&[uint(CUE_TIME, time + 500), place(3, line)]),
                ),
            ])
        };
        let cues = |first: u64| {
            el(
                CUES,
                &cat(&(0..4).map(|n| point(n, first)).collect::<Vec<_>>()),
            )
        };
        let first = (info.len() + tracks.len() + chapters.len() + cues(0).len()) as u64;
        let body = cat(&[info, tracks, chapters, cues(first), clusters.concat()]);
        let bytes = cat(&[el(EBML, &text(DOC_TYPE, "matroska")), el(SEGMENT, &body)]);
        let mut d = open_bytes(bytes.clone());
        assert!(
            (d.info().duration_secs - 30.5).abs() < 1e-9,
            "{}",
            d.info().duration_secs
        );
        let named: Vec<(f64, &str)> = d
            .info()
            .chapters
            .iter()
            .map(|c| (c.start_secs, &*c.title))
            .collect();
        assert_eq!(named, [(0.0, "Into it"), (20.0, "Later")]);
        d.seek(25.0).unwrap();
        let p = d.next_packet().unwrap().unwrap();
        assert_eq!((p.pts_secs, p.data[0]), (20.0, 2));
        let keys = d.key_index().unwrap();
        assert_eq!(keys.times, [0.0, 10.0, 20.0, 30.0]);
        let spoken: Vec<f64> = d.spoken().unwrap()(3).iter().map(|l| l.from).collect();
        assert_eq!(spoken, [0.5, 10.5, 20.5, 30.5]);
        let ahead = LinesWanted::Ahead {
            after: 5.0,
            until: 25.0,
            first: false,
        };
        let reader = Box::new(std::io::Cursor::new(bytes));
        let lines = d.line_index().unwrap().read(reader, 3, ahead).unwrap();
        let shown: Vec<f64> = lines.iter().map(|p| p.pts_secs).collect();
        assert_eq!(shown, [10.5, 20.5]);
    }

    /// A recording whose program was closed never got its length written.
    #[test]
    fn a_file_without_a_length_is_as_long_as_its_last_block() {
        let whole = film(40, 5000, 0, None);
        let d = open_bytes(whole.clone());
        assert_eq!(d.info().duration_secs, 39.0);
        // Cut off in the middle of its last picture.
        let mut segment_open = whole[..whole.len() - 3000].to_vec();
        let at = segment_open
            .windows(4)
            .position(|w| w == [0x18, 0x53, 0x80, 0x67])
            .unwrap()
            + 4;
        segment_open[at..at + 8].copy_from_slice(&[1, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF]);
        let d = open_bytes(segment_open);
        assert_eq!(d.info().duration_secs, 39.0);
        // Only its end is read for it.
        let (reader, read) = counting_reader(film(40, 1 << 20, 0, None));
        let d = MkvDemuxer::open_reader(Box::new(reader)).unwrap();
        assert_eq!(d.info().duration_secs, 39.0);
        assert!(read.load(Ordering::Relaxed) < 21 << 20);
    }

    /// WebVTT as ffmpeg stores it (`D_WEBVTT`): the name of the cue and its
    /// settings stand before the text, in the block itself.
    #[test]
    fn webm_cues_show_their_text_alone() {
        let track = |codec: &str| {
            let entry = [
                uint(TRACK_NUMBER, 2),
                uint(TRACK_TYPE, TRACK_TYPE_SUBTITLE),
                text(CODEC_ID, codec),
            ];
            el(TRACK_ENTRY, &cat(&entry))
        };
        let read = |codec: &str, block: &[u8]| {
            let tracks = [pcm_track(1, "A_PCM/INT/LIT", 16), track(codec)];
            let mut d = open_bytes(mkv_file(&tracks, &[simple_block(2, 0, block)]));
            d.select_subtitle_track(Some(2)).unwrap();
            let p = d.next_packet().unwrap().unwrap();
            crate::subs::decode_packet_styled(&SubtitleCodec::WebVtt, &p, None).unwrap()
        };
        let cue = read(
            "D_WEBVTT/SUBTITLES",
            b"12\nline:10% align:center\nHello\nthere",
        );
        assert_eq!(cue.cue.text, "Hello\nthere");
        assert_ne!(cue.placement, Default::default(), "its settings go along");
        assert_eq!(
            read("D_WEBVTT/CAPTIONS", b"\r\n\r\nHello").cue.text,
            "Hello"
        );
        // The older name holds the text alone.
        assert_eq!(read("S_TEXT/WEBVTT", b"12\n13").cue.text, "12\n13");
        assert_eq!(subtitle_codec("D_WEBVTT/METADATA"), None);
    }

    /// "Ordered chapters": the opening of a series is one file for all of its
    /// episodes, and the list names it among their own.
    #[test]
    fn a_chapter_in_another_file_is_no_place_in_this_one() {
        let elsewhere = |uuid: &[u8]| {
            let mut atom = uint(CHAPTER_TIME_START, 0);
            atom.extend(uint(CHAPTER_TIME_END, 90_000_000_000));
            atom.extend(el(CHAPTER_SEGMENT_UUID, uuid));
            atom.extend(el(CHAPTER_DISPLAY, &text(CHAP_STRING, "Opening")));
            el(CHAPTER_ATOM, &atom)
        };
        let edition = |uuid: &[u8]| {
            let atoms = [
                chapter(0, Some(105_000), "Prologue", false),
                elsewhere(uuid),
                chapter(105_000, None, "Part A", false),
            ];
            el(EDITION_ENTRY, &cat(&atoms))
        };
        let titles = |b: &[u8]| -> Vec<String> {
            let chapters = parse_chapters(b, Some(&[1; 16]));
            chapters.into_iter().map(|c| c.title).collect()
        };
        assert_eq!(titles(&edition(&[2; 16])), ["Prologue", "Part A"]);
        assert_eq!(titles(&edition(&[1; 16])).len(), 3, "it names this file");
    }

    #[test]
    fn cropped_lines_do_not_stretch_the_picture() {
        let track = |display: (u64, u64), crop: [u64; 4]| TrackEntry {
            width: 1920,
            height: 1080,
            display_width: Some(display.0),
            display_height: Some(display.1),
            crop,
            ..TrackEntry::default()
        };
        // The display size counts the crop (as the standard has it), or not.
        assert_eq!(track_sar(&track((1920, 800), [140, 140, 0, 0])), (1, 1));
        assert_eq!(track_sar(&track((1920, 1080), [140, 140, 0, 0])), (1, 1));
        assert_eq!(track_sar(&track((1440, 1080), [0, 0, 240, 240])), (1, 1));
        assert_eq!(track_sar(&track((1920, 800), [0; 4])), (27, 20));
        let mut video = uint(PIXEL_WIDTH, 1920);
        for (n, id) in PIXEL_CROP.into_iter().enumerate() {
            video.extend(uint(id, n as u64 + 1));
        }
        assert_eq!(parse_track_entry(&el(VIDEO, &video)).crop, [1, 2, 3, 4]);
    }

    #[test]
    fn a_name_tells_the_language_that_is_not_written() {
        let of_name = |n: &str| (n == "VFF").then_some("fre");
        let of = |bcp47, language, name| track_language(bcp47, language, name, of_name);
        assert_eq!(of(None, None, ""), "eng", "the default of the standard");
        assert_eq!(of(None, None, "Surround 5.1"), "eng");
        assert_eq!(of(None, None, "VFF"), "fre");
        assert_eq!(
            of(None, Some("eng"), "VFF"),
            "eng",
            "what is written counts"
        );
        assert_eq!(of(Some("und"), Some("eng"), "VFF"), "fre");
        assert_eq!(of(Some("und"), Some("eng"), "Stereo"), "");
        assert_eq!(of(Some("pt-BR"), Some("por"), "VFF"), "pt-BR");
        assert_eq!(of(Some(""), Some("ita"), ""), "ita");
    }
}
