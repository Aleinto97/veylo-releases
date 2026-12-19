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
//!   declare one).
//! - Lists separate audio `AdaptationSet`s as tracks in [`MediaInfo::audio_tracks`]
//!   (track ids `AUDIO_TRACK_BASE + index`) and switches between them with
//!   [`Demuxer::select_audio_track`]. When a manifest has no separate audio
//!   `AdaptationSet`s, any muxed audio inside the video segments is exposed.
//! - Fetches each init segment once and caches it by [`Location`].
//! - Demuxes fMP4 media segments with [`Mp4Demuxer::open_segment`], interleaves
//!   video and audio packets in DTS order, reports duration from the MPD, and
//!   seeks by jumping directly to the target segment.
//! - Enforces strict size bounds (MPD 4 MiB, init 16 MiB, segment 64 MiB) and
//!   never panics on malformed, empty, or truncated manifests or missing segments.
//!
//! Privacy: manifest/segment URLs (paths, queries, tokens) and header values are
//! never logged or included in error messages; only the host (or `"local file"`)
//! is reported.

use std::collections::HashMap;
use std::fmt;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use reqwest::blocking::{Client, Response};
use reqwest::header::{HeaderMap, HeaderName, HeaderValue, ACCEPT_ENCODING};
use reqwest::StatusCode;
use url::Url;

use super::dash_mpd::{
    expand_segments, parse_mpd, DashAdaptationSet, DashManifest, DashPeriod, DashRepresentation,
    MAX_MPD_BYTES as MPD_BYTE_LIMIT,
};
use super::mp4::Mp4Demuxer;
use crate::{
    AudioCodec, AudioTrackInfo, Demuxer, MediaInfo, Packet, PlayerError, Result, TrackKind,
};

/// Largest MPD manifest accepted (4 MiB).
const MAX_MPD_BYTES: u64 = MPD_BYTE_LIMIT as u64;
/// Largest fMP4 initialization segment accepted (16 MiB).
const MAX_INIT_BYTES: u64 = 16 << 20;
/// Largest fMP4 media segment accepted (64 MiB).
const MAX_SEGMENT_BYTES: u64 = 64 << 20;
/// Maximum buffer preallocated from a server-declared `Content-Length` (16 MiB).
const PREALLOC_CAP: u64 = 16 << 20;
/// Track ids for separate audio AdaptationSets (`AUDIO_TRACK_BASE + index`).
const AUDIO_TRACK_BASE: u32 = 0x0001_0000;
/// HTTP request timeout.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
/// Maximum retries on transient HTTP failures (5xx, 429, timeout).
const MAX_HTTP_RETRIES: u32 = 2;
/// Maximum retry backoff.
const MAX_BACKOFF: Duration = Duration::from_millis(500);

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
            return match u.scheme() {
                "http" | "https" => Ok(Location::Url(u)),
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

fn is_loopback(url: &Url) -> bool {
    match url.host() {
        Some(url::Host::Domain(d)) => d.eq_ignore_ascii_case("localhost"),
        Some(url::Host::Ipv4(ip)) => ip.is_loopback(),
        Some(url::Host::Ipv6(ip)) => ip.is_loopback(),
        None => false,
    }
}

// ---------------------------------------------------------------------------
// Fetching
// ---------------------------------------------------------------------------

enum FetchFailure {
    Transient(String),
    Fatal(String),
}

fn describe_reqwest_error(e: reqwest::Error) -> FetchFailure {
    let transient = e.is_timeout() || e.is_connect() || e.is_request() || e.is_body();
    let e = e.without_url();
    let mut msg = e.to_string();
    let mut source = std::error::Error::source(&e);
    while let Some(s) = source {
        msg.push_str(": ");
        msg.push_str(&s.to_string());
        source = s.source();
    }
    if transient {
        FetchFailure::Transient(msg)
    } else {
        FetchFailure::Fatal(msg)
    }
}

fn build_headers(pairs: &[(String, String)]) -> Result<HeaderMap> {
    let mut map = HeaderMap::new();
    for (name, value) in pairs {
        let name = HeaderName::from_bytes(name.trim().as_bytes())
            .map_err(|_| PlayerError::Network("invalid HTTP header name".into()))?;
        let mut value = HeaderValue::from_str(value.trim())
            .map_err(|_| PlayerError::Network(format!("invalid value for HTTP header {name}")))?;
        value.set_sensitive(true);
        map.append(name, value);
    }
    map.insert(ACCEPT_ENCODING, HeaderValue::from_static("identity"));
    Ok(map)
}

fn read_limited(resp: Response, limit: u64) -> std::result::Result<Vec<u8>, FetchFailure> {
    let hint = resp
        .content_length()
        .map_or(0, |n| n.min(limit).min(PREALLOC_CAP));
    let mut body = Vec::with_capacity(usize::try_from(hint).unwrap_or(0));
    let mut reader = resp.take(limit.saturating_add(1));
    let mut chunk = vec![0u8; 64 << 10];
    loop {
        match reader.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => body.extend_from_slice(&chunk[..n]),
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(e) => {
                return Err(FetchFailure::Transient(format!(
                    "reading body: {}",
                    e.kind()
                )))
            }
        }
    }
    if body.len() as u64 > limit {
        return Err(FetchFailure::Fatal(format!(
            "response larger than {limit} bytes"
        )));
    }
    Ok(body)
}

struct Fetcher {
    headers: Vec<(String, String)>,
    header_map: Option<HeaderMap>,
    client: Option<Client>,
}

impl Fetcher {
    fn new(headers: &[(String, String)]) -> Self {
        Self {
            headers: headers.to_vec(),
            header_map: None,
            client: None,
        }
    }

    fn client(&mut self, url: &Url) -> Result<Client> {
        if let Some(c) = &self.client {
            return Ok(c.clone());
        }
        let header_map = build_headers(&self.headers)?;
        let (client, _) = crate::io::http::shared_client(is_loopback(url), REQUEST_TIMEOUT)
            .map_err(|e| {
                let (FetchFailure::Transient(m) | FetchFailure::Fatal(m)) =
                    describe_reqwest_error(e);
                PlayerError::Network(format!("HTTP client setup: {m}"))
            })?;
        self.header_map = Some(header_map);
        self.client = Some(client.clone());
        Ok(client)
    }

    fn fetch(&mut self, loc: &Location, what: &str, limit: u64) -> Result<Vec<u8>> {
        match loc {
            Location::Path(p) => {
                let f = std::fs::File::open(p)
                    .map_err(|e| err(format!("DASH {what} could not be opened: {}", e.kind())))?;
                let mut buf = Vec::new();
                f.take(limit.saturating_add(1))
                    .read_to_end(&mut buf)
                    .map_err(|e| err(format!("DASH {what} could not be read: {}", e.kind())))?;
                if buf.len() as u64 > limit {
                    return Err(err(format!("DASH {what} larger than {limit} bytes")));
                }
                Ok(buf)
            }
            Location::Url(url) => {
                let client = self.client(url)?;
                let headers = self.header_map.clone().unwrap_or_default();
                let label = host_label(url);
                let mut tries = 0u32;
                loop {
                    match Self::try_get(&client, &headers, url, limit) {
                        Ok(body) => return Ok(body),
                        Err(FetchFailure::Transient(msg)) if tries < MAX_HTTP_RETRIES => {
                            let backoff =
                                Duration::from_millis(100 << tries.min(4)).min(MAX_BACKOFF);
                            log::warn!(
                                "dash: {label} {what} failed ({msg}); retry {} of {} in {backoff:?}",
                                tries + 1,
                                MAX_HTTP_RETRIES
                            );
                            std::thread::sleep(backoff);
                            tries += 1;
                        }
                        Err(FetchFailure::Transient(msg) | FetchFailure::Fatal(msg)) => {
                            return Err(PlayerError::Network(format!(
                                "DASH {what} from {label}: {msg}"
                            )));
                        }
                    }
                }
            }
        }
    }

    fn try_get(
        client: &Client,
        headers: &HeaderMap,
        url: &Url,
        limit: u64,
    ) -> std::result::Result<Vec<u8>, FetchFailure> {
        let resp = client
            .get(url.clone())
            .headers(headers.clone())
            .send()
            .map_err(describe_reqwest_error)?;
        let status = resp.status();
        if status.is_server_error()
            || status == StatusCode::TOO_MANY_REQUESTS
            || status == StatusCode::REQUEST_TIMEOUT
        {
            return Err(FetchFailure::Transient(format!("HTTP {status}")));
        }
        if !status.is_success() {
            return Err(FetchFailure::Fatal(format!("HTTP {status}")));
        }
        read_limited(resp, limit)
    }

    fn fetch_text(&mut self, loc: &Location, what: &str) -> Result<String> {
        let bytes = self.fetch(loc, what, MAX_MPD_BYTES)?;
        String::from_utf8(bytes).map_err(|_| err(format!("DASH {what} is not UTF-8 text")))
    }
}

// ---------------------------------------------------------------------------
// Manifest selection helpers
// ---------------------------------------------------------------------------

const PLAYABLE_VIDEO_PREFIXES: &[&str] = &[
    "avc1", "avc3", "hvc1", "hev1", "dvh1", "dvhe", "vp09", "vp9", "av01",
];

const AUDIO_CODEC_PREFIXES: &[&str] = &["mp4a", "opus", "flac", "ac-3", "ec-3", "vorbis"];

fn effective_codecs<'a>(adaptation: &'a DashAdaptationSet, rep: &'a DashRepresentation) -> &'a str {
    rep.codecs
        .as_deref()
        .or(adaptation.codecs.as_deref())
        .unwrap_or("")
        .trim()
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

#[derive(Clone)]
struct ResolvedSegment {
    number: u64,
    url: Location,
    init_url: Option<Location>,
    start_secs: f64,
    duration_secs: f64,
}

fn resolve_segments(
    base: &Location,
    manifest: &DashManifest,
    period: &DashPeriod,
    adaptation: &DashAdaptationSet,
    rep: &DashRepresentation,
) -> Result<Vec<ResolvedSegment>> {
    let expanded = expand_segments(manifest, period, adaptation, rep);
    let mut out = Vec::with_capacity(expanded.len());
    for seg in expanded {
        let url = base.resolve(&seg.url)?;
        let init_url = seg
            .init_url
            .as_deref()
            .map(|u| base.resolve(u))
            .transpose()?;
        out.push(ResolvedSegment {
            number: seg.number,
            url,
            init_url,
            start_secs: seg.start_secs,
            duration_secs: seg.duration_secs,
        });
    }
    Ok(out)
}

struct InitCache {
    entries: HashMap<Location, Arc<Vec<u8>>>,
    fetches: u64,
}

impl InitCache {
    fn new() -> Self {
        Self {
            entries: HashMap::new(),
            fetches: 0,
        }
    }

    fn get_or_fetch(&mut self, fetcher: &mut Fetcher, loc: &Location) -> Result<Arc<Vec<u8>>> {
        if let Some(cached) = self.entries.get(loc) {
            return Ok(Arc::clone(cached));
        }
        let bytes = fetcher.fetch(loc, "init segment", MAX_INIT_BYTES)?;
        let arc = Arc::new(bytes);
        self.entries.insert(loc.clone(), Arc::clone(&arc));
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
    segments_fetched: u64,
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
            segments_fetched: 0,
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
        let init_loc = seg.init_url.as_ref().ok_or_else(|| {
            err(format!(
                "DASH {} segment missing init URL",
                self.what_prefix
            ))
        })?;
        let init_bytes = init_cache.get_or_fetch(fetcher, init_loc)?;
        let what = format!("{} segment {}", self.what_prefix, seg.number);
        let seg_bytes = fetcher.fetch(&seg.url, &what, MAX_SEGMENT_BYTES)?;
        let mut demux = Mp4Demuxer::open_segment(&init_bytes, &seg_bytes)?;
        self.segments_fetched += 1;

        // Detect whether segment timestamps are already absolute (tfdt >= ~seg.start_secs)
        // or relative to 0.
        let mut offset = 0.0;
        if seg.start_secs > 0.1 {
            if let Ok(Some(first)) = demux.next_packet() {
                if first.pts_secs < seg.start_secs * 0.5 && first.pts_secs < 0.1 {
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
    /// every request. URLs and header values are never logged.
    pub fn open_url(url: &str, headers: &[(String, String)]) -> Result<Self> {
        let parsed =
            Url::parse(url).map_err(|_| PlayerError::Network("invalid DASH URL".into()))?;
        if parsed.scheme() != "http" && parsed.scheme() != "https" {
            return Err(PlayerError::Network(format!(
                "unsupported URL scheme {:?}",
                parsed.scheme()
            )));
        }
        Self::open_location(Location::Url(parsed), Fetcher::new(headers))
    }

    /// Opens a local `.mpd` manifest, resolving relative segment paths on disk.
    pub fn open_file(path: &Path) -> Result<Self> {
        Self::open_location(Location::Path(path.to_path_buf()), Fetcher::new(&[]))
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
        let xml = fetcher.fetch_text(&loc, "manifest")?;
        Self::open_xml(loc, fetcher, &xml)
    }

    fn open_xml(loc: Location, mut fetcher: Fetcher, xml: &str) -> Result<Self> {
        let label = loc.label();
        let manifest = parse_mpd(xml)?;
        if manifest.periods.is_empty() {
            return Err(err("DASH manifest has no <Period> elements"));
        }

        // Find the first period containing a playable video AdaptationSet.
        let (period, video_ad, video_rep) = manifest
            .periods
            .iter()
            .find_map(|p| select_video_representation(p).map(|(ad, rep)| (p, ad, rep)))
            .ok_or_else(|| err("DASH manifest has no playable video AdaptationSet"))?;

        let video_segments = resolve_segments(&loc, &manifest, period, video_ad, video_rep)?;
        if video_segments.is_empty() {
            return Err(err("DASH video representation has no segments"));
        }

        // Resolve any separate audio AdaptationSets in the same period.
        let mut audio_specs = Vec::new();
        for ad in &period.adaptation_sets {
            if !is_audio_adaptation(ad) {
                continue;
            }
            let Some(rep) = select_audio_representation(ad) else {
                continue;
            };
            let segments = resolve_segments(&loc, &manifest, period, ad, rep)?;
            if segments.is_empty() {
                continue;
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
            .or(period.duration)
            .filter(|d| d.is_finite() && *d > 0.0)
            .unwrap_or_else(|| video.total_duration());

        info.duration_secs = duration;
        if let Some(v) = info.video.as_mut() {
            v.duration_secs = duration;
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
            if !self
                .info
                .audio_tracks
                .iter()
                .any(|t| t.track_id == track_id)
            {
                return Err(err(format!("unknown DASH audio track id {track_id}")));
            }
            if let Some(d) = self.video.current.as_mut() {
                d.select_audio_track(track_id)?;
            }
            self.active_audio_track_id = Some(track_id);
            self.info.audio = self
                .info
                .audio_tracks
                .iter()
                .find(|t| t.track_id == track_id)
                .cloned();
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
}
