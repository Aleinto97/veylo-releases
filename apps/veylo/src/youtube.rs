//! In-app YouTube trailers and clips: a pure-Rust resolver over YouTube's InnerTube player
//! endpoint (ported from the Flutter client's core), so a title's trailers play in Veylo's own
//! native player instead of a browser tab. No external tools, no new crates.
//!
//! Primary: the VISIONOS client's `hlsManifestUrl`, trimmed to the single best hardware-friendly
//! H.264 (else VP9) variant plus its matching AAC audio group and served from a tiny loopback
//! `.m3u8` endpoint, so the player opens it quickly instead of probing every variant.
//! Fallback, from the same answer: the direct links to the picture and the sound
//! (`adaptiveFormats`), which the player joins. YouTube no longer gives any client a link to one
//! file with both.
//!
//! Stream links carry signed per-session parameters: they are never logged, and
//! errors leave the URL out.

use std::collections::HashMap;
use std::sync::{LazyLock, Mutex, OnceLock};
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use veylo_base::error::{ensure, error, Result};
use veylo_base::json;
use veylo_base::json::Value;

const PLAYER_ENDPOINT: &str = "https://www.youtube.com/youtubei/v1/player?prettyPrint=false";
const VISITOR_ENDPOINT: &str = "https://www.youtube.com/youtubei/v1/visitor_id?prettyPrint=false";

const VISIONOS_UA: &str = "Mozilla/5.0 (Macintosh; Intel Mac OS X 15_7_3) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/26.0 Safari/605.1.15";
const VISIONOS_VER: &str = "1.02";

/// Loopback playlist requests: the whole header block must arrive within this, in this many bytes.
const HLS_REQUEST_TIMEOUT: Duration = Duration::from_secs(5);
const HLS_REQUEST_LIMIT: usize = 8 * 1024;

/// One pooled client for every trailer lookup, so repeated trailers reuse warm TLS connections.
static CLIENT: LazyLock<reqwest::Result<reqwest::Client>> = LazyLock::new(|| {
    veylo_http::client()
        .connect_timeout(Duration::from_secs(5))
        .timeout(Duration::from_secs(12))
        .pool_idle_timeout(Duration::from_secs(90))
        .build()
});

fn client() -> Result<&'static reqwest::Client> {
    CLIENT.as_ref().map_err(|e| {
        error!(
            "YouTube client unavailable: {}",
            crate::backend::redact_diagnostic(&e.to_string())
        )
    })
}

/// A reqwest error without its URL: YouTube stream URLs carry signed, per-session parameters.
fn net(e: reqwest::Error) -> veylo_base::error::Error {
    veylo_base::error::Error::new(e.without_url())
}

/// Read one HTTP request head (through the blank line), bounded in time and size.
async fn read_request_head(sock: &mut tokio::net::TcpStream) -> Option<Vec<u8>> {
    let mut head = Vec::with_capacity(1024);
    tokio::time::timeout(HLS_REQUEST_TIMEOUT, async {
        let mut chunk = [0u8; 1024];
        loop {
            let n = sock.read(&mut chunk).await.ok()?;
            if n == 0 {
                return None;
            }
            head.extend_from_slice(&chunk[..n]);
            if head.windows(4).any(|w| w == b"\r\n\r\n") {
                return Some(());
            }
            if head.len() >= HLS_REQUEST_LIMIT {
                return None;
            }
        }
    })
    .await
    .ok()??;
    Some(head)
}

static VISITOR_CACHE: OnceLock<Mutex<Option<(String, Instant)>>> = OnceLock::new();
static HLS_STORE: OnceLock<Mutex<HashMap<String, (String, Instant)>>> = OnceLock::new();
static HLS_PORT: OnceLock<u16> = OnceLock::new();

fn hls_store() -> &'static Mutex<HashMap<String, (String, Instant)>> {
    HLS_STORE.get_or_init(|| Mutex::new(HashMap::new()))
}

async fn ensure_hls_server() -> Result<u16> {
    if let Some(&port) = HLS_PORT.get() {
        return Ok(port);
    }
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let port = listener.local_addr()?.port();
    if HLS_PORT.set(port).is_err() {
        return Ok(*HLS_PORT.get().unwrap());
    }
    tokio::spawn(async move {
        loop {
            let Ok((mut sock, _)) = listener.accept().await else {
                tokio::time::sleep(Duration::from_millis(50)).await;
                continue;
            };
            tokio::spawn(async move {
                let Some(head) = read_request_head(&mut sock).await else {
                    return;
                };
                let req = String::from_utf8_lossy(&head);
                let mut first = req.lines().next().unwrap_or("").split_whitespace();
                let method = first.next().unwrap_or("GET");
                let path = first.next().unwrap_or("");
                let token = path
                    .strip_prefix("/yt/")
                    .and_then(|s| s.strip_suffix(".m3u8"))
                    .unwrap_or("");
                let body = hls_store()
                    .lock()
                    .ok()
                    .and_then(|m| m.get(token).map(|(b, _)| b.clone()));
                let resp = match body {
                    Some(m3u8) if method.eq_ignore_ascii_case("HEAD") => format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/vnd.apple.mpegurl\r\nContent-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n",
                        m3u8.len()
                    ),
                    Some(m3u8) => format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/vnd.apple.mpegurl\r\nContent-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n{}",
                        m3u8.len(),
                        m3u8
                    ),
                    None => "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_owned(),
                };
                let _ = tokio::time::timeout(HLS_REQUEST_TIMEOUT, sock.write_all(resp.as_bytes()))
                    .await;
            });
        }
    });
    Ok(port)
}

async fn register_trimmed_hls(m3u8: String) -> Result<String> {
    let port = ensure_hls_server().await?;
    let mut raw = [0u8; 16];
    crate::secrets::fill(&mut raw).map_err(|e| error!("random token failed: {e}"))?;
    let token: String = raw.iter().map(|b| format!("{b:02x}")).collect();
    if let Ok(mut map) = hls_store().lock() {
        map.retain(|_, (_, at)| at.elapsed() < Duration::from_secs(3600));
        map.insert(token.clone(), (m3u8, Instant::now()));
    }
    Ok(format!("http://127.0.0.1:{port}/yt/{token}.m3u8"))
}

/// `https://www.youtube.com/watch?v=<id>` for a well-formed YouTube video id (11 characters of
/// `A-Z a-z 0-9 - _`), so nothing else can be smuggled into the URL that gets opened.
pub fn watch_url(id: &str) -> Result<String> {
    let id = id.trim();
    ensure!(is_valid_id(id), "not a YouTube video id");
    Ok(format!("https://www.youtube.com/watch?v={id}"))
}

/// Extract a strict 11-character YouTube video ID from a raw ID or a YouTube URL.
pub fn extract_id(input: &str) -> Option<String> {
    let s = input.trim();
    if is_valid_id(s) {
        return Some(s.to_owned());
    }
    let parsed = url::Url::parse(s).ok()?;
    let host = parsed.host_str()?.to_ascii_lowercase();
    if host == "youtu.be" || host.ends_with(".youtu.be") {
        let seg = parsed.path_segments()?.next()?;
        return is_valid_id(seg).then(|| seg.to_owned());
    }
    if host == "youtube.com"
        || host.ends_with(".youtube.com")
        || host == "youtube-nocookie.com"
        || host.ends_with(".youtube-nocookie.com")
    {
        for (k, v) in parsed.query_pairs() {
            if k == "v" && is_valid_id(&v) {
                return Some(v.into_owned());
            }
        }
        let mut segs = parsed.path_segments()?;
        if let Some(first) = segs.next() {
            if matches!(first, "embed" | "shorts" | "live" | "v") {
                let seg = segs.next()?;
                return is_valid_id(seg).then(|| seg.to_owned());
            }
        }
    }
    None
}

fn is_valid_id(s: &str) -> bool {
    s.len() == 11
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

fn quality_label(height: u64) -> String {
    match height {
        2160.. => "4K".to_owned(),
        1440..=2159 => "1440p".to_owned(),
        1080..=1439 => "1080p".to_owned(),
        720..=1079 => "720p".to_owned(),
        480..=719 => "480p".to_owned(),
        360..=479 => "360p".to_owned(),
        h => format!("{h}p"),
    }
}

struct TrimmedHls {
    m3u8: String,
    quality: Option<String>,
    hdr: Option<&'static str>,
}

/// Trim a multi-variant YouTube HLS master playlist down to the single best hardware-friendly
/// stream (preferring H.264 `avc1` at the highest height <= 2160p, then VP9) plus its referenced
/// AUDIO group. Cuts HLS open time and avoids probing every unused variant.
fn trim_hls_master(m3u8: &str) -> Option<TrimmedHls> {
    let lines: Vec<&str> = m3u8.lines().collect();
    let mut audio_lines: Vec<&str> = Vec::new();
    type HlsCandidate<'a> = (
        (bool, u64, u8, u64),
        &'a str,
        &'a str,
        u64,
        Option<&'static str>,
    );
    let mut best: Option<HlsCandidate<'_>> = None;

    for (i, &line) in lines.iter().enumerate() {
        if line.starts_with("#EXT-X-MEDIA:") && line.contains("TYPE=AUDIO") {
            audio_lines.push(line);
        } else if line.starts_with("#EXT-X-STREAM-INF:") && i + 1 < lines.len() {
            let uri = lines[i + 1].trim();
            if uri.is_empty() || uri.starts_with('#') {
                continue;
            }
            let h = line
                .find("RESOLUTION=")
                .and_then(|pos| line[pos + 11..].split(',').next())
                .and_then(|tok| tok.split_once('x'))
                .and_then(|(_, hs)| hs.trim().parse::<u64>().ok())
                .unwrap_or(0);
            if h == 0 || h > 2160 {
                continue;
            }
            let lower = line.to_ascii_lowercase();
            let codec_rank: u8 = if lower.contains("avc1") {
                3
            } else if lower.contains("vp09") || lower.contains("vp9") {
                2
            } else if lower.contains("av01") {
                1
            } else {
                0
            };
            let bw = line
                .find("BANDWIDTH=")
                .and_then(|pos| line[pos + 10..].split(',').next())
                .and_then(|s| s.trim().parse::<u64>().ok())
                .unwrap_or(0);
            let hdr = if line.contains("VIDEO-RANGE=PQ") {
                Some("HDR10")
            } else if line.contains("VIDEO-RANGE=HLG") {
                Some("HLG")
            } else {
                None
            };
            let score = (codec_rank >= 3, h, codec_rank, bw);
            if best.is_none_or(|b| score > b.0) {
                best = Some((score, line, uri, h, hdr));
            }
        }
    }

    let (_, inf, uri, h, hdr) = best?;
    let audio_group = inf
        .find("AUDIO=\"")
        .and_then(|pos| inf[pos + 7..].split('"').next());
    let mut out = String::from("#EXTM3U\n#EXT-X-INDEPENDENT-SEGMENTS\n");
    for al in &audio_lines {
        let keep = match audio_group {
            Some(g) => al.contains(&format!("GROUP-ID=\"{g}\"")),
            None => true,
        };
        if keep {
            out.push_str(al);
            out.push('\n');
        }
    }
    out.push_str(inf);
    out.push('\n');
    out.push_str(uri);
    out.push('\n');

    Some(TrimmedHls {
        m3u8: out,
        quality: Some(quality_label(h)),
        hdr,
    })
}

/// One playable stream of a clip. `audio_url` is set when `url` is the picture alone.
#[derive(Clone, PartialEq, Eq)]
pub struct Stream {
    pub url: String,
    pub audio_url: Option<String>,
    pub headers: Vec<(String, String)>,
    /// "1080p · HLS", "1080p · H.264".
    pub label: String,
}

impl std::fmt::Debug for Stream {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Stream")
            .field("label", &self.label)
            .field("dual", &self.audio_url.is_some())
            .finish_non_exhaustive()
    }
}

/// What [`resolve`] found for one clip.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Resolved {
    pub id: String,
    pub title: String,
    pub author: String,
    pub duration_secs: u64,
    /// Best first: the trimmed HLS stream, then the picture and sound by their own links.
    pub streams: Vec<Stream>,
}

fn ua_headers(ua: &str) -> Vec<(String, String)> {
    vec![("User-Agent".to_owned(), ua.to_owned())]
}

fn hls_stream(url: &str, quality: Option<String>, hdr: Option<&'static str>, ua: &str) -> Stream {
    let q = quality.unwrap_or_else(|| "Auto".to_owned());
    let label = match hdr {
        Some(h) => format!("{q} · {h} · HLS"),
        None => format!("{q} · HLS"),
    };
    Stream {
        url: url.to_owned(),
        audio_url: None,
        headers: ua_headers(ua),
        label,
    }
}

/// The best picture up to 1080p (H.264, else VP9) with the AAC sound, by their direct https links.
fn dual_stream(body: &Value, ua: &str) -> Option<Stream> {
    let formats = body
        .pointer("/streamingData/adaptiveFormats")
        .and_then(Value::as_array)?;
    let link = |f: &Value| {
        f["url"]
            .as_str()
            .filter(|u| u.starts_with("https://"))
            .map(str::to_owned)
    };
    let mime = |f: &Value| f["mimeType"].as_str().unwrap_or("").to_ascii_lowercase();
    let bitrate = |f: &Value| f["bitrate"].as_u64().unwrap_or(0);
    let (_, url, height, codec) = formats
        .iter()
        .filter_map(|f| {
            let mime = mime(f);
            let codec = if mime.contains("avc1") {
                "H.264"
            } else if mime.contains("vp9") || mime.contains("vp09") {
                "VP9"
            } else {
                return None;
            };
            let height = f["height"].as_u64().filter(|h| (1..=1080).contains(h))?;
            let rank = (codec == "H.264", height, bitrate(f));
            Some((rank, link(f)?, height, codec))
        })
        .max_by_key(|(rank, ..)| *rank)?;
    let (_, audio_url) = formats
        .iter()
        .filter(|f| mime(f).starts_with("audio/mp4") && mime(f).contains("mp4a"))
        .filter_map(|f| {
            // The clip's own language before a dub, the original loudness before the flattened one.
            let own = f["audioTrack"]["audioIsDefault"].as_bool().unwrap_or(true);
            let flat = f["isDrc"].as_bool().unwrap_or(false);
            Some(((own, !flat, bitrate(f)), link(f)?))
        })
        .max_by_key(|(rank, _)| *rank)?;
    Some(Stream {
        url,
        audio_url: Some(audio_url),
        headers: ua_headers(ua),
        label: format!("{} · {codec}", quality_label(height)),
    })
}

/// YouTube answered that it does not play this clip (removed, private, not in this country):
/// another clip may well play.
#[derive(Debug)]
pub struct Unavailable(String);

impl std::fmt::Display for Unavailable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}
impl std::error::Error for Unavailable {}

/// The facts of a player response whose playability is OK, else YouTube's own reason.
struct Details {
    title: Option<String>,
    author: Option<String>,
    duration_secs: u64,
}

fn playable(body: &Value) -> Result<Details> {
    let status = body
        .pointer("/playabilityStatus/status")
        .and_then(Value::as_str)
        .unwrap_or("");
    if status != "OK" {
        let reason = body
            .pointer("/playabilityStatus/reason")
            .and_then(Value::as_str)
            .unwrap_or("Unavailable");
        let status = if status.is_empty() {
            "an error"
        } else {
            status
        };
        return Err(Unavailable(tr!("YouTube returned {status}: {reason}")).into());
    }
    let text = |p: &str| {
        body.pointer(p)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
    };
    Ok(Details {
        title: text("/videoDetails/title"),
        author: text("/videoDetails/author"),
        duration_secs: body
            .pointer("/videoDetails/lengthSeconds")
            .and_then(Value::as_str)
            .and_then(|s| s.parse::<u64>().ok())
            .unwrap_or(0),
    })
}

/// The clip's facts and streams from the player answer `body`; `hls` is the stream already made
/// from it.
fn resolved(id: String, body: &Value, hls: Option<Stream>) -> Result<Resolved> {
    let facts = playable(body)?;
    let streams: Vec<Stream> = hls
        .into_iter()
        .chain(dual_stream(body, VISIONOS_UA))
        .collect();
    if streams.is_empty() {
        return Err(Unavailable(tr!("No playable YouTube stream found").into()).into());
    }
    Ok(Resolved {
        id,
        title: facts.title.unwrap_or_else(|| "Trailer".to_owned()),
        author: facts.author.unwrap_or_default(),
        duration_secs: facts.duration_secs,
        streams,
    })
}

async fn json_body(resp: reqwest::Response) -> Result<Value> {
    let bytes = resp.bytes().await.map_err(net)?;
    Ok(json::from_slice(&bytes)?)
}

async fn visitor_data(client: &reqwest::Client) -> Option<String> {
    let cache = VISITOR_CACHE.get_or_init(|| Mutex::new(None));
    if let Ok(g) = cache.lock() {
        if let Some((ref vd, at)) = *g {
            if at.elapsed() < Duration::from_secs(1800) {
                return Some(vd.clone());
            }
        }
    }
    let payload = json!({
        "context": {
            "client": {
                "clientName": "WEB",
                "clientVersion": "2.20260708.00.00"
            }
        }
    });
    let resp = client
        .post(VISITOR_ENDPOINT)
        .header("User-Agent", VISIONOS_UA)
        .header("Content-Type", "application/json")
        .body(payload.to_string())
        .send()
        .await
        .ok()?;
    let body = json_body(resp).await.ok()?;
    let vd = body
        .pointer("/responseContext/visitorData")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())?
        .to_owned();
    if let Ok(mut g) = cache.lock() {
        *g = Some((vd.clone(), Instant::now()));
    }
    Some(vd)
}

async fn fetch_visionos(client: &reqwest::Client, id: &str, vd: &str) -> Result<Value> {
    let payload = json!({
        "context": {
            "client": {
                "clientName": "VISIONOS",
                "clientVersion": VISIONOS_VER,
                "deviceMake": "Apple",
                "deviceModel": "RealityDevice17,1",
                "userAgent": VISIONOS_UA,
                "osName": "visionOS",
                "osVersion": "26.5.23O471",
                "visitorData": vd,
                "hl": "en",
                "gl": "US"
            }
        },
        "videoId": id,
        "contentCheckOk": true,
        "racyCheckOk": true,
    });
    let resp = client
        .post(PLAYER_ENDPOINT)
        .header("User-Agent", VISIONOS_UA)
        .header("Content-Type", "application/json")
        .header("X-YouTube-Client-Name", "101")
        .header("X-YouTube-Client-Version", VISIONOS_VER)
        .header("X-Goog-Visitor-Id", vd)
        .header("Origin", "https://www.youtube.com")
        .body(payload.to_string())
        .send()
        .await
        .map_err(net)?;
    ensure!(resp.status().is_success(), "YouTube HTTP {}", resp.status());
    json_body(resp).await
}

/// VISIONOS's HLS master as one stream: trimmed and served on loopback when it can be, else
/// the master itself.
async fn hls_from(client: &reqwest::Client, body: &Value) -> Option<Stream> {
    playable(body).ok()?;
    let hls = body
        .pointer("/streamingData/hlsManifestUrl")
        .and_then(Value::as_str)
        .filter(|u| u.starts_with("https://"))?;
    let trimmed = match client
        .get(hls)
        .header("User-Agent", VISIONOS_UA)
        .send()
        .await
    {
        Ok(r) if r.status().is_success() => trim_hls_master(&r.text().await.unwrap_or_default()),
        _ => None,
    };
    Some(match trimmed {
        Some(t) => match register_trimmed_hls(t.m3u8).await {
            Ok(local) => hls_stream(&local, t.quality, t.hdr, VISIONOS_UA),
            Err(_) => hls_stream(hls, t.quality, t.hdr, VISIONOS_UA),
        },
        None => hls_stream(hls, None, None, VISIONOS_UA),
    })
}

/// Resolve a YouTube video id (or link) to streams Veylo's player opens natively. Must run on
/// a Tokio runtime (the loopback playlist server is spawned on it).
pub async fn resolve(id_or_url: &str) -> Result<Resolved> {
    let id = extract_id(id_or_url).ok_or_else(|| error!("Invalid YouTube video id"))?;
    let client = client()?;
    let visitor = visitor_data(client)
        .await
        .ok_or_else(|| error!(tr!("YouTube could not be reached")))?;
    let body = fetch_visionos(client, &id, &visitor).await?;
    let hls = hls_from(client, &body).await;
    resolved(id, &body, hls)
}

// ---------------------------------------------------------------- clip links

/// The reserved host a YouTube clip's link in the player's Trailers & Clips list uses. It
/// never reaches the network: the app resolves the id behind it with [`resolve`] first.
const CLIP_HOST: &str = "trailer.veylo.invalid";

/// The player's clip list holds links to video files; a YouTube clip stands in it as
/// `https://trailer.veylo.invalid/youtube/<id>.mp4`.
pub fn clip_link(id: &str) -> Option<String> {
    let id = id.trim();
    is_valid_id(id).then(|| format!("https://{CLIP_HOST}/youtube/{id}.mp4"))
}

/// The YouTube id behind a [`clip_link`], or `None` for any other link.
pub fn clip_id(link: &str) -> Option<String> {
    let url = url::Url::parse(link).ok()?;
    if url.scheme() != "https" || url.host_str()? != CLIP_HOST || url.query().is_some() {
        return None;
    }
    let id = url.path().strip_prefix("/youtube/")?.strip_suffix(".mp4")?;
    is_valid_id(id).then(|| id.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn watch_url_accepts_only_video_ids() {
        assert_eq!(
            watch_url("dQw4w9WgXcQ").unwrap(),
            "https://www.youtube.com/watch?v=dQw4w9WgXcQ"
        );
        assert_eq!(
            watch_url(" a_b-c1234XY ").unwrap(),
            "https://www.youtube.com/watch?v=a_b-c1234XY"
        );
        for bad in [
            "",
            "short",
            "dQw4w9WgXcQ&list=x",
            "dQw4w9WgXc/",
            "https://x.y",
            "dQw4w9WgXcQQ",
        ] {
            assert!(watch_url(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn extract_id_handles_ids_and_urls() {
        assert_eq!(extract_id("vKQi3bBA1y8").as_deref(), Some("vKQi3bBA1y8"));
        assert_eq!(
            extract_id("https://www.youtube.com/watch?v=vKQi3bBA1y8&t=12s").as_deref(),
            Some("vKQi3bBA1y8")
        );
        assert_eq!(
            extract_id("https://youtu.be/Way9Dexny3w").as_deref(),
            Some("Way9Dexny3w")
        );
        assert_eq!(
            extract_id("https://www.youtube-nocookie.com/embed/Way9Dexny3w?autoplay=1").as_deref(),
            Some("Way9Dexny3w")
        );
        assert_eq!(
            extract_id("https://m.youtube.com/shorts/Way9Dexny3w").as_deref(),
            Some("Way9Dexny3w")
        );
        assert_eq!(extract_id("https://example.com/watch?v=vKQi3bBA1y8"), None);
        assert_eq!(
            extract_id("https://evilyoutube.com/watch?v=vKQi3bBA1y8"),
            None
        );
        assert_eq!(extract_id("not-valid"), None);
    }

    #[test]
    fn clip_links_round_trip_and_reject_lookalikes() {
        let link = clip_link("vKQi3bBA1y8").unwrap();
        assert_eq!(clip_id(&link).as_deref(), Some("vKQi3bBA1y8"));
        assert_eq!(clip_link("bad id!"), None);
        for other in [
            "https://cdn.example.invalid/youtube/vKQi3bBA1y8.mp4",
            "http://trailer.veylo.invalid/youtube/vKQi3bBA1y8.mp4",
            "https://trailer.veylo.invalid/youtube/vKQi3bBA1y8.mp4?x=1",
            "https://trailer.veylo.invalid/youtube/short.mp4",
            "https://www.youtube.com/watch?v=vKQi3bBA1y8",
        ] {
            assert_eq!(clip_id(other), None, "{other}");
        }
    }

    #[test]
    fn trims_hls_master_to_single_h264_variant_and_matching_audio() {
        let m3u8 = "\
#EXTM3U
#EXT-X-INDEPENDENT-SEGMENTS
#EXT-X-MEDIA:URI=\"https://cdn.invalid/a1.m3u8\",TYPE=AUDIO,GROUP-ID=\"a1\",NAME=\"Default\",DEFAULT=YES
#EXT-X-MEDIA:URI=\"https://cdn.invalid/a2.m3u8\",TYPE=AUDIO,GROUP-ID=\"a2\",NAME=\"Default\",DEFAULT=YES
#EXT-X-STREAM-INF:BANDWIDTH=1200000,CODECS=\"avc1.4D401F,mp4a.40.2\",RESOLUTION=1280x720,AUDIO=\"a1\"
https://cdn.invalid/720.m3u8
#EXT-X-STREAM-INF:BANDWIDTH=3200000,CODECS=\"avc1.640028,mp4a.40.2\",RESOLUTION=1920x1080,AUDIO=\"a2\"
https://cdn.invalid/1080-h264.m3u8
#EXT-X-STREAM-INF:BANDWIDTH=3800000,CODECS=\"vp09.00.40.08,mp4a.40.2\",RESOLUTION=1920x1080,VIDEO-RANGE=PQ,AUDIO=\"a2\"
https://cdn.invalid/1080-vp9.m3u8
#EXT-X-STREAM-INF:BANDWIDTH=9800000,CODECS=\"avc1.640033,mp4a.40.2\",RESOLUTION=7680x4320,AUDIO=\"a2\"
https://cdn.invalid/8k.m3u8
";
        let trimmed = trim_hls_master(m3u8).unwrap();
        assert_eq!(trimmed.quality.as_deref(), Some("1080p"));
        assert!(trimmed.m3u8.contains("1080-h264.m3u8"));
        assert!(!trimmed.m3u8.contains("1080-vp9.m3u8") && !trimmed.m3u8.contains("8k.m3u8"));
        assert!(trimmed.m3u8.contains("GROUP-ID=\"a2\""));
        assert!(!trimmed.m3u8.contains("GROUP-ID=\"a1\""));
        assert!(trim_hls_master("#EXTM3U\n").is_none());
    }

    /// The shape of YouTube's answer to the VISIONOS client (links made up).
    fn player_answer() -> Value {
        json!({
            "playabilityStatus": { "status": "OK" },
            "videoDetails": { "title": "Official Trailer", "author": "Studio", "lengthSeconds": "151" },
            "streamingData": { "adaptiveFormats": [
                { "itag": 401, "url": "https://cdn.invalid/2160", "height": 2160, "mimeType": "video/mp4; codecs=\"avc1.640033\"", "bitrate": 9000000 },
                { "itag": 248, "url": "https://cdn.invalid/1080-vp9", "height": 1080, "mimeType": "video/webm; codecs=\"vp9\"", "bitrate": 4000000 },
                { "itag": 136, "url": "https://cdn.invalid/720", "height": 720, "mimeType": "video/mp4; codecs=\"avc1.4D401F\"", "bitrate": 1400000 },
                { "itag": 137, "url": "https://cdn.invalid/1080", "height": 1080, "mimeType": "video/mp4; codecs=\"avc1.640028\"", "bitrate": 3000000 },
                { "itag": 299, "signatureCipher": "s=abc&url=x", "height": 1080, "mimeType": "video/mp4; codecs=\"avc1.64002a\"", "bitrate": 5000000 },
                { "itag": 139, "url": "https://cdn.invalid/aac-low", "mimeType": "audio/mp4; codecs=\"mp4a.40.5\"", "bitrate": 50000 },
                { "itag": 140, "url": "https://cdn.invalid/aac-flat", "mimeType": "audio/mp4; codecs=\"mp4a.40.2\"", "bitrate": 131000, "isDrc": true },
                { "itag": 140, "url": "https://cdn.invalid/aac", "mimeType": "audio/mp4; codecs=\"mp4a.40.2\"", "bitrate": 130000 },
                { "itag": 140, "url": "https://cdn.invalid/aac-dub", "mimeType": "audio/mp4; codecs=\"mp4a.40.2\"", "bitrate": 132000, "audioTrack": { "audioIsDefault": false } },
                { "itag": 251, "url": "https://cdn.invalid/opus", "mimeType": "audio/webm; codecs=\"opus\"", "bitrate": 145000 }
            ] }
        })
    }

    #[test]
    fn without_hls_the_picture_and_sound_links_play() {
        let r = resolved("vKQi3bBA1y8".into(), &player_answer(), None).unwrap();
        assert_eq!(r.streams.len(), 1);
        let s = &r.streams[0];
        assert_eq!(s.url, "https://cdn.invalid/1080");
        assert_eq!(s.audio_url.as_deref(), Some("https://cdn.invalid/aac"));
        assert_eq!(s.label, "1080p · H.264");
        assert_eq!(s.headers, ua_headers(VISIONOS_UA));
        // Debug output never carries a signed link.
        assert!(!format!("{s:?}").contains("https://"));
        // A picture without sound is no trailer.
        let mut silent = player_answer();
        let formats = silent["streamingData"]["adaptiveFormats"]
            .as_array_mut()
            .unwrap();
        formats.retain(|f| f["height"].is_u64());
        assert!(dual_stream(&silent, "ua").is_none());
    }

    #[test]
    fn hls_comes_first_and_the_links_after_it() {
        let hls = hls_stream(
            "http://127.0.0.1:1/yt/t.m3u8",
            Some("1080p".into()),
            None,
            "ua",
        );
        let r = resolved("vKQi3bBA1y8".into(), &player_answer(), Some(hls)).unwrap();
        assert_eq!(
            (r.title.as_str(), r.author.as_str()),
            ("Official Trailer", "Studio")
        );
        assert_eq!(r.duration_secs, 151);
        assert_eq!(r.streams.len(), 2);
        assert_eq!(r.streams[0].label, "1080p · HLS");
        assert!(r.streams[0].audio_url.is_none() && r.streams[1].audio_url.is_some());
    }

    #[test]
    fn an_unavailable_clip_keeps_youtubes_reason() {
        let blocked = json!({ "playabilityStatus": { "status": "LOGIN_REQUIRED", "reason": "Sign in to confirm your age" } });
        let e = resolved("vKQi3bBA1y8".into(), &blocked, None).unwrap_err();
        assert!(e.is::<Unavailable>());
        assert_eq!(
            e.to_string(),
            "YouTube returned LOGIN_REQUIRED: Sign in to confirm your age"
        );
        let empty = json!({ "playabilityStatus": { "status": "OK" } });
        let e = resolved("vKQi3bBA1y8".into(), &empty, None).unwrap_err();
        assert!(e.is::<Unavailable>());
    }

    #[tokio::test]
    async fn trimmed_playlists_are_served_on_loopback_only_by_token() {
        let local = register_trimmed_hls("#EXTM3U\n#EXT-X-ENDLIST\n".into())
            .await
            .unwrap();
        assert!(local.starts_with("http://127.0.0.1:") && local.ends_with(".m3u8"));
        let path = local.splitn(4, '/').nth(3).unwrap().to_owned();
        let port = HLS_PORT.get().copied().unwrap();
        let get = |path: String| async move {
            let mut s = tokio::net::TcpStream::connect(("127.0.0.1", port))
                .await
                .unwrap();
            s.write_all(format!("GET /{path} HTTP/1.1\r\nHost: x\r\n\r\n").as_bytes())
                .await
                .unwrap();
            let mut out = String::new();
            s.read_to_string(&mut out).await.unwrap();
            out
        };
        let ok = get(path).await;
        assert!(
            ok.starts_with("HTTP/1.1 200") && ok.ends_with("#EXT-X-ENDLIST\n"),
            "{ok}"
        );
        assert!(get("yt/nope.m3u8".into()).await.starts_with("HTTP/1.1 404"));
    }

    /// Live check against YouTube: `VEYLO_YT_LIVE=<id> cargo test --release -- --ignored live`.
    /// Prints only labels, never a stream link.
    #[tokio::test]
    #[ignore = "needs the network"]
    async fn live_resolve() {
        let id = std::env::var("VEYLO_YT_LIVE").unwrap_or_else(|_| "dQw4w9WgXcQ".into());
        let r = resolve(&id).await.unwrap();
        assert!(r.streams.len() >= 2, "HLS and its fallback");
        eprintln!("{} · {}s · {:?}", r.title, r.duration_secs, r.streams);
    }
}
