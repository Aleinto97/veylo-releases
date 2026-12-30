//! A film in segments, as HLS and DASH give it, read as one.
//!
//! A playlist or a manifest names what there is: qualities of the picture
//! ([`Rung`]), sound and subtitles in files of their own ([`Rendition`]), and
//! where the list of the segments of each is ([`Listing`]). From there on
//! both are the same:
//!
//! - The picture begins with the quality that suits the device, its screen
//!   and the line ([`super::quality`]), in the segment that holds the place
//!   asked for; when that quality cannot be had, with the next one.
//! - Every stream (picture, sound, subtitles) has a [`Lane`]: its list, and a
//!   thread that loads ahead of it what the memory for a film holds and keeps
//!   a part of what went by ([`super::loader`]), with the keys and init
//!   sections the segments need.
//! - Another quality takes over at the first boundary that is not loaded yet,
//!   on the same timeline: its segments follow those of the first in the one
//!   list. A download that would come too late is given up for a smaller one.
//! - Timestamps stay continuous: one [`TsClock`] goes from segment to segment
//!   (fMP4 segments have absolute times and one offset), each run between two
//!   discontinuities is anchored where the list puts it, and a time base that
//!   starts over without a word is anchored anew.
//! - A live list is loaded again while what it had is played, so that its next
//!   segment is on its way when it is due. When the stream went on without us
//!   or began anew, picture and sound jump to its newest segments together.
//! - A segment that is gone is left out; the film goes on after it.
//!
//! Privacy: playlist, segment and key URLs (paths, queries, tokens), header
//! values and key bytes are never logged or put into errors; only the host is.

use std::collections::{HashMap, VecDeque};
use std::fmt;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};
use veylo_base::log;

use veylo_base::url::Url;

use super::loader::{Came, Id, Loaded, Loader, Loads, Reserve, Room, Sample, Taken, Wanted};
use super::mp4::Mp4Demuxer;
use super::packed::PackedAudio;
use super::quality::{self, Abr, Choice, Quality, StreamHints};
use super::ts::{TsClock, TsDemuxer};
use crate::io::net::{Download, HttpGetter};
use crate::io::CancelToken;
use crate::subs::ttml;
use crate::subs::vtt::VttCue;
use crate::{
    AudioCodec, AudioTrackInfo, Demuxer, MediaInfo, Packet, PlayerError, Result, SubtitleCodec,
    SubtitleTrackInfo, TrackKind, VideoCodec, VideoTrackInfo,
};

#[path = "aes128.rs"]
pub(super) mod aes128;

/// Largest playlist accepted.
const MAX_PLAYLIST_BYTES: u64 = 16 << 20;
/// Largest segment accepted (a 10 s segment at 200 Mb/s is 250 MB).
const MAX_SEGMENT_BYTES: u64 = 256 << 20;
/// Largest fMP4 init section accepted.
const MAX_INIT_BYTES: u64 = 16 << 20;
/// Largest key response read (AES-128 keys are 16 bytes).
const MAX_KEY_BYTES: u64 = 1024;
/// Longest stall of one HTTP wait (connect, each body read).
const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
/// Most seconds of a film loaded ahead, and most segments.
const AHEAD_SECS: f64 = 40.0;
const AHEAD_SEGMENTS: usize = 64;
/// Segments from the end of a live list where playback starts.
pub(super) const LIVE_START_SEGMENTS: usize = 3;
/// Live: what the server no longer lists is forgotten once it is this many.
const LIVE_TRIM_SLACK: usize = 32;
/// Boundaries that are looked at for one that another quality has too.
const CHANGE_BOUNDS: usize = 8;
/// Two boundaries this close are one.
const SAME_BOUND_SECS: f64 = 0.1;
/// Segments in a row that are left out before the film counts as gone.
const MOST_MISSING: u32 = 3;
/// A quality that could not be had is asked for again after this long.
const ASK_AGAIN: Duration = Duration::from_secs(60);
/// How often a download under way is looked at.
const LOOK_EVERY: Duration = Duration::from_millis(250);
/// What the player still has when a segment is used up.
const PLAYER_HOLDS_SECS: f64 = 1.5;
/// Track ids of separate sound and of subtitles: `BASE + index` (clear of
/// MPEG-TS PIDs and MP4 track ids).
pub(super) const RENDITION_TRACK_BASE: u32 = 0x0001_0000;
const TEXT_TRACK_BASE: u32 = 0x0002_0000;
/// Subtitles are looked for this far ahead of the picture.
const TEXT_AHEAD_SECS: f64 = 5.0;

fn err(msg: impl Into<String>) -> PlayerError {
    PlayerError::Demux(msg.into())
}

// ---------------------------------------------------------------------------
// What a list says
// ---------------------------------------------------------------------------

/// Where a list or a segment lives. `Debug` never shows URL paths or queries.
#[derive(Clone, PartialEq, Eq, Hash)]
pub enum Location {
    Url(Url),
    Path(PathBuf),
}

impl fmt::Debug for Location {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Location({})", self.label())
    }
}

impl Location {
    /// Resolves the URI of a playlist or manifest against this location.
    pub fn resolve(&self, reference: &str) -> Result<Location> {
        let r = reference.trim();
        if r.is_empty() {
            return Err(err("empty URI in a playlist"));
        }
        let has_scheme = r.split_once(':').is_some_and(|(s, _)| {
            s.len() > 1
                && s.chars()
                    .all(|c| c.is_ascii_alphanumeric() || "+.-".contains(c))
        });
        if has_scheme {
            let u = Url::parse(r).map_err(|_| err("invalid URI in a playlist"))?;
            return match u.scheme() {
                "http" | "https" if self.may_name(&u) => Ok(Location::Url(u)),
                "http" | "https" => Err(err("a playlist points into the home network")),
                // A remote playlist must not read local files.
                "file" if matches!(self, Location::Url(_)) => {
                    Err(err("a remote playlist cannot reference a file:// URI"))
                }
                "file" => u
                    .to_file_path()
                    .map(Location::Path)
                    .ok_or_else(|| err("invalid file:// URI in a playlist")),
                s => Err(err(format!("unsupported URI scheme {s:?} in a playlist"))),
            };
        }
        match self {
            Location::Url(base) => base
                .join(r)
                .map(Location::Url)
                .map_err(|_| err("invalid relative URI in a playlist")),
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

    /// Whether a playlist here may name `target`: one from the internet has no business with the
    /// devices at home.
    fn may_name(&self, target: &Url) -> bool {
        match self {
            Location::Url(own) => veylo_http::may_name(own, target),
            Location::Path(_) => true,
        }
    }

    /// Text safe for logs and errors: the host, or "local file".
    pub fn label(&self) -> String {
        match self {
            Location::Url(url) => {
                let host = url.host_str().unwrap_or("unknown-host");
                match url.port() {
                    Some(p) => format!("{host}:{p}"),
                    None => host.to_string(),
                }
            }
            Location::Path(_) => "local file".to_string(),
        }
    }
}

/// A part of a resource.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ByteRange {
    pub offset: u64,
    pub length: u64,
}

/// AES-128 decryption of a segment or init section.
#[derive(Clone, PartialEq, Eq)]
pub struct SegmentKey {
    /// Where the 16-byte key is fetched from; never logged.
    pub uri: Location,
    /// The explicit `IV`, or the media sequence number (RFC 8216 §5.2).
    pub iv: [u8; 16],
}

impl fmt::Debug for SegmentKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "SegmentKey(AES-128, {:?})", self.uri)
    }
}

/// What the segments after it refer to: an fMP4 init section, or the
/// programme tables of MPEG-TS ones.
#[derive(Debug, Clone, PartialEq)]
pub struct InitSection {
    pub location: Location,
    /// Where else it is, should it not be there.
    pub mirrors: Vec<Location>,
    pub byte_range: Option<ByteRange>,
    pub key: Option<SegmentKey>,
}

/// One media segment.
#[derive(Debug, Clone, PartialEq)]
pub struct Segment {
    pub location: Location,
    /// Where else it is, should it not be there.
    pub mirrors: Vec<Location>,
    /// How long it plays, as its list says.
    pub duration: f64,
    /// Where it begins in the film.
    pub start: f64,
    /// Its number in the list.
    pub sequence: u64,
    /// The run it belongs to: each has a time base of its own.
    pub discontinuity: u64,
    pub byte_range: Option<ByteRange>,
    /// Shared by every segment it covers.
    pub init: Option<Arc<InitSection>>,
    /// AES-128 decryption, when a key applies (shared by the segments of a
    /// key with an explicit IV).
    pub key: Option<Arc<SegmentKey>>,
    /// The server says itself that it does not have it.
    pub gap: bool,
    /// Seconds from its own times to those of the film, where a manifest
    /// says so.
    pub offset: Option<f64>,
    /// Which quality it is of ([`Rung`]).
    pub variant: u32,
}

/// The segments of one stream.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct MediaPlaylist {
    pub target_duration: f64,
    pub media_sequence: u64,
    /// The number of the run the list begins in.
    pub discontinuity_sequence: u64,
    pub segments: Vec<Segment>,
    /// The list is final.
    pub ended: bool,
    /// It grows, and nothing is taken off it (`EVENT`): a film being written.
    pub event: bool,
    /// Where to begin, from its start (or, below 0, from its end).
    pub start_offset: Option<f64>,
}

impl MediaPlaylist {
    /// Sum of segment durations.
    pub fn duration(&self) -> f64 {
        self.segments.iter().map(|s| s.duration).sum()
    }

    /// Index of the segment holding `time_secs` (clamped to the list).
    pub fn segment_at(&self, time_secs: f64) -> usize {
        self.segments
            .iter()
            .rposition(|s| s.start <= time_secs + 1e-6)
            .unwrap_or(0)
    }

    /// Where the last segment ends.
    fn end(&self) -> f64 {
        self.segments.last().map_or(0.0, |s| s.start + s.duration)
    }

    /// Moves all times by `secs`.
    fn shift(&mut self, secs: f64) {
        for s in &mut self.segments {
            s.start += secs;
        }
    }

    /// Where a live list is entered: near its end, unless it says otherwise.
    fn live_start(&self) -> usize {
        let edge = self.segments.len().saturating_sub(LIVE_START_SEGMENTS);
        match self.start_offset {
            Some(at) if at >= 0.0 => {
                let first = self.segments.first().map_or(0.0, |s| s.start);
                self.segment_at(first + at).min(edge)
            }
            Some(before) => self.segment_at(self.end() + before).min(edge),
            None if self.event => 0,
            None => edge,
        }
    }

    /// Segment `i` begins at `starts` in truth: the lengths a list gives are
    /// rounded, all of them alike.
    fn learn_start(&mut self, i: usize, starts: f64) {
        let Some(first) = self.segments.first().map(|s| s.start) else {
            return;
        };
        let Some(said) = self.segments.get(i).map(|s| s.start - first) else {
            return;
        };
        let factor = (starts - first) / said;
        if said <= 0.0 || !factor.is_finite() || !(0.5..2.0).contains(&factor) {
            return;
        }
        for s in &mut self.segments {
            s.start = first + (s.start - first) * factor;
            s.duration *= factor;
        }
    }
}

// ---------------------------------------------------------------------------
// What there is
// ---------------------------------------------------------------------------

/// How a list of segments is had.
#[derive(Clone)]
pub(super) enum Listing {
    /// A playlist to load.
    Playlist(Location),
    /// It is here, with where it is loaded again from when it grows.
    Here(Box<MediaPlaylist>, Option<Location>),
    /// It has to be found out from the file (a DASH `SegmentBase`).
    Asked(Arc<Ask>),
}
/// Finds out from the file what a playlist would say.
type Ask = dyn Fn(&mut Fetcher) -> Result<MediaPlaylist> + Send + Sync;

impl fmt::Debug for Listing {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Listing::Playlist(l) => write!(f, "Playlist({})", l.label()),
            Listing::Here(l, _) => write!(f, "Here({} segments)", l.segments.len()),
            Listing::Asked(_) => write!(f, "Asked"),
        }
    }
}

impl Listing {
    fn load(&self, fetcher: &mut Fetcher, what: &str) -> Result<(MediaPlaylist, Option<Location>)> {
        let (list, from) = match self {
            Listing::Playlist(loc) => (fetcher.playlist(loc, what, None)?, Some(loc.clone())),
            Listing::Here(list, from) => ((**list).clone(), from.clone()),
            Listing::Asked(ask) => (ask(fetcher)?, None),
        };
        if list.segments.is_empty() {
            return Err(err(format!("{what} has no segments")));
        }
        Ok((list, from))
    }
}

/// One quality of the picture (and its sound, where that is in it).
#[derive(Debug, Clone)]
pub(super) struct Rung {
    pub quality: Quality,
    /// The group its separate sound is in, and whether all of that is in
    /// files of its own.
    pub sound_group: Option<String>,
    pub sound_apart: bool,
    pub listing: Listing,
}

/// Sound or subtitles in files of their own.
#[derive(Debug, Clone, Default)]
pub(super) struct Rendition {
    pub name: String,
    pub language: String,
    pub default: bool,
    pub autoselect: bool,
    pub forced: bool,
    pub channels: Option<u16>,
    /// Its codec where it is known beforehand.
    pub codec: Option<AudioCodec>,
    /// `None`: it is in the segments of the picture.
    pub listing: Option<Listing>,
}

/// A film as its playlist or manifest describes it.
#[derive(Default)]
pub(super) struct Presentation {
    /// Where it comes from, safe to show.
    pub label: String,
    /// By ascending bandwidth.
    pub rungs: Vec<Rung>,
    /// Those of the group the chosen rung names (see [`Rung::sound_group`]).
    pub sounds: HashMap<String, Vec<Rendition>>,
    pub texts: Vec<Rendition>,
    /// The length, where it is not that of the list.
    pub duration: Option<f64>,
}

// ---------------------------------------------------------------------------
// Fetching
// ---------------------------------------------------------------------------

/// Loads lists and segments from HTTP(S) (see [`HttpGetter`]: headers scoped
/// to the origin of the film, retries, cancellation) or local files.
#[derive(Clone)]
pub(super) struct Fetcher {
    pub http: HttpGetter,
    /// "HLS" or "DASH", for errors.
    kind: &'static str,
    /// Retries the last download needed (a sign of a bad line).
    last_retries: u32,
    /// Which of the places a manifest gives answered last.
    place: Arc<AtomicUsize>,
}

impl Fetcher {
    pub fn new(
        kind: &'static str,
        headers: &[(String, String)],
        cancel: Option<CancelToken>,
    ) -> Self {
        Self {
            http: HttpGetter::new(headers, REQUEST_TIMEOUT, cancel),
            kind,
            last_retries: 0,
            place: Arc::default(),
        }
    }

    /// The whole resource at `loc`, or `range` of it, and where it was found
    /// (the final URL after redirects), for the URIs in it.
    pub fn fetch(
        &mut self,
        loc: &Location,
        range: Option<ByteRange>,
        what: &str,
        limit: u64,
        job: Option<&Arc<Download>>,
    ) -> Result<(Vec<u8>, Location)> {
        self.last_retries = 0;
        let what = format!("{} {what}", self.kind);
        match loc {
            Location::Path(p) => {
                let failed =
                    |e: std::io::Error| err(format!("{what} cannot be read: {}", e.kind()));
                let mut file = std::fs::File::open(p).map_err(failed)?;
                let mut bytes = Vec::new();
                let most = range.map_or(limit, |r| r.length);
                if let Some(r) = range {
                    file.seek(SeekFrom::Start(r.offset)).map_err(failed)?;
                }
                let read = file.take(most.min(limit).saturating_add(1));
                { read }.read_to_end(&mut bytes).map_err(failed)?;
                if bytes.len() as u64 > limit || most > limit {
                    return Err(err(format!("{what} larger than {limit} bytes")));
                }
                if let Some(r) = range {
                    if (bytes.len() as u64) < r.length {
                        return Err(err(format!("{what}: byte range outside the file")));
                    }
                    bytes.truncate(usize::try_from(r.length).unwrap_or(usize::MAX));
                }
                Ok((bytes, loc.clone()))
            }
            Location::Url(url) => {
                let range = range.map(|r| (r.offset, r.length));
                let (bytes, found) = self.http.get(url, range, limit, &what, job)?;
                self.last_retries = self.http.last_retries;
                Ok((bytes, Location::Url(found)))
            }
        }
    }

    /// `loc`, from there or one of its `mirrors`: the place that answered
    /// last is asked first, and one that fails is asked no more than once
    /// while there are others.
    pub fn fetch_any(
        &mut self,
        loc: &Location,
        mirrors: &[Location],
        range: Option<ByteRange>,
        what: &str,
        limit: u64,
        job: Option<&Arc<Download>>,
    ) -> Result<Vec<u8>> {
        let places: Vec<&Location> = std::iter::once(loc).chain(mirrors).collect();
        let first = self.place.load(Ordering::Relaxed) % places.len();
        let order = (0..places.len()).map(|n| (first + n) % places.len());
        let mut last = None;
        for (n, i) in order.enumerate() {
            let others = n + 1 < places.len();
            self.http.be_patient(!others);
            let answer = self.fetch(places[i], range, what, limit, job);
            self.http.be_patient(true);
            match answer {
                Ok((bytes, _)) => {
                    if places.len() > 1 {
                        self.place.store(i, Ordering::Relaxed);
                    }
                    return Ok(bytes);
                }
                Err(e) if self.stopped() || job.is_some_and(|j| j.is_stopped()) => return Err(e),
                Err(e) => {
                    if others {
                        let host = places[i].label();
                        log::warn!("{what} from {host} failed ({e}); trying the next place");
                    }
                    last = Some(e);
                }
            }
        }
        Err(last.unwrap_or_else(|| err(format!("{what}: no place to load it from"))))
    }

    /// A text file. (Only its URIs and tags matter: a title in an old
    /// alphabet does no harm, and some servers compress it unasked.)
    pub fn text(
        &mut self,
        loc: &Location,
        what: &str,
        limit: u64,
        job: Option<&Arc<Download>>,
    ) -> Result<(String, Location)> {
        let (bytes, base) = self.fetch(loc, None, what, limit, job)?;
        Ok((super::manifest_text(bytes, limit)?, base))
    }

    fn playlist(
        &mut self,
        loc: &Location,
        what: &str,
        job: Option<&Arc<Download>>,
    ) -> Result<MediaPlaylist> {
        let (text, base) = self.text(loc, what, MAX_PLAYLIST_BYTES, job)?;
        match super::hls::parse_playlist(&text, &base)? {
            super::hls::Playlist::Media(list) => Ok(list),
            super::hls::Playlist::Master(_) => Err(err("nested HLS master playlists")),
        }
    }

    /// Whoever waits here has something else to do, or nothing any more.
    fn stopped(&self) -> bool {
        self.http.cancelled() || self.http.given_up()
    }
}

/// The status a server refused with, as the error of a download says it.
pub(super) fn http_status(e: &PlayerError) -> Option<u16> {
    let text = match e {
        PlayerError::Network(m) => m,
        _ => return None,
    };
    let after = text.rsplit_once("HTTP ")?.1;
    after.get(..3)?.parse().ok()
}

/// Whether this one resource is not to be had, while the server answers.
fn is_gone(e: &PlayerError) -> bool {
    http_status(e).is_some_and(|s| (400..500).contains(&s))
}

// ---------------------------------------------------------------------------
// The loader's work
// ---------------------------------------------------------------------------

/// An initialisation section and its bytes.
type Init = (Arc<InitSection>, Arc<Vec<u8>>);

/// What the streams of one film share.
#[derive(Default)]
struct Common {
    /// Keys by URI. Never logged.
    keys: Mutex<HashMap<Location, [u8; 16]>>,
    inits: Mutex<VecDeque<Init>>,
    #[cfg(test)]
    key_fetches: std::sync::atomic::AtomicU64,
    #[cfg(test)]
    init_fetches: std::sync::atomic::AtomicU64,
}

/// Init sections that are kept: those of a few qualities.
const INITS_KEPT: usize = 16;

fn locked<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    // Plain data: a panic elsewhere cannot leave it half written.
    m.lock().unwrap_or_else(|e| e.into_inner())
}

impl Common {
    fn init(&self, of: &InitSection) -> Option<Arc<Vec<u8>>> {
        let inits = locked(&self.inits);
        inits
            .iter()
            .find(|(i, _)| **i == *of)
            .map(|i| Arc::clone(&i.1))
    }

    fn keep_init(&self, of: &Arc<InitSection>, bytes: Vec<u8>) -> Arc<Vec<u8>> {
        #[cfg(test)]
        self.init_fetches
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let bytes = Arc::new(bytes);
        let mut inits = locked(&self.inits);
        inits.push_back((Arc::clone(of), Arc::clone(&bytes)));
        if inits.len() > INITS_KEPT {
            inits.pop_front();
        }
        bytes
    }

    fn keep_key(&self, uri: &Location, bytes: &[u8]) -> Result<[u8; 16]> {
        #[cfg(test)]
        self.key_fetches
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let key: [u8; 16] = bytes.try_into().map_err(|_| {
            err(format!(
                "AES-128 key from {} has {} bytes, expected 16",
                uri.label(),
                bytes.len()
            ))
        })?;
        locked(&self.keys).insert(uri.clone(), key);
        Ok(key)
    }
}

/// A list that came, for the reader.
enum News {
    /// The live list, loaded again.
    Live(MediaPlaylist, Instant),
    /// The quality that `asked` was for takes over with segment `index` of
    /// its list, where segment `at` was to come.
    Change {
        asked: Id,
        to: usize,
        list: MediaPlaylist,
        from: Option<Location>,
        at: usize,
        index: usize,
    },
    /// It does not list that place yet, or cannot be had.
    NoChange {
        asked: Id,
        to: usize,
        error: Option<PlayerError>,
    },
}

/// What a lane has its loader do.
#[derive(Clone)]
pub(super) enum Job {
    Segment(Box<Segment>),
    Live(LiveJob),
    Change(Box<ChangeJob>),
}

/// The live list again.
#[derive(Clone)]
pub(super) struct LiveJob {
    from: Location,
    /// The last segment that is known.
    after: u64,
    variant: u32,
    target: f64,
    /// When the list was loaded last.
    loaded: Instant,
}

/// Another quality.
#[derive(Clone)]
pub(super) struct ChangeJob {
    to: usize,
    listing: Listing,
    point: ChangePoint,
}

/// Where another quality may take over.
#[derive(Debug, Clone)]
struct ChangePoint {
    /// The first segment that may come from it, and where that one and those
    /// after it begin (time, number).
    at: usize,
    bounds: Vec<(f64, u64)>,
    /// Neither list grows.
    ended: bool,
    /// Whether the segments are fMP4, when known.
    fmp4: Option<bool>,
}

impl ChangePoint {
    /// Which of the boundaries `list` has too, and the segment of it that
    /// begins there: `(boundary, segment)`. With none in common it is the
    /// first one, and the segment that holds it. A live list is moved onto
    /// the film's time. `None`: a live one that does not list it yet.
    fn place(&self, list: &mut MediaPlaylist) -> Result<Option<(usize, usize)>> {
        let &(start, sequence) = self
            .bounds
            .first()
            .ok_or_else(|| err("nothing is left to play"))?;
        if list.segments.is_empty() {
            return Err(err("the list of another quality is empty"));
        }
        let place = if self.ended {
            if !list.ended {
                return Err(err("the list of another quality is live"));
            }
            if start >= list.end() - 1e-3 {
                return Err(err("the list of another quality ends sooner"));
            }
            let begins = |t: f64| {
                let same = |s: &Segment| (s.start - t).abs() < SAME_BOUND_SECS;
                list.segments.iter().position(same)
            };
            let bounds = self.bounds.iter().enumerate();
            let common = bounds
                .filter_map(|(k, b)| begins(b.0).map(|i| (k, i)))
                .next();
            common.unwrap_or_else(|| (0, list.segment_at(start)))
        } else {
            let Some(i) = list.segments.iter().position(|s| s.sequence == sequence) else {
                return Ok(None);
            };
            list.shift(start - list.segments[i].start);
            (0, i)
        };
        let fmp4 = list.segments[place.1].init.is_some();
        if self.fmp4.is_some_and(|f| f != fmp4) {
            return Err(err("another quality uses another container"));
        }
        Ok(Some(place))
    }
}

/// Something fetched on a thread of its own, beside the segment that needs it.
struct Beside {
    rx: std::sync::mpsc::Receiver<Result<Vec<u8>>>,
}

impl Beside {
    fn fetch(
        fetcher: &Fetcher,
        loc: &Location,
        mirrors: &[Location],
        range: Option<ByteRange>,
        what: &'static str,
        limit: u64,
        job: &Arc<Download>,
    ) -> Self {
        let (tx, rx) = std::sync::mpsc::sync_channel(1);
        let mut fetcher = fetcher.clone();
        let (loc, mirrors) = (loc.clone(), mirrors.to_vec());
        // (It ends with the segment it is for, and does not count for its progress.)
        let own = Arc::new(Download::beside(job));
        let work = move || {
            let _ = tx.send(fetcher.fetch_any(&loc, &mirrors, range, what, limit, Some(&own)));
        };
        let thread = std::thread::Builder::new().name("veylo-segment-key".into());
        if let Err(e) = thread.spawn(work) {
            log::warn!("no thread to load a {what} on ({e})");
        }
        Self { rx }
    }

    fn wait(self, what: &str) -> Result<Vec<u8>> {
        let lost = |_| err(format!("the {what} was not loaded"));
        self.rx.recv().map_err(lost)?
    }
}

/// Does what a lane's loader is asked for, on its thread.
struct Worker {
    fetcher: Fetcher,
    common: Arc<Common>,
    mail: Arc<Mutex<Vec<News>>>,
    label: String,
}

impl Worker {
    /// Loads a segment with the key and the init section it needs. What is
    /// not here yet comes beside it, not one round trip after the other.
    fn segment(&mut self, seg: &Segment, job: &Arc<Download>) -> Result<(Loaded, Sample)> {
        let what = format!("segment {}", seg.sequence);
        let began = Instant::now();
        let key = |k: &SegmentKey| locked(&self.common.keys).get(&k.uri).copied();
        let init = seg.init.as_ref();
        let init_here = init.and_then(|i| self.common.init(i));
        let load_init = init.filter(|_| init_here.is_none()).map(|i| {
            let range = i.byte_range;
            let what = "init section";
            Beside::fetch(
                &self.fetcher,
                &i.location,
                &i.mirrors,
                range,
                what,
                MAX_INIT_BYTES,
                job,
            )
        });
        let mut keys: Vec<&SegmentKey> = seg.key.as_deref().into_iter().collect();
        if load_init.is_some() {
            keys.extend(init.and_then(|i| i.key.as_ref()));
        }
        keys.dedup_by(|a, b| a.uri == b.uri);
        let load_keys: Vec<(&Location, Beside)> = keys
            .into_iter()
            .filter(|k| key(k).is_none())
            .map(|k| {
                let from = &k.uri;
                let load = Beside::fetch(&self.fetcher, from, &[], None, "key", MAX_KEY_BYTES, job);
                (from, load)
            })
            .collect();
        let (from, range) = (&seg.location, seg.byte_range);
        let bytes = self.fetcher.fetch_any(
            from,
            &seg.mirrors,
            range,
            &what,
            MAX_SEGMENT_BYTES,
            Some(job),
        )?;
        let (secs, wire) = (began.elapsed().as_secs_f64(), bytes.len());
        let retries = self.fetcher.last_retries;
        for (uri, load) in load_keys {
            self.common.keep_key(uri, &load.wait("key")?)?;
        }
        let decrypt = |k: Option<&SegmentKey>, bytes: Vec<u8>, what: &str| -> Result<Vec<u8>> {
            let Some(k) = k else { return Ok(bytes) };
            let secret = locked(&self.common.keys).get(&k.uri).copied();
            let secret = secret.ok_or_else(|| err(format!("{what}: its key is missing")))?;
            aes128::cbc_decrypt_segment(&secret, &k.iv, bytes)
                .map_err(|e| err(format!("{what}: AES-128 decryption failed: {e}")))
        };
        let init = match (init_here, load_init, init) {
            (Some(here), ..) => Some(here),
            (None, Some(load), Some(of)) => {
                let bytes = decrypt(of.key.as_ref(), load.wait("init section")?, "init section")?;
                Some(self.common.keep_init(of, bytes))
            }
            _ => None,
        };
        let bytes = Arc::new(decrypt(seg.key.as_deref(), bytes, &what)?);
        let sample = Sample {
            id: id_of(seg),
            bytes: wire,
            secs,
            retries,
            plays: seg.duration,
        };
        Ok((Loaded { bytes, init }, sample))
    }

    /// Loads the live list until it has something new. Asked too often, a
    /// server says no: RFC 8216 (6.3.4) allows it once per target duration,
    /// and after half of one when nothing had changed.
    fn live(&mut self, live: &LiveJob, job: &Arc<Download>) -> Result<Vec<Wanted<Job>>> {
        let target = Duration::from_secs_f64(live.target.max(1.0));
        let patience = Instant::now() + (target * 3).max(Duration::from_secs(10));
        let mut due = live.loaded + target;
        loop {
            let wait = due.saturating_duration_since(Instant::now());
            if !self.fetcher.http.sleep(wait, Some(job)) {
                return Err(crate::io::net::cancelled("live playlist"));
            }
            let list = self
                .fetcher
                .playlist(&live.from, "live playlist", Some(job))?;
            let loaded = Instant::now();
            let new = list.follows(live.after);
            let (ended, target_now) = (list.ended, list.target_duration);
            let mut next: Vec<Wanted<Job>> = Vec::new();
            let mut last = live.after;
            // (What does not follow on is the reader's to see.)
            for s in list
                .segments
                .iter()
                .skip(new.unwrap_or(list.segments.len()))
            {
                last = s.sequence;
                let mut s = s.clone();
                s.variant = live.variant;
                next.extend(wanted(&s));
            }
            if new.is_none_or(|n| n < list.segments.len()) || ended {
                if new.is_some() && !ended {
                    let live = LiveJob {
                        after: last,
                        target: if target_now > 0.0 {
                            target_now
                        } else {
                            live.target
                        },
                        loaded,
                        ..live.clone()
                    };
                    next.push(live.wanted());
                }
                locked(&self.mail).push(News::Live(list, loaded));
                return Ok(next);
            }
            if loaded >= patience {
                return Err(PlayerError::Network(format!(
                    "HLS live playlist from {} stopped updating",
                    self.label
                )));
            }
            let half = target / 2;
            due = loaded + half.clamp(Duration::from_millis(500), Duration::from_secs(5));
        }
    }

    fn change(&mut self, change: &ChangeJob, job: &Arc<Download>) -> News {
        let (asked, to) = (change.id(), change.to);
        let what = "variant playlist";
        let list = match &change.listing {
            Listing::Playlist(loc) => {
                let list = self.fetcher.playlist(loc, what, Some(job));
                list.map(|l| (l, Some(loc.clone())))
            }
            listing => listing.load(&mut self.fetcher, what),
        };
        let placed = list.and_then(|(mut list, from)| {
            let place = change.point.place(&mut list)?;
            Ok(place.map(|(skip, index)| (list, from, skip, index)))
        });
        match placed {
            Ok(Some((list, from, skip, index))) => News::Change {
                asked,
                to,
                list,
                from,
                at: change.point.at + skip,
                index,
            },
            Ok(None) => News::NoChange {
                asked,
                to,
                error: None,
            },
            Err(e) => News::NoChange {
                asked,
                to,
                error: Some(e),
            },
        }
    }
}

impl Loads for Worker {
    type Job = Job;

    fn load(&mut self, wanted: &Wanted<Job>, download: &Arc<Download>) -> Result<Came<Job>> {
        match &wanted.job {
            Job::Segment(seg) => {
                let (loaded, sample) = self.segment(seg, download)?;
                Ok(Came::Segment(loaded, sample))
            }
            Job::Live(live) => self.live(live, download).map(Came::List),
            Job::Change(change) => {
                let news = self.change(change, download);
                locked(&self.mail).push(news);
                Ok(Came::List(Vec::new()))
            }
        }
    }
}

fn id_of(seg: &Segment) -> Id {
    Id {
        variant: seg.variant,
        number: seg.sequence,
    }
}

/// The job of loading `seg`, unless the server does not have it.
fn wanted(seg: &Segment) -> Option<Wanted<Job>> {
    (!seg.gap).then(|| Wanted {
        id: id_of(seg),
        ends: seg.start + seg.duration,
        plays: seg.duration,
        job: Job::Segment(Box::new(seg.clone())),
    })
}

impl LiveJob {
    fn id(&self) -> Id {
        Id {
            variant: Id::LIST,
            number: self.after,
        }
    }

    fn wanted(self) -> Wanted<Job> {
        Wanted {
            id: self.id(),
            ends: 0.0,
            plays: 0.0,
            job: Job::Live(self),
        }
    }
}

impl ChangeJob {
    fn id(&self) -> Id {
        let place = self.point.bounds.first().map_or(0, |b| b.1);
        Id {
            variant: Id::CHANGE,
            number: (self.to as u64) << 48 ^ place,
        }
    }

    fn wanted(self) -> Wanted<Job> {
        Wanted {
            id: self.id(),
            ends: 0.0,
            plays: 0.0,
            job: Job::Change(Box::new(self)),
        }
    }
}

impl MediaPlaylist {
    /// Index of the first segment after number `after`. `None`: this list
    /// does not go on from there (the stream left us behind, or began anew).
    fn follows(&self, after: u64) -> Option<usize> {
        let (first, last) = (
            self.segments.first()?.sequence,
            self.segments.last()?.sequence,
        );
        // Back by more than its own length: no old copy (a load or two
        // behind), the numbers began again.
        let window = self.segments.len() as u64;
        let restarted = last.saturating_add(window) < after;
        if restarted || first > after.saturating_add(1) {
            return None;
        }
        let new = self.segments.iter().position(|s| s.sequence > after);
        Some(new.unwrap_or(self.segments.len()))
    }
}

// ---------------------------------------------------------------------------
// A list and its loader
// ---------------------------------------------------------------------------

/// The part of a list that another quality took the place of, until the
/// first segment of that one has shown that it plays.
struct Tail {
    at: usize,
    segments: Vec<Segment>,
    ended: bool,
    live_from: Option<Location>,
    variant: u32,
}

/// The list of one stream with all that was played and comes next, whichever
/// quality it is of, and the thread that loads it.
pub(super) struct Lane {
    list: MediaPlaylist,
    /// Where the list is loaded again from while it grows.
    live_from: Option<Location>,
    listed_at: Instant,
    /// The number of the first segment the server still has (live).
    first_listed: u64,
    /// The quality of the last part of the list.
    variant: u32,
    /// The next segment to play.
    next_index: usize,
    pub(super) change: Option<ChangeJob>,
    tail: Option<Tail>,
    /// The live stream went on without us, or began anew.
    jumped: bool,
    /// See [`Lane::split_run`].
    runs_split: u64,
    pub(super) loader: Loader<Job>,
    mail: Arc<Mutex<Vec<News>>>,
    label: String,
    common: Arc<Common>,
    /// Knows whether the waits of this thread were given up.
    stopped: Fetcher,
}

/// What news made of a lane.
#[derive(Debug, PartialEq)]
enum Heard {
    /// It goes on.
    Same,
    /// The live stream went on without us, or began anew.
    Jump,
    /// Another quality takes over, or does not (`false`) for now or for good.
    Changed {
        to: usize,
        taken: bool,
        error: Option<String>,
        lasting: bool,
    },
}

/// What a lane is made with.
struct LaneSource<'a> {
    fetcher: &'a Fetcher,
    common: &'a Arc<Common>,
    reserve: Arc<Reserve>,
    room: Room,
}

impl Lane {
    fn new(
        list: MediaPlaylist,
        live_from: Option<Location>,
        label: String,
        with: LaneSource<'_>,
    ) -> Result<Self> {
        let mail = Arc::<Mutex<Vec<News>>>::default();
        let worker = Worker {
            fetcher: with.fetcher.clone(),
            common: Arc::clone(with.common),
            mail: Arc::clone(&mail),
            label: label.clone(),
        };
        let cancel = with.fetcher.http.cancel_token().cloned();
        let loader = Loader::spawn(worker, with.room, cancel, with.reserve, label.clone())?;
        Ok(Self {
            first_listed: list.media_sequence,
            list,
            live_from,
            listed_at: Instant::now(),
            variant: 0,
            next_index: 0,
            change: None,
            tail: None,
            jumped: false,
            runs_split: 0,
            loader,
            mail,
            label,
            common: Arc::clone(with.common),
            stopped: with.fetcher.clone(),
        })
    }

    fn grows(&self) -> bool {
        !self.list.ended && self.live_from.is_some()
    }

    fn live_job(&self) -> Option<LiveJob> {
        let from = self.live_from.clone().filter(|_| !self.list.ended)?;
        Some(LiveJob {
            from,
            after: self.list.segments.last()?.sequence,
            variant: self.variant,
            target: self.list.target_duration,
            loaded: self.listed_at,
        })
    }

    /// Has the loader bring segment `from` and what follows it.
    fn queue(&self, from: usize) {
        let segments = &self.list.segments;
        let upto = self.change.as_ref().map_or(segments.len(), |c| c.point.at);
        let (mut list, mut secs, mut whole) = (Vec::new(), 0.0, true);
        for s in segments.iter().take(upto).skip(from) {
            if secs > AHEAD_SECS || list.len() >= AHEAD_SEGMENTS {
                whole = false;
                break;
            }
            secs += s.duration;
            list.extend(wanted(s));
        }
        if whole {
            match &self.change {
                Some(change) => list.push(change.clone().wanted()),
                None => list.extend(self.live_job().map(LiveJob::wanted)),
            }
        }
        self.loader.want(list);
    }

    /// Takes in the lists that came. The first thing the owner has to act on
    /// ends it; it asks again.
    fn hear(&mut self) -> Heard {
        loop {
            if self.jumped {
                return Heard::Jump;
            }
            let news = {
                let mut mail = locked(&self.mail);
                if mail.is_empty() {
                    return Heard::Same;
                }
                mail.remove(0)
            };
            match news {
                News::Live(list, at) => {
                    self.listed_at = at;
                    self.jumped = !self.merge(list);
                }
                // (Playback may have gone elsewhere meanwhile, and asked for
                // another change there.)
                News::Change { asked, .. } | News::NoChange { asked, .. }
                    if self.change.as_ref().map(ChangeJob::id) != Some(asked) => {}
                News::Change {
                    to,
                    list,
                    from,
                    at,
                    index,
                    ..
                } => {
                    self.change = None;
                    self.splice(to as u32, list, from, at, index);
                    return Heard::Changed {
                        to,
                        taken: true,
                        error: None,
                        lasting: false,
                    };
                }
                News::NoChange { to, error, .. } => {
                    self.change = None;
                    let lasting = matches!(&error, Some(e) if !is_passing(e));
                    let error = error.map(|e| e.to_string());
                    return Heard::Changed {
                        to,
                        taken: false,
                        error,
                        lasting,
                    };
                }
            }
        }
    }

    /// Adds the segments of a live list that follow the known ones, timed on
    /// from the last. `false`: it does not go on from there.
    fn merge(&mut self, fresh: MediaPlaylist) -> bool {
        let Some(last) = self.list.segments.last() else {
            self.list = fresh;
            return true;
        };
        let Some(new) = fresh.follows(last.sequence) else {
            log::warn!("the live playlist from {} does not follow on", self.label);
            return false;
        };
        // Both number their runs; the server's count may start at the first
        // that it still lists. A segment both have tells the difference.
        let known = |s: &Segment| {
            let ours = self
                .list
                .segments
                .iter()
                .rev()
                .find(|o| o.sequence == s.sequence)?;
            Some(ours.discontinuity.wrapping_sub(s.discontinuity))
        };
        let shift = fresh.segments.iter().rev().find_map(known);
        let shift = shift.unwrap_or(
            last.discontinuity
                .wrapping_sub(fresh.discontinuity_sequence),
        );
        let mut end = last.start + last.duration;
        self.list.ended = fresh.ended;
        if fresh.target_duration > 0.0 {
            self.list.target_duration = fresh.target_duration;
        }
        self.first_listed = fresh
            .segments
            .first()
            .map_or(self.first_listed, |s| s.sequence);
        for mut s in fresh.segments.into_iter().skip(new) {
            s.start = end;
            end += s.duration;
            s.discontinuity = s.discontinuity.wrapping_add(shift);
            s.variant = self.variant;
            self.list.segments.push(s);
        }
        true
    }

    fn is_stopped(&self) -> bool {
        self.stopped.stopped()
    }

    fn init_of(&self, of: &InitSection) -> Option<Arc<Vec<u8>>> {
        self.common.init(of)
    }

    /// A new run begins with segment `i`, though its list does not say so:
    /// its number.
    fn split_run(&mut self, i: usize, role: Role) -> u64 {
        // (Clear of the numbers of a list, and of those of the other stream.)
        let first = if role == Role::Main { 1 << 62 } else { 1 << 63 };
        let new = first + self.runs_split;
        self.runs_split += 1;
        let was = self.list.segments.get(i).map(|s| s.discontinuity);
        for s in self.list.segments.iter_mut().skip(i) {
            if Some(s.discontinuity) != was {
                break;
            }
            s.discontinuity = new;
        }
        new
    }

    /// Drops what lies before `playing` and is no longer to be had, so that a
    /// stream that runs for hours keeps a bounded list. How many it were.
    fn trim(&mut self, playing: usize) -> usize {
        if self.list.ended || self.list.event {
            return 0;
        }
        let gone = |s: &&Segment| s.sequence < self.first_listed;
        let gone = self.list.segments.iter().take_while(gone).count();
        let k = gone.min(playing);
        if k < LIVE_TRIM_SLACK || self.change.is_some() || self.tail.is_some() {
            return 0;
        }
        self.list.segments.drain(..k);
        self.next_index -= k;
        k
    }

    /// Goes on with segment `index` of `list` in place of segment `at`.
    fn splice(
        &mut self,
        variant: u32,
        mut list: MediaPlaylist,
        from: Option<Location>,
        at: usize,
        index: usize,
    ) {
        let at = at.min(self.list.segments.len());
        let old = self.list.segments.split_off(at);
        self.tail = Some(Tail {
            at,
            segments: old,
            ended: self.list.ended,
            live_from: std::mem::replace(&mut self.live_from, from),
            variant: std::mem::replace(&mut self.variant, variant),
        });
        if !list.ended {
            // (Its runs may be numbered otherwise.)
            let ours = self.list.segments.last().map(|s| s.discontinuity);
            let theirs = index.checked_sub(1).map(|i| list.segments[i].discontinuity);
            if let Some((ours, theirs)) = ours.zip(theirs) {
                for s in &mut list.segments {
                    s.discontinuity = s.discontinuity.wrapping_sub(theirs).wrapping_add(ours);
                }
            }
            self.first_listed = list.media_sequence;
        }
        self.listed_at = Instant::now();
        self.list.ended = list.ended;
        self.list.target_duration = list.target_duration;
        for mut s in list.segments.drain(index..) {
            s.variant = variant;
            self.list.segments.push(s);
        }
    }

    /// The other quality does not play here: on with the one before.
    fn take_back(&mut self) {
        let Some(tail) = self.tail.take() else { return };
        self.list.segments.truncate(tail.at);
        self.list.segments.extend(tail.segments);
        self.list.ended = tail.ended;
        self.live_from = tail.live_from;
        self.variant = tail.variant;
    }

    /// Starts over with `list`, whose segment `first` is played next and
    /// begins at `at` in the film.
    fn restart(&mut self, mut list: MediaPlaylist, first: usize, at: f64) {
        self.loader.clear();
        locked(&self.mail).clear();
        let first = first.min(list.segments.len().saturating_sub(1));
        list.shift(at - list.segments.get(first).map_or(0.0, |s| s.start));
        for s in &mut list.segments {
            s.variant = self.variant;
        }
        self.first_listed = list.media_sequence;
        self.list = list;
        self.listed_at = Instant::now();
        self.next_index = first;
        (self.change, self.tail) = (None, None);
        self.jumped = false;
    }

    /// Waits for the next part of a live list. `false`: it is over.
    fn await_more(&mut self) -> Result<bool> {
        let (Some(live), false) = (self.live_job(), self.change.is_some()) else {
            return Ok(self.change.is_some());
        };
        let id = live.id();
        loop {
            match self.loader.take(id, |_| false)? {
                Taken::Unknown => self.queue(self.next_index),
                _ => return Ok(true),
            }
        }
    }

    /// A live list that could not be loaded is asked for again, for a lane at
    /// whose end nobody waits.
    fn ask_again(&mut self) {
        let Some(live) = self.live_job() else { return };
        if let Some(Err(e)) = self.loader.take_if_here(live.id()) {
            log::warn!("live playlist from {}: {e}", self.label);
            self.listed_at = Instant::now();
            self.queue(self.next_index);
        }
    }

    /// Waits for the answer to the change of quality under way.
    fn await_change(&mut self) -> Result<()> {
        let Some(id) = self.change.as_ref().map(ChangeJob::id) else {
            return Ok(());
        };
        loop {
            match self.loader.take(id, |_| false)? {
                Taken::Unknown => self.queue(self.next_index),
                _ => return Ok(()),
            }
        }
    }
}

/// Whether what failed may do another time.
fn is_passing(e: &PlayerError) -> bool {
    matches!(e, PlayerError::Network(_) | PlayerError::Io(_)) && !is_gone(e)
}

// ---------------------------------------------------------------------------
// Picture and sound
// ---------------------------------------------------------------------------

/// Where the times of each run (between two discontinuities) lie in the film.
/// All streams of a film carry the same ones: what one of them finds out
/// holds for the others, and picture and separate sound stay together.
#[derive(Default)]
struct Clocks {
    /// MPEG-TS and packed audio.
    ts: HashMap<u64, TsClock>,
    /// fMP4: seconds added to its own times.
    mp4: HashMap<u64, f64>,
}

/// The demuxer of the segment being played.
enum Current {
    Ts(Box<TsDemuxer>),
    /// `offset` seconds map container time to the film's.
    Mp4 {
        demux: Box<Mp4Demuxer>,
        offset: f64,
    },
    /// Bare audio frames.
    Packed(Box<PackedAudio>),
}

impl Current {
    fn info(&self) -> &MediaInfo {
        match self {
            Current::Ts(d) => d.info(),
            Current::Mp4 { demux, .. } => demux.info(),
            Current::Packed(p) => p.info(),
        }
    }

    /// Raw 90 kHz timestamp the segment starts at (MPEG-TS and packed audio).
    fn first_timestamp(&self) -> Option<u64> {
        match self {
            Current::Ts(d) => d.first_timestamp(),
            Current::Packed(p) => p.first_timestamp(),
            Current::Mp4 { .. } => None,
        }
    }

    fn next_packet(&mut self) -> Result<Option<Packet>> {
        match self {
            Current::Ts(d) => d.next_packet(),
            Current::Mp4 { demux, offset } => Ok(demux.next_packet()?.map(|p| Packet {
                pts_secs: p.pts_secs + *offset,
                dts_secs: p.dts_secs + *offset,
                ..p
            })),
            Current::Packed(p) => Ok(p.next_packet()),
        }
    }

    fn select_audio_track(&mut self, id: u32) -> Result<()> {
        match self {
            Current::Ts(d) => d.select_audio_track(id),
            Current::Mp4 { demux, .. } => demux.select_audio_track(id),
            Current::Packed(_) => Ok(()),
        }
    }

    fn seek(&mut self, secs: f64) -> Result<()> {
        match self {
            Current::Ts(d) => d.seek(secs),
            Current::Mp4 { demux, offset } => demux.seek(secs - *offset),
            Current::Packed(p) => {
                p.seek(secs);
                Ok(())
            }
        }
    }
}

/// What a stream contributes to the output.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Role {
    /// The picture, plus the sound in its segments unless separate sound
    /// plays.
    Main,
    /// Separate sound.
    Audio,
}

/// The video configuration [`MediaInfo`] announced; fMP4 segments of other
/// qualities are adapted to it.
struct VideoBase {
    extra_data: Vec<u8>,
    nal_length_size: u8,
}

/// What [`Stream::advance`] came to.
enum Step {
    Loaded,
    End,
    /// The live stream went on without us, or began anew.
    Jump,
    /// The lane heard of another quality.
    Changed(Heard),
    /// The segment under way comes too late: the line in bits a second.
    TooSlow(f64),
    /// Segment `0` is gone, and what its server said.
    Missing(usize, PlayerError),
}

/// Plays the segments of one list in order.
pub(super) struct Stream {
    role: Role,
    pub(super) lane: Lane,
    current: Option<Current>,
    /// Index of the segment in `current`.
    current_index: Option<usize>,
    /// The segment that was read to its end, and its clock (linear playback).
    finished: Option<usize>,
    clock: Option<TsClock>,
    /// The decode time that the last packet read ends at.
    read_to: Option<f64>,
    /// Audio in the segments: index of the track to play among theirs.
    audio_index: Option<usize>,
    /// Emit audio packets (false while separate sound plays).
    pass_audio: bool,
    /// Track ids written on output packets (stable across qualities).
    video_id: Option<u32>,
    audio_id: Option<u32>,
    base_video: Option<VideoBase>,
    /// Another quality's parameter sets went out: the decoder no longer has
    /// those it was opened with.
    other_sets: bool,
    /// Parameter sets to put in front of the next video keyframe.
    inject: Option<Vec<u8>>,
    /// Rewrite NAL length prefixes from `.0` to `.1` bytes.
    relength: Option<(u8, u8)>,
    /// Segments in a row that were left out.
    missing: u32,
    segments_played: u64,
}

impl Stream {
    fn new(role: Role, lane: Lane) -> Self {
        Self {
            role,
            lane,
            current: None,
            current_index: None,
            finished: None,
            clock: None,
            read_to: None,
            audio_index: None,
            pass_audio: true,
            video_id: None,
            audio_id: None,
            base_video: None,
            other_sets: false,
            inject: None,
            relength: None,
            missing: 0,
            segments_played: 0,
        }
    }

    /// Loads segment `i` and opens it, at `seek_to` when that is inside.
    /// `enough`: see [`Loader::take`]; `None` when it said so.
    fn load_segment(
        &mut self,
        clocks: &mut Clocks,
        i: usize,
        seek_to: Option<f64>,
        mut enough: impl FnMut(&super::loader::Progress) -> bool,
    ) -> Result<bool> {
        self.lane.queue(i);
        let seg = self.lane.list.segments.get(i);
        let seg = seg.ok_or_else(|| err("no such segment"))?.clone();
        let loaded = loop {
            match self.lane.loader.take(id_of(&seg), &mut enough)? {
                Taken::Segment(loaded) => break loaded,
                Taken::Enough => return Ok(false),
                Taken::Unknown | Taken::List if seg.gap => {
                    return Err(PlayerError::Network(
                        "HTTP 404: the list has a gap here".into(),
                    ))
                }
                Taken::Unknown | Taken::List => {
                    // (Another list may have led the loader elsewhere.)
                    self.lane.queue(i);
                    if self.lane.loader.has_ended() {
                        return Err(err("the loading thread is gone"));
                    }
                }
            }
        };
        self.open(clocks, i, &seg, loaded, seek_to)?;
        self.segments_played += 1;
        Ok(true)
    }

    fn open(
        &mut self,
        clocks: &mut Clocks,
        i: usize,
        seg: &Segment,
        loaded: Loaded,
        seek_to: Option<f64>,
    ) -> Result<()> {
        let in_segment = |e: PlayerError| match e {
            PlayerError::Demux(m) => err(format!("segment {}: {m}", seg.sequence)),
            e => e,
        };
        self.inject = None;
        self.relength = None;
        let run = seg.discontinuity;
        // It begins where the one before it ended: a time base that started
        // over shows by times that go back. (Another quality may be cut
        // otherwise.) After a jump it is where the list has it, more or less:
        // the lengths of a list may be rounded, all of them alike.
        let before = i
            .checked_sub(1)
            .and_then(|p| self.lane.list.segments.get(p));
        let follows = self.finished.is_some_and(|f| f + 1 == i);
        let goes_on = follows && before.is_some_and(|b| b.variant == seg.variant);
        let far = (2.0 * self.lane.list.target_duration).max(10.0);
        let (due, back, ahead) = match self.read_to.filter(|_| goes_on) {
            Some(end) => (end, 1.0, far),
            None => {
                let slack = far + seg.start.abs() * 0.1;
                (seg.start, slack, slack)
            }
        };
        let agrees = |at: f64| at >= due - back && at <= due + ahead;
        let bytes = loaded.bytes;
        // (The programme tables of a transport stream may be in a map.)
        let ts = |b: &[u8]| b.first() == Some(&0x47) && b.get(188).is_none_or(|x| *x == 0x47);
        let init = loaded
            .init
            .filter(|_| !ts(&bytes) && !PackedAudio::sniff(&bytes));
        let tables = match (&init, &seg.init) {
            (None, Some(_)) => loaded_tables(&seg.init, &self.lane, &ts),
            _ => None,
        };
        if let Some(init) = init {
            // The segment is shared with the loader: no copy of it, and none
            // of `init` + segment joined.
            let mut mp4 = Mp4Demuxer::open_segment_owned(init, bytes).map_err(in_segment)?;
            let first = mp4.first_dts().unwrap_or(0.0);
            let offset = match (seg.offset, clocks.mp4.get(&run)) {
                // Times that a manifest maps, unless they begin at 0 in each
                // segment.
                (Some(o), _)
                    if seg.start - o > 0.1 && first < (seg.start - o) * 0.5 && first < 0.1 =>
                {
                    seg.start
                }
                (Some(o), _) => o,
                (None, Some(&o)) if agrees(first + o) => o,
                (None, known) => {
                    let o = due - first;
                    let run = match known {
                        Some(_) => self.lane.split_run(i, self.role),
                        None => run,
                    };
                    clocks.mp4.insert(run, o);
                    o
                }
            };
            let audio = self
                .audio_index
                .and_then(|k| mp4.info().audio_tracks.get(k));
            if let Some(id) = audio.map(|a| a.track_id) {
                mp4.select_audio_track(id)?;
            }
            self.adapt_video(mp4.info().video.as_ref());
            if let Some(t) = seek_to {
                mp4.seek(t - offset)?;
            }
            let demux = Box::new(mp4);
            self.current = Some(Current::Mp4 { demux, offset });
            self.current_index = Some(i);
            return Ok(());
        }
        let mut cur = if PackedAudio::sniff(&bytes) {
            Current::Packed(Box::new(PackedAudio::open(bytes).map_err(in_segment)?))
        } else {
            let bytes = match tables {
                Some(tables) => Arc::new([&tables[..], &bytes[..]].concat()),
                None => bytes,
            };
            // Its length comes from the list: its own end is only read when a
            // seek inside it can use it.
            let ts = TsDemuxer::open_segment(bytes, seek_to.is_some()).map_err(in_segment)?;
            Current::Ts(Box::new(ts))
        };
        let first = cur.first_timestamp();
        let fits = |c: &TsClock| first.is_none_or(|f| agrees(c.peek_secs(f)));
        let same_run = before.is_some_and(|b| b.discontinuity == run);
        let linear = self.clock.filter(|_| follows && same_run);
        let known = || {
            let mut c = *clocks.ts.get(&run)?;
            c.expect_near(due);
            Some(c)
        };
        let clock = linear.filter(fits).or_else(|| known().filter(fits));
        let clock = clock.unwrap_or_else(|| {
            let c = TsClock::new(first.unwrap_or(0), due);
            let run = match clocks.ts.contains_key(&run) {
                true => self.lane.split_run(i, self.role),
                false => run,
            };
            clocks.ts.insert(run, c);
            c
        });
        match &mut cur {
            Current::Ts(ts) => ts.set_clock(clock),
            Current::Packed(p) => p.set_clock(clock, due),
            Current::Mp4 { .. } => {}
        }
        let audio = self
            .audio_index
            .and_then(|k| cur.info().audio_tracks.get(k));
        if let Some(id) = audio.map(|a| a.track_id) {
            cur.select_audio_track(id)?;
        }
        if let Some(t) = seek_to {
            cur.seek(t)?;
        }
        self.current = Some(cur);
        self.current_index = Some(i);
        Ok(())
    }

    /// Where the segment in hand begins by its own times.
    fn begins(&self) -> Option<f64> {
        let first = self.current.as_ref()?;
        match first {
            Current::Mp4 { demux, offset } => demux.first_dts().map(|t| t + offset),
            Current::Ts(ts) => ts.first_timestamp().map(|t| ts.base_clock().peek_secs(t)),
            Current::Packed(p) => p.first_timestamp().map(|t| p.clock().peek_secs(t)),
        }
    }

    /// fMP4 segments of another quality: their parameter sets go in-band
    /// and their NAL length prefixes match the announced ones, so the
    /// running decoder keeps going.
    fn adapt_video(&mut self, v: Option<&VideoTrackInfo>) {
        let (Some(base), Some(v)) = (&self.base_video, v) else {
            return;
        };
        if base.nal_length_size != 0
            && v.nal_length_size != 0
            && v.nal_length_size != base.nal_length_size
        {
            self.relength = Some((v.nal_length_size, base.nal_length_size));
        }
        // Encoders number them all 0, so those of one quality take the place
        // of another's: once they did, every segment brings its own, those of
        // the first quality too.
        self.other_sets |= v.extra_data != base.extra_data;
        if self.other_sets {
            self.inject = parameter_set_nals(&v.codec, &v.extra_data, base.nal_length_size);
        }
    }

    /// Applies the role's filters and track ids to a segment packet.
    fn relabel(&mut self, mut p: Packet) -> Option<Packet> {
        match p.kind {
            TrackKind::Video => {
                if self.role == Role::Audio {
                    return None;
                }
                if let Some((from, to)) = self.relength {
                    if let Some(d) = relength_nals(&p.data, from, to) {
                        p.data = d;
                    }
                }
                if p.is_keyframe {
                    if let Some(mut ps) = self.inject.take() {
                        ps.extend_from_slice(&p.data);
                        p.data = ps;
                    }
                }
                if let Some(id) = self.video_id {
                    p.track_id = id;
                }
            }
            TrackKind::Audio => {
                if !self.pass_audio {
                    return None;
                }
                if let Some(id) = self.audio_id {
                    p.track_id = id;
                }
            }
            TrackKind::Subtitle => {
                if self.role == Role::Audio {
                    return None;
                }
            }
        }
        Some(p)
    }

    /// The next packet of the segment in hand; `None` once it is exhausted.
    fn packet_from_current(&mut self) -> Result<Option<Packet>> {
        loop {
            let Some(cur) = self.current.as_mut() else {
                return Ok(None);
            };
            match cur.next_packet()? {
                Some(p) => {
                    if p.kind != TrackKind::Subtitle && p.dts_secs.is_finite() {
                        let end = p.dts_secs + p.duration_secs.max(0.0);
                        self.read_to = Some(self.read_to.map_or(end, |r| r.max(end)));
                    }
                    if let Some(p) = self.relabel(p) {
                        return Ok(Some(p));
                    }
                }
                None => {
                    let clock = match cur {
                        Current::Ts(ts) => Some(ts.clock()),
                        Current::Packed(p) => Some(p.clock()),
                        Current::Mp4 { .. } => None,
                    };
                    self.finished = self.current_index;
                    self.clock = clock;
                    self.current = None;
                }
            }
        }
    }

    /// Takes the next segment in hand.
    fn advance(
        &mut self,
        clocks: &mut Clocks,
        enough: impl FnMut(&super::loader::Progress) -> Option<f64>,
    ) -> Result<Step> {
        let mut enough = enough;
        loop {
            match self.lane.hear() {
                Heard::Same => {}
                Heard::Jump => return Ok(Step::Jump),
                changed => return Ok(Step::Changed(changed)),
            }
            let playing = self.current_index.unwrap_or(self.lane.next_index);
            let k = self.lane.trim(playing.min(self.lane.next_index));
            if k > 0 {
                self.current_index = self.current_index.and_then(|i| i.checked_sub(k));
                self.finished = self.finished.and_then(|i| i.checked_sub(k));
            }
            let i = self.lane.next_index;
            if self.lane.change.as_ref().is_some_and(|c| c.point.at <= i) {
                self.lane.await_change()?;
                continue;
            }
            if i >= self.lane.list.segments.len() {
                if !self.lane.grows() || !self.lane.await_more()? {
                    return Ok(Step::End);
                }
                continue;
            }
            let mut line = None;
            let loaded = self.load_segment(clocks, i, None, |p| {
                line = enough(p);
                line.is_some()
            });
            return match loaded {
                Ok(true) => {
                    self.lane.next_index = i + 1;
                    self.missing = 0;
                    Ok(Step::Loaded)
                }
                Ok(false) => Ok(Step::TooSlow(line.unwrap_or(0.0))),
                Err(e) if self.lane.is_stopped() => Err(e),
                Err(e) if self.lane.grows() && matches!(e, PlayerError::Network(_)) => {
                    // Behind the window, or not where the list says: the
                    // newest segments are there, if any is.
                    log::warn!("live segment from {} failed ({e})", self.lane.label);
                    self.missing += 1;
                    if self.missing > MOST_MISSING {
                        self.missing = 0;
                        return Err(e);
                    }
                    Ok(Step::Jump)
                }
                Err(e) if is_gone(&e) || matches!(e, PlayerError::Demux(_)) => {
                    Ok(Step::Missing(i, e))
                }
                Err(e) => Err(e),
            };
        }
    }

    /// Leaves segment `i` out. `false`: too many in a row.
    fn skip(&mut self, i: usize) -> bool {
        self.missing += 1;
        self.lane.next_index = i + 1;
        (self.finished, self.clock, self.read_to) = (None, None, None);
        self.missing <= MOST_MISSING
    }

    /// Whether segment `i` is the one in hand.
    fn holds(&self, i: usize) -> bool {
        self.current.is_some() && self.current_index == Some(i)
    }

    fn drop_current(&mut self) {
        self.current = None;
        self.current_index = None;
        (self.finished, self.clock, self.read_to) = (None, None, None);
    }

    fn seek(&mut self, clocks: &mut Clocks, time_secs: f64) -> Result<()> {
        // The lengths in a list may be rounded: what a segment says itself
        // goes, and is kept for the next time.
        const TRIES: usize = 3;
        let mut tried: Vec<usize> = Vec::new();
        loop {
            let i = self.lane.list.segment_at(time_secs);
            if self.holds(i) {
                // Already in memory (a new audio track, a short step): neither
                // it nor the ones after it are downloaded again.
                (self.finished, self.clock, self.read_to) = (None, None, None);
                self.lane.next_index = i + 1;
                if let Some(cur) = self.current.as_mut() {
                    cur.seek(time_secs)?;
                }
                // The decoder starts over: another quality's parameter sets
                // go in front of its next keyframe again.
                if let Some(Current::Mp4 { demux, .. }) = &self.current {
                    let video = demux.info().video.clone();
                    self.adapt_video(video.as_ref());
                }
                return Ok(());
            }
            self.drop_current();
            let loaded = self.load_segment(clocks, i, Some(time_secs), |_| false);
            let at_hand = tried.len() + 1 >= TRIES || tried.contains(&i);
            match loaded {
                Ok(_) => self.lane.next_index = i + 1,
                Err(e) if is_gone(&e) && !self.lane.is_stopped() => {
                    // From the one after it, then.
                    if !self.skip(i) || self.lane.next_index >= self.lane.list.segments.len() {
                        return Err(e);
                    }
                    let next = self.lane.next_index;
                    self.load_segment(clocks, next, None, |_| false)?;
                    self.lane.next_index = next + 1;
                    return Ok(());
                }
                Err(e) => return Err(e),
            }
            let said = self.lane.list.segments[i].start;
            let Some(begins) = self.begins().filter(|_| self.lane.list.ended && !at_hand) else {
                return Ok(());
            };
            if (begins - said).abs() < SAME_BOUND_SECS * 2.0 {
                return Ok(());
            }
            self.lane.list.learn_start(i, begins);
            if self.lane.list.segment_at(time_secs) == i {
                return Ok(());
            }
            tried.push(i);
        }
    }
}

/// The programme tables that a map holds for MPEG-TS segments, loaded with
/// the segment as its init section.
fn loaded_tables(
    of: &Option<Arc<InitSection>>,
    lane: &Lane,
    is_ts: &dyn Fn(&[u8]) -> bool,
) -> Option<Arc<Vec<u8>>> {
    let bytes = lane.init_of(of.as_ref()?)?;
    is_ts(&bytes).then_some(bytes)
}

/// SPS and PPS NAL units of an `avcC` record.
fn avcc_parameter_sets(avcc: &[u8]) -> Option<Vec<Vec<u8>>> {
    let mut out = Vec::new();
    let mut pos = 6;
    let mut take = |count: usize, pos: &mut usize| -> Option<()> {
        for _ in 0..count {
            let len = usize::from(u16::from_be_bytes([*avcc.get(*pos)?, *avcc.get(*pos + 1)?]));
            out.push(avcc.get(*pos + 2..*pos + 2 + len)?.to_vec());
            *pos += 2 + len;
        }
        Some(())
    };
    take(usize::from(*avcc.get(5)? & 0x1F), &mut pos)?;
    let pps = usize::from(*avcc.get(pos)?);
    pos += 1;
    take(pps, &mut pos)?;
    Some(out)
}

/// The parameter sets of an `avcC` / `hvcC` record as length-prefixed NAL
/// units (`nal_length_size` bytes each), to send in-band.
pub(super) fn parameter_set_nals(
    codec: &VideoCodec,
    extra: &[u8],
    nal_length_size: u8,
) -> Option<Vec<u8>> {
    let nals = match codec {
        VideoCodec::H264 => avcc_parameter_sets(extra)?,
        VideoCodec::Hevc => crate::bitstream::hevc::HvccConfig::parse(extra)
            .ok()?
            .parameter_sets(),
        _ => return None,
    };
    if nals.is_empty() || !(1..=4).contains(&nal_length_size) {
        return None;
    }
    let mut out = Vec::new();
    for nal in nals {
        push_nal(&mut out, &nal, nal_length_size)?;
    }
    Some(out)
}

/// Re-prefixes length-prefixed NAL units with `to`-byte lengths.
fn relength_nals(data: &[u8], from: u8, to: u8) -> Option<Vec<u8>> {
    let nals = crate::bitstream::split_avcc_nals(data, from).ok()?;
    if !(1..=4).contains(&to) {
        return None;
    }
    let mut out = Vec::with_capacity(data.len() + nals.len() * 4);
    for nal in nals {
        push_nal(&mut out, nal, to)?;
    }
    Some(out)
}

/// Appends `nal` with its length in `n` bytes; `None` when that is too few.
fn push_nal(out: &mut Vec<u8>, nal: &[u8], n: u8) -> Option<()> {
    let n = usize::from(n);
    let len = u32::try_from(nal.len()).ok()?;
    if n < 4 && len >> (8 * n) != 0 {
        return None;
    }
    out.extend_from_slice(&len.to_be_bytes()[4 - n..]);
    out.extend_from_slice(nal);
    Some(())
}

// ---------------------------------------------------------------------------
// Subtitles
// ---------------------------------------------------------------------------

/// Subtitles in segments of their own (WebVTT, or that in fMP4), read beside
/// the picture: what is not here yet when its time comes is shown when it is.
struct Texts {
    lane: Lane,
    track_id: u32,
    lines: VecDeque<Packet>,
    /// Lines before this were given or passed.
    from: f64,
}

impl Texts {
    /// Goes to `secs`.
    fn seek(&mut self, secs: f64) {
        self.lines.clear();
        self.from = secs;
        self.lane.next_index = self.lane.list.segment_at(secs);
        self.lane.queue(self.lane.next_index);
    }

    /// Reads the segments that are here, up to a little after `now`. `false`:
    /// their live list went on without them.
    fn read(&mut self, clocks: &Clocks, now: f64) -> bool {
        loop {
            if self.lane.hear() == Heard::Jump {
                return false;
            }
            self.lane.trim(self.lane.next_index);
            let i = self.lane.next_index;
            let Some(seg) = self.lane.list.segments.get(i) else {
                self.lane.ask_again();
                return true;
            };
            if seg.start > now + TEXT_AHEAD_SECS {
                return true;
            }
            let seg = seg.clone();
            match self.lane.loader.take_if_here(id_of(&seg)) {
                Some(Ok(loaded)) => self.add(&seg, &loaded, clocks),
                Some(Err(e)) => log::warn!("subtitles from {}: {e}", self.lane.label),
                None if seg.gap => {}
                None => return true,
            }
            self.lane.next_index = i + 1;
            self.lane.queue(i + 1);
        }
    }

    fn add(&mut self, seg: &Segment, loaded: &Loaded, clocks: &Clocks) {
        let mut lines = match &loaded.init {
            Some(init) => mp4_lines(init, &loaded.bytes, seg, clocks),
            None => text_lines(&loaded.bytes, seg, clocks),
        };
        for line in &mut lines {
            line.track_id = self.track_id;
        }
        lines.retain(|l| l.pts_secs + l.duration_secs > self.from);
        // A line that goes on over a boundary stands in both segments.
        let known = |l: &Packet| {
            let same = |o: &Packet| (o.pts_secs - l.pts_secs).abs() < 0.01 && o.data == l.data;
            self.lines.iter().any(same)
        };
        lines.retain(|l| !known(l));
        self.lines.extend(lines);
        let lines = self.lines.make_contiguous();
        lines.sort_by(|a, b| a.pts_secs.total_cmp(&b.pts_secs));
    }

    /// The next line that is on at `now`.
    fn next(&mut self, now: f64) -> Option<Packet> {
        let due = self
            .lines
            .front()
            .is_some_and(|l| l.pts_secs <= now + TEXT_AHEAD_SECS);
        due.then(|| self.lines.pop_front()).flatten()
    }
}

/// Lines as the packets of a track, `shift` seconds further on.
fn as_packets(cues: Vec<VttCue>, shift: f64) -> impl Iterator<Item = Packet> {
    cues.into_iter().map(move |c| Packet {
        track_id: 0,
        kind: TrackKind::Subtitle,
        pts_secs: c.start_secs + shift,
        dts_secs: c.start_secs + shift,
        duration_secs: c.end_secs - c.start_secs,
        is_keyframe: true,
        data: crate::subs::wvtt_cue(c.settings.as_bytes(), c.text.as_bytes()),
    })
}

/// The lines of a TTML document. Their times are the film's, but for the
/// `shift` a manifest tells.
fn ttml_lines(text: &str, seg: &Segment, shift: f64) -> Vec<Packet> {
    match ttml::read_cues(text) {
        Ok(cues) => as_packets(cues, shift).collect(),
        Err(e) => {
            log::warn!("subtitle segment {}: {e}", seg.sequence);
            Vec::new()
        }
    }
}

/// The lines of a segment that is a text file: TTML, or WebVTT. The times of
/// that are mapped by its `X-TIMESTAMP-MAP` onto the clock of the picture;
/// without one they are the film's.
fn text_lines(bytes: &[u8], seg: &Segment, clocks: &Clocks) -> Vec<Packet> {
    let text = String::from_utf8_lossy(bytes);
    let told = seg.offset.unwrap_or(0.0);
    if ttml::is_ttml(&text) {
        return ttml_lines(&text, seg, told);
    }
    let vtt = match crate::subs::vtt::read_cues(&text) {
        Ok(vtt) => vtt,
        Err(e) => {
            log::warn!("subtitle segment {}: {e}", seg.sequence);
            return Vec::new();
        }
    };
    let shift = vtt.map.map_or(told, |(local, mpegts)| {
        let run = seg.discontinuity;
        let film = match (clocks.ts.get(&run), clocks.mp4.get(&run)) {
            (Some(clock), _) => {
                let mut clock = *clock;
                clock.expect_near(seg.start);
                clock.secs(mpegts)
            }
            (None, Some(offset)) => mpegts as f64 / 90_000.0 + offset,
            // (The picture has not told its times yet.)
            (None, None) => mpegts as f64 / 90_000.0,
        };
        film - local
    });
    as_packets(vtt.cues, shift).collect()
}

/// The lines of an fMP4 subtitle segment.
fn mp4_lines(
    init: &Arc<Vec<u8>>,
    bytes: &Arc<Vec<u8>>,
    seg: &Segment,
    clocks: &Clocks,
) -> Vec<Packet> {
    let read = || -> Result<Vec<Packet>> {
        let mut mp4 = Mp4Demuxer::open_texts(Arc::clone(init), Arc::clone(bytes))?;
        let offset = clocks.mp4.get(&seg.discontinuity).copied();
        let offset = seg.offset.or(offset).unwrap_or(0.0);
        let mut lines = Vec::new();
        while let Some(mut p) = mp4.next_packet()? {
            if p.data.first() == Some(&b'<') {
                // (A document in each sample, on the same clock.)
                let text = String::from_utf8_lossy(&p.data);
                lines.extend(ttml_lines(&text, seg, offset));
                continue;
            }
            p.pts_secs += offset;
            p.dts_secs += offset;
            lines.push(p);
        }
        Ok(lines)
    };
    read().unwrap_or_else(|e| {
        log::warn!("subtitle segment {}: {e}", seg.sequence);
        Vec::new()
    })
}

// ---------------------------------------------------------------------------
// The film
// ---------------------------------------------------------------------------

/// The rendition played first: the default one, else one that may be chosen
/// by itself, else the first.
fn default_rendition(renditions: &[Rendition]) -> usize {
    renditions
        .iter()
        .position(|r| r.default)
        .or_else(|| renditions.iter().position(|r| r.autoselect))
        .unwrap_or(0)
}

/// [`AudioTrackInfo`] of rendition `index`, from the codec parameters of
/// `probe` (a probed rendition). `exact`: `probe` is this rendition's own.
fn rendition_track(
    probe: &AudioTrackInfo,
    r: &Rendition,
    index: usize,
    duration: f64,
    exact: bool,
) -> AudioTrackInfo {
    let mut t = probe.clone();
    t.track_id = RENDITION_TRACK_BASE + index as u32;
    t.lang = r.language.clone();
    t.title = r.name.clone();
    t.default = r.default;
    t.forced = r.forced;
    t.duration_secs = duration;
    let other = r.codec.clone().filter(|c| !exact && *c != t.codec);
    if let Some(codec) = other {
        // Its own segments tell the rest once it is chosen.
        t.codec = codec;
        t.sample_rate = 0;
        t.channels = r.channels.unwrap_or(0);
        t.extra_data = Vec::new();
        t.pcm_format = None;
    } else if !exact && t.codec == AudioCodec::Aac {
        if let Some(ch) = r.channels.filter(|&c| c != t.channels && c <= 8) {
            let object_type = t.extra_data.first().map_or(2, |b| b >> 3);
            t.channels = ch;
            t.extra_data = super::make_aac_config(object_type, t.sample_rate, ch);
        }
    } else if !exact {
        t.channels = r.channels.unwrap_or(t.channels);
    }
    t
}

/// How much of a film's memory each of its streams gets.
fn room(memory: usize, share: usize) -> Room {
    Room {
        ahead_bytes: memory / 4 * 3 / share,
        ahead_secs: AHEAD_SECS,
        behind_bytes: memory / 4 / share,
    }
}

/// Separate sound and subtitles get these parts of it.
const SOUND_SHARE: usize = 8;
const TEXT_SHARE: usize = 32;

/// See the module.
pub struct SegmentedDemuxer {
    fetcher: Fetcher,
    common: Arc<Common>,
    clocks: Clocks,
    memory: usize,
    hints: StreamHints,
    pub(super) main: Stream,
    /// The separate sound being played, if any.
    audio: Option<Stream>,
    /// What there is of it (empty: the sound is in the picture's segments).
    renditions: Vec<Rendition>,
    rendition: Option<usize>,
    text_renditions: Vec<Rendition>,
    /// The subtitles that are shown, and those read beside them.
    texts: [Option<Texts>; 2],
    /// The qualities by ascending bandwidth, the one that plays, and until
    /// when one that failed is left alone (`None`: for good).
    ladder: Vec<Rung>,
    rung: usize,
    pub(super) blocked: Vec<Option<Option<Instant>>>,
    abr: Abr,
    /// The last news of the loader that was looked at, and when.
    heard: u64,
    looked: Instant,
    variant_switches: u64,
    info: MediaInfo,
    main_peek: Option<Packet>,
    audio_peek: Option<Packet>,
    main_done: bool,
    audio_done: bool,
    /// Audio packets before this time are dropped (after a change of the
    /// sound or of the quality).
    audio_floor: Option<f64>,
    /// End time of the last audio packet handed out.
    audio_end: Option<f64>,
    /// Where playback last (re)started: where it began, or a seek's video
    /// keyframe.
    start_point: f64,
    /// Where it began.
    begins: f64,
    /// How far picture and sound are loaded.
    reserves: [Arc<Reserve>; 2],
}

impl fmt::Debug for SegmentedDemuxer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SegmentedDemuxer")
            .field("host", &self.main.lane.label)
            .field("segments", &self.main.lane.list.segments.len())
            .field("ended", &self.main.lane.list.ended)
            .field("next_index", &self.main.lane.next_index)
            .field("renditions", &self.renditions.len())
            .field("variants", &self.ladder.len())
            .finish_non_exhaustive()
    }
}

impl SegmentedDemuxer {
    /// Opens `film` where `hints` say, in the quality that suits them.
    pub(super) fn open(
        film: Presentation,
        fetcher: Fetcher,
        hints: StreamHints,
        memory: usize,
    ) -> Result<Self> {
        let qualities: Vec<Quality> = film.rungs.iter().map(|r| r.quality.clone()).collect();
        let order = quality::order(&qualities, &hints);
        let common = Arc::<Common>::default();
        let mut fetcher = fetcher;
        let mut failed = None;
        for i in order {
            let rung = &film.rungs[i];
            log::info!(
                "{} quality(ies) from {}; taking {} bit/s {:?} {:?}",
                film.rungs.len(),
                film.label,
                rung.quality.bandwidth,
                rung.quality.size,
                rung.quality.video
            );
            match Self::open_rung(&film, i, &mut fetcher, &common, &hints, memory) {
                Ok(d) => return Ok(d),
                Err(e) if fetcher.stopped() => return Err(e),
                Err(e) => {
                    log::warn!("a quality from {} cannot be had ({e})", film.label);
                    // (The first one was the best: its error says the most.)
                    failed.get_or_insert(e);
                }
            }
        }
        Err(failed.unwrap_or_else(|| err("nothing in this playlist can be played")))
    }

    fn open_rung(
        film: &Presentation,
        chosen: usize,
        fetcher: &mut Fetcher,
        common: &Arc<Common>,
        hints: &StreamHints,
        memory: usize,
    ) -> Result<Self> {
        let rung = &film.rungs[chosen];
        let (mut list, live_from) = rung.listing.load(fetcher, "variant playlist")?;
        for s in &mut list.segments {
            s.variant = chosen as u32;
        }
        // Where to begin: a film where it was left, a live stream near its edge.
        let grows = !list.ended && live_from.is_some();
        let (first, at) = if grows {
            let first = list.live_start();
            (first, list.segments[first].start)
        } else {
            let from = list
                .start_offset
                .filter(|_| hints.start_secs <= 0.0)
                .unwrap_or(0.0);
            let from = if from < 0.0 { list.end() + from } else { from };
            let at = hints.start_secs.max(from).max(0.0);
            // (The place of a longer film: from the start, then.)
            let at = if at < list.end() { at } else { 0.0 };
            (list.segment_at(at), at)
        };
        let label = film.label.clone();
        let reserves = [Arc::<Reserve>::default(), Arc::default()];
        let mut lane = Lane::new(
            list,
            live_from,
            label,
            LaneSource {
                fetcher,
                common,
                reserve: Arc::clone(&reserves[0]),
                room: room(memory, 1),
            },
        )?;
        lane.variant = chosen as u32;
        lane.next_index = first;
        let mut main = Stream::new(Role::Main, lane);
        let mut clocks = Clocks::default();
        let inside = (!grows && at > 0.0).then_some(at);
        main.load_segment(&mut clocks, first, inside, |_| false)?;
        main.lane.next_index = first + 1;
        let segment = main
            .current
            .as_ref()
            .ok_or_else(|| err("the first segment did not open"))?;
        let mut info = segment.info().clone();
        let duration = match film.duration {
            Some(d) => d,
            None if grows => 0.0,
            None => main.lane.list.duration(),
        };
        info.duration_secs = duration;
        if let Some(v) = info.video.as_mut() {
            v.duration_secs = duration;
            // TS segments say nothing about Dolby Vision unless the PMT has
            // a DOVI descriptor; the playlist's codec string fills that in.
            if v.dolby_vision_profile.is_none() {
                v.dolby_vision_profile = rung.quality.dolby_vision;
            }
            if let Some((w, h)) = rung.quality.size.filter(|_| v.width == 0 || v.height == 0) {
                (v.width, v.height) = (w, h);
            }
        }
        for a in info.audio_tracks.iter_mut().chain(info.audio.as_mut()) {
            a.duration_secs = duration;
        }
        main.base_video = info.video.as_ref().map(|v| VideoBase {
            extra_data: v.extra_data.clone(),
            nal_length_size: v.nal_length_size,
        });
        main.video_id = info.video.as_ref().map(|v| v.track_id);
        let sounds = rung.sound_group.as_ref().and_then(|g| film.sounds.get(g));
        let apart = |r: &Vec<Rendition>| r.iter().any(|r| r.listing.is_some());
        let renditions = sounds.filter(|r| apart(r)).cloned().unwrap_or_default();
        // The sound that plays goes with every quality that has it apart, or
        // is of the same group.
        let goes_with = |other: &Rung| {
            let same = other.sound_group == rung.sound_group;
            other.quality.is_playable() && (same || rung.sound_apart && other.sound_apart)
        };
        let blocked = film
            .rungs
            .iter()
            .map(|r| (!goes_with(r)).then_some(None))
            .collect();
        let mut d = Self {
            fetcher: fetcher.clone(),
            common: Arc::clone(common),
            clocks,
            memory,
            hints: hints.clone(),
            main,
            audio: None,
            renditions,
            rendition: None,
            text_renditions: film.texts.clone(),
            texts: [None, None],
            ladder: film.rungs.clone(),
            rung: chosen,
            blocked,
            abr: Abr::default(),
            heard: 0,
            looked: Instant::now(),
            variant_switches: 0,
            info,
            main_peek: None,
            audio_peek: None,
            main_done: false,
            audio_done: false,
            audio_floor: None,
            audio_end: None,
            start_point: at,
            begins: if grows || hints.start_secs <= 0.0 {
                at
            } else {
                0.0
            },
            reserves,
        };
        d.list_texts();
        if d.renditions.is_empty() {
            d.main.audio_index = d.muxed_audio_index();
            d.main.audio_id = d.info.audio.as_ref().map(|a| a.track_id);
        } else {
            d.open_renditions(duration)?;
        }
        log::info!(
            "{} segment(s), {} from {}, {} separate sound(s), {} subtitle(s)",
            d.main.lane.list.segments.len(),
            if grows {
                "live".to_string()
            } else {
                format!("{duration:.1} s")
            },
            d.main.lane.label,
            d.renditions.len(),
            d.text_renditions.len()
        );
        Ok(d)
    }

    /// The separate subtitles as tracks.
    fn list_texts(&mut self) {
        self.text_renditions.retain(|t| t.listing.is_some());
        for (i, t) in self.text_renditions.iter().enumerate() {
            self.info.subtitle_tracks.push(SubtitleTrackInfo {
                track_id: TEXT_TRACK_BASE + i as u32,
                codec: SubtitleCodec::WebVtt,
                lang: t.language.clone(),
                title: t.name.clone(),
                default: t.default,
                forced: t.forced,
                extra_data: Vec::new(),
            });
        }
    }

    /// Index of `info.audio` among the muxed audio tracks.
    fn muxed_audio_index(&self) -> Option<usize> {
        let a = self.info.audio.as_ref()?;
        let tracks = &self.info.audio_tracks;
        tracks.iter().position(|t| t.track_id == a.track_id)
    }

    /// Lists the separate sounds as tracks and starts the default one (its
    /// own list, or the sound in the picture's segments).
    fn open_renditions(&mut self, duration: f64) -> Result<()> {
        let pick = default_rendition(&self.renditions);
        let probe = if self.renditions[pick].listing.is_some() {
            let at = self
                .main
                .begins()
                .map_or(self.start_point, |b| b.min(self.start_point));
            let stream = self.open_rendition(pick, at)?;
            let probe = stream.current.as_ref().and_then(|c| c.info().audio.clone());
            self.audio = Some(stream);
            self.main.pass_audio = false;
            probe.ok_or_else(|| err("the separate sound has no audio track"))?
        } else {
            self.main.audio_index = self.muxed_audio_index();
            self.main.pass_audio = true;
            let muxed = self.info.audio.clone();
            muxed.ok_or_else(|| err("the default sound is not in the picture's segments"))?
        };
        let all = self.renditions.iter().enumerate();
        let track = |(i, r)| rendition_track(&probe, r, i, duration, i == pick);
        self.info.audio_tracks = all.map(track).collect();
        self.main.audio_id = Some(RENDITION_TRACK_BASE + pick as u32);
        self.rendition = Some(pick);
        self.info.audio = Some(self.info.audio_tracks[pick].clone());
        Ok(())
    }

    /// A lane for `rendition`'s list, `share` of the film's memory for it. A
    /// live list is moved onto the times of the picture's.
    fn rendition_lane(
        &mut self,
        of: &Rendition,
        share: usize,
        reserve: Arc<Reserve>,
    ) -> Result<Lane> {
        let listing = of
            .listing
            .as_ref()
            .ok_or_else(|| err("nothing to load it from"))?;
        let (mut list, live_from) = listing.load(&mut self.fetcher, "rendition playlist")?;
        if !list.ended {
            align_live(&mut list, &self.main.lane.list);
        }
        Lane::new(
            list,
            live_from,
            self.main.lane.label.clone(),
            LaneSource {
                fetcher: &self.fetcher,
                common: &self.common,
                reserve,
                room: room(self.memory, share),
            },
        )
    }

    /// Opens rendition `idx` positioned at `at` seconds.
    fn open_rendition(&mut self, idx: usize, at: f64) -> Result<Stream> {
        let of = self.renditions[idx].clone();
        let lane = self.rendition_lane(&of, SOUND_SHARE, Arc::clone(&self.reserves[1]))?;
        let mut s = Stream::new(Role::Audio, lane);
        s.audio_index = Some(0);
        s.audio_id = Some(RENDITION_TRACK_BASE + idx as u32);
        let first = s.lane.list.segment_at(at);
        if at > s.lane.list.segments[first].start + 1e-6 {
            s.seek(&mut self.clocks, at)?;
        } else {
            s.load_segment(&mut self.clocks, first, None, |_| false)?;
            s.lane.next_index = first + 1;
        }
        Ok(s)
    }

    /// The list being played.
    pub fn playlist(&self) -> &MediaPlaylist {
        &self.main.lane.list
    }

    /// `BANDWIDTH` of the quality being played (with more than one).
    pub fn variant_bandwidth(&self) -> Option<u64> {
        let many = self.ladder.len() > 1;
        many.then(|| self.ladder[self.rung].quality.bandwidth)
    }

    /// Changes of quality so far.
    pub fn variant_switches(&self) -> u64 {
        self.variant_switches
    }

    // -- quality ------------------------------------------------------------

    /// Whether the running decoder goes on with quality `i`.
    fn is_compatible(&self, i: usize, enough: u64) -> bool {
        let blocked = |b: &Option<Instant>| b.is_none_or(|until| Instant::now() < until);
        if self.blocked[i].as_ref().is_some_and(blocked) {
            return false;
        }
        let active = &self.ladder[self.main.lane.variant as usize].quality;
        let v = &self.ladder[i].quality;
        // Lists without codecs are common: such qualities are taken to be
        // alike, and the first segment tells (see `check_formats`).
        let undeclared =
            !v.declared && !active.declared && v.size.is_some() == active.size.is_some();
        let codec = self.info.video.as_ref().map(|v| &v.codec);
        let pixels = v.size.map(|(w, h)| u64::from(w) * u64::from(h));
        let bytes_only = v.bandwidth <= active.bandwidth;
        (v.video.as_ref() == codec || undeclared)
            && v.dolby_vision == active.dolby_vision
            && v.is_decoded(&self.hints)
            && (bytes_only || pixels.is_none_or(|p| p <= enough))
    }

    fn choices(&self) -> Vec<Choice> {
        let qualities: Vec<Quality> = self.ladder.iter().map(|r| r.quality.clone()).collect();
        let enough = quality::enough_pixels(&qualities, self.hints.screen);
        let current = self.main.lane.variant as usize;
        let choice = |(i, q): (usize, &Quality)| Choice {
            bandwidth: q.bandwidth,
            compatible: i == current || self.is_compatible(i, enough),
        };
        qualities.iter().enumerate().map(choice).collect()
    }

    /// The smallest quality there is below the one that is loaded.
    fn next_lower(&self, choices: &[Choice]) -> Option<u64> {
        let current = choices.get(self.main.lane.variant as usize)?.bandwidth;
        let lower = choices
            .iter()
            .filter(|c| c.compatible && c.bandwidth < current);
        lower.map(|c| c.bandwidth).min()
    }

    /// How many seconds after the segment in hand are loaded without a hole.
    fn held_secs(&self) -> f64 {
        let lane = &self.main.lane;
        let next = lane.list.segments.get(lane.next_index);
        let held = next
            .zip(self.reserves[0].loaded_to())
            .map(|(s, to)| to - s.start);
        held.map_or(0.0, |h| h.max(0.0))
    }

    /// Looks at what the loader has done and at what it does: the quality
    /// follows the line, segment by segment, and in the middle of one that
    /// would come too late.
    fn watch_line(&mut self) {
        let news = self.main.lane.loader.news();
        let due = self.looked.elapsed() >= LOOK_EVERY;
        if news == self.heard && !due {
            return;
        }
        self.looked = Instant::now();
        let ended = std::mem::replace(&mut self.heard, news) != news;
        let mut slow = false;
        let mut sampled = false;
        if ended {
            for s in self.main.lane.loader.samples() {
                self.abr.record(s.bytes, s.secs);
                sampled = true;
                // With enough of the film here, one bad moment is none.
                let late = s.retries > 0 || s.secs > s.plays.max(0.5);
                slow |= late && self.held_secs() < 2.0 * s.plays;
            }
            // (A jump waits until what is here was played.)
            match self.main.lane.hear() {
                Heard::Same | Heard::Jump => {}
                heard => self.changed(heard),
            }
        }
        if self.ladder.len() < 2 || self.main.lane.change.is_some() || self.main.lane.tail.is_some()
        {
            return;
        }
        if sampled {
            let current = self.main.lane.variant as usize;
            if let Some(to) = self.abr.decide(&self.choices(), current, slow) {
                self.change_to(to, false);
                return;
            }
        }
        let Some(p) = self
            .main
            .lane
            .loader
            .progress()
            .filter(|p| p.id.variant != Id::LIST)
        else {
            return;
        };
        let lane = &self.main.lane;
        let running = lane
            .list
            .segments
            .iter()
            .skip(lane.next_index)
            .find(|s| id_of(s) == p.id);
        let Some(seg) = running else { return };
        let needed_in = self.held_secs() + PLAYER_HOLDS_SECS;
        let lower = self.next_lower(&self.choices());
        if let Some(bps) = quality::comes_too_late(&p, needed_in, seg.duration, lower) {
            self.give_up_for_less(bps);
        }
    }

    /// The line fell to `bps` while a segment was under way: a smaller
    /// quality takes its place.
    fn give_up_for_less(&mut self, bps: f64) {
        self.abr.fell_to(bps);
        let current = self.main.lane.variant as usize;
        if let Some(to) = self.abr.decide(&self.choices(), current, true) {
            log::info!("the line fell to {:.1} Mbit/s", bps / 1e6);
            self.change_to(to, true);
        }
    }

    /// Has quality `to` take over at the first segment that is not here yet:
    /// `now`, also in place of the one under way.
    fn change_to(&mut self, to: usize, now: bool) {
        let lane = &mut self.main.lane;
        let segments = &lane.list.segments;
        let running = lane.loader.progress().map(|p| p.id).filter(|_| !now);
        let has = |s: &Segment| s.gap || lane.loader.is_here(id_of(s)) || running == Some(id_of(s));
        let mut at = lane.next_index.min(segments.len());
        while segments.get(at).is_some_and(has) {
            at += 1;
        }
        if to == lane.variant as usize || at >= segments.len() && lane.list.ended {
            return;
        }
        let mut bounds: Vec<(f64, u64)> = Vec::new();
        for s in segments.iter().skip(at).take(CHANGE_BOUNDS) {
            bounds.push((s.start, s.sequence));
        }
        if let Some(last) = segments.last().filter(|_| bounds.is_empty()) {
            bounds.push((last.start + last.duration, last.sequence + 1));
        }
        let before = at.checked_sub(1).and_then(|i| segments.get(i));
        lane.change = Some(ChangeJob {
            to,
            listing: self.ladder[to].listing.clone(),
            point: ChangePoint {
                at,
                bounds,
                ended: lane.list.ended,
                fmp4: before.or(segments.first()).map(|s| s.init.is_some()),
            },
        });
        lane.queue(lane.next_index);
    }

    /// Quality `to` answered, or could not.
    fn changed(&mut self, heard: Heard) {
        let Heard::Changed {
            to,
            taken,
            error,
            lasting,
        } = heard
        else {
            return;
        };
        if let Some(e) = error {
            log::warn!(
                "the quality of {} bit/s from {} cannot be had ({e})",
                self.ladder[to].quality.bandwidth,
                self.main.lane.label
            );
            self.blocked[to] = Some((!lasting).then(|| Instant::now() + ASK_AGAIN));
        } else if taken {
            log::debug!("quality {to} takes over");
        }
        self.main.lane.queue(self.main.lane.next_index);
    }

    /// The segment just opened may be the first of another quality: whether
    /// it plays. When it does not, everything stays as it was.
    fn entered(&mut self) -> Result<()> {
        let lane = &self.main.lane;
        let at = self.main.current_index;
        let variant = at
            .and_then(|i| lane.list.segments.get(i))
            .map(|s| s.variant as usize);
        let Some(to) = variant.filter(|v| *v != self.rung) else {
            return Ok(());
        };
        let first = lane.tail.is_some();
        if let Err(e) = self.check_formats(to).map_err(|e| (e, first)) {
            if !first {
                return Err(e.0);
            }
            log::warn!(
                "changing to {} bit/s: {}",
                self.ladder[to].quality.bandwidth,
                e.0
            );
            self.blocked[to] = Some(None);
            let i = at.unwrap_or(0);
            self.main.lane.take_back();
            self.main.current = None;
            self.main.finished = i.checked_sub(1);
            self.main.lane.next_index = i;
            return Ok(());
        }
        self.main.lane.tail = None;
        self.rung = to;
        self.variant_switches += 1;
        // Where the two are cut otherwise, the first segment begins before
        // what was played: that is not heard twice.
        self.audio_floor = self.audio_end.map(|end| end - 0.01);
        log::info!(
            "playing {} bit/s {:?} from {}",
            self.ladder[to].quality.bandwidth,
            self.ladder[to].quality.size,
            self.main.lane.label
        );
        Ok(())
    }

    /// Whether the segment just loaded from quality `to` suits the running
    /// decoders: a playlist without `CODECS` does not say so beforehand.
    fn check_formats(&self, to: usize) -> Result<()> {
        let declared = self.ladder[to].quality.declared;
        let now = self.main.current.as_ref().map(Current::info);
        let video = now.and_then(|i| i.video.as_ref());
        let same_video = match (&self.info.video, video) {
            (Some(a), Some(b)) => {
                a.codec == b.codec && (declared || a.dolby_vision_profile == b.dolby_vision_profile)
            }
            // A quality with sound alone.
            _ => declared,
        };
        let audio = now.and_then(|i| i.audio_tracks.get(self.main.audio_index?));
        let same_audio = !self.main.pass_audio
            || match (&self.info.audio, audio) {
                // Another rate needs another decoder set-up, which a change
                // does not make: the sound would be lost.
                (Some(a), Some(b)) => {
                    a.codec == b.codec && (declared || a.sample_rate == b.sample_rate)
                }
                _ => true,
            };
        if same_video && same_audio {
            Ok(())
        } else {
            Err(err("it uses other codecs"))
        }
    }

    // -- reading ------------------------------------------------------------

    /// The next packet of the picture's segments.
    fn main_next(&mut self) -> Result<Option<Packet>> {
        loop {
            self.watch_line();
            if let Some(p) = self.main.packet_from_current()? {
                return Ok(Some(p));
            }
            let choices = self.choices();
            let lower = self.next_lower(&choices);
            let lower = lower.filter(|_| self.main.lane.change.is_none());
            let next = self.main.lane.list.segments.get(self.main.lane.next_index);
            let plays = next.map_or(0.0, |s| s.duration);
            let began = Instant::now();
            let enough = |p: &super::loader::Progress| {
                let left = PLAYER_HOLDS_SECS - began.elapsed().as_secs_f64();
                quality::comes_too_late(p, left.max(0.0), plays, lower)
            };
            match self.main.advance(&mut self.clocks, enough)? {
                Step::Loaded => self.entered()?,
                Step::End => return Ok(None),
                Step::Jump => self.jump()?,
                Step::Changed(heard) => self.changed(heard),
                Step::TooSlow(bps) => self.give_up_for_less(bps),
                Step::Missing(i, e) => self.missing(i, e)?,
            }
        }
    }

    /// Segment `i` of the picture is gone: another quality may have it, else
    /// the film goes on after it.
    fn missing(&mut self, i: usize, e: PlayerError) -> Result<()> {
        let lane = &self.main.lane;
        let first_of_change = lane.tail.as_ref().is_some_and(|t| t.at == i);
        if first_of_change {
            let to = lane.variant as usize;
            log::warn!(
                "changing to {} bit/s: {e}",
                self.ladder[to].quality.bandwidth
            );
            self.blocked[to] = Some(Some(Instant::now() + ASK_AGAIN));
            self.main.lane.take_back();
            return Ok(());
        }
        let choices = self.choices();
        let current = lane.variant as usize;
        let mut others: Vec<usize> = (0..choices.len()).collect();
        others.retain(|&o| o != current && choices[o].compatible);
        others.sort_by_key(|&o| choices[o].bandwidth.abs_diff(choices[current].bandwidth));
        if let Some(&to) = others.first().filter(|_| self.main.missing == 0) {
            log::warn!("{e}; asking for it in another quality");
            self.main.missing += 1;
            self.blocked[current] = Some(Some(Instant::now() + ASK_AGAIN));
            self.change_to(to, true);
            if self.main.lane.change.is_some() {
                return Ok(());
            }
        }
        log::warn!("{e}; going on after it");
        let more = self.main.skip(i);
        let any = self.main.lane.next_index < self.main.lane.list.segments.len();
        if more && (any || self.main.segments_played > 0) {
            Ok(())
        } else {
            Err(e)
        }
    }

    /// The next packet of the separate sound.
    fn audio_next(&mut self) -> Result<Option<Packet>> {
        loop {
            let Some(audio) = self.audio.as_mut() else {
                return Ok(None);
            };
            if let Some(p) = audio.packet_from_current()? {
                return Ok(Some(p));
            }
            match audio.advance(&mut self.clocks, |_| None)? {
                Step::Loaded | Step::Changed(_) | Step::TooSlow(_) => {}
                Step::End => return Ok(None),
                Step::Jump => {
                    self.jump()?;
                    // (The picture begins anew too: it is read again.)
                    self.main_peek = None;
                    self.main_done = false;
                }
                Step::Missing(i, e) => {
                    log::warn!("sound: {e}; going on after it");
                    if !audio.skip(i) {
                        return Err(e);
                    }
                }
            }
        }
    }

    /// The live stream went on without us, or began anew: picture and sound
    /// go on together with its newest segments, on one new clock.
    fn jump(&mut self) -> Result<()> {
        let fetch = |s: &Stream, fetcher: &mut Fetcher| -> Result<MediaPlaylist> {
            let from = s.lane.live_from.clone();
            let from = from.ok_or_else(|| err("this list cannot be loaded again"))?;
            let list = fetcher.playlist(&from, "live playlist", None)?;
            if list.segments.is_empty() {
                return Err(PlayerError::Network("HLS live playlist is empty".into()));
            }
            Ok(list)
        };
        let list = fetch(&self.main, &mut self.fetcher)?;
        let sound = match &self.audio {
            Some(a) => Some(fetch(a, &mut self.fetcher)?),
            None => None,
        };
        let ends = |s: &Stream| s.read_to.unwrap_or(0.0).max(s.lane.list.end());
        let read_to = [Some(&self.main), self.audio.as_ref()];
        let at = read_to.into_iter().flatten().map(ends).fold(0.0, f64::max);
        let first = list.segments.len().saturating_sub(LIVE_START_SEGMENTS);
        let number = list.segments[first].sequence;
        log::warn!(
            "the live stream from {} went on without us; going on at its newest segments",
            self.main.lane.label
        );
        self.clocks = Clocks::default();
        self.main.drop_current();
        self.main.lane.restart(list, first, at);
        if let (Some(a), Some(list)) = (self.audio.as_mut(), sound) {
            // The same segment of the sound where both are numbered alike,
            // else its newest: the clock keeps the two together.
            let same = list.segments.iter().position(|s| s.sequence == number);
            let edge = list.segments.len().saturating_sub(LIVE_START_SEGMENTS);
            a.drop_current();
            a.lane.restart(list, same.unwrap_or(edge), at);
        }
        self.audio_peek = None;
        self.audio_done = false;
        self.audio_floor = None;
        self.start_point = at;
        for i in 0..self.texts.len() {
            self.reopen_texts(i);
        }
        Ok(())
    }

    // -- sound and subtitles --------------------------------------------------

    /// Where a new sound picks up: the end of the last audio packet handed
    /// out, else where playback (re)started.
    fn audio_resume_point(&self) -> f64 {
        self.audio_end.unwrap_or(self.start_point)
    }

    /// Drops a peeked packet of the picture's segments that is (old) audio.
    fn drop_peeked_audio(&mut self) {
        let audio = |p: &Packet| p.kind == TrackKind::Audio;
        if self.main_peek.as_ref().is_some_and(audio) {
            self.main_peek = None;
        }
    }

    fn select_rendition(&mut self, idx: usize) -> Result<()> {
        if self.rendition == Some(idx) {
            return Ok(());
        }
        let at = self.audio_resume_point();
        if self.renditions[idx].listing.is_some() {
            let stream = self.open_rendition(idx, at)?;
            if let Some(probe) = stream.current.as_ref().and_then(|c| c.info().audio.clone()) {
                let t = &mut self.info.audio_tracks[idx];
                t.codec = probe.codec;
                t.sample_rate = probe.sample_rate;
                t.channels = probe.channels;
                t.extra_data = probe.extra_data;
                t.pcm_format = probe.pcm_format;
            }
            self.audio = Some(stream);
            self.main.pass_audio = false;
        } else {
            self.audio = None;
            self.main.pass_audio = true;
        }
        self.main.audio_id = Some(RENDITION_TRACK_BASE + idx as u32);
        self.audio_peek = None;
        self.audio_done = false;
        self.audio_floor = Some(at);
        self.drop_peeked_audio();
        self.rendition = Some(idx);
        self.info.audio = Some(self.info.audio_tracks[idx].clone());
        Ok(())
    }

    fn open_texts(&mut self, track_id: Option<u32>) -> Result<Option<Texts>> {
        let Some(id) = track_id else { return Ok(None) };
        let idx = id.checked_sub(TEXT_TRACK_BASE).map(|i| i as usize);
        let of = idx.and_then(|i| self.text_renditions.get(i)).cloned();
        let of = of.ok_or_else(|| err(format!("no subtitle track with id {id}")))?;
        let lane = self.rendition_lane(&of, TEXT_SHARE, Arc::default())?;
        let mut texts = Texts {
            lane,
            track_id: id,
            lines: VecDeque::new(),
            from: 0.0,
        };
        texts.seek(self.start_point.max(self.main.read_to.unwrap_or(0.0)));
        Ok(Some(texts))
    }

    /// Their live list went on without them, or that of the picture did.
    fn reopen_texts(&mut self, i: usize) {
        let id = self.texts[i].take().map(|t| t.track_id);
        self.texts[i] = self.open_texts(id).unwrap_or_else(|e| {
            log::warn!("subtitles: {e}");
            None
        });
    }

    /// A subtitle line that is due at `now`.
    fn next_line(&mut self, now: f64) -> Option<Packet> {
        for i in 0..self.texts.len() {
            let Some(texts) = &mut self.texts[i] else {
                continue;
            };
            let goes_on = texts.read(&self.clocks, now);
            if let Some(line) = texts.next(now) {
                return Some(line);
            }
            if !goes_on {
                self.reopen_texts(i);
            }
        }
        None
    }
}

/// Moves the times of the live `list` onto those of the picture's: by a
/// segment both number alike, else by their ends.
fn align_live(list: &mut MediaPlaylist, to: &MediaPlaylist) {
    let same = list.segments.iter().find_map(|s| {
        let ours = to.segments.iter().find(|o| o.sequence == s.sequence)?;
        Some(ours.start - s.start)
    });
    list.shift(same.unwrap_or(to.end() - list.end()));
}

impl Demuxer for SegmentedDemuxer {
    fn info(&self) -> &MediaInfo {
        &self.info
    }

    /// Picture, separate sound and subtitles interleaved by decode time.
    fn next_packet(&mut self) -> Result<Option<Packet>> {
        loop {
            if self.main_peek.is_none() && !self.main_done {
                self.main_peek = self.main_next()?;
                self.main_done = self.main_peek.is_none();
            }
            if self.audio_peek.is_none() && !self.audio_done && self.audio.is_some() {
                self.audio_peek = self.audio_next()?;
                self.audio_done = self.audio_peek.is_none();
                if self.main_peek.is_none() && !self.main_done {
                    continue;
                }
            }
            let take_audio = match (&self.main_peek, &self.audio_peek) {
                (Some(m), Some(a)) => a.dts_secs < m.dts_secs,
                (None, Some(_)) => true,
                _ => false,
            };
            if self.texts.iter().any(Option::is_some) {
                let next = if take_audio {
                    &self.audio_peek
                } else {
                    &self.main_peek
                };
                let now = next.as_ref().map(|p| p.dts_secs);
                if let Some(line) = now.and_then(|now| self.next_line(now)) {
                    return Ok(Some(line));
                }
            }
            let p = if take_audio {
                self.audio_peek.take()
            } else {
                self.main_peek.take()
            };
            let Some(p) = p else {
                return Ok(None);
            };
            if p.kind == TrackKind::Audio {
                // (A packet that is mostly new is heard.)
                let heard_to = |f: f64| p.pts_secs + p.duration_secs * 0.5 < f;
                if self.audio_floor.is_some_and(heard_to) {
                    continue;
                }
                self.audio_end = Some(p.pts_secs + p.duration_secs);
            }
            return Ok(Some(p));
        }
    }

    fn seek(&mut self, time_secs: f64) -> Result<()> {
        let time_secs = if time_secs.is_finite() {
            time_secs
        } else {
            0.0
        };
        if let Some(a) = self.audio.as_mut() {
            // The sound's segment comes while the picture's is loaded and
            // scanned for its keyframe. The sound goes to that keyframe's
            // time or earlier, nearly always inside the same segment.
            let i = a.lane.list.segment_at(time_secs);
            if !a.holds(i) {
                a.lane.queue(i);
            }
        }
        // A change of quality under way was meant for another place.
        self.main.lane.change = None;
        self.main.seek(&mut self.clocks, time_secs)?;
        self.main_peek = None;
        self.audio_peek = None;
        self.main_done = false;
        self.audio_done = false;
        self.audio_floor = None;
        self.audio_end = None;
        self.start_point = time_secs;
        self.entered()?;
        if self.main.current.is_none() {
            // (Another quality began there that does not play.)
            self.main.seek(&mut self.clocks, time_secs)?;
        }
        if self.audio.is_some() {
            // Line the sound up with the keyframe the picture starts on.
            self.main_peek = self.main_next()?;
            self.main_done = self.main_peek.is_none();
            let video = self
                .main_peek
                .as_ref()
                .filter(|p| p.kind == TrackKind::Video);
            let at = video.map_or(time_secs, |p| p.pts_secs.min(time_secs));
            self.start_point = at;
            if let Some(a) = self.audio.as_mut() {
                a.seek(&mut self.clocks, at)?;
            }
        }
        let at = self.start_point;
        for t in self.texts.iter_mut().flatten() {
            t.seek(at);
        }
        Ok(())
    }

    fn is_live(&self) -> bool {
        let list = &self.main.lane.list;
        !list.ended && !list.event && self.main.lane.live_from.is_some()
    }

    fn begins_at(&self) -> f64 {
        self.begins
    }

    fn live_begin(&self) -> Option<f64> {
        let lane = &self.main.lane;
        let listed = |s: &&Segment| s.sequence >= lane.first_listed;
        // (The first of them goes next.)
        let first = lane.list.segments.iter().filter(listed).nth(1);
        first
            .filter(|_| lane.grows() && !lane.list.event)
            .map(|s| s.start)
    }

    fn live_end(&self) -> Option<f64> {
        let lane = &self.main.lane;
        lane.grows().then(|| lane.list.end())
    }

    fn quality(&self) -> Option<u64> {
        self.variant_bandwidth()
    }

    fn reserves(&self) -> Vec<Arc<Reserve>> {
        self.reserves.to_vec()
    }

    fn select_audio_track(&mut self, track_id: u32) -> Result<()> {
        let tracks = &self.info.audio_tracks;
        let idx = tracks.iter().position(|a| a.track_id == track_id);
        let idx = idx.ok_or_else(|| err(format!("no audio track with id {track_id}")))?;
        if !self.renditions.is_empty() {
            return self.select_rendition(idx);
        }
        let current = self.main.current.as_ref();
        let seg_id = current
            .and_then(|c| c.info().audio_tracks.get(idx))
            .map(|a| a.track_id);
        if let (Some(cur), Some(id)) = (self.main.current.as_mut(), seg_id) {
            cur.select_audio_track(id)?;
        }
        self.main.audio_index = Some(idx);
        self.main.audio_id = Some(track_id);
        self.drop_peeked_audio();
        self.info.audio = Some(self.info.audio_tracks[idx].clone());
        Ok(())
    }

    fn select_subtitle_track(&mut self, track_id: Option<u32>) -> Result<()> {
        self.texts[0] = self.open_texts(track_id)?;
        Ok(())
    }

    fn subtitles_beside(&mut self, track_id: Option<u32>) -> Result<()> {
        self.texts[1] = self.open_texts(track_id)?;
        Ok(())
    }
}

#[cfg(test)]
impl SegmentedDemuxer {
    /// Segments opened so far.
    pub(super) fn segments_fetched(&self) -> u64 {
        self.main.segments_played
    }

    /// Index of the segment in hand.
    pub(super) fn current_segment(&self) -> Option<usize> {
        self.main.current_index
    }

    pub(super) fn key_fetches(&self) -> u64 {
        self.common
            .key_fetches
            .load(std::sync::atomic::Ordering::SeqCst)
    }

    pub(super) fn init_fetches(&self) -> u64 {
        self.common
            .init_fetches
            .load(std::sync::atomic::Ordering::SeqCst)
    }

    /// Blocks until everything is loaded that there is room for.
    pub(super) fn settle(&self) {
        for s in std::iter::once(&self.main).chain(self.audio.as_ref()) {
            s.lane.loader.wait_settled();
        }
    }

    /// Changes of quality go by this throughput instead of the measured one.
    pub(super) fn pin_throughput(&mut self, bps: Option<f64>) {
        self.abr.pinned_bps = bps;
    }
}

#[cfg(test)]
#[path = "segmented_tests.rs"]
mod tests;
