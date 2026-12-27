//! Pure-Rust VOD MPEG-DASH (`.mpd`) demuxer over fragmented MP4 (CMAF) segments.
//!
//! [`DashDemuxer`] reads an MPD manifest from an `http(s)://` URL
//! ([`DashDemuxer::open_url`]) or a local `.mpd` file
//! ([`DashDemuxer::open_file`]):
//!
//! - Parses the manifest with [`super::dash_mpd::parse_mpd`] and expands segment
//!   URLs with [`super::dash_mpd::expand_segments`].
//! - Selects the highest-bandwidth playable video `Representation`
//!   (H.264 / HEVC / VP9 / AV1; falls back to an unspecified codec when none
//!   declare one). Dolby Vision (`dvh1`/`dvhe`, `dav1`, `dva1`/`dvav`) plays
//!   through its base layer; the profile the manifest names (codecs,
//!   `supplementalCodecs` or a property) fills in the video track's when the
//!   init segment carries no `dvcC`/`dvvC`.
//! - Lists separate audio `AdaptationSet`s as tracks in [`MediaInfo::audio_tracks`]
//!   (track ids `AUDIO_TRACK_BASE + index`) and switches between them with
//!   [`Demuxer::select_audio_track`]. When a manifest has no separate audio
//!   `AdaptationSet`s, any muxed audio inside the video segments is exposed.
//! - Fetches each init segment once and caches it by [`Location`].
//! - Demuxes fMP4 media segments with [`Mp4Demuxer::open_segment`], interleaves
//!   video and audio packets in DTS order, reports duration from the MPD, and
//!   seeks by jumping directly to the target segment.
//! - While a segment plays, the next one of the stream downloads in the
//!   background, so segment boundaries do not wait on the network.
//! - Enforces strict size bounds (MPD 4 MiB, init 16 MiB, segment 64 MiB) and
//!   never panics on malformed, empty, or truncated manifests or missing segments.
//!
//! Privacy: manifest/segment URLs (paths, queries, tokens) and header values are
//! never logged or included in error messages; only the host (or `"local file"`)
//! is reported.

use std::collections::HashMap;
use std::fmt;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use url::Url;

use super::dash_mpd::{
    base_url_layers, expand_segments_relative, fill_period_durations, parse_byte_range, parse_mpd,
    DashAdaptationSet, DashManifest, DashManifestType, DashPeriod, DashRepresentation,
    DashSegmentBase, MAX_EXPANDED_SEGMENTS, MAX_MPD_BYTES as MPD_BYTE_LIMIT,
};
use super::mp4::Mp4Demuxer;
use super::prefetch::{Fetched, Prefetcher};
use crate::io::net::HttpGetter;
use crate::io::CancelToken;
use crate::{
    AudioCodec, AudioTrackInfo, Demuxer, MediaInfo, Packet, PlayerError, Result, TrackKind,
};

/// Largest MPD manifest accepted (4 MiB).
const MAX_MPD_BYTES: u64 = MPD_BYTE_LIMIT as u64;
/// Largest fMP4 initialization segment accepted (16 MiB).
const MAX_INIT_BYTES: u64 = 16 << 20;
/// Largest fMP4 media segment accepted (256 MiB: a 10 s segment at 200 Mb/s).
const MAX_SEGMENT_BYTES: u64 = 256 << 20;
/// Largest `sidx` segment index read for a `SegmentBase` representation.
const MAX_INDEX_BYTES: u64 = 4 << 20;
/// `BaseURL` combinations tried for one segment (the first is preferred).
const MAX_BASES: usize = 4;
/// Track ids for separate audio AdaptationSets (`AUDIO_TRACK_BASE + index`).
const AUDIO_TRACK_BASE: u32 = 0x0001_0000;
/// Longest stall of one HTTP wait (connect, each body read).
const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);

fn err(msg: impl Into<String>) -> PlayerError {
    PlayerError::Demux(msg.into())
}

// ---------------------------------------------------------------------------
// Locations & Privacy
// ---------------------------------------------------------------------------

/// Where a manifest or segment lives. `Debug` never prints URL paths or queries.
#[derive(Clone, PartialEq, Eq, Hash)]
enum Location {
    Url(Url),
    Path(PathBuf),
}

impl fmt::Debug for Location {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Location::Url(u) => write!(f, "Url({})", host_label(u)),
            Location::Path(_) => write!(f, "Path(local file)"),
        }
    }
}

impl Location {
    /// Resolves a manifest/segment URI against this location.
    ///
    /// Rejects `file://` references when the base is HTTP(S).
    fn resolve(&self, reference: &str) -> Result<Location> {
        let r = reference.trim();
        if r.is_empty() {
            return Err(err("empty URI in DASH manifest"));
        }
        let has_scheme = r.split_once(':').is_some_and(|(s, _)| {
            s.len() > 1
                && s.chars()
                    .all(|c| c.is_ascii_alphanumeric() || "+.-".contains(c))
        });
        if has_scheme {
            let u = Url::parse(r).map_err(|_| err("invalid URI in DASH manifest"))?;
            let may_name = match self {
                Location::Url(own) => veylo_http::may_name(own, &u),
                Location::Path(_) => true,
            };
            return match u.scheme() {
                "http" | "https" if may_name => Ok(Location::Url(u)),
                "http" | "https" => Err(err("DASH manifest points into the home network")),
                "file" => {
                    if matches!(self, Location::Url(_)) {
                        return Err(err("remote DASH manifest cannot reference file:// URI"));
                    }
                    u.to_file_path()
                        .map(Location::Path)
                        .map_err(|_| err("invalid file:// URI in DASH manifest"))
                }
                s => Err(err(format!(
                    "unsupported URI scheme {s:?} in DASH manifest"
                ))),
            };
        }
        match self {
            Location::Url(base) => base
                .join(r)
                .map(Location::Url)
                .map_err(|_| err("invalid relative URI in DASH manifest")),
            Location::Path(p) => {
                let rp = Path::new(r);
                Ok(Location::Path(if rp.is_absolute() {
                    rp.to_path_buf()
                } else {
                    p.parent().unwrap_or_else(|| Path::new("")).join(rp)
                }))
            }
        }
    }

    /// Safe label for logs and error messages (host[:port] or `"local file"`).
    fn label(&self) -> String {
        match self {
            Location::Url(u) => host_label(u),
            Location::Path(_) => "local file".to_string(),
        }
    }
}

fn host_label(url: &Url) -> String {
    let host = url.host_str().unwrap_or("unknown-host");
    match url.port() {
        Some(p) => format!("{host}:{p}"),
        None => host.to_string(),
    }
}

// ---------------------------------------------------------------------------
// Fetching
// ---------------------------------------------------------------------------

/// Loads manifests, segments and segment indexes from HTTP(S) (see
/// [`HttpGetter`]: headers scoped to the manifest's origin, retries within
/// a time budget, cancellation) or local files.
#[derive(Clone)]
struct Fetcher {
    http: HttpGetter,
}

impl Fetcher {
    fn new(headers: &[(String, String)], cancel: Option<CancelToken>) -> Self {
        Self {
            http: HttpGetter::new(headers, REQUEST_TIMEOUT, cancel),
        }
    }

    fn cancelled(&self) -> bool {
        self.http.cancelled()
    }

    /// The whole resource at `loc`, or `range` (`(offset, length)`) of it;
    /// also where it was found (the final URL after redirects). `stop`: the
    /// flag of a background download (on its own thread already).
    fn fetch_at(
        &mut self,
        loc: &Location,
        range: Option<(u64, u64)>,
        what: &str,
        limit: u64,
        stop: Option<&AtomicBool>,
    ) -> Result<(Vec<u8>, Location)> {
        match loc {
            Location::Path(p) => {
                let open_err =
                    |e: std::io::Error| err(format!("DASH {what} could not be read: {}", e.kind()));
                let mut f = std::fs::File::open(p).map_err(open_err)?;
                let mut buf = Vec::new();
                match range {
                    Some((offset, length)) => {
                        if length > limit {
                            return Err(err(format!("DASH {what} larger than {limit} bytes")));
                        }
                        f.seek(SeekFrom::Start(offset)).map_err(open_err)?;
                        f.take(length).read_to_end(&mut buf).map_err(open_err)?;
                        if (buf.len() as u64) < length {
                            return Err(err(format!("DASH {what}: byte range outside the file")));
                        }
                    }
                    None => {
                        f.take(limit.saturating_add(1))
                            .read_to_end(&mut buf)
                            .map_err(open_err)?;
                        if buf.len() as u64 > limit {
                            return Err(err(format!("DASH {what} larger than {limit} bytes")));
                        }
                    }
                }
                Ok((buf, loc.clone()))
            }
            Location::Url(url) => {
                let what = format!("DASH {what}");
                let (bytes, final_url) = match stop {
                    Some(_) => self.http.get(url, range, limit, &what, stop)?,
                    None => self.http.get_interruptible(url, range, limit, &what)?,
                };
                Ok((bytes, Location::Url(final_url)))
            }
        }
    }

    /// `media` (or the base itself when empty) resolved against each of
    /// `bases` in turn until one serves it: further `BaseURL`s are failover.
    fn fetch_ref(
        &mut self,
        bases: &[Location],
        media: &str,
        range: Option<(u64, u64)>,
        what: &str,
        limit: u64,
        stop: Option<&AtomicBool>,
    ) -> Result<Vec<u8>> {
        let mut last_err = None;
        for (i, base) in bases.iter().enumerate() {
            let loc = join_ref(base, media)?;
            match self.fetch_at(&loc, range, what, limit, stop) {
                Ok((bytes, _)) => return Ok(bytes),
                Err(e)
                    if self.cancelled()
                        || self.http.given_up()
                        || stop.is_some_and(|s| s.load(Ordering::Acquire)) =>
                {
                    return Err(e)
                }
                Err(e) => {
                    if i + 1 < bases.len() {
                        log::warn!(
                            "dash: {what} from {} failed ({e}); trying the next BaseURL",
                            base.label()
                        );
                    }
                    last_err = Some(e);
                }
            }
        }
        Err(last_err.unwrap_or_else(|| err(format!("DASH {what}: no BaseURL to fetch from"))))
    }

    fn fetch_text(&mut self, loc: &Location, what: &str) -> Result<(String, Location)> {
        let (bytes, base) = self.fetch_at(loc, None, what, MAX_MPD_BYTES, None)?;
        let text =
            String::from_utf8(bytes).map_err(|_| err(format!("DASH {what} is not UTF-8 text")))?;
        Ok((text, base))
    }
}

/// Resolves `reference` against `base` like a browser (RFC 3986): `BaseURL`
/// levels and segment references alike. An empty reference is `base`
/// itself. Local manifests resolve through `file:` URLs so a directory
/// `BaseURL` (`video/`) keeps its meaning; remote ones never reach files.
fn join_ref(base: &Location, reference: &str) -> Result<Location> {
    let r = reference.trim();
    if r.is_empty() {
        return Ok(base.clone());
    }
    match base {
        Location::Url(_) => base.resolve(r),
        Location::Path(p) => {
            let abs = if p.is_absolute() {
                p.clone()
            } else {
                std::env::current_dir()
                    .map_err(|e| err(format!("DASH local path: {}", e.kind())))?
                    .join(p)
            };
            // A directory BaseURL ("video/") keeps its trailing slash so the
            // next layer joins inside it rather than next to it.
            let raw = abs.as_os_str().to_string_lossy();
            let is_dir = raw.ends_with('/') || raw.ends_with(std::path::MAIN_SEPARATOR);
            let file_url = if is_dir {
                Url::from_directory_path(&abs)
            } else {
                Url::from_file_path(&abs)
            };
            let Ok(file_url) = file_url else {
                return base.resolve(r);
            };
            let joined = file_url
                .join(r)
                .map_err(|_| err("invalid relative URI in DASH manifest"))?;
            match joined.scheme() {
                "file" => {
                    let dir = joined.path().ends_with('/');
                    joined
                        .to_file_path()
                        .map(|p| Location::Path(if dir { p.join("") } else { p }))
                        .map_err(|_| err("invalid file:// URI in DASH manifest"))
                }
                "http" | "https" => Ok(Location::Url(joined)),
                s => Err(err(format!(
                    "unsupported URI scheme {s:?} in DASH manifest"
                ))),
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Manifest selection helpers
// ---------------------------------------------------------------------------

const PLAYABLE_VIDEO_PREFIXES: &[&str] = &[
    "avc1", "avc3", "hvc1", "hev1", "dvh1", "dvhe", "dav1", "dva1", "dvav", "vp09", "vp9", "av01",
];

const AUDIO_CODEC_PREFIXES: &[&str] = &["mp4a", "opus", "flac", "ac-3", "ec-3", "vorbis"];

fn effective_codecs<'a>(adaptation: &'a DashAdaptationSet, rep: &'a DashRepresentation) -> &'a str {
    rep.codecs
        .as_deref()
        .or(adaptation.codecs.as_deref())
        .unwrap_or("")
        .trim()
}

/// Dolby Vision profile a video representation declares: a DV `codecs`
/// string (`dvh1.05.06`), else SCTE 214 `supplementalCodecs`
/// (`dvh1.08.06` on an `hvc1` base layer), else a `SupplementalProperty` /
/// `EssentialProperty` whose value is a DV codec string. The
/// Representation's own values come before its AdaptationSet's.
fn dovi_profile_of(adaptation: &DashAdaptationSet, rep: &DashRepresentation) -> Option<u8> {
    let from_list = |list: Option<&String>| {
        list?
            .split([',', ' '])
            .find_map(|c| super::dovi_codec(c).and_then(|(_, p)| p))
    };
    let from_properties =
        |props: &[(String, String)]| props.iter().find_map(|(_, value)| from_list(Some(value)));
    from_list(rep.codecs.as_ref().or(adaptation.codecs.as_ref()))
        .or_else(|| from_list(rep.supplemental_codecs.as_ref()))
        .or_else(|| from_list(adaptation.supplemental_codecs.as_ref()))
        .or_else(|| from_properties(&rep.properties))
        .or_else(|| from_properties(&adaptation.properties))
}

fn effective_mime<'a>(adaptation: &'a DashAdaptationSet, rep: &'a DashRepresentation) -> &'a str {
    rep.mime_type
        .as_deref()
        .or(adaptation.mime_type.as_deref())
        .unwrap_or("")
        .trim()
}

fn is_video_adaptation(adaptation: &DashAdaptationSet) -> bool {
    if let Some(ct) = adaptation.content_type.as_deref() {
        if ct.eq_ignore_ascii_case("video") {
            return true;
        }
        if ct.eq_ignore_ascii_case("audio") || ct.eq_ignore_ascii_case("text") {
            return false;
        }
    }
    if let Some(mime) = adaptation.mime_type.as_deref() {
        let m = mime.to_ascii_lowercase();
        if m.starts_with("video/") {
            return true;
        }
        if m.starts_with("audio/") || m.starts_with("text/") {
            return false;
        }
    }
    adaptation.representations.iter().any(|r| {
        let m = effective_mime(adaptation, r).to_ascii_lowercase();
        if m.starts_with("video/") {
            return true;
        }
        if r.width.is_some() || r.height.is_some() {
            return true;
        }
        let codecs = effective_codecs(adaptation, r).to_ascii_lowercase();
        codecs.split(',').any(|c| {
            let c = c.trim();
            PLAYABLE_VIDEO_PREFIXES.iter().any(|p| c.starts_with(p))
        })
    })
}

fn is_audio_adaptation(adaptation: &DashAdaptationSet) -> bool {
    if let Some(ct) = adaptation.content_type.as_deref() {
        if ct.eq_ignore_ascii_case("audio") {
            return true;
        }
        if ct.eq_ignore_ascii_case("video") || ct.eq_ignore_ascii_case("text") {
            return false;
        }
    }
    if let Some(mime) = adaptation.mime_type.as_deref() {
        let m = mime.to_ascii_lowercase();
        if m.starts_with("audio/") {
            return true;
        }
        if m.starts_with("video/") || m.starts_with("text/") {
            return false;
        }
    }
    adaptation.representations.iter().any(|r| {
        let m = effective_mime(adaptation, r).to_ascii_lowercase();
        if m.starts_with("audio/") {
            return true;
        }
        let codecs = effective_codecs(adaptation, r).to_ascii_lowercase();
        codecs.split(',').any(|c| {
            let c = c.trim();
            AUDIO_CODEC_PREFIXES.iter().any(|p| c.starts_with(p))
        })
    })
}

fn is_playable_video_codec(codecs: &str) -> bool {
    codecs.split(',').any(|c| {
        let c = c.trim().to_ascii_lowercase();
        PLAYABLE_VIDEO_PREFIXES.iter().any(|p| c.starts_with(p))
    })
}

fn audio_codec_hint(codecs: &str) -> AudioCodec {
    for c in codecs.split(',') {
        let c = c.trim().to_ascii_lowercase();
        if c.starts_with("mp4a") {
            return AudioCodec::Aac;
        } else if c.starts_with("opus") {
            return AudioCodec::Opus;
        } else if c.starts_with("flac") {
            return AudioCodec::Flac;
        } else if c.starts_with("ac-3") {
            return AudioCodec::Ac3;
        } else if c.starts_with("ec-3") {
            return AudioCodec::Eac3;
        } else if c.starts_with("vorbis") {
            return AudioCodec::Vorbis;
        }
    }
    AudioCodec::Unknown(codecs.to_string())
}

/// Selects the highest-bandwidth playable video representation from a period.
///
/// Prefers representations that explicitly declare a playable codec
/// (H.264 / HEVC / VP9 / AV1); falls back to one with unspecified `codecs`
/// only when no explicitly playable video representation exists.
fn select_video_representation(
    period: &DashPeriod,
) -> Option<(&DashAdaptationSet, &DashRepresentation)> {
    let mut best_explicit: Option<(&DashAdaptationSet, &DashRepresentation)> = None;
    let mut best_unspecified: Option<(&DashAdaptationSet, &DashRepresentation)> = None;

    for ad in &period.adaptation_sets {
        if !is_video_adaptation(ad) {
            continue;
        }
        for rep in &ad.representations {
            let codecs = effective_codecs(ad, rep);
            if is_playable_video_codec(codecs) {
                if best_explicit.is_none_or(|(_, b)| rep.bandwidth > b.bandwidth) {
                    best_explicit = Some((ad, rep));
                }
            } else if codecs.is_empty()
                && best_unspecified.is_none_or(|(_, b)| rep.bandwidth > b.bandwidth)
            {
                best_unspecified = Some((ad, rep));
            }
        }
    }

    best_explicit.or(best_unspecified)
}

/// Selects the highest-bandwidth representation from an audio AdaptationSet.
fn select_audio_representation(adaptation: &DashAdaptationSet) -> Option<&DashRepresentation> {
    adaptation
        .representations
        .iter()
        .rev()
        .max_by_key(|r| r.bandwidth)
}

// ---------------------------------------------------------------------------
// Segments & Caching
// ---------------------------------------------------------------------------

/// What to fetch for a segment or init section: a reference (empty: the
/// representation's `BaseURL` itself) and an optional byte range, resolved
/// against the stream's `BaseURL` candidates.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct MediaRef {
    media: String,
    range: Option<(u64, u64)>,
}

#[derive(Clone)]
struct ResolvedSegment {
    number: u64,
    media: MediaRef,
    init: Option<MediaRef>,
    /// Where `media` and `init` resolve, in order of preference (further
    /// `BaseURL`s are failover).
    bases: Arc<Vec<Location>>,
    /// Presentation time of the segment start.
    start_secs: f64,
    duration_secs: f64,
    /// Seconds added to the segment's own timestamps: its period's start
    /// minus `presentationTimeOffset`.
    time_offset: f64,
}

/// The `BaseURL` chains of a representation, resolved level by level from
/// `root` (the manifest's final URL): the first `BaseURL` of every level
/// first, then each alternative of one level (at most [`MAX_BASES`]).
fn base_candidates(root: &Location, layers: [&[String]; 4]) -> Result<Vec<Location>> {
    let mut picks = vec![[0usize; 4]];
    for (level, urls) in layers.iter().enumerate() {
        for alt in 1..urls.len() {
            let mut pick = [0usize; 4];
            pick[level] = alt;
            picks.push(pick);
        }
    }
    let mut out: Vec<Location> = Vec::new();
    for (n, pick) in picks.iter().enumerate() {
        if out.len() >= MAX_BASES {
            break;
        }
        let mut loc = root.clone();
        let mut usable = true;
        for (level, urls) in layers.iter().enumerate() {
            let Some(b) = urls.get(pick[level]) else {
                continue;
            };
            match join_ref(&loc, b) {
                Ok(next) => loc = next,
                // The preferred chain must resolve; an alternative may not.
                Err(e) if n == 0 => return Err(e),
                Err(_) => {
                    usable = false;
                    break;
                }
            }
        }
        if usable && !out.contains(&loc) {
            out.push(loc);
        }
    }
    Ok(out)
}

/// The segments of `rep` in `period` (starting at `period_start` seconds of
/// the presentation): `SegmentTemplate`, `SegmentList`, or `SegmentBase`
/// (whose `sidx` index is fetched here).
fn resolve_segments(
    fetcher: &mut Fetcher,
    root: &Location,
    manifest: &DashManifest,
    period: &DashPeriod,
    adaptation: &DashAdaptationSet,
    rep: &DashRepresentation,
    period_start: f64,
) -> Result<Vec<ResolvedSegment>> {
    let bases = Arc::new(base_candidates(
        root,
        base_url_layers(manifest, period, adaptation, rep),
    )?);
    let expanded = expand_segments_relative(manifest, period, adaptation, rep);
    if expanded.is_empty() {
        if let Some(sb) = rep
            .segment_base
            .as_ref()
            .or(adaptation.segment_base.as_ref())
        {
            return index_segments(fetcher, &bases, sb, period_start);
        }
        return Ok(Vec::new());
    }
    Ok(expanded
        .into_iter()
        .map(|seg| ResolvedSegment {
            number: seg.number,
            media: MediaRef {
                media: seg.url,
                range: seg.media_range,
            },
            init: seg.init_url.map(|media| MediaRef {
                media,
                range: seg.init_range,
            }),
            bases: Arc::clone(&bases),
            start_secs: period_start + seg.start_secs,
            duration_secs: seg.duration_secs,
            time_offset: period_start - seg.presentation_time_offset_secs,
        })
        .collect())
}

/// A parsed `sidx` box.
#[derive(Debug, PartialEq)]
struct SegmentIndex {
    timescale: u32,
    earliest: u64,
    /// File offset of the first referenced byte.
    first_offset: u64,
    /// `(size in bytes, duration in timescale units)` of each subsegment.
    refs: Vec<(u64, u64)>,
}

/// Finds and parses the `sidx` box in `data`, which starts at file offset
/// `at` (offsets in the box count from its end).
fn parse_sidx(data: &[u8], at: u64) -> Result<SegmentIndex> {
    let bad = || err("DASH segment index (sidx) is malformed");
    let be32 = |b: &[u8], i: usize| -> Option<u32> {
        Some(u32::from_be_bytes(b.get(i..i + 4)?.try_into().ok()?))
    };
    let be64 = |b: &[u8], i: usize| -> Option<u64> {
        Some(u64::from_be_bytes(b.get(i..i + 8)?.try_into().ok()?))
    };
    let mut pos = 0usize;
    while pos + 8 <= data.len() {
        let size32 = be32(data, pos).ok_or_else(bad)?;
        let kind = &data[pos + 4..pos + 8];
        let (size, header) = match size32 {
            1 => (be64(data, pos + 8).ok_or_else(bad)?, 16usize),
            0 => ((data.len() - pos) as u64, 8),
            n => (u64::from(n), 8),
        };
        if size < header as u64 {
            return Err(bad());
        }
        if kind != b"sidx" {
            pos = usize::try_from(size)
                .ok()
                .and_then(|s| pos.checked_add(s))
                .ok_or_else(bad)?;
            continue;
        }
        let body_end = usize::try_from(size)
            .ok()
            .and_then(|s| pos.checked_add(s))
            .filter(|&e| e <= data.len())
            .ok_or_else(bad)?;
        let b = &data[pos + header..body_end];
        let version = *b.first().ok_or_else(bad)?;
        let timescale = be32(b, 8).ok_or_else(bad)?;
        let (earliest, first_offset, mut i) = if version == 0 {
            (
                u64::from(be32(b, 12).ok_or_else(bad)?),
                u64::from(be32(b, 16).ok_or_else(bad)?),
                20,
            )
        } else {
            (
                be64(b, 12).ok_or_else(bad)?,
                be64(b, 20).ok_or_else(bad)?,
                28,
            )
        };
        let count = b
            .get(i + 2..i + 4)
            .map(|c| u16::from_be_bytes([c[0], c[1]]))
            .ok_or_else(bad)?;
        i += 4;
        let mut refs = Vec::with_capacity(usize::from(count));
        for _ in 0..count {
            let word = be32(b, i).ok_or_else(bad)?;
            let duration = be32(b, i + 4).ok_or_else(bad)?;
            if word & 0x8000_0000 != 0 {
                return Err(err("DASH hierarchical segment index is not supported"));
            }
            refs.push((u64::from(word & 0x7FFF_FFFF), u64::from(duration)));
            i += 12;
            if refs.len() >= MAX_EXPANDED_SEGMENTS {
                break;
            }
        }
        if timescale == 0 {
            return Err(bad());
        }
        let anchor = at
            .checked_add(body_end as u64)
            .and_then(|a| a.checked_add(first_offset))
            .ok_or_else(bad)?;
        return Ok(SegmentIndex {
            timescale,
            earliest,
            first_offset: anchor,
            refs,
        });
    }
    Err(err("DASH segment index has no sidx box"))
}

/// The segments of a `SegmentBase` representation: byte ranges of one file
/// listed by its `sidx` index (fetched from `indexRange`).
fn index_segments(
    fetcher: &mut Fetcher,
    bases: &Arc<Vec<Location>>,
    sb: &DashSegmentBase,
    period_start: f64,
) -> Result<Vec<ResolvedSegment>> {
    let (index_at, index_len) = sb
        .index_range
        .as_deref()
        .and_then(parse_byte_range)
        .ok_or_else(|| err("DASH SegmentBase without a valid indexRange"))?;
    let data = fetcher.fetch_ref(
        bases,
        "",
        Some((index_at, index_len)),
        "segment index",
        MAX_INDEX_BYTES,
        None,
    )?;
    let index = parse_sidx(&data, index_at)?;
    let ts = f64::from(index.timescale);
    let pto_secs = sb.presentation_time_offset.unwrap_or(0) as f64
        / sb.timescale
            .filter(|&t| t > 0)
            .unwrap_or(u64::from(index.timescale)) as f64;
    // The init section: as declared, else everything before the index.
    let init_range = sb
        .initialization_range
        .as_deref()
        .and_then(parse_byte_range)
        .or((index_at > 0).then_some((0, index_at)));
    let init = MediaRef {
        media: sb.initialization_url.clone().unwrap_or_default(),
        range: init_range,
    };
    let mut segments = Vec::with_capacity(index.refs.len());
    let mut offset = index.first_offset;
    let mut t = index.earliest;
    for (i, &(size, dur)) in index.refs.iter().enumerate() {
        segments.push(ResolvedSegment {
            number: i as u64 + 1,
            media: MediaRef {
                media: String::new(),
                range: Some((offset, size)),
            },
            init: Some(init.clone()),
            bases: Arc::clone(bases),
            start_secs: period_start + t as f64 / ts - pto_secs,
            duration_secs: dur as f64 / ts,
            time_offset: period_start - pto_secs,
        });
        offset = offset.saturating_add(size);
        t = t.saturating_add(dur);
    }
    Ok(segments)
}

/// An init section: where it lives and its byte range, if any.
type InitKey = (Location, Option<(u64, u64)>);

struct InitCache {
    entries: HashMap<InitKey, Arc<Vec<u8>>>,
    fetches: u64,
}

impl InitCache {
    fn new() -> Self {
        Self {
            entries: HashMap::new(),
            fetches: 0,
        }
    }

    fn get_or_fetch(
        &mut self,
        fetcher: &mut Fetcher,
        bases: &[Location],
        init: &MediaRef,
    ) -> Result<Arc<Vec<u8>>> {
        let first = bases
            .first()
            .ok_or_else(|| err("DASH init segment has no BaseURL"))?;
        let key = (join_ref(first, &init.media)?, init.range);
        if let Some(cached) = self.entries.get(&key) {
            return Ok(Arc::clone(cached));
        }
        let bytes = fetcher.fetch_ref(
            bases,
            &init.media,
            init.range,
            "init segment",
            MAX_INIT_BYTES,
            None,
        )?;
        let arc = Arc::new(bytes);
        self.entries.insert(key, Arc::clone(&arc));
        self.fetches += 1;
        Ok(arc)
    }
}

struct SegmentStream {
    label: String,
    what_prefix: &'static str,
    segments: Vec<ResolvedSegment>,
    current: Option<Mp4Demuxer>,
    current_index: Option<usize>,
    /// Seconds added to container timestamps to map onto presentation time.
    /// Zero for standard CMAF/DASH segments with absolute `tfdt`.
    current_offset: f64,
    next_index: usize,
    /// Muxed audio: index of the chosen track among a segment's audio
    /// tracks (`None`: its first).
    audio_index: Option<usize>,
    segments_fetched: u64,
    /// Segments taken from the prefetch thread instead of a direct fetch.
    prefetch_hits: u64,
    /// Started with the first prefetch; stopped on drop.
    prefetcher: Option<Prefetcher<ResolvedSegment>>,
}

/// Downloads the media of `seg`. `stop`: see [`Fetcher::fetch_at`].
fn fetch_segment(
    fetcher: &mut Fetcher,
    kind: &str,
    seg: &ResolvedSegment,
    stop: Option<&AtomicBool>,
) -> Result<Vec<u8>> {
    let what = format!("{kind} segment {}", seg.number);
    fetcher.fetch_ref(
        &seg.bases,
        &seg.media.media,
        seg.media.range,
        &what,
        MAX_SEGMENT_BYTES,
        stop,
    )
}

impl SegmentStream {
    fn new(label: String, what_prefix: &'static str, segments: Vec<ResolvedSegment>) -> Self {
        Self {
            label,
            what_prefix,
            segments,
            current: None,
            current_index: None,
            current_offset: 0.0,
            next_index: 0,
            audio_index: None,
            segments_fetched: 0,
            prefetch_hits: 0,
            prefetcher: None,
        }
    }

    /// Starts downloading segment `index` in the background, if it exists.
    fn prefetch(&mut self, fetcher: &Fetcher, index: usize) {
        let Some(seg) = self.segments.get(index) else {
            return;
        };
        if self.prefetcher.is_none() {
            let mut worker = fetcher.clone();
            let cancel = worker.http.cancel_token().cloned();
            let kind = self.what_prefix;
            let download = move |seg: ResolvedSegment, stop: &AtomicBool| {
                let started = Instant::now();
                let bytes = fetch_segment(&mut worker, kind, &seg, Some(stop))?;
                Ok(Fetched {
                    wire_bytes: bytes.len(),
                    bytes,
                    decrypted: false,
                    secs: started.elapsed().as_secs_f64(),
                    retries: worker.http.last_retries,
                })
            };
            match Prefetcher::spawn(download, cancel, self.label.clone()) {
                Ok(p) => self.prefetcher = Some(p),
                Err(e) => {
                    log::warn!("dash: no prefetch thread ({e}); segments load on demand");
                    return;
                }
            }
        }
        if let Some(p) = &self.prefetcher {
            p.request(index, seg.number, seg.clone());
        }
    }

    fn segment_at(&self, time_secs: f64) -> usize {
        self.segments
            .iter()
            .rposition(|s| s.start_secs <= time_secs + 1e-6)
            .unwrap_or(0)
    }

    fn total_duration(&self) -> f64 {
        self.segments
            .last()
            .map_or(0.0, |s| (s.start_secs + s.duration_secs).max(0.0))
    }

    fn load_segment(
        &mut self,
        fetcher: &mut Fetcher,
        init_cache: &mut InitCache,
        index: usize,
        seek_to: Option<f64>,
    ) -> Result<()> {
        let seg = self
            .segments
            .get(index)
            .ok_or_else(|| {
                err(format!(
                    "DASH {} segment index out of range",
                    self.what_prefix
                ))
            })?
            .clone();
        let init = seg.init.as_ref().ok_or_else(|| {
            err(format!(
                "DASH {} segment missing init URL",
                self.what_prefix
            ))
        })?;
        let init_bytes = init_cache.get_or_fetch(fetcher, &seg.bases, init)?;
        let prefetched = self
            .prefetcher
            .as_ref()
            .and_then(|p| p.take(index, seg.number));
        let seg_bytes = match prefetched {
            Some(Ok(f)) => {
                self.prefetch_hits += 1;
                f.bytes
            }
            // Failed in the background: once more here, where it is reported.
            Some(Err(_)) | None => fetch_segment(fetcher, self.what_prefix, &seg, None)?,
        };
        self.prefetch(fetcher, index + 1);
        let mut demux = Mp4Demuxer::open_segment_owned(&init_bytes, seg_bytes)?;
        self.segments_fetched += 1;
        let audio = self
            .audio_index
            .and_then(|i| demux.info().audio_tracks.get(i))
            .map(|a| a.track_id);
        if let Some(id) = audio {
            demux.select_audio_track(id)?;
        }

        // Container times plus the period start minus presentationTimeOffset
        // are presentation times. A segment whose own times restart at 0
        // (no absolute `tfdt`) is placed at its manifest start instead.
        let expected = seg.start_secs - seg.time_offset;
        let mut offset = seg.time_offset;
        if expected > 0.1 {
            if let Ok(Some(first)) = demux.next_packet() {
                if first.pts_secs < expected * 0.5 && first.pts_secs < 0.1 {
                    offset = seg.start_secs;
                }
            }
            let local_seek = seek_to.map(|t| (t - offset).max(0.0)).unwrap_or(0.0);
            demux.seek(local_seek)?;
        } else if let Some(t) = seek_to {
            demux.seek((t - offset).max(0.0))?;
        }

        self.current = Some(demux);
        self.current_index = Some(index);
        self.current_offset = offset;
        self.next_index = index + 1;
        Ok(())
    }

    fn next_packet(
        &mut self,
        fetcher: &mut Fetcher,
        init_cache: &mut InitCache,
    ) -> Result<Option<Packet>> {
        loop {
            if let Some(d) = self.current.as_mut() {
                if let Some(mut p) = d.next_packet()? {
                    p.pts_secs += self.current_offset;
                    p.dts_secs += self.current_offset;
                    return Ok(Some(p));
                }
                self.current = None;
            }
            if self.next_index >= self.segments.len() {
                return Ok(None);
            }
            let idx = self.next_index;
            self.load_segment(fetcher, init_cache, idx, None)?;
        }
    }

    fn seek(
        &mut self,
        fetcher: &mut Fetcher,
        init_cache: &mut InitCache,
        time_secs: f64,
    ) -> Result<()> {
        if self.segments.is_empty() {
            return Err(err(format!("DASH {} has no segments", self.what_prefix)));
        }
        let target = if time_secs.is_finite() {
            time_secs.max(0.0)
        } else {
            0.0
        };
        let idx = self.segment_at(target);
        if self.current_index == Some(idx) {
            if let Some(d) = self.current.as_mut() {
                let local_target = (target - self.current_offset).max(0.0);
                d.seek(local_target)?;
                self.next_index = idx + 1;
                return Ok(());
            }
        }
        self.load_segment(fetcher, init_cache, idx, Some(target))
    }
}

struct AudioTrackSpec {
    track_id: u32,
    lang: String,
    title: String,
    codec_hint: AudioCodec,
    segments: Vec<ResolvedSegment>,
}

// ---------------------------------------------------------------------------
// DashDemuxer
// ---------------------------------------------------------------------------

/// Pure-Rust VOD MPEG-DASH demuxer.
pub struct DashDemuxer {
    fetcher: Fetcher,
    init_cache: InitCache,
    video: SegmentStream,
    audio_specs: Vec<AudioTrackSpec>,
    audio: Option<SegmentStream>,
    active_audio_idx: Option<usize>,
    /// True when the manifest has no separate audio AdaptationSets and audio
    /// (if any) is muxed inside the video segments.
    pass_muxed_audio: bool,
    video_track_id: Option<u32>,
    active_audio_track_id: Option<u32>,
    info: MediaInfo,
    video_peek: Option<Packet>,
    audio_peek: Option<Packet>,
    video_done: bool,
    audio_done: bool,
    /// Drop audio packets whose PTS is earlier than this after a track switch.
    audio_floor: Option<f64>,
    /// End timestamp of the last emitted audio packet.
    audio_end: Option<f64>,
    /// Where playback last (re)started (0 or the last seek keyframe time).
    start_point: f64,
}

impl fmt::Debug for DashDemuxer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DashDemuxer")
            .field("source", &self.video.label)
            .field("video_segments", &self.video.segments.len())
            .field("audio_tracks", &self.info.audio_tracks.len())
            .field("active_audio", &self.active_audio_idx)
            .field("duration_secs", &self.info.duration_secs)
            .finish_non_exhaustive()
    }
}

impl DashDemuxer {
    /// Opens an `http://` / `https://` VOD MPD manifest, sending `headers` on
    /// every request to its origin (only the public ones elsewhere). URLs
    /// and header values are never logged.
    pub fn open_url(url: &str, headers: &[(String, String)]) -> Result<Self> {
        Self::open_url_with(url, headers, None)
    }

    /// [`Self::open_url`] with a cancel token that stops every network wait.
    pub(crate) fn open_url_with(
        url: &str,
        headers: &[(String, String)],
        cancel: Option<CancelToken>,
    ) -> Result<Self> {
        let parsed =
            Url::parse(url).map_err(|_| PlayerError::Network("invalid DASH URL".into()))?;
        if parsed.scheme() != "http" && parsed.scheme() != "https" {
            return Err(PlayerError::Network(format!(
                "unsupported URL scheme {:?}",
                parsed.scheme()
            )));
        }
        Self::open_location(Location::Url(parsed), Fetcher::new(headers, cancel))
    }

    /// Opens a manifest already downloaded from `url` (the final URL after
    /// redirects: relative references resolve against it). `headers` belong
    /// to `origin`, the link as given.
    pub(crate) fn open_url_text(
        url: Url,
        origin: &Url,
        headers: &[(String, String)],
        cancel: Option<CancelToken>,
        xml: &str,
    ) -> Result<Self> {
        let mut fetcher = Fetcher::new(headers, cancel);
        fetcher.http.set_origin(origin);
        Self::open_xml(Location::Url(url), fetcher, xml)
    }

    /// Opens a local `.mpd` manifest, resolving relative segment paths on disk.
    pub fn open_file(path: &Path) -> Result<Self> {
        Self::open_location(Location::Path(path.to_path_buf()), Fetcher::new(&[], None))
    }

    /// Number of unique init segments fetched so far.
    #[cfg(test)]
    fn init_fetches(&self) -> u64 {
        self.init_cache.fetches
    }

    /// Number of video media segments fetched so far.
    #[cfg(test)]
    fn video_segments_fetched(&self) -> u64 {
        self.video.segments_fetched
    }

    fn open_location(loc: Location, mut fetcher: Fetcher) -> Result<Self> {
        let (xml, base) = fetcher.fetch_text(&loc, "manifest")?;
        Self::open_xml(base, fetcher, &xml)
    }

    /// Opens the presentation of manifest `xml`, found at `loc` (its final
    /// URL: the root of every relative reference). Periods play one after
    /// another, each with its own representations.
    fn open_xml(loc: Location, mut fetcher: Fetcher, xml: &str) -> Result<Self> {
        let label = loc.label();
        let mut manifest = parse_mpd(xml)?;
        fill_period_durations(&mut manifest);
        if manifest.manifest_type == DashManifestType::Dynamic {
            return Err(err("live (dynamic) DASH manifests are not supported"));
        }
        if manifest.periods.is_empty() {
            return Err(err("DASH manifest has no <Period> elements"));
        }

        // Video: the best playable representation of every period, back to
        // back on the presentation timeline.
        let mut video_segments = Vec::new();
        let mut first_video: Option<(&DashPeriod, &DashRepresentation, f64, Option<u8>)> = None;
        let mut period_end = 0.0f64;
        let mut period_starts = Vec::with_capacity(manifest.periods.len());
        for period in &manifest.periods {
            let start = period.start.unwrap_or(period_end);
            period_starts.push(start);
            let Some((ad, rep)) = select_video_representation(period) else {
                period_end = period.duration.map_or(start, |d| start + d);
                continue;
            };
            let segs = resolve_segments(&mut fetcher, &loc, &manifest, period, ad, rep, start)?;
            let seg_end = segs
                .last()
                .map_or(start, |s| s.start_secs + s.duration_secs);
            period_end = period.duration.map_or(seg_end, |d| start + d);
            if first_video.is_none() && !segs.is_empty() {
                first_video = Some((period, rep, start, dovi_profile_of(ad, rep)));
            }
            video_segments.extend(segs);
        }
        let (period, video_rep, first_start, manifest_dovi) =
            first_video.ok_or_else(|| err("DASH manifest has no playable video AdaptationSet"))?;
        if video_segments.is_empty() {
            return Err(err("DASH video representation has no segments"));
        }

        // Separate audio AdaptationSets of the first video period are the
        // tracks; later periods continue each with the set of the same
        // language (else the same position among their audio sets).
        let mut audio_specs = Vec::new();
        let audio_sets: Vec<&DashAdaptationSet> = period
            .adaptation_sets
            .iter()
            .filter(|a| is_audio_adaptation(a))
            .collect();
        for (pos, ad) in audio_sets.iter().enumerate() {
            let Some(rep) = select_audio_representation(ad) else {
                continue;
            };
            let mut segments =
                resolve_segments(&mut fetcher, &loc, &manifest, period, ad, rep, first_start)?;
            if segments.is_empty() {
                continue;
            }
            for (later, &start) in manifest.periods.iter().zip(&period_starts) {
                if start <= first_start {
                    continue;
                }
                let sets: Vec<&DashAdaptationSet> = later
                    .adaptation_sets
                    .iter()
                    .filter(|a| is_audio_adaptation(a))
                    .collect();
                let matched = sets
                    .iter()
                    .find(|a| a.lang.is_some() && a.lang == ad.lang)
                    .or_else(|| sets.get(pos))
                    .copied();
                let Some((later_ad, later_rep)) =
                    matched.and_then(|a| select_audio_representation(a).map(|r| (a, r)))
                else {
                    continue;
                };
                segments.extend(resolve_segments(
                    &mut fetcher,
                    &loc,
                    &manifest,
                    later,
                    later_ad,
                    later_rep,
                    start,
                )?);
            }
            let idx = audio_specs.len();
            let lang = ad.lang.clone().unwrap_or_default();
            let title = if !lang.is_empty() {
                lang.clone()
            } else {
                ad.id
                    .clone()
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(|| format!("Audio {}", idx + 1))
            };
            let codec_hint = audio_codec_hint(effective_codecs(ad, rep));
            audio_specs.push(AudioTrackSpec {
                track_id: AUDIO_TRACK_BASE + idx as u32,
                lang,
                title,
                codec_hint,
                segments,
            });
        }

        let mut init_cache = InitCache::new();
        let mut video = SegmentStream::new(label.clone(), "video", video_segments);
        video.load_segment(&mut fetcher, &mut init_cache, 0, None)?;

        let mut info = video
            .current
            .as_ref()
            .ok_or_else(|| err("DASH video segment did not open"))?
            .info()
            .clone();

        let duration = manifest
            .media_presentation_duration
            .or(if manifest.periods.len() == 1 {
                period.duration
            } else {
                None
            })
            .filter(|d| d.is_finite() && *d > 0.0)
            .unwrap_or_else(|| video.total_duration());

        info.duration_secs = duration;
        if let Some(v) = info.video.as_mut() {
            v.duration_secs = duration;
            // The init segment's `dvcC`/`dvvC` wins; the manifest fills in
            // when the segments carry none (WebM, or a stripped init).
            v.dolby_vision_profile = v.dolby_vision_profile.or(manifest_dovi);
            if v.width == 0 || v.height == 0 {
                if let (Some(w), Some(h)) = (video_rep.width, video_rep.height) {
                    v.width = w;
                    v.height = h;
                }
            }
        }
        let video_track_id = info.video.as_ref().map(|v| v.track_id);

        let mut audio_stream = None;
        let mut active_audio_idx = None;
        let active_audio_track_id;
        let pass_muxed_audio = audio_specs.is_empty();

        if pass_muxed_audio {
            for a in info.audio_tracks.iter_mut().chain(info.audio.as_mut()) {
                a.duration_secs = duration;
            }
            active_audio_track_id = info.audio.as_ref().map(|a| a.track_id);
        } else {
            // Probe the default (first) audio AdaptationSet so MediaInfo carries
            // exact sample rate, channel count, and decoder extra_data.
            let mut a_stream =
                SegmentStream::new(label.clone(), "audio", audio_specs[0].segments.clone());
            a_stream.load_segment(&mut fetcher, &mut init_cache, 0, None)?;
            let probe_info = a_stream
                .current
                .as_ref()
                .and_then(|d| d.info().audio.clone());

            let tracks: Vec<AudioTrackInfo> = audio_specs
                .iter()
                .enumerate()
                .map(|(i, spec)| {
                    if i == 0 {
                        if let Some(mut p) = probe_info.clone() {
                            p.track_id = spec.track_id;
                            p.duration_secs = duration;
                            p.lang = spec.lang.clone();
                            p.title = spec.title.clone();
                            p.default = true;
                            p.forced = false;
                            return p;
                        }
                    }
                    AudioTrackInfo {
                        track_id: spec.track_id,
                        codec: spec.codec_hint.clone(),
                        sample_rate: 0,
                        channels: 0,
                        extra_data: Vec::new(),
                        duration_secs: duration,
                        lang: spec.lang.clone(),
                        title: spec.title.clone(),
                        default: i == 0,
                        forced: false,
                        pcm_format: None,
                    }
                })
                .collect();

            info.audio = tracks.first().cloned();
            info.audio_tracks = tracks;
            active_audio_idx = Some(0);
            active_audio_track_id = Some(audio_specs[0].track_id);
            audio_stream = Some(a_stream);
        }

        log::info!(
            "dash: {} video segment(s), {:.1} s, {} audio track(s) from {label}",
            video.segments.len(),
            duration,
            info.audio_tracks.len()
        );

        Ok(Self {
            fetcher,
            init_cache,
            video,
            audio_specs,
            audio: audio_stream,
            active_audio_idx,
            pass_muxed_audio,
            video_track_id,
            active_audio_track_id,
            info,
            video_peek: None,
            audio_peek: None,
            video_done: false,
            audio_done: false,
            audio_floor: None,
            audio_end: None,
            start_point: 0.0,
        })
    }

    fn next_video_stream_packet(&mut self) -> Result<Option<Packet>> {
        loop {
            let Some(mut p) = self
                .video
                .next_packet(&mut self.fetcher, &mut self.init_cache)?
            else {
                return Ok(None);
            };
            match p.kind {
                TrackKind::Video => {
                    if let Some(id) = self.video_track_id {
                        p.track_id = id;
                    }
                    return Ok(Some(p));
                }
                TrackKind::Audio if self.pass_muxed_audio => {
                    if let Some(id) = self.active_audio_track_id {
                        p.track_id = id;
                    }
                    return Ok(Some(p));
                }
                _ => continue,
            }
        }
    }

    fn next_audio_stream_packet(&mut self) -> Result<Option<Packet>> {
        let Some(a) = self.audio.as_mut() else {
            return Ok(None);
        };
        loop {
            let Some(mut p) = a.next_packet(&mut self.fetcher, &mut self.init_cache)? else {
                return Ok(None);
            };
            if p.kind == TrackKind::Audio {
                if let Some(id) = self.active_audio_track_id {
                    p.track_id = id;
                }
                return Ok(Some(p));
            }
        }
    }
}

impl Demuxer for DashDemuxer {
    fn info(&self) -> &MediaInfo {
        &self.info
    }

    fn next_packet(&mut self) -> Result<Option<Packet>> {
        loop {
            if self.video_peek.is_none() && !self.video_done {
                self.video_peek = self.next_video_stream_packet()?;
                self.video_done = self.video_peek.is_none();
            }
            if self.audio_peek.is_none() && !self.audio_done && self.audio.is_some() {
                self.audio_peek = self.next_audio_stream_packet()?;
                self.audio_done = self.audio_peek.is_none();
            }

            let take_audio = match (&self.video_peek, &self.audio_peek) {
                (Some(v), Some(a)) => a.dts_secs < v.dts_secs,
                (None, Some(_)) => true,
                _ => false,
            };

            let pkt = if take_audio {
                self.audio_peek.take()
            } else {
                self.video_peek.take()
            };

            let Some(p) = pkt else {
                return Ok(None);
            };

            if p.kind == TrackKind::Audio {
                if self.audio_floor.is_some_and(|f| p.pts_secs + 1e-3 < f) {
                    continue;
                }
                self.audio_end = Some(p.pts_secs + p.duration_secs);
            }
            return Ok(Some(p));
        }
    }

    fn seek(&mut self, time_secs: f64) -> Result<()> {
        let clamped = if time_secs.is_finite() {
            time_secs.clamp(0.0, self.info.duration_secs.max(0.0))
        } else {
            0.0
        };

        self.video
            .seek(&mut self.fetcher, &mut self.init_cache, clamped)?;
        self.video_peek = None;
        self.audio_peek = None;
        self.video_done = false;
        self.audio_done = false;
        self.audio_floor = None;
        self.audio_end = None;
        self.start_point = clamped;

        if self.audio.is_some() {
            self.video_peek = self.next_video_stream_packet()?;
            self.video_done = self.video_peek.is_none();
            let align_at = self
                .video_peek
                .as_ref()
                .filter(|p| p.kind == TrackKind::Video)
                .map_or(clamped, |p| p.pts_secs.min(clamped));
            self.start_point = align_at;
            if let Some(a) = self.audio.as_mut() {
                a.seek(&mut self.fetcher, &mut self.init_cache, align_at)?;
            }
        }
        Ok(())
    }

    fn select_audio_track(&mut self, track_id: u32) -> Result<()> {
        if self.pass_muxed_audio {
            let tracks = &self.info.audio_tracks;
            let Some(idx) = tracks.iter().position(|t| t.track_id == track_id) else {
                return Err(err(format!("unknown DASH audio track id {track_id}")));
            };
            if let Some(d) = self.video.current.as_mut() {
                let id = d.info().audio_tracks.get(idx).map(|a| a.track_id);
                if let Some(id) = id {
                    d.select_audio_track(id)?;
                }
            }
            self.info.audio = Some(tracks[idx].clone());
            // The segments that follow play it too.
            self.video.audio_index = Some(idx);
            self.active_audio_track_id = Some(track_id);
            if self
                .video_peek
                .as_ref()
                .is_some_and(|p| p.kind == TrackKind::Audio)
            {
                self.video_peek = None;
            }
            return Ok(());
        }

        let Some(idx) = self.audio_specs.iter().position(|s| s.track_id == track_id) else {
            return Err(err(format!("unknown DASH audio track id {track_id}")));
        };

        if self.active_audio_idx == Some(idx) {
            return Ok(());
        }

        let at = self.audio_end.unwrap_or(self.start_point);
        let mut new_stream = SegmentStream::new(
            self.video.label.clone(),
            "audio",
            self.audio_specs[idx].segments.clone(),
        );
        new_stream.seek(&mut self.fetcher, &mut self.init_cache, at)?;

        if let Some(probe) = new_stream
            .current
            .as_ref()
            .and_then(|d| d.info().audio.clone())
        {
            let t = &mut self.info.audio_tracks[idx];
            t.codec = probe.codec;
            t.sample_rate = probe.sample_rate;
            t.channels = probe.channels;
            t.extra_data = probe.extra_data;
            t.pcm_format = probe.pcm_format;
        }

        self.audio = Some(new_stream);
        self.active_audio_idx = Some(idx);
        self.active_audio_track_id = Some(track_id);
        self.audio_peek = None;
        self.audio_done = false;
        self.audio_floor = Some(at);
        self.info.audio = Some(self.info.audio_tracks[idx].clone());
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use crate::io::test_server::{ServerOptions, TestServer};
    use crate::VideoCodec;
    use std::process::Command;

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(name: &str) -> Option<Self> {
            let dir =
                std::env::temp_dir().join(format!("veylo-dash-test-{}-{name}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).ok()?;
            Some(Self(dir))
        }

        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// Generates a 4 s H.264 video (160x120, 25 fps, GOP 25) + 2 separate
    /// AAC audio streams (stereo `eng`, mono `ita`) packaged as VOD MPEG-DASH
    /// with 2 s segments. Returns `None` if ffmpeg is unavailable.
    fn make_dash_fixture(dir: &Path) -> Option<PathBuf> {
        let mpd_path = dir.join("manifest.mpd");
        let status = Command::new("ffmpeg")
            .current_dir(dir)
            .args([
                "-hide_banner",
                "-loglevel",
                "error",
                "-y",
                "-f",
                "lavfi",
                "-i",
                "testsrc=size=160x120:rate=25:duration=4",
                "-f",
                "lavfi",
                "-i",
                "sine=frequency=440:sample_rate=48000:duration=4",
                "-f",
                "lavfi",
                "-i",
                "sine=frequency=880:sample_rate=48000:duration=4",
                "-map",
                "0:v",
                "-map",
                "1:a",
                "-map",
                "2:a",
                "-c:v",
                "libx264",
                "-g",
                "25",
                "-keyint_min",
                "25",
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
                "-metadata:s:a:0",
                "language=eng",
                "-metadata:s:a:1",
                "language=ita",
                "-f",
                "dash",
                "-seg_duration",
                "2",
                "-init_seg_name",
                "init-$RepresentationID$.m4s",
                "-media_seg_name",
                "chunk-$RepresentationID$-$Number%05d$.m4s",
                "manifest.mpd",
            ])
            .status()
            .ok()?;
        if !status.success() || !mpd_path.exists() {
            eprintln!("ffmpeg could not generate DASH fixture; skipping");
            return None;
        }
        Some(mpd_path)
    }

    fn collect_packets(d: &mut dyn Demuxer) -> Vec<Packet> {
        let mut out = Vec::new();
        while let Some(p) = d.next_packet().expect("next_packet") {
            out.push(p);
        }
        out
    }

    #[test]
    fn codec_selection_picks_highest_playable_video() {
        let xml = r#"<?xml version="1.0"?>
<MPD type="static" mediaPresentationDuration="PT4S">
  <Period>
    <AdaptationSet contentType="video" mimeType="video/mp4">
      <Representation id="unplayable" bandwidth="9000000" codecs="theora" width="1920" height="1080">
        <SegmentTemplate initialization="i-$RepresentationID$.m4s" media="c-$RepresentationID$-$Number$.m4s" duration="2" timescale="1"/>
      </Representation>
      <Representation id="low" bandwidth="500000" codecs="avc1.4d401e" width="640" height="360">
        <SegmentTemplate initialization="i-$RepresentationID$.m4s" media="c-$RepresentationID$-$Number$.m4s" duration="2" timescale="1"/>
      </Representation>
      <Representation id="high" bandwidth="2500000" codecs="hvc1.1.6.L120.90" width="1920" height="1080">
        <SegmentTemplate initialization="i-$RepresentationID$.m4s" media="c-$RepresentationID$-$Number$.m4s" duration="2" timescale="1"/>
      </Representation>
      <Representation id="vp9" bandwidth="1500000" codecs="vp09.00.31.08" width="1280" height="720">
        <SegmentTemplate initialization="i-$RepresentationID$.m4s" media="c-$RepresentationID$-$Number$.m4s" duration="2" timescale="1"/>
      </Representation>
    </AdaptationSet>
  </Period>
</MPD>"#;
        let m = parse_mpd(xml).unwrap();
        let (_, rep) = select_video_representation(&m.periods[0]).unwrap();
        assert_eq!(rep.id, "high");
        assert!(is_playable_video_codec("av01.0.04M.08"));
        assert!(is_playable_video_codec("vp09.00.31.08"));
        assert!(is_playable_video_codec("avc1.640028"));
        assert!(is_playable_video_codec("hvc1.1.6.L120.90"));
        assert!(!is_playable_video_codec("theora"));
    }

    #[test]
    fn dolby_vision_representations() {
        let xml = r#"<?xml version="1.0"?>
<MPD type="static" mediaPresentationDuration="PT4S" xmlns:scte214="urn:scte:dash:scte214-extensions">
  <Period>
    <AdaptationSet contentType="video" mimeType="video/mp4">
      <Representation id="p5" bandwidth="9000000" codecs="dvh1.05.06"/>
      <Representation id="p81" bandwidth="8000000" codecs="hvc1.2.4.L153.B0" scte214:supplementalCodecs="dvh1.08.06" scte214:supplementalProfiles="db1p"/>
      <Representation id="hdr10" bandwidth="7000000" codecs="hvc1.2.4.L153.B0"/>
      <Representation id="p10" bandwidth="6000000" codecs="dav1.10.09"/>
      <Representation id="p9" bandwidth="5000000" codecs="dvav.09.05"/>
      <Representation id="prop" bandwidth="4000000" codecs="hvc1.2.4.L150.B0">
        <SupplementalProperty schemeIdUri="urn:dolby:dash:dolbyvision:2014" value="dvhe.07.06"/>
      </Representation>
    </AdaptationSet>
    <AdaptationSet contentType="video" mimeType="video/mp4" codecs="hvc1.2.4.L153.B0">
      <EssentialProperty schemeIdUri="urn:example:supplemental-codecs" value="dvh1.08.07"/>
      <Representation id="set" bandwidth="1000"/>
    </AdaptationSet>
  </Period>
</MPD>"#;
        let m = parse_mpd(xml).unwrap();
        let p = &m.periods[0];
        let got: Vec<(&str, bool, Option<u8>)> = p
            .adaptation_sets
            .iter()
            .flat_map(|ad| {
                ad.representations.iter().map(move |r| {
                    (
                        r.id.as_str(),
                        is_playable_video_codec(effective_codecs(ad, r)),
                        dovi_profile_of(ad, r),
                    )
                })
            })
            .collect();
        assert_eq!(
            got,
            [
                ("p5", true, Some(5)),
                ("p81", true, Some(8)),
                ("hdr10", true, None),
                ("p10", true, Some(10)),
                ("p9", true, Some(9)),
                ("prop", true, Some(7)),
                ("set", true, Some(8)),
            ]
        );
        assert_eq!(
            p.adaptation_sets[0].representations[5].properties,
            [(
                "urn:dolby:dash:dolbyvision:2014".to_string(),
                "dvhe.07.06".to_string()
            )]
        );
        // DV representations are eligible and rank by bandwidth.
        let (_, rep) = select_video_representation(p).unwrap();
        assert_eq!(rep.id, "p5");
    }

    #[test]
    fn malformed_and_empty_manifests_return_errors() {
        let dir = TempDir::new("malformed").unwrap();
        let cases = [
            ("empty.mpd", ""),
            ("garbage.mpd", "not xml at all"),
            (
                "no_period.mpd",
                r#"<MPD type="static" mediaPresentationDuration="PT4S"></MPD>"#,
            ),
            (
                "no_video.mpd",
                r#"<MPD type="static" mediaPresentationDuration="PT4S"><Period>
                  <AdaptationSet contentType="audio" mimeType="audio/mp4">
                    <Representation id="a" bandwidth="64000" codecs="mp4a.40.2"/>
                  </AdaptationSet>
                </Period></MPD>"#,
            ),
            (
                "no_segments.mpd",
                r#"<MPD type="static"><Period>
                  <AdaptationSet contentType="video" mimeType="video/mp4">
                    <Representation id="v" bandwidth="500000" codecs="avc1.4d401e"/>
                  </AdaptationSet>
                </Period></MPD>"#,
            ),
            (
                "missing_seg.mpd",
                r#"<MPD type="static" mediaPresentationDuration="PT4S"><Period>
                  <AdaptationSet contentType="video" mimeType="video/mp4">
                    <Representation id="v" bandwidth="500000" codecs="avc1.4d401e">
                      <SegmentTemplate initialization="missing-init.m4s" media="missing-$Number$.m4s" timescale="1" duration="2" startNumber="1"/>
                    </Representation>
                  </AdaptationSet>
                </Period></MPD>"#,
            ),
        ];

        for (name, body) in cases {
            let p = dir.path().join(name);
            std::fs::write(&p, body).unwrap();
            assert!(
                DashDemuxer::open_file(&p).is_err(),
                "expected error for {name}"
            );
        }

        // Missing file path.
        assert!(DashDemuxer::open_file(&dir.path().join("does-not-exist.mpd")).is_err());

        // Remote URL cannot resolve file:// URIs.
        let remote = Location::Url(Url::parse("https://example.com/live/manifest.mpd").unwrap());
        assert!(remote.resolve("file:///etc/passwd").is_err());
        assert!(remote.resolve("ftp://example.com/seg.m4s").is_err());
        assert!(remote.resolve("").is_err());
    }

    #[test]
    fn debug_and_errors_do_not_leak_secrets() {
        let loc = Location::Url(
            Url::parse("https://cdn.example.com:8443/private/path/manifest.mpd?token=SUPERSECRET")
                .unwrap(),
        );
        let dbg = format!("{loc:?}");
        assert!(dbg.contains("cdn.example.com:8443"), "{dbg}");
        assert!(!dbg.contains("private"), "{dbg}");
        assert!(!dbg.contains("SUPERSECRET"), "{dbg}");
        assert!(!dbg.contains("token"), "{dbg}");

        let err = DashDemuxer::open_url(
            "ftp://cdn.example.com/video.mpd?token=SUPERSECRET",
            &[("Authorization".into(), "Bearer HEADERSECRET".into())],
        )
        .unwrap_err();
        let msg = err.to_string();
        assert!(!msg.contains("SUPERSECRET"), "{msg}");
        assert!(!msg.contains("HEADERSECRET"), "{msg}");
    }

    #[test]
    fn open_file_interleaves_tracks_seeks_and_switches_audio() {
        let Some(dir) = TempDir::new("file") else {
            return;
        };
        let Some(mpd_path) = make_dash_fixture(dir.path()) else {
            return;
        };

        let mut d = DashDemuxer::open_file(&mpd_path).expect("open local DASH MPD");
        let info = d.info().clone();
        let v = info.video.as_ref().expect("video track");
        assert_eq!(v.codec, VideoCodec::H264);
        assert_eq!((v.width, v.height), (160, 120));
        assert!(
            (info.duration_secs - 4.0).abs() < 0.2,
            "duration {}",
            info.duration_secs
        );
        assert_eq!(info.audio_tracks.len(), 2, "{:?}", info.audio_tracks);
        let a0 = info.audio_tracks[0].clone();
        let a1 = info.audio_tracks[1].clone();
        assert_ne!(a0.track_id, a1.track_id);
        assert_eq!(a0.codec, AudioCodec::Aac);
        assert_eq!(a0.channels, 2);
        assert_eq!(a0.lang, "eng");
        assert_eq!(a1.lang, "ita");
        assert_eq!(info.audio.as_ref(), Some(&a0));

        let init_after_open = d.init_fetches();
        assert_eq!(init_after_open, 2, "video + audio init fetched once each");

        let packets = collect_packets(&mut d);
        let video_count = packets
            .iter()
            .filter(|p| p.kind == TrackKind::Video)
            .count();
        let audio_count = packets
            .iter()
            .filter(|p| p.kind == TrackKind::Audio)
            .count();
        assert_eq!(video_count, 100, "4 s at 25 fps");
        assert!(audio_count > 100, "audio packets {audio_count}");
        assert!(
            packets
                .iter()
                .filter(|p| p.kind == TrackKind::Audio)
                .all(|p| p.track_id == a0.track_id),
            "only active audio track emitted"
        );
        // Packets are interleaved in non-decreasing DTS order.
        for pair in packets.windows(2) {
            assert!(
                pair[0].dts_secs <= pair[1].dts_secs + 1e-6,
                "out of DTS order: {} > {}",
                pair[0].dts_secs,
                pair[1].dts_secs
            );
        }
        // Init segments stayed cached across all media segments.
        assert_eq!(d.init_fetches(), init_after_open);
        assert!(d.video_segments_fetched() >= 2);

        // Seek into the second segment (t = 2.5 s).
        d.seek(2.5).expect("seek to 2.5s");
        let after_seek = collect_packets(&mut d);
        let first_v = after_seek
            .iter()
            .find(|p| p.kind == TrackKind::Video)
            .expect("video after seek");
        assert!(first_v.is_keyframe, "seek must land on keyframe");
        assert!(
            first_v.pts_secs >= 1.9 && first_v.pts_secs <= 2.6,
            "first video pts after seek: {}",
            first_v.pts_secs
        );
        let first_a = after_seek
            .iter()
            .find(|p| p.kind == TrackKind::Audio)
            .expect("audio after seek");
        assert!(
            first_a.pts_secs >= 1.5 && first_a.pts_secs <= 2.6,
            "first audio pts after seek: {}",
            first_a.pts_secs
        );

        // Switch audio track to the mono `ita` AdaptationSet.
        d.seek(0.0).expect("seek to 0");
        d.select_audio_track(a1.track_id).expect("switch to a1");
        assert_eq!(
            d.info().audio.as_ref().map(|a| a.track_id),
            Some(a1.track_id)
        );
        assert_eq!(d.info().audio.as_ref().map(|a| a.channels), Some(1));
        assert_eq!(
            d.info().audio.as_ref().map(|a| a.codec.clone()),
            Some(AudioCodec::Aac)
        );
        let switched = collect_packets(&mut d);
        let sw_audio: Vec<&Packet> = switched
            .iter()
            .filter(|p| p.kind == TrackKind::Audio)
            .collect();
        assert!(sw_audio.len() > 100);
        assert!(sw_audio.iter().all(|p| p.track_id == a1.track_id));

        // Unknown track id is rejected without changing active track.
        assert!(d.select_audio_track(9999).is_err());
        assert_eq!(
            d.info().audio.as_ref().map(|a| a.track_id),
            Some(a1.track_id)
        );

        // Non-finite and out-of-range seeks are safe.
        assert!(d.seek(f64::NAN).is_ok());
        assert!(d.seek(-5.0).is_ok());
        assert!(d.seek(999.0).is_ok());
    }

    #[test]
    fn open_url_uses_headers_matches_local_and_caches_init() {
        let Some(dir) = TempDir::new("http") else {
            return;
        };
        let Some(mpd_path) = make_dash_fixture(dir.path()) else {
            return;
        };

        let mut files: Vec<(String, Vec<u8>)> = Vec::new();
        for entry in std::fs::read_dir(dir.path()).unwrap() {
            let entry = entry.unwrap();
            let path = entry.path();
            if path.is_file() {
                let name = path.file_name().unwrap().to_string_lossy().to_string();
                let route = format!("/dash/{name}");
                files.push((route, std::fs::read(&path).unwrap()));
            }
        }
        let routes: Vec<(&str, Vec<u8>)> =
            files.iter().map(|(k, v)| (k.as_str(), v.clone())).collect();
        let opts = ServerOptions {
            required_header: Some(("x-dash-auth".into(), "topsecret".into())),
            ..ServerOptions::default()
        };
        let server = TestServer::start(routes, opts);
        let url = server.url("/dash/manifest.mpd?sig=URLSECRET");
        let headers = vec![("X-Dash-Auth".to_string(), "topsecret".to_string())];

        // Missing header fails cleanly without leaking URL query or secret.
        let e = DashDemuxer::open_url(&url, &[]).unwrap_err();
        let msg = e.to_string();
        assert!(!msg.contains("URLSECRET"), "{msg}");
        assert!(!msg.contains("topsecret"), "{msg}");

        let mut http = DashDemuxer::open_url(&url, &headers).expect("open over http");
        let mut local = DashDemuxer::open_file(&mpd_path).expect("open local");
        assert_eq!(http.info(), local.info());

        let http_pkts = collect_packets(&mut http);
        let local_pkts = collect_packets(&mut local);
        assert_eq!(http_pkts.len(), local_pkts.len());
        assert_eq!(http_pkts, local_pkts);
        assert_eq!(http.init_fetches(), 2);

        // The next segments download while the first ones play: at the
        // boundary nothing waits for the server, which no longer answers.
        let from = server.state.seen().len();
        let mut ahead = DashDemuxer::open_url(&url, &headers).unwrap();
        for s in [Some(&ahead.video), ahead.audio.as_ref()] {
            s.unwrap().prefetcher.as_ref().unwrap().wait_settled();
        }
        server
            .state
            .hang
            .store(true, std::sync::atomic::Ordering::SeqCst);
        let started = Instant::now();
        let mut pkts = Vec::new();
        while ahead.video.current_index != Some(1)
            || ahead.audio.as_ref().unwrap().current_index != Some(1)
        {
            pkts.push(ahead.next_packet().unwrap().expect("two segments"));
        }
        assert!(started.elapsed() < Duration::from_secs(5));
        server
            .state
            .hang
            .store(false, std::sync::atomic::Ordering::SeqCst);
        pkts.extend(collect_packets(&mut ahead));
        assert_eq!(pkts, local_pkts);
        assert_eq!(ahead.video.prefetch_hits + 1, ahead.video.segments_fetched);
        let mut paths: Vec<String> = server.state.seen()[from..]
            .iter()
            .map(|q| q.path.clone())
            .collect();
        let requests = paths.len();
        paths.sort();
        paths.dedup();
        assert_eq!(paths.len(), requests, "each URL once: {paths:?}");

        // Debug never exposes query strings.
        let dbg = format!("{http:?}");
        assert!(!dbg.contains("URLSECRET"), "{dbg}");
        assert!(!dbg.contains("sig="), "{dbg}");

        // Seeking over HTTP jumps straight to the target segment.
        http.seek(2.5).expect("http seek");
        let after = collect_packets(&mut http);
        let first_v = after
            .iter()
            .find(|p| p.kind == TrackKind::Video)
            .expect("video after http seek");
        assert!(first_v.is_keyframe);
        assert!(first_v.pts_secs >= 1.9 && first_v.pts_secs <= 2.6);
        assert_eq!(http.init_fetches(), 2);
    }

    #[test]
    fn oversized_response_is_rejected() {
        let server = TestServer::start(
            vec![("/big.mpd", vec![b'x'; (MAX_MPD_BYTES as usize) + 1024])],
            ServerOptions::default(),
        );
        let url = server.url("/big.mpd?secret=HIDE");
        let err = DashDemuxer::open_url(&url, &[]).unwrap_err();
        let msg = err.to_string();
        assert!(msg.contains("larger than"), "{msg}");
        assert!(!msg.contains("HIDE"), "{msg}");
    }

    fn ffmpeg_ok(dir: &Path, args: &[&str]) -> bool {
        Command::new("ffmpeg")
            .current_dir(dir)
            .args(["-hide_banner", "-loglevel", "error", "-y"])
            .args(args)
            .status()
            .is_ok_and(|s| s.success())
    }

    const VIDEO_IN: [&str; 4] = [
        "-f",
        "lavfi",
        "-i",
        "testsrc=size=160x120:rate=25:duration=4",
    ];
    const H264: [&str; 12] = [
        "-c:v",
        "libx264",
        "-g",
        "25",
        "-keyint_min",
        "25",
        "-sc_threshold",
        "0",
        "-bf",
        "2",
        "-pix_fmt",
        "yuv420p",
    ];

    #[test]
    fn live_manifests_are_refused_clearly() {
        let dir = TempDir::new("dynamic").unwrap();
        let p = dir.path().join("live.mpd");
        std::fs::write(
            &p,
            r#"<MPD type="dynamic"><Period><AdaptationSet contentType="video">
              <Representation id="v" bandwidth="1" codecs="avc1.4d401e">
                <SegmentTemplate media="s-$Number$.m4s" initialization="i.m4s" duration="2"/>
              </Representation></AdaptationSet></Period></MPD>"#,
        )
        .unwrap();
        let e = DashDemuxer::open_file(&p).unwrap_err();
        assert!(e.to_string().contains("live (dynamic)"), "{e}");
    }

    #[test]
    fn base_urls_join_like_a_browser_and_fail_over() {
        let root = Location::Url(Url::parse("https://a.example/x/manifest.mpd?t=1").unwrap());
        let mpd = vec![
            "https://cdn1.example/base/".to_string(),
            "https://cdn2.example/b/".into(),
        ];
        let period = vec!["../p/".to_string()];
        let rep = vec!["v/".to_string()];
        let bases = base_candidates(&root, [&mpd, &period, &[], &rep]).unwrap();
        let urls: Vec<String> = bases
            .iter()
            .map(|b| match b {
                Location::Url(u) => u.to_string(),
                Location::Path(_) => unreachable!(),
            })
            .collect();
        assert_eq!(
            urls,
            ["https://cdn1.example/p/v/", "https://cdn2.example/p/v/"]
        );
        let seg = join_ref(&bases[0], "seg-1.m4s?x=2").unwrap();
        assert_eq!(
            seg,
            Location::Url(Url::parse("https://cdn1.example/p/v/seg-1.m4s?x=2").unwrap())
        );
        // An absolute path keeps the host; no BaseURL keeps the manifest's.
        assert_eq!(
            join_ref(&root, "/abs/s.m4s").unwrap(),
            Location::Url(Url::parse("https://a.example/abs/s.m4s").unwrap())
        );
        assert!(join_ref(&root, "file:///etc/passwd").is_err());
        // Local manifests: a directory BaseURL stays a directory (Unix
        // paths: Windows has no absolute path without a drive).
        #[cfg(unix)]
        {
            let local = Location::Path(PathBuf::from("/srv/media/manifest.mpd"));
            let dir = join_ref(&local, "video/").unwrap();
            assert_eq!(
                join_ref(&dir, "s1.m4s").unwrap(),
                Location::Path(PathBuf::from("/srv/media/video/s1.m4s"))
            );
        }
    }

    #[test]
    fn presentation_time_offset_moves_packets_with_segments() {
        let xml = r#"<MPD type="static" mediaPresentationDuration="PT8S">
          <Period start="PT0S" duration="PT4S"><AdaptationSet contentType="video">
            <Representation id="v" bandwidth="1" codecs="avc1.4d401e">
              <SegmentTemplate media="s-$Number$.m4s" initialization="i.m4s" timescale="1000"
                 duration="2000" presentationTimeOffset="10000"/>
            </Representation></AdaptationSet></Period>
          <Period duration="PT4S"><AdaptationSet contentType="video">
            <Representation id="v" bandwidth="1" codecs="avc1.4d401e">
              <SegmentTemplate media="t-$Number$.m4s" initialization="j.m4s" timescale="1" duration="2"/>
            </Representation></AdaptationSet></Period></MPD>"#;
        let m = parse_mpd(xml).unwrap();
        let root = Location::Url(Url::parse("https://h.example/m.mpd").unwrap());
        let mut f = Fetcher::new(&[], None);
        let p0 = &m.periods[0];
        let (ad, rep) = select_video_representation(p0).unwrap();
        let segs = resolve_segments(&mut f, &root, &m, p0, ad, rep, 0.0).unwrap();
        // The media's own time 10 s is presentation time 0.
        assert!((segs[0].time_offset + 10.0).abs() < 1e-9);
        assert!(segs[0].start_secs.abs() < 1e-9);
        assert!((segs[1].start_secs - 2.0).abs() < 1e-9);
        let p1 = &m.periods[1];
        let (ad, rep) = select_video_representation(p1).unwrap();
        let segs = resolve_segments(&mut f, &root, &m, p1, ad, rep, 4.0).unwrap();
        assert!((segs[0].start_secs - 4.0).abs() < 1e-9);
        assert!((segs[0].time_offset - 4.0).abs() < 1e-9);
        assert_eq!(segs[1].media.media, "t-2.m4s");
    }

    #[test]
    fn sidx_parsing() {
        let mut b = Vec::new();
        b.extend_from_slice(&[0, 0, 0, 8]);
        b.extend_from_slice(b"free");
        let body_len = 4 + 4 + 4 + 4 + 4 + 2 + 2 + 2 * 12;
        b.extend_from_slice(&(8 + body_len as u32).to_be_bytes());
        b.extend_from_slice(b"sidx");
        b.extend_from_slice(&[0, 0, 0, 0]); // version 0, flags
        b.extend_from_slice(&1u32.to_be_bytes()); // reference_ID
        b.extend_from_slice(&1000u32.to_be_bytes()); // timescale
        b.extend_from_slice(&500u32.to_be_bytes()); // earliest
        b.extend_from_slice(&16u32.to_be_bytes()); // first_offset
        b.extend_from_slice(&[0, 0, 0, 2]); // reserved, count
        for (size, dur) in [(100u32, 2000u32), (200, 1500)] {
            b.extend_from_slice(&size.to_be_bytes());
            b.extend_from_slice(&dur.to_be_bytes());
            b.extend_from_slice(&0x9000_0000u32.to_be_bytes());
        }
        let idx = parse_sidx(&b, 1000).unwrap();
        assert_eq!(idx.timescale, 1000);
        assert_eq!(idx.earliest, 500);
        assert_eq!(idx.first_offset, 1000 + b.len() as u64 + 16);
        assert_eq!(idx.refs, vec![(100, 2000), (200, 1500)]);
        assert!(parse_sidx(&b[..20], 0).is_err());
        assert!(parse_sidx(b"\0\0\0\x08free", 0).is_err());
    }

    /// Video packets of a file opened directly (no DASH), for comparisons.
    fn video_pts(path: &Path) -> Vec<f64> {
        let mut d = crate::demux::open_file(path).unwrap();
        let mut out = Vec::new();
        while let Some(p) = d.next_packet().unwrap() {
            if p.kind == TrackKind::Video {
                out.push(p.pts_secs);
            }
        }
        out
    }

    #[test]
    fn segment_list_single_file_over_http_without_ranges() {
        let Some(dir) = TempDir::new("seglist") else {
            return;
        };
        let mut args: Vec<&str> = VIDEO_IN.to_vec();
        args.extend(H264);
        args.extend([
            "-f",
            "dash",
            "-seg_duration",
            "2",
            "-single_file",
            "1",
            "-single_file_name",
            "media-$RepresentationID$.mp4",
            "manifest.mpd",
        ]);
        if !ffmpeg_ok(dir.path(), &args) {
            return;
        }
        let xml = std::fs::read_to_string(dir.path().join("manifest.mpd")).unwrap();
        assert!(
            xml.contains("SegmentList") && xml.contains("mediaRange"),
            "{xml}"
        );
        let mut local = DashDemuxer::open_file(&dir.path().join("manifest.mpd")).unwrap();
        let local_pkts = collect_packets(&mut local);
        assert_eq!(
            local_pkts
                .iter()
                .filter(|p| p.kind == TrackKind::Video)
                .count(),
            100
        );
        // Over a server that ignores Range: the ranges are cut from the stream.
        let routes = vec![
            ("/d/manifest.mpd", xml.clone().into_bytes()),
            (
                "/d/media-0.mp4",
                std::fs::read(dir.path().join("media-0.mp4")).unwrap(),
            ),
        ];
        let server = TestServer::start(
            routes,
            ServerOptions {
                ignore_ranges: true,
                ..ServerOptions::default()
            },
        );
        let mut http = DashDemuxer::open_url(&server.url("/d/manifest.mpd"), &[]).unwrap();
        assert_eq!(collect_packets(&mut http), local_pkts);
    }

    #[test]
    fn a_chosen_muxed_audio_track_stays_chosen() {
        let Some(dir) = TempDir::new("muxed") else {
            return;
        };
        let mut args: Vec<&str> = VIDEO_IN.to_vec();
        args.extend(["-f", "lavfi", "-i", "sine=frequency=440:duration=4"]);
        args.extend(["-f", "lavfi", "-i", "sine=frequency=880:duration=4"]);
        args.extend(["-map", "0:v", "-map", "1:a", "-map", "2:a", "-c:a", "aac"]);
        args.extend(H264);
        args.extend(["-f", "hls", "-hls_time", "1", "-hls_playlist_type", "vod"]);
        args.extend(["-hls_segment_type", "fmp4", "-hls_segment_filename"]);
        args.extend(["s%d.m4s", "v.m3u8"]);
        if !ffmpeg_ok(dir.path(), &args) {
            return;
        }
        let count = (0..)
            .take_while(|i| dir.path().join(format!("s{i}.m4s")).exists())
            .count();
        assert!(count >= 2);
        let xml = format!(
            r#"<MPD type="static" mediaPresentationDuration="PT4S"><Period>
              <AdaptationSet contentType="video" mimeType="video/mp4">
              <SegmentTemplate initialization="init.mp4" media="s$Number$.m4s" startNumber="0" duration="{}" timescale="1000"/>
              <Representation id="v" bandwidth="1" codecs="avc1.64000b" width="160" height="120"/>
              </AdaptationSet></Period></MPD>"#,
            4000 / count
        );
        let mpd = dir.path().join("m.mpd");
        std::fs::write(&mpd, &xml).unwrap();
        let audio = |d: &mut dyn Demuxer, track: usize| -> Vec<Vec<u8>> {
            let id = d.info().audio_tracks[track].track_id;
            d.select_audio_track(id).unwrap();
            collect_packets(d)
                .into_iter()
                .filter(|p| p.kind == TrackKind::Audio)
                .inspect(|p| assert_eq!(p.track_id, id))
                .map(|p| p.data)
                .collect()
        };
        let list = dir.path().join("v.m3u8");
        for track in [1, 0] {
            let mut hls = crate::demux::hls::HlsDemuxer::open_file(&list).unwrap();
            let mut dash = DashDemuxer::open_file(&mpd).unwrap();
            let want = audio(&mut hls, track);
            assert!(want.len() > 100);
            assert_eq!(audio(&mut dash, track), want, "track {track}");
        }
    }

    #[test]
    fn segment_base_with_sidx_and_two_periods() {
        let Some(dir) = TempDir::new("segbase") else {
            return;
        };
        let mut args: Vec<&str> = VIDEO_IN.to_vec();
        args.extend(H264);
        args.extend([
            "-an",
            "-f",
            "mp4",
            "-frag_duration",
            "2000000",
            "-movflags",
            "+dash+global_sidx",
            "v.mp4",
        ]);
        if !ffmpeg_ok(dir.path(), &args) {
            return;
        }
        let file = std::fs::read(dir.path().join("v.mp4")).unwrap();
        let sidx = file.windows(4).position(|w| w == b"sidx").unwrap() - 4;
        let size = u32::from_be_bytes(file[sidx..sidx + 4].try_into().unwrap()) as usize;
        let rep = format!(
            r#"<Representation id="v" bandwidth="1" codecs="avc1.64000b" width="160" height="120">
              <BaseURL>v.mp4</BaseURL>
              <SegmentBase indexRange="{}-{}"><Initialization range="0-{}"/></SegmentBase>
            </Representation>"#,
            sidx,
            sidx + size - 1,
            sidx - 1
        );
        let xml = format!(
            r#"<MPD type="static" mediaPresentationDuration="PT8S">
              <Period duration="PT4S"><AdaptationSet contentType="video">{rep}</AdaptationSet></Period>
              <Period duration="PT4S"><AdaptationSet contentType="video">{rep}</AdaptationSet></Period>
            </MPD>"#
        );
        let mpd = dir.path().join("two.mpd");
        std::fs::write(&mpd, &xml).unwrap();
        let mut d = DashDemuxer::open_file(&mpd).unwrap();
        assert!((d.info().duration_secs - 8.0).abs() < 1e-6);
        let pkts = collect_packets(&mut d);
        let mut pts: Vec<f64> = pkts
            .iter()
            .filter(|p| p.kind == TrackKind::Video)
            .map(|p| p.pts_secs)
            .collect();
        pts.sort_by(f64::total_cmp);
        let mut once = video_pts(&dir.path().join("v.mp4"));
        once.sort_by(f64::total_cmp);
        assert_eq!(pts.len(), 2 * once.len(), "both periods play");
        // The second period continues 4 s later on the same timeline.
        for (a, b) in once.iter().zip(&pts[once.len()..]) {
            assert!((b - a - 4.0).abs() < 1e-3, "{a} vs {b}");
        }
        // Seeking into the second period.
        d.seek(5.0).unwrap();
        let first = collect_packets(&mut d)
            .into_iter()
            .find(|p| p.kind == TrackKind::Video)
            .unwrap();
        assert!(
            first.pts_secs >= 3.9 && first.pts_secs <= 5.0,
            "{}",
            first.pts_secs
        );
    }

    #[test]
    fn credentials_stay_on_the_manifest_origin() {
        let Some(dir) = TempDir::new("origins") else {
            return;
        };
        let Some(_) = make_dash_fixture(dir.path()) else {
            return;
        };
        let mut files: Vec<(String, Vec<u8>)> = Vec::new();
        for entry in std::fs::read_dir(dir.path()).unwrap() {
            let path = entry.unwrap().path();
            let name = path.file_name().unwrap().to_string_lossy().to_string();
            files.push((format!("/c/{name}"), std::fs::read(&path).unwrap()));
        }
        let cdn = TestServer::start(
            files.iter().map(|(k, v)| (k.as_str(), v.clone())).collect(),
            ServerOptions::default(),
        );
        // The manifest (behind a redirect) points at the CDN with a BaseURL.
        let xml = std::fs::read_to_string(dir.path().join("manifest.mpd")).unwrap();
        let xml = xml.replacen(
            "<Period",
            &format!("<BaseURL>{}</BaseURL><Period", cdn.url("/c/")),
            1,
        );
        let origin = TestServer::start(
            vec![("/real/m.mpd", xml.into_bytes())],
            ServerOptions {
                required_header: Some(("authorization".into(), "Bearer SECRET".into())),
                redirects: vec![("/m.mpd".into(), "/real/m.mpd".into())],
                ..ServerOptions::default()
            },
        );
        let headers = vec![("Authorization".to_string(), "Bearer SECRET".to_string())];
        let mut d = DashDemuxer::open_url(&origin.url("/m.mpd"), &headers).unwrap();
        assert_eq!(
            collect_packets(&mut d)
                .iter()
                .filter(|p| p.kind == TrackKind::Video)
                .count(),
            100
        );
        let seen = cdn.state.seen();
        assert!(!seen.is_empty());
        assert!(seen
            .iter()
            .all(|q| !q.headers.contains_key("authorization")));
    }
}
