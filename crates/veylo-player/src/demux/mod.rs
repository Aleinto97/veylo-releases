//! `demux` stage: pure-Rust container readers producing [`crate::Packet`]s.
//!
//! - [`mp4::Mp4Demuxer`]: ISO-BMFF (MP4 / MOV / M4A): progressive `moov` files
//!   and fragmented MP4 / CMAF (`moof`), including init + media segment pairs.
//! - [`mkv::MkvDemuxer`]: Matroska / WebM (EBML).
//! - [`ts::TsDemuxer`]: MPEG-2 Transport Stream (`.ts`, `.m2ts`).
//! - [`hls`] and [`dash`]: films in segments (`.m3u8`, `.mpd`), played by
//!   [`SegmentedDemuxer`].
//!
//! [`open_file`] picks the reader from the file's magic bytes, falling back to
//! the extension. [`open_url`] does the same over HTTP/HTTPS Range requests
//! ([`crate::io::HttpRangeReader`]), and [`open_source`] dispatches between
//! the two. Both readers list every audio and text subtitle track in
//! [`crate::MediaInfo`] and switch with [`Demuxer::select_audio_track`] /
//! [`Demuxer::select_subtitle_track`] (subtitles start disabled).
//!
//! Codec configuration conventions shared by both readers:
//! - H.264 / HEVC: `extra_data` is the raw `avcC` / `hvcC` record and packets
//!   are length-prefixed NAL units (`nal_length_size` bytes per prefix).
//! - MPEG-TS H.264 / HEVC: `extra_data` is empty, packets are Annex-B
//!   (`nal_length_size` 0) with in-band parameter sets.
//! - AV1 / VP9: `extra_data` is the raw `av1C` / `vpcC` record (MP4) or
//!   `CodecPrivate` (MKV); `nal_length_size` is 0 (not NAL based).
//! - AAC: `extra_data` is the AudioSpecificConfig.
//! - FLAC: `extra_data` is the 34-byte STREAMINFO block body.
//! - Opus: `extra_data` is an `OpusHead` structure (MP4 `dOps` is converted).

pub(crate) mod ahead;
pub mod dash;
pub mod dash_mpd;
pub mod dovi_probe;
pub mod dual;
pub mod flv;
mod forward;
pub mod hls;
pub mod keys;
mod loader;
pub mod mkv;
pub mod mp4;
mod packed;
mod quality;
mod segmented;
pub mod ts;
pub mod wav;

pub use dual::DualSourceDemuxer;
pub use loader::Reserve;
pub use quality::StreamHints;
pub use segmented::SegmentedDemuxer;

use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

use crate::io::http::{open_http_source, HttpSource};
use crate::io::{Cookies, HttpConfig, HttpStatsHandle};
use crate::{ChapterInfo, ColorSpace, Demuxer, PlayerError, ReadSeek, Result, TransferFunction};

/// Bytes in memory that others hold too, read like a file.
pub(crate) type Shared = std::io::Cursor<SharedBytes>;

pub(crate) struct SharedBytes(std::sync::Arc<Vec<u8>>);

impl AsRef<[u8]> for SharedBytes {
    fn as_ref(&self) -> &[u8] {
        &self.0
    }
}

pub(crate) fn shared(bytes: std::sync::Arc<Vec<u8>>) -> Shared {
    std::io::Cursor::new(SharedBytes(bytes))
}

/// `remaining` bytes of a source, at most `cap`. The minimum is taken in
/// 64 bits: a `remaining as usize` first would lose everything above 4 GiB
/// on a 32-bit device.
pub(crate) const fn capped_len(remaining: u64, cap: usize) -> usize {
    if remaining < cap as u64 {
        remaining as usize
    } else {
        cap
    }
}

// Checked by the compiler for the target it builds, so the 32-bit Android
// build proves it too (a test only runs on 64-bit hosts).
const _: () = {
    assert!(capped_len(1 << 32, 100) == 100);
    assert!(capped_len((1 << 32) + 5, 100) == 100);
    assert!(capped_len(7, 100) == 7);
};

/// Container formats recognised by [`open_file`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ContainerFormat {
    Mp4,
    Matroska,
    /// MPEG-2 Transport Stream (188-byte, or 192-byte BDAV packets).
    MpegTs,
    /// HLS playlist (`#EXTM3U`).
    Hls,
    /// RIFF/WAVE uncompressed PCM (`.wav`).
    Wav,
    /// Flash Video (`.flv`).
    Flv,
    /// MPEG-DASH VOD manifest (`.mpd`).
    Dash,
}

/// Bytes read to recognise a container.
const HEAD_LEN: usize = 512;

/// Top-level ISO-BMFF box types that may start an MP4/MOV file.
const MP4_START_BOXES: [&[u8; 4]; 8] = [
    b"ftyp", b"moov", b"mdat", b"free", b"skip", b"wide", b"pnot", b"styp",
];

const EBML_MAGIC: [u8; 4] = [0x1A, 0x45, 0xDF, 0xA3];

/// Guesses the container from the first bytes of a file.
pub fn detect_format(head: &[u8]) -> Option<ContainerFormat> {
    if head.len() >= 4 && head[..4] == EBML_MAGIC {
        return Some(ContainerFormat::Matroska);
    }
    if head.len() >= 8 && MP4_START_BOXES.iter().any(|b| &head[4..8] == *b) {
        return Some(ContainerFormat::Mp4);
    }
    if head.len() >= 12 && &head[0..4] == b"RIFF" && &head[8..12] == b"WAVE" {
        return Some(ContainerFormat::Wav);
    }
    if head.len() >= 4 && &head[0..4] == b"FLV\x01" {
        return Some(ContainerFormat::Flv);
    }
    if looks_like_hls(head) {
        return Some(ContainerFormat::Hls);
    }
    if looks_like_dash(head) {
        return Some(ContainerFormat::Dash);
    }
    if looks_like_ts(head) {
        return Some(ContainerFormat::MpegTs);
    }
    None
}

/// `#EXTM3U` at the start (after an optional BOM and whitespace).
pub(crate) fn looks_like_hls(head: &[u8]) -> bool {
    let h = head.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(head);
    let start = h
        .iter()
        .position(|b| !b.is_ascii_whitespace())
        .unwrap_or(h.len());
    h[start..].starts_with(b"#EXTM3U")
}

/// MPEG-DASH XML manifest (`<MPD` near the start, optionally after BOM / `<?xml`).
pub(crate) fn looks_like_dash(head: &[u8]) -> bool {
    let h = head.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(head);
    let Ok(s) = std::str::from_utf8(h) else {
        return false;
    };
    let trimmed = s.trim_start();
    trimmed.starts_with("<MPD")
        || (trimmed.starts_with("<?xml") && (trimmed.contains("<MPD") || trimmed.contains(":MPD")))
}

/// Sync bytes every 188 bytes (offsets 0, 188, 376), or at the distance of
/// one of the other [`ts::PACKET_LAYOUTS`].
fn looks_like_ts(head: &[u8]) -> bool {
    ts::PACKET_LAYOUTS.iter().any(|&(size, first)| {
        let at: Vec<usize> = (0..3)
            .map(|k| first + k * size)
            .take_while(|&i| i < head.len())
            .collect();
        at.len() >= 2 && at.iter().all(|&i| head[i] == ts::TS_SYNC_BYTE)
    })
}

fn format_from_extension(path: &Path) -> Option<ContainerFormat> {
    let ext = path.extension()?.to_str()?.to_ascii_lowercase();
    match ext.as_str() {
        "mp4" | "m4v" | "m4a" | "mov" | "3gp" | "3g2" | "qt" => Some(ContainerFormat::Mp4),
        "mkv" | "mka" | "webm" | "mk3d" => Some(ContainerFormat::Matroska),
        "ts" | "m2ts" | "mts" | "m2t" | "tsv" => Some(ContainerFormat::MpegTs),
        "m3u8" | "m3u" => Some(ContainerFormat::Hls),
        "wav" | "wave" => Some(ContainerFormat::Wav),
        "flv" | "f4v" => Some(ContainerFormat::Flv),
        "mpd" => Some(ContainerFormat::Dash),
        _ => None,
    }
}

/// Reads up to `buf.len()` bytes from the start of `r`.
fn read_head(r: &mut (impl Read + ?Sized), buf: &mut [u8]) -> Result<usize> {
    let mut n = 0;
    while n < buf.len() {
        let got = r.read(&mut buf[n..])?;
        if got == 0 {
            break;
        }
        n += got;
    }
    Ok(n)
}

/// Opens `path` with the matching demuxer.
pub fn open_file(path: &Path) -> Result<Box<dyn Demuxer>> {
    let mut head = [0u8; HEAD_LEN];
    let mut file = File::open(path)?;
    let n = read_head(&mut file, &mut head)?;
    drop(file);
    let format = detect_format(&head[..n])
        .or_else(|| format_from_extension(path))
        .ok_or_else(|| PlayerError::Demux(format!("unrecognised container: {}", path.display())))?;
    match format {
        ContainerFormat::Mp4 => Ok(Box::new(mp4::Mp4Demuxer::open(path)?)),
        ContainerFormat::Matroska => Ok(Box::new(mkv::MkvDemuxer::open(path)?)),
        ContainerFormat::MpegTs => Ok(Box::new(ts::TsDemuxer::open(path)?)),
        ContainerFormat::Hls => Ok(Box::new(hls::open_file(path)?)),
        ContainerFormat::Wav => Ok(Box::new(wav::WavDemuxer::open(path)?)),
        ContainerFormat::Flv => Ok(Box::new(flv::FlvDemuxer::open(path)?)),
        ContainerFormat::Dash => Ok(Box::new(dash::open_file(path)?)),
    }
}

/// Container of a byte source from its magic bytes (or `hint` when they
/// are inconclusive); the reader is left at the start.
fn sniff_format(
    reader: &mut dyn ReadSeek,
    hint: Option<ContainerFormat>,
    label: &str,
) -> Result<ContainerFormat> {
    let mut head = [0u8; HEAD_LEN];
    reader.seek(SeekFrom::Start(0))?;
    let n = read_head(reader, &mut head)?;
    reader.seek(SeekFrom::Start(0))?;
    detect_format(&head[..n])
        .or(hint)
        .ok_or_else(|| PlayerError::Demux(format!("unrecognised container from {label}")))
}

/// How the bytes of a source can be got at.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Access {
    /// Any of them, each at its own cost.
    Anywhere,
    /// From front to back alone (a server without byte ranges): what lies
    /// further on costs all that lies before it. With the length, where the
    /// server states one.
    FrontToBack(Option<u64>),
}

/// The length taken for a source whose length nobody states: its end shows
/// itself when it comes.
const ENDLESS: u64 = i64::MAX as u64;

/// A film that begins later than this, in seconds, was cut out of another or
/// carries a broadcaster's clock: its times are counted from its beginning.
const FAR_START_SECS: f64 = 5.0;

/// Whether a read failed because nothing is left.
fn is_eof(e: &PlayerError) -> bool {
    matches!(e, PlayerError::Io(io) if io.kind() == std::io::ErrorKind::UnexpectedEof)
}

/// The chapters of a film whose times are counted from `start` on.
fn chapters_from(mut chapters: Vec<ChapterInfo>, start: f64) -> Vec<ChapterInfo> {
    // (Those of a part that all lie before it count from its beginning.)
    if start <= 0.0 || chapters.iter().all(|c| c.start_secs < start) {
        return chapters;
    }
    for c in &mut chapters {
        c.start_secs -= start;
        c.end_secs = c.end_secs.map(|e| e - start);
    }
    let next: Vec<f64> = chapters.iter().skip(1).map(|c| c.start_secs).collect();
    let mut next = next.into_iter().map(Some).chain([None]);
    chapters.retain(|c| {
        let end = c.end_secs.or(next.next().flatten());
        end.is_none_or(|e| e > 0.0)
    });
    for c in &mut chapters {
        c.start_secs = c.start_secs.max(0.0);
    }
    chapters
}

impl Access {
    /// The length of `reader`, which is left at its start ([`ENDLESS`] when
    /// it is not known).
    fn length(self, reader: &mut dyn ReadSeek) -> std::io::Result<u64> {
        let len = match self {
            Self::Anywhere => reader.seek(SeekFrom::End(0))?,
            Self::FrontToBack(len) => len.unwrap_or(ENDLESS),
        };
        reader.seek(SeekFrom::Start(0))?;
        Ok(len)
    }
}

/// Opens a byte source as `format`.
fn open_format(
    reader: Box<dyn ReadSeek>,
    format: ContainerFormat,
    access: Access,
) -> Result<Box<dyn Demuxer>> {
    open_format_beside(reader, format, access, None)
}

/// The same for a film that is played from its beginning, whose index may be
/// read `beside` it meanwhile.
fn open_format_beside(
    reader: Box<dyn ReadSeek>,
    format: ContainerFormat,
    access: Access,
    beside: Option<mkv::Beside>,
) -> Result<Box<dyn Demuxer>> {
    // Without an index at its front such a source is sought by reading on.
    let sought = |d: Box<dyn Demuxer>| match access {
        Access::Anywhere => d,
        Access::FrontToBack(len) => Box::new(forward::Forward::new(d, len.is_some())),
    };
    match format {
        ContainerFormat::Mp4 => Ok(Box::new(mp4::Mp4Demuxer::open_with(reader, access)?)),
        ContainerFormat::Matroska => {
            let d = mkv::MkvDemuxer::open_from_the_start(reader, access, beside)?;
            Ok(if d.has_index() {
                Box::new(d)
            } else {
                sought(Box::new(d))
            })
        }
        ContainerFormat::MpegTs => {
            let d = ts::TsDemuxer::open_with(reader, access)?;
            Ok(sought(Box::new(d)))
        }
        ContainerFormat::Hls => Err(PlayerError::Demux(
            "HLS playlists must be opened from a URL or file path".into(),
        )),
        ContainerFormat::Wav => Ok(Box::new(wav::WavDemuxer::open_with(reader, access)?)),
        ContainerFormat::Flv => {
            let d = flv::FlvDemuxer::open_with(reader, access)?;
            Ok(sought(Box::new(d)))
        }
        ContainerFormat::Dash => Err(PlayerError::Demux(
            "DASH manifests must be opened from a URL or file path".into(),
        )),
    }
}

/// Opens a demuxer over any byte source, picking the container from its
/// magic bytes (or `hint` when they are inconclusive).
fn open_detected(
    mut reader: Box<dyn ReadSeek>,
    hint: Option<ContainerFormat>,
    label: &str,
) -> Result<Box<dyn Demuxer>> {
    let format = sniff_format(&mut *reader, hint, label)?;
    open_format(reader, format, Access::Anywhere)
}

/// Opens a demuxer over an arbitrary seekable byte source, detected by magic bytes.
pub fn open_reader(reader: Box<dyn ReadSeek>) -> Result<Box<dyn Demuxer>> {
    open_detected(reader, None, "stream")
}

/// Streams an `http://` / `https://` URL with Range requests, sending
/// `headers` (e.g. `Authorization`) on every request to its origin. The URL
/// and header values are never logged or included in errors.
///
/// HLS playlists (`.m3u8`, or a body starting with `#EXTM3U`) open as
/// [`hls::HlsDemuxer`] and DASH manifests (`.mpd`, or `<MPD`) as
/// [`dash::DashDemuxer`]; servers without byte-range support are read front
/// to back (see [`crate::io::http::SequentialHttpReader`]).
pub fn open_url(url: &str, headers: &[(String, String)]) -> Result<Box<dyn Demuxer>> {
    let config = HttpConfig {
        headers: headers.to_vec(),
        ..HttpConfig::default()
    };
    open_http(url, config).map(|(d, _)| d)
}

/// Opens an HTTP(S) URL with `config` (headers, caches, cancel token), and
/// the stats handle of its range reader when it streams through one. The
/// URL is requested once: a server without byte ranges is read from the
/// probe's own response, and a playlist found by its bytes is read from
/// there too; an unreachable server fails at once, without a second open.
pub(crate) fn open_http(
    url: &str,
    config: HttpConfig,
) -> Result<(Box<dyn Demuxer>, Option<HttpStatsHandle>)> {
    // (An add-on's link may say nothing of it, the address it leads to does.)
    let ending = |link: &str| {
        let at = veylo_base::url::Url::parse(link).ok()?;
        format_from_extension(Path::new(at.path()))
    };
    let hint = ending(url).or_else(|| config.start_at.as_deref().and_then(ending));
    if hint == Some(ContainerFormat::Hls) {
        return Ok((Box::new(hls::open_url(url, &config)?), None));
    }
    if hint == Some(ContainerFormat::Dash) {
        return Ok((Box::new(dash::open_url(url, &config)?), None));
    }
    // Configured credentials stay scoped to the link they were given for,
    // wherever its redirects lead.
    let origin =
        veylo_base::url::Url::parse(url).map_err(|_| PlayerError::Network("invalid URL".into()))?;
    let kept = config.clone();
    let goes_on = config.goes_on;
    match open_http_source(url, config)? {
        HttpSource::Ranged(mut reader) => {
            let stats = reader.stats_handle();
            let label = reader.label().to_string();
            let format = sniff_format(&mut reader, hint, &label)?;
            match format {
                ContainerFormat::Hls | ContainerFormat::Dash => {
                    // A manifest is small: read it from the reader.
                    let text = read_manifest(&mut reader, &label)?;
                    // Relative URIs resolve against where the redirects led.
                    let found = (reader.final_url(), reader.cookies());
                    drop(reader);
                    open_manifest(format, found, &origin, &kept, &text)
                }
                _ => {
                    let beside = goes_on.then(|| {
                        let (reader, notes) = stats.side_reader(false);
                        let expect = Box::new(move |bytes| notes.expect(bytes)) as Box<_>;
                        (Box::new(reader) as Box<dyn ReadSeek>, expect)
                    });
                    let film = open_format_beside(reader, format, Access::Anywhere, beside)?;
                    Ok((film, Some(stats)))
                }
            }
        }
        HttpSource::Sequential(mut reader) => {
            let label = reader.label().to_string();
            let mut head = [0u8; HEAD_LEN];
            let n = read_head(&mut reader, &mut head)?;
            let format = detect_format(&head[..n]).or(hint).ok_or_else(|| {
                PlayerError::Demux(format!("unrecognised container from {label}"))
            })?;
            reader.seek(SeekFrom::Start(0))?;
            match format {
                ContainerFormat::Hls | ContainerFormat::Dash => {
                    let text = read_manifest(&mut reader, &label)?;
                    let found = (reader.final_url(), reader.cookies());
                    drop(reader);
                    open_manifest(format, found, &origin, &kept, &text)
                }
                _ => {
                    let access = Access::FrontToBack(reader.content_length());
                    Ok((open_format(Box::new(reader), format, access)?, None))
                }
            }
        }
    }
}

/// Largest manifest read through [`open_http`].
const MAX_MANIFEST_BYTES: u64 = 16 << 20;

/// The whole (bounded) manifest text from the start of `reader`.
fn read_manifest(reader: &mut dyn ReadSeek, label: &str) -> Result<String> {
    let mut bytes = Vec::new();
    reader.seek(SeekFrom::Start(0))?;
    reader
        .take(MAX_MANIFEST_BYTES + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_MANIFEST_BYTES {
        return Err(PlayerError::Demux(format!(
            "manifest from {label} is too large"
        )));
    }
    manifest_text(bytes, MAX_MANIFEST_BYTES)
}

/// A playlist or manifest as text: inflated, when a server compresses it
/// unasked, and whatever alphabet its titles are in (only tags and URIs
/// matter).
fn manifest_text(bytes: Vec<u8>, limit: u64) -> Result<String> {
    let limit = usize::try_from(limit).unwrap_or(usize::MAX);
    let bytes = veylo_http::packed::Packed::from_kept(bytes).open(limit);
    let bytes =
        bytes.ok_or_else(|| PlayerError::Demux("a damaged or oversized playlist".into()))?;
    Ok(match String::from_utf8(bytes) {
        Ok(text) => text,
        Err(e) => String::from_utf8_lossy(e.as_bytes()).into_owned(),
    })
}

/// Opens an HLS playlist or DASH manifest already downloaded from `base`,
/// where the redirects of the link on `origin` ended, and whose servers set
/// `cookies`.
fn open_manifest(
    format: ContainerFormat,
    (base, cookies): (veylo_base::url::Url, Cookies),
    origin: &veylo_base::url::Url,
    config: &HttpConfig,
    text: &str,
) -> Result<(Box<dyn Demuxer>, Option<HttpStatsHandle>)> {
    let d = if format == ContainerFormat::Hls {
        hls::open_url_text(base, origin, cookies, config, text)?
    } else {
        dash::open_url_text(base, origin, cookies, config, text)?
    };
    Ok((Box::new(d), None))
}

fn has_scheme(source: &str, scheme: &str) -> bool {
    source
        .get(..scheme.len())
        .is_some_and(|p| p.eq_ignore_ascii_case(scheme))
}

/// Opens a URL (`http://`, `https://`, `file://`) or a local path.
/// `headers` only apply to HTTP sources.
pub fn open_source(source: &str, headers: &[(String, String)]) -> Result<Box<dyn Demuxer>> {
    if has_scheme(source, "http://") || has_scheme(source, "https://") {
        return open_url(source, headers);
    }
    open_file(&local_path(source)?)
}

/// The file a `file://` URL or a plain path names.
pub(crate) fn local_path(source: &str) -> Result<PathBuf> {
    if !has_scheme(source, "file://") {
        return Ok(PathBuf::from(source));
    }
    veylo_base::url::Url::parse(source)
        .ok()
        .filter(|u| {
            u.host_str()
                .is_none_or(|h| h.eq_ignore_ascii_case("localhost"))
        })
        .and_then(|u| u.to_file_path())
        .ok_or_else(|| PlayerError::Demux("invalid file:// URL".into()))
}

/// Matrix coefficients code point (H.273) to the colour spaces we render.
pub(crate) fn h273_matrix(v: u64) -> Option<ColorSpace> {
    match v {
        1 => Some(ColorSpace::Bt709),
        5 | 6 => Some(ColorSpace::Bt601),
        9 | 10 => Some(ColorSpace::Bt2020),
        _ => None,
    }
}

/// Transfer characteristics code point (H.273) to a transfer function.
pub(crate) fn h273_transfer(v: u64) -> Option<TransferFunction> {
    match v {
        16 => Some(TransferFunction::Pq),
        18 => Some(TransferFunction::Hlg),
        1 | 6 | 14 | 15 => Some(TransferFunction::Sdr),
        _ => None,
    }
}

/// Dolby Vision profile from a `dvcC` / `dvvC` / `dvwC` record body
/// (`dv_version_major`, `dv_version_minor`, then 7 bits of profile).
pub(crate) fn dovi_profile(record: &[u8]) -> Option<u8> {
    record.get(2).map(|b| (b >> 1) & 0x7F)
}

/// What the base layer is without Dolby Vision, from the same record body
/// (`dv_bl_signal_compatibility_id`, the four bits after the layers).
pub(crate) fn dovi_base(record: &[u8]) -> Option<u8> {
    record.get(4).map(|b| b >> 4)
}

/// Video codec and Dolby Vision profile of one RFC 6381 codec string
/// naming a Dolby Vision sample entry (`dvh1.05.06`: profile 5, level 6;
/// `dav1.10.09`; `dvav.09.05`). Dolby Vision plays through its base layer,
/// so `dvh1`/`dvhe` are HEVC, `dav1` is AV1 and `dva1`/`dvav` are H.264.
/// The profile is `None` when the string has no (valid) profile field.
/// `None` for any other codec string. A `/db1p`-style compatibility brand
/// (HLS `SUPPLEMENTAL-CODECS`) after the string is ignored.
pub(crate) fn dovi_codec(codec: &str) -> Option<(crate::VideoCodec, Option<u8>)> {
    let codec = codec.trim();
    let codec = codec.split_once('/').map_or(codec, |(c, _)| c);
    let mut parts = codec.split('.');
    let fourcc = parts.next()?.to_ascii_lowercase();
    let base = match fourcc.as_str() {
        "dvh1" | "dvhe" => crate::VideoCodec::Hevc,
        "dav1" => crate::VideoCodec::Av1,
        "dva1" | "dvav" => crate::VideoCodec::H264,
        _ => return None,
    };
    let profile = parts
        .next()
        .and_then(|p| p.parse::<u8>().ok())
        .filter(|&p| p < 0x80);
    Some((base, profile))
}

/// Reduced `(num, den)`; `(1, 1)` when either side is zero.
pub(crate) fn reduce_ratio(num: u64, den: u64) -> (u32, u32) {
    fn gcd(a: u64, b: u64) -> u64 {
        if b == 0 {
            a
        } else {
            gcd(b, a % b)
        }
    }
    if num == 0 || den == 0 {
        return (1, 1);
    }
    let g = gcd(num, den);
    let (mut n, mut d) = (num / g, den / g);
    while n > u64::from(u32::MAX) || d > u64::from(u32::MAX) {
        n >>= 1;
        d >>= 1;
    }
    (n.max(1) as u32, d.max(1) as u32)
}

/// NAL length prefix size from an `avcC` record: 4 without one, 0 (start
/// codes) where Annex B parameter sets stand in its place.
pub(crate) fn avcc_nal_length_size(avcc: &[u8]) -> u8 {
    record_length_size(avcc, 4)
}

/// NAL length prefix size from an `hvcC` record, likewise.
pub(crate) fn hvcc_nal_length_size(hvcc: &[u8]) -> u8 {
    record_length_size(hvcc, 21)
}

fn record_length_size(record: &[u8], at: usize) -> u8 {
    if crate::bitstream::looks_like_annexb(record) {
        return 0;
    }
    record.get(at).map_or(4, |b| (b & 0x03) + 1)
}

/// Parsed FLAC STREAMINFO essentials.
pub(crate) struct FlacStreamInfo {
    /// The raw 34-byte block body.
    pub body: Vec<u8>,
    pub sample_rate: u32,
    pub channels: u16,
}

/// Finds STREAMINFO in a sequence of FLAC metadata blocks (optionally
/// preceded by the `fLaC` marker).
pub(crate) fn flac_streaminfo(mut blocks: &[u8]) -> Option<FlacStreamInfo> {
    if blocks.starts_with(b"fLaC") {
        blocks = &blocks[4..];
    }
    while blocks.len() >= 4 {
        let kind = blocks[0] & 0x7F;
        let last = blocks[0] & 0x80 != 0;
        let len = u32::from_be_bytes([0, blocks[1], blocks[2], blocks[3]]) as usize;
        let body = blocks.get(4..4 + len)?;
        if kind == 0 {
            if body.len() < 34 {
                return None;
            }
            let sample_rate = (u32::from(body[10]) << 12)
                | (u32::from(body[11]) << 4)
                | (u32::from(body[12]) >> 4);
            let channels = u16::from((body[12] >> 1) & 0x07) + 1;
            return Some(FlacStreamInfo {
                body: body[..34].to_vec(),
                sample_rate,
                channels,
            });
        }
        if last {
            break;
        }
        blocks = &blocks[4 + len..];
    }
    None
}

/// Sample rate and channel count from an AAC AudioSpecificConfig.
pub(crate) fn aac_config_rate_channels(asc: &[u8]) -> Option<(u32, u16)> {
    const RATES: [u32; 13] = [
        96000, 88200, 64000, 48000, 44100, 32000, 24000, 22050, 16000, 12000, 11025, 8000, 7350,
    ];
    if asc.len() < 2 {
        return None;
    }
    let bits = u64::from_be_bytes({
        let mut b = [0u8; 8];
        let n = asc.len().min(8);
        b[..n].copy_from_slice(&asc[..n]);
        b
    });
    let mut pos = 0u32;
    let mut take = |n: u32| {
        let v = (bits >> (64 - pos - n)) & ((1u64 << n) - 1);
        pos += n;
        v as u32
    };
    let mut object_type = take(5);
    if object_type == 31 {
        object_type = 32 + take(6);
    }
    let _ = object_type;
    let index = take(4);
    let rate = if index == 15 {
        take(24)
    } else {
        *RATES.get(index as usize)?
    };
    // (The number of a layout, not of its channels, from 7 on; 0 leaves them to the stream.)
    let channels = match take(4) as u16 {
        7 | 12 | 14 => 8,
        11 => 7,
        13 => 24,
        n @ 0..=6 => n,
        _ => 0,
    };
    Some((rate, channels))
}

/// Builds an AAC AudioSpecificConfig for containers that only name the profile.
pub(crate) fn make_aac_config(object_type: u8, sample_rate: u32, channels: u16) -> Vec<u8> {
    const RATES: [u32; 13] = [
        96000, 88200, 64000, 48000, 44100, 32000, 24000, 22050, 16000, 12000, 11025, 8000, 7350,
    ];
    let index = RATES.iter().position(|&r| r == sample_rate).unwrap_or(4) as u16;
    let v: u16 = (u16::from(object_type & 0x1F) << 11) | (index << 7) | ((channels & 0x0F) << 3);
    v.to_be_bytes().to_vec()
}

#[cfg(test)]
pub(crate) mod test_util {
    use super::{Demuxer, ReadSeek};
    use crate::{Result, TrackKind};
    use std::io::{Cursor, Read, Seek, SeekFrom};
    use std::path::{Path, PathBuf};
    use std::process::Command;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::Arc;

    /// Bytes of which one read, once, at or after `at` fails; then it works
    /// again. They come in small pieces, as from a network.
    pub(crate) struct FailsOnce {
        inner: Cursor<Vec<u8>>,
        at: Arc<AtomicU64>,
    }

    impl FailsOnce {
        pub fn new(bytes: Vec<u8>, at: Arc<AtomicU64>) -> Self {
            let inner = Cursor::new(bytes);
            Self { inner, at }
        }
    }

    impl Read for FailsOnce {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            if self.inner.position() >= self.at.load(Ordering::Relaxed) {
                self.at.store(u64::MAX, Ordering::Relaxed);
                return Err(std::io::Error::other("connection lost"));
            }
            let n = buf.len().min(188);
            self.inner.read(&mut buf[..n])
        }
    }

    impl Seek for FailsOnce {
        fn seek(&mut self, to: SeekFrom) -> std::io::Result<u64> {
            self.inner.seek(to)
        }
    }

    /// A film's pictures as a container describes them.
    pub(crate) fn some_video() -> crate::VideoTrackInfo {
        crate::VideoTrackInfo {
            track_id: 1,
            codec: crate::VideoCodec::H264,
            width: 1920,
            height: 1080,
            fps: 25.0,
            timescale: 1000,
            duration_secs: 0.0,
            extra_data: Vec::new(),
            nal_length_size: 4,
            color_space: None,
            color_range: None,
            transfer: None,
            hdr_metadata: Default::default(),
            sar: (1, 1),
            rotation_deg: 0,
            dolby_vision_profile: None,
            dolby_vision_base: None,
        }
    }

    /// A read that gives way to a command fails once, and the same demuxer is
    /// then asked to seek and go on: wherever that happens in `bytes` (all
    /// over them, and at each of `cuts`), no picture may be missing from
    /// there to the end.
    pub(crate) fn goes_on_after_a_failed_read<D: Demuxer>(
        bytes: &[u8],
        cuts: &[u64],
        open: impl Fn(Box<dyn ReadSeek>) -> Result<D>,
    ) {
        let start = |at: &Arc<AtomicU64>| {
            open(Box::new(FailsOnce::new(bytes.to_vec(), at.clone()))).unwrap()
        };
        let video = |d: &mut D| -> Result<Option<f64>> {
            loop {
                match d.next_packet()? {
                    Some(p) if p.kind == TrackKind::Video => return Ok(Some(p.pts_secs)),
                    Some(_) => {}
                    None => return Ok(None),
                }
            }
        };
        let never = Arc::new(AtomicU64::new(u64::MAX));
        let mut d = start(&never);
        let mut all = Vec::new();
        while let Some(t) = video(&mut d).unwrap() {
            all.push(t);
        }
        assert!(all.len() > 20);
        let mut failed = 0;
        let spread = (1..60).map(|i| bytes.len() as u64 * i / 60);
        for cut in spread.chain(cuts.iter().copied()) {
            let at = never.clone();
            let mut d = start(&at);
            at.store(cut, Ordering::Relaxed);
            let mut last = all[0];
            loop {
                match video(&mut d) {
                    Ok(Some(t)) => last = t,
                    Ok(None) => break,
                    Err(_) => {
                        failed += 1;
                        d.seek(last).unwrap();
                        let mut rest = Vec::new();
                        while let Some(t) = video(&mut d).unwrap() {
                            rest.push(t);
                        }
                        for t in all.iter().filter(|t| **t >= last) {
                            assert!(
                                rest.contains(t),
                                "cut at {cut}: {t} after {last} is missing"
                            );
                        }
                        break;
                    }
                }
            }
            at.store(u64::MAX, Ordering::Relaxed);
        }
        assert!(failed > 10, "{failed} reads failed");
    }

    /// This test run's own temp directory. Those of runs that are over go first:
    /// what the tests make adds up to gigabytes.
    pub fn sample_root() -> PathBuf {
        const NAME: &str = "veylo-demux-test-";
        static ROOT: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();
        let make = || {
            let temp = std::env::temp_dir();
            let running = Path::new("/proc");
            // (Only Linux tells here whether a process is still there.)
            let known = running.join(std::process::id().to_string()).exists();
            let entries = std::fs::read_dir(&temp).into_iter().flatten().flatten();
            for entry in entries.filter(|_| known) {
                let name = entry.file_name();
                let of = name.to_str().and_then(|n| n.strip_prefix(NAME));
                let over = of
                    .and_then(|n| n.parse::<u32>().ok())
                    .is_some_and(|pid| !running.join(pid.to_string()).exists());
                if over {
                    let _ = std::fs::remove_dir_all(entry.path());
                }
            }
            let own = temp.join(format!("{NAME}{}", std::process::id()));
            let _ = std::fs::create_dir_all(&own);
            own
        };
        ROOT.get_or_init(make).clone()
    }

    /// Creates `name` (unique per test) in [`sample_root`] with ffmpeg, or
    /// returns `None` when ffmpeg (or the needed encoder) is unavailable.
    pub fn ffmpeg_sample(name: &str, args: &[&str]) -> Option<PathBuf> {
        let out = sample_root().join(name);
        let status = Command::new("ffmpeg")
            .args(["-hide_banner", "-loglevel", "error", "-y"])
            .args(args)
            .arg(&out)
            .status()
            .ok()?;
        if !status.success() || !out.exists() {
            eprintln!("ffmpeg could not produce {name}; skipping");
            return None;
        }
        Some(out)
    }

    /// Standard 2 s 160x120 25 fps H.264 (GOP 10, B-frames) + 48 kHz AAC input args.
    pub fn h264_aac_args() -> Vec<&'static str> {
        vec![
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
            "-g",
            "10",
            "-keyint_min",
            "10",
            "-sc_threshold",
            "0",
            "-bf",
            "2",
            "-pix_fmt",
            "yuv420p",
            "-c:a",
            "aac",
            "-ac",
            "2",
            "-shortest",
        ]
    }

    /// A byte source over `bytes`, and how many of them were read from it.
    pub fn counting_reader(bytes: Vec<u8>) -> (Counting, Arc<AtomicU64>) {
        let read = Arc::new(AtomicU64::new(0));
        (Counting(Cursor::new(bytes), read.clone()), read)
    }

    pub struct Counting(Cursor<Vec<u8>>, Arc<AtomicU64>);

    impl Read for Counting {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            let n = self.0.read(buf)?;
            self.1.fetch_add(n as u64, Ordering::Relaxed);
            Ok(n)
        }
    }

    impl Seek for Counting {
        fn seek(&mut self, to: SeekFrom) -> std::io::Result<u64> {
            self.0.seek(to)
        }
    }

    pub fn remove(path: &Path) {
        let _ = std::fs::remove_file(path);
    }

    /// Writes `contents` to `name` in [`sample_root`].
    pub fn write_temp(name: &str, contents: &str) -> Option<PathBuf> {
        let out = sample_root().join(name);
        std::fs::write(&out, contents).ok()?;
        Some(out)
    }
}

#[cfg(test)]
mod tests {
    use super::test_util::{ffmpeg_sample, remove, write_temp};
    use super::*;
    use crate::{Line, TrackKind};

    /// Two languages in one file: which lines come, and when they are shown.
    #[test]
    fn two_subtitle_tracks_come_side_by_side_and_their_times_are_known() {
        let line = |n: u8, from: &str, to: &str, text: &str| {
            format!("{n}\n00:00:0{from} --> 00:00:0{to}\n{text}\n\n")
        };
        let ita = line(1, "0,400", "0,900", "Ciao") + &line(2, "1,200", "1,600", "Addio");
        let eng = line(1, "0,500", "1,000", "Hello");
        let (Some(ita), Some(eng)) = (write_temp("ita.srt", &ita), write_temp("eng.srt", &eng))
        else {
            return;
        };
        let (ita_at, eng_at) = (ita.to_string_lossy(), eng.to_string_lossy());
        for (name, codec) in [("two_subs.mkv", "srt"), ("two_subs.mp4", "mov_text")] {
            let video = [
                "-f",
                "lavfi",
                "-i",
                "testsrc=size=160x120:rate=25:duration=2",
            ];
            let texts = [
                "-i", &ita_at, "-i", &eng_at, "-map", "0", "-map", "1", "-map", "2",
            ];
            let how = [
                "-c:v", "libx264", "-g", "10", "-pix_fmt", "yuv420p", "-c:s", codec,
            ];
            let Some(path) = ffmpeg_sample(name, &[&video[..], &texts, &how].concat()) else {
                return;
            };
            let mut d = open_file(&path).unwrap();
            let ids: Vec<u32> = (d.info().subtitle_tracks.iter().map(|t| t.track_id)).collect();
            let lines = d.spoken().expect("the file lists them");
            let near = |lines: &[Line], want: &[(f64, f64)]| {
                assert_eq!(lines.len(), want.len(), "{name}: {lines:?}");
                for (l, w) in lines.iter().zip(want) {
                    let off = (l.from - w.0).abs().max((l.to - w.1).abs());
                    assert!(off < 0.002, "{name}: {lines:?}");
                }
            };
            near(&lines(ids[0]), &[(0.4, 0.9), (1.2, 1.6)]);
            near(&lines(ids[1]), &[(0.5, 1.0)]);
            assert!(lines(99).is_empty());

            let read = |d: &mut Box<dyn Demuxer>| -> Vec<u32> {
                d.seek(0.0).unwrap();
                let all = std::iter::from_fn(|| d.next_packet().unwrap());
                let subs = all.filter(|p| p.kind == TrackKind::Subtitle);
                subs.map(|p| p.track_id).collect()
            };
            assert!(read(&mut d).is_empty(), "{name}");
            d.subtitles_beside(Some(ids[1])).unwrap();
            assert_eq!(read(&mut d), [ids[1]], "{name}: with none chosen");
            d.select_subtitle_track(Some(ids[0])).unwrap();
            assert_eq!(read(&mut d), [ids[0], ids[1], ids[0]], "{name}");
            d.subtitles_beside(Some(ids[0])).unwrap();
            assert_eq!(read(&mut d), [ids[0]; 2], "{name}: the same one, once");
            d.subtitles_beside(None).unwrap();
            assert_eq!(read(&mut d), [ids[0]; 2], "{name}: the chosen one stays");
            assert!(d.subtitles_beside(Some(99)).is_err());
            remove(&path);
        }
        remove(&ita);
        remove(&eng);
    }

    #[test]
    fn dolby_vision_codec_strings() {
        use crate::VideoCodec::{Av1, Hevc, H264};
        assert_eq!(dovi_codec("dvh1.05.06"), Some((Hevc, Some(5))));
        assert_eq!(dovi_codec(" DVHE.08.07 "), Some((Hevc, Some(8))));
        assert_eq!(dovi_codec("dvh1.08.07/db4h"), Some((Hevc, Some(8))));
        assert_eq!(dovi_codec("dav1.10.09"), Some((Av1, Some(10))));
        assert_eq!(dovi_codec("dvav.09.05"), Some((H264, Some(9))));
        assert_eq!(dovi_codec("dva1"), Some((H264, None)));
        assert_eq!(dovi_codec("dvh1.xx.06"), Some((Hevc, None)));
        assert_eq!(dovi_codec("hvc1.2.4.L153.b0"), None);
        assert_eq!(dovi_codec("av01.0.08M.10"), None);
        assert_eq!(dovi_codec(""), None);
    }

    #[test]
    fn detects_magic() {
        assert_eq!(
            detect_format(&[0, 0, 0, 0x20, b'f', b't', b'y', b'p']),
            Some(ContainerFormat::Mp4)
        );
        assert_eq!(
            detect_format(&[0x1A, 0x45, 0xDF, 0xA3, 0x01]),
            Some(ContainerFormat::Matroska)
        );
        assert_eq!(detect_format(b"RIFF....WAVE"), Some(ContainerFormat::Wav));
        assert_eq!(
            format_from_extension(Path::new("a/b.WebM")),
            Some(ContainerFormat::Matroska)
        );
        assert_eq!(
            format_from_extension(Path::new("x.m4a")),
            Some(ContainerFormat::Mp4)
        );
    }

    #[test]
    fn detects_ts_and_hls() {
        let mut ts = vec![0u8; 512];
        for i in [0, 188, 376] {
            ts[i] = 0x47;
        }
        assert_eq!(detect_format(&ts), Some(ContainerFormat::MpegTs));
        let mut m2ts = vec![0u8; 512];
        for i in [4, 196, 388] {
            m2ts[i] = 0x47;
        }
        assert_eq!(detect_format(&m2ts), Some(ContainerFormat::MpegTs));
        ts[188] = 0;
        assert_eq!(detect_format(&ts), None);
        assert_eq!(detect_format(&[0x47]), None);
        assert_eq!(
            detect_format(b"#EXTM3U\n#EXT-X-VERSION:3"),
            Some(ContainerFormat::Hls)
        );
        assert_eq!(
            detect_format(b"\xEF\xBB\xBF\r\n#EXTM3U\n"),
            Some(ContainerFormat::Hls)
        );
        assert_eq!(detect_format(b"#EXTINF"), None);
        for (name, f) in [
            ("a.ts", ContainerFormat::MpegTs),
            ("b.M2TS", ContainerFormat::MpegTs),
            ("c.mts", ContainerFormat::MpegTs),
            ("d.m3u8", ContainerFormat::Hls),
        ] {
            assert_eq!(format_from_extension(Path::new(name)), Some(f), "{name}");
        }
        assert!(open_reader(Box::new(std::io::Cursor::new(b"#EXTM3U\n".to_vec()))).is_err());
    }

    #[test]
    fn aac_config_roundtrip() {
        let asc = make_aac_config(2, 48000, 2);
        assert_eq!(asc, vec![0x11, 0x90]);
        assert_eq!(aac_config_rate_channels(&asc), Some((48000, 2)));
    }

    #[test]
    fn nal_length_sizes() {
        assert_eq!(avcc_nal_length_size(&[1, 0x64, 0, 0x1F, 0xFF]), 4);
        assert_eq!(avcc_nal_length_size(&[1, 0x64, 0, 0x1F, 0xFD]), 2);
        assert_eq!(avcc_nal_length_size(&[]), 4);
        // Annex B parameter sets, as some Matroska files have them.
        assert_eq!(avcc_nal_length_size(&[0, 0, 0, 1, 0x67, 0x64]), 0);
        assert_eq!(
            hvcc_nal_length_size(&[&[0, 0, 1, 0x40][..], &[9; 30]].concat()),
            0
        );
        let mut hvcc = [0u8; 23];
        hvcc[21] = 0x0F;
        assert_eq!(hvcc_nal_length_size(&hvcc), 4);
    }
}

#[cfg(test)]
mod http_tests {
    use super::test_util::{ffmpeg_sample, remove, write_temp};
    use super::*;
    use crate::io::test_server::{ServerOptions, TestServer};
    use crate::io::HttpRangeReader;
    use crate::{AudioCodec, Packet, SubtitleCodec, TrackKind, VideoCodec};

    use std::sync::atomic::Ordering;

    const SRT: &str = "1\n00:00:00,500 --> 00:00:01,000\nHello\n\n\
                       2\n00:00:01,200 --> 00:00:01,800\nWorld\n";

    /// 2 s H.264 video, two AAC tracks (stereo "eng", mono "ita") and one
    /// text subtitle track ("eng", "English") encoded with `sub_codec`.
    fn multi_track_sample(name: &str, sub_codec: &str) -> Option<PathBuf> {
        let srt = write_temp(&format!("{name}.srt"), SRT)?;
        let srt = srt.to_str()?.to_string();
        let args = [
            "-f",
            "lavfi",
            "-i",
            "testsrc=size=160x120:rate=25:duration=2",
            "-f",
            "lavfi",
            "-i",
            "sine=frequency=440:sample_rate=48000:duration=2",
            "-f",
            "lavfi",
            "-i",
            "sine=frequency=880:sample_rate=48000:duration=2",
            "-i",
            &srt,
            "-map",
            "0:v",
            "-map",
            "1:a",
            "-map",
            "2:a",
            "-map",
            "3:s",
            "-c:v",
            "libx264",
            "-g",
            "10",
            "-keyint_min",
            "10",
            "-sc_threshold",
            "0",
            "-bf",
            "2",
            "-pix_fmt",
            "yuv420p",
            "-c:a",
            "aac",
            "-ac:a:0",
            "2",
            "-ac:a:1",
            "1",
            "-c:s",
            sub_codec,
            "-metadata:s:a:0",
            "language=eng",
            "-metadata:s:a:1",
            "language=ita",
            "-metadata:s:s:0",
            "language=eng",
            "-metadata:s:s:0",
            "title=English",
        ];
        let out = ffmpeg_sample(name, &args);
        remove(Path::new(&srt));
        out
    }

    fn collect(d: &mut dyn Demuxer) -> Vec<Packet> {
        let mut out = Vec::new();
        while let Some(p) = d.next_packet().unwrap() {
            out.push(p);
        }
        out
    }

    fn subtitle_text(codec: &SubtitleCodec, data: &[u8]) -> String {
        match codec {
            SubtitleCodec::Tx3g => {
                let len = usize::from(u16::from_be_bytes([data[0], data[1]]));
                String::from_utf8_lossy(&data[2..2 + len]).into_owned()
            }
            _ => String::from_utf8_lossy(data).into_owned(),
        }
    }

    /// Track discovery, selection and subtitle packets, shared by MP4 and MKV.
    /// `cue_kept_after_seek`: whether a cue that started before the seek
    /// point (and is still on screen) is delivered. MP4 sample tables allow
    /// it; in Matroska the cue lives in an earlier cluster.
    fn check_multi_track(d: &mut dyn Demuxer, sub_codec: SubtitleCodec, cue_kept_after_seek: bool) {
        let info = d.info().clone();
        let v = info.video.as_ref().expect("video");
        assert_eq!(v.codec, VideoCodec::H264);
        assert_eq!((v.width, v.height), (160, 120));
        assert_eq!(info.audio_tracks.len(), 2, "{:?}", info.audio_tracks);
        let (a0, a1) = (&info.audio_tracks[0], &info.audio_tracks[1]);
        assert_ne!(a0.track_id, a1.track_id);
        assert_eq!((a0.codec.clone(), a0.channels), (AudioCodec::Aac, 2));
        assert_eq!((a1.codec.clone(), a1.channels), (AudioCodec::Aac, 1));
        assert_eq!(info.audio.as_ref(), Some(a0), "first track active");
        assert_eq!(info.subtitle_tracks.len(), 1);
        let s = &info.subtitle_tracks[0];
        assert_eq!(s.codec, sub_codec);
        assert_eq!(s.lang, "eng");

        // Subtitles start disabled; only the active audio track is emitted.
        let all = collect(d);
        assert!(all.iter().all(|p| p.kind != TrackKind::Subtitle));
        assert_eq!(
            all.iter().filter(|p| p.kind == TrackKind::Video).count(),
            50
        );
        let audio: Vec<&Packet> = all.iter().filter(|p| p.kind == TrackKind::Audio).collect();
        assert!(audio.len() > 80, "audio packets {}", audio.len());
        assert!(audio.iter().all(|p| p.track_id == a0.track_id));

        // Enable subtitles: cues arrive in time order with their durations.
        d.select_subtitle_track(Some(s.track_id)).unwrap();
        d.seek(0.0).unwrap();
        let all = collect(d);
        let subs: Vec<&Packet> = all
            .iter()
            .filter(|p| p.kind == TrackKind::Subtitle)
            .collect();
        assert_eq!(subs.len(), 2, "{subs:?}");
        let expect = [("Hello", 0.5, 0.5), ("World", 1.2, 0.6)];
        for (p, (text, start, dur)) in subs.iter().zip(expect) {
            assert_eq!(p.track_id, s.track_id);
            assert_eq!(subtitle_text(&sub_codec, &p.data), text);
            assert!(
                (p.pts_secs - start).abs() < 0.01,
                "{text} at {}",
                p.pts_secs
            );
            assert!(
                (p.duration_secs - dur).abs() < 0.01,
                "{text} lasts {}",
                p.duration_secs
            );
        }
        // Each cue sits among video/audio packets of similar time.
        let hello = all
            .iter()
            .position(|p| p.kind == TrackKind::Subtitle)
            .unwrap();
        assert!(hello > 0 && all[hello - 1].dts_secs <= 0.5 + 0.05);

        // Switch audio after a seek: only the new track's packets follow.
        d.seek(1.0).unwrap();
        d.select_audio_track(a1.track_id).unwrap();
        assert_eq!(d.info().audio.as_ref(), Some(a1));
        let rest = collect(d);
        let first_video = rest.iter().find(|p| p.kind == TrackKind::Video).unwrap();
        assert!(first_video.is_keyframe && (first_video.pts_secs - 0.8).abs() < 1e-3);
        let audio: Vec<&Packet> = rest.iter().filter(|p| p.kind == TrackKind::Audio).collect();
        assert!(audio.len() > 20, "audio after switch {}", audio.len());
        assert!(audio.iter().all(|p| p.track_id == a1.track_id));
        assert!(
            audio[0].pts_secs > 0.7,
            "audio resumes at {}",
            audio[0].pts_secs
        );
        let expect_cues: &[&str] = if cue_kept_after_seek {
            &["Hello", "World"]
        } else {
            &["World"]
        };
        assert_eq!(
            rest.iter()
                .filter(|p| p.kind == TrackKind::Subtitle)
                .map(|p| subtitle_text(&sub_codec, &p.data))
                .collect::<Vec<_>>(),
            expect_cues
        );

        // Unknown ids are rejected; disabling subtitles stops them.
        assert!(d.select_audio_track(9999).is_err());
        assert!(d.select_subtitle_track(Some(9999)).is_err());
        assert_eq!(d.info().audio.as_ref(), Some(a1));
        d.select_subtitle_track(None).unwrap();
        d.seek(0.0).unwrap();
        assert!(collect(d).iter().all(|p| p.kind != TrackKind::Subtitle));
    }

    fn serve_and_check(name: &str, sub_codec: &str, expect: SubtitleCodec, cue_kept: bool) {
        let Some(path) = multi_track_sample(name, sub_codec) else {
            return;
        };
        let bytes = std::fs::read(&path).unwrap();
        let route = format!("/{name}");
        let opts = ServerOptions {
            required_header: Some(("x-test-auth".into(), "abc".into())),
            ..ServerOptions::default()
        };
        let server = TestServer::start(vec![(route.as_str(), bytes.clone())], opts);
        let url = server.url(&format!("{route}?sig=PRIVATE"));
        let headers = vec![("X-Test-Auth".to_string(), "abc".to_string())];

        let e = open_source(&url, &[]).err().expect("header required");
        assert!(!e.to_string().contains("PRIVATE"), "{e}");

        let mut http = open_source(&url, &headers).expect("open over http");
        let mut local = open_source(path.to_str().unwrap(), &[]).expect("open local");
        assert_eq!(http.info(), local.info());
        assert_eq!(collect(&mut *http), collect(&mut *local), "same packets");
        http.seek(0.0).unwrap();
        check_multi_track(&mut *http, expect.clone(), cue_kept);

        // Small blocks: the probe and playback go through many cached ranges.
        let cfg = HttpConfig {
            headers: headers.clone(),
            block_size: 4096,
            max_cached_blocks: 32,
            ..HttpConfig::default()
        };
        let gets = server.state.gets.load(Ordering::SeqCst);
        let reader = HttpRangeReader::open(&url, cfg).unwrap();
        let blocks = reader.content_length().div_ceil(4096) as usize;
        let mut small = open_reader(Box::new(reader)).expect("open small-block stream");
        let open_gets = server.state.gets.load(Ordering::SeqCst) - gets;
        assert!(open_gets <= 6, "{open_gets} GETs to open {name}");
        local.seek(0.0).unwrap();
        assert_eq!(collect(&mut *small), collect(&mut *local));
        let total = server.state.gets.load(Ordering::SeqCst) - gets;
        assert!(
            total < blocks / 2,
            "{total} GETs for {blocks} blocks: read-ahead and cache"
        );
        small.seek(0.0).unwrap();
        check_multi_track(&mut *small, expect, cue_kept);
        remove(&path);
    }

    #[test]
    fn http_mp4_moov_at_end_multi_track() {
        let Some(path) = multi_track_sample("probe.mp4", "mov_text") else {
            return;
        };
        // ffmpeg's default layout keeps `moov` after `mdat`.
        let bytes = std::fs::read(&path).unwrap();
        let at = |t: &[u8]| bytes.windows(4).position(|w| w == t).unwrap();
        assert!(at(b"mdat") < at(b"moov"), "moov at end");
        let d = open_file(&path).unwrap();
        assert_eq!(d.info().subtitle_tracks[0].title, "English", "udta/name");
        remove(&path);
        serve_and_check("video.mp4", "mov_text", SubtitleCodec::Tx3g, true);
    }

    #[test]
    fn http_mkv_multi_audio_and_srt() {
        serve_and_check("video.mkv", "srt", SubtitleCodec::Srt, false);
        let Some(path) = multi_track_sample("title.mkv", "srt") else {
            return;
        };
        let d = open_file(&path).unwrap();
        assert_eq!(d.info().subtitle_tracks[0].title, "English");
        remove(&path);
    }

    #[test]
    fn open_source_dispatch() {
        assert!(has_scheme("HTTPS://x", "https://"));
        assert!(!has_scheme("http", "http://"));
        let e = open_source("/definitely/missing/file.mp4", &[])
            .err()
            .unwrap();
        assert!(matches!(e, PlayerError::Io(_)), "{e}");
        assert!(open_source("file://relative", &[]).is_err());
        let server = TestServer::start(
            vec![("/x.txt", b"plain text".to_vec())],
            ServerOptions::default(),
        );
        let e = open_source(&server.url("/x.txt"), &[]).err().unwrap();
        assert!(e.to_string().contains("unrecognised container"), "{e}");
    }

    #[test]
    fn missing_file_costs_one_request() {
        let server = TestServer::start(vec![], ServerOptions::default());
        let e = open_source(&server.url("/gone.mkv?t=SECRET"), &[])
            .err()
            .unwrap();
        assert!(
            e.to_string().contains("404") && !e.to_string().contains("SECRET"),
            "{e}"
        );
        let requests =
            server.state.gets.load(Ordering::SeqCst) + server.state.heads.load(Ordering::SeqCst);
        assert_eq!(requests, 1);
    }

    #[test]
    fn servers_without_range_support_still_play() {
        let Some(path) = multi_track_sample("norange.mkv", "srt") else {
            return;
        };
        let bytes = std::fs::read(&path).unwrap();
        let server = TestServer::start(
            vec![("/v/norange.mkv", bytes)],
            ServerOptions {
                ignore_ranges: true,
                head_allowed: false,
                ..ServerOptions::default()
            },
        );
        let mut http = open_source(&server.url("/v/norange.mkv"), &[]).expect("sequential open");
        let mut local = open_file(&path).unwrap();
        assert_eq!(http.info(), local.info());
        assert_eq!(collect(&mut *http), collect(&mut *local));
        // Seeking back reopens the stream from the start.
        http.seek(0.0).unwrap();
        local.seek(0.0).unwrap();
        assert_eq!(collect(&mut *http), collect(&mut *local));
        remove(&path);
    }

    /// The packets of a film, and what is told of it.
    fn played(d: &mut dyn Demuxer) -> Vec<(TrackKind, i64, Vec<u8>)> {
        let mut all = Vec::new();
        while let Some(p) = d.next_packet().unwrap() {
            all.push((p.kind, (p.pts_secs * 1e4).round() as i64, p.data));
        }
        all
    }

    /// Servers that know no byte ranges, and those that do not say how long
    /// the film is either: every container plays from them, in one go.
    #[test]
    fn films_from_servers_that_only_send_them_from_the_front() {
        use crate::io::test_server::{ServerOptions, TestServer};
        use std::sync::atomic::Ordering;
        let noise = "testsrc2=size=480x270:rate=25:duration=8,noise=alls=40:allf=t";
        let sine = "sine=frequency=440:sample_rate=48000:duration=8";
        let video = [
            &["-f", "lavfi", "-i", noise, "-f", "lavfi", "-i", sine][..],
            &[
                "-c:v",
                "libx264",
                "-preset",
                "ultrafast",
                "-qp",
                "28",
                "-g",
                "25",
            ],
            &["-c:a", "aac", "-shortest"],
        ]
        .concat();
        for (name, more) in [
            // Its index stands at its end, and the front says so.
            ("front.mkv", &[][..]),
            ("front.ts", &[]),
            ("front.flv", &[]),
            ("front.mp4", &["-movflags", "+faststart"]),
            ("front_frag.mp4", &["-movflags", "frag_keyframe+empty_moov"]),
        ] {
            let args = [&video[..], more].concat();
            let Some(path) = ffmpeg_sample(name, &args) else {
                return;
            };
            let bytes = std::fs::read(&path).unwrap();
            let whole = played(&mut *open_file(&path).unwrap());
            remove(&path);
            assert!(bytes.len() > 8 << 20, "{name}: {}", bytes.len());
            for no_length in [false, true] {
                let case = format!("{name}, no length: {no_length}");
                let options = ServerOptions {
                    ignore_ranges: true,
                    no_length,
                    ..ServerOptions::default()
                };
                let path = format!("/{name}");
                let server = TestServer::start(vec![(&path, bytes.clone())], options);
                let gets = || server.state.gets.load(Ordering::SeqCst);
                // Five megabytes of what went by are all that is kept.
                let small = || HttpConfig {
                    block_size: 64 << 10,
                    max_cached_blocks: 320,
                    ..HttpConfig::default()
                };
                let open = || {
                    let opened = open_http(&server.url(&path), small());
                    opened.unwrap_or_else(|e| panic!("{case}: {e}")).0
                };
                assert_eq!(played(&mut *open()), whole, "{case}");
                assert_eq!(gets(), 1, "{case}: one request from the front to the end");
                // Ahead and back, and to the beginning.
                let mut d = open();
                for target in [5.5, 6.2, 2.5, 0.0] {
                    d.seek(target).unwrap();
                    let p = std::iter::from_fn(|| d.next_packet().unwrap());
                    let p = { p }.find(|p| p.kind == TrackKind::Video).unwrap();
                    assert!(p.is_keyframe, "{case}, to {target}");
                    let key = target.floor();
                    assert!(
                        (p.pts_secs - key).abs() < 0.25,
                        "{case}, to {target}: {}",
                        p.pts_secs
                    );
                }
            }
        }
    }

    /// A film whose index stands at its end cannot be played from the front.
    #[test]
    fn an_index_behind_a_whole_film_is_not_gone_for() {
        let mut head = b"\0\0\0\x10ftypisom\0\0\0\0".to_vec();
        head.extend((200u32 << 20).to_be_bytes());
        head.extend(b"mdat");
        head.extend([0; 5000]);
        let reader = || Box::new(std::io::Cursor::new(head.clone()));
        let from_front = Access::FrontToBack(Some(201 << 20));
        let e = open_format(reader(), ContainerFormat::Mp4, from_front)
            .err()
            .unwrap();
        assert!(e.to_string().contains("front to back"), "{e}");
    }
}
