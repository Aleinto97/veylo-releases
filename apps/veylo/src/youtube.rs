//! In-app YouTube trailers and clips: a pure-Rust resolver over YouTube's InnerTube player
//! endpoint (ported from the Flutter client's core), so a title's trailers play in Veylo's own
//! native player instead of a browser tab. No external tools, no new crates.
//!
//! Primary: the VISIONOS client's `hlsManifestUrl`, trimmed to the single best hardware-friendly
//! H.264 (else VP9) variant plus its matching AAC audio group and served from a tiny loopback
//! `.m3u8` endpoint, so the player opens it quickly instead of probing every variant.
//! Fallback: the ANDROID client's muxed MP4 (`formats`, e.g. itag 18), fetched in parallel.
//!
//! Stream and caption links carry signed per-session parameters: they are never logged, and
//! errors leave the URL out.

use anyhow::{anyhow, ensure, Result};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::sync::{LazyLock, Mutex, OnceLock};
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

const PLAYER_ENDPOINT: &str = "https://www.youtube.com/youtubei/v1/player?prettyPrint=false";
const VISITOR_ENDPOINT: &str = "https://www.youtube.com/youtubei/v1/visitor_id?prettyPrint=false";

const VISIONOS_UA: &str = "Mozilla/5.0 (Macintosh; Intel Mac OS X 15_7_3) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/26.0 Safari/605.1.15";
const VISIONOS_VER: &str = "1.02";
const ANDROID_UA: &str = "com.google.android.youtube/21.26.364 (Linux; U; Android 11) gzip";
const ANDROID_VER: &str = "21.26.364";

/// Loopback playlist requests: the whole header block must arrive within this, in this many bytes.
const HLS_REQUEST_TIMEOUT: Duration = Duration::from_secs(5);
const HLS_REQUEST_LIMIT: usize = 8 * 1024;

/// One pooled client for every trailer lookup, so repeated trailers reuse warm TLS connections.
static CLIENT: LazyLock<reqwest::Result<reqwest::Client>> = LazyLock::new(|| {
    reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(5))
        .timeout(Duration::from_secs(12))
        .pool_idle_timeout(Duration::from_secs(90))
        .build()
});

fn client() -> Result<&'static reqwest::Client> {
    CLIENT.as_ref().map_err(|e| {
        anyhow!(
            "YouTube client unavailable: {}",
            crate::backend::redact_diagnostic(&e.to_string())
        )
    })
}

/// A reqwest error without its URL: YouTube stream URLs carry signed, per-session parameters.
fn net(e: reqwest::Error) -> anyhow::Error {
    anyhow::Error::new(e.without_url())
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
    getrandom::fill(&mut raw).map_err(|e| anyhow!("random token failed: {e}"))?;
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

fn format_bytes(bytes: u64) -> Option<String> {
    if bytes == 0 {
        return None;
    }
    let mb = bytes as f64 / (1024.0 * 1024.0);
    if mb >= 1024.0 {
        Some(format!("{:.2} GiB", mb / 1024.0))
    } else {
        Some(format!("{:.1} MiB", mb))
    }
}

fn codec_label(mime: &str) -> &'static str {
    let m = mime.to_ascii_lowercase();
    if m.contains("avc1") {
        "H.264"
    } else if m.contains("vp09") || m.contains("vp9") {
        "VP9"
    } else if m.contains("av01") {
        "AV1"
    } else {
        "MP4"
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

fn replace_query_param(raw: &str, key: &str, value: &str) -> String {
    let Ok(mut parsed) = url::Url::parse(raw) else {
        return format!("{raw}&{key}={value}");
    };
    let pairs: Vec<(String, String)> = parsed
        .query_pairs()
        .filter(|(k, _)| k != key)
        .map(|(k, v)| (k.into_owned(), v.into_owned()))
        .collect();
    {
        let mut q = parsed.query_pairs_mut();
        q.clear();
        for (k, v) in pairs {
            q.append_pair(&k, &v);
        }
        q.append_pair(key, value);
    }
    parsed.into()
}

fn extract_captions(body: &Value) -> Vec<Caption> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    let tracks = body
        .pointer("/captions/playerCaptionsTracklistRenderer/captionTracks")
        .and_then(Value::as_array);
    for t in tracks.into_iter().flatten() {
        let Some(base) = t["baseUrl"].as_str().filter(|u| u.starts_with("https://")) else {
            continue;
        };
        let lang_code = t["languageCode"].as_str().unwrap_or("").to_owned();
        let label = t
            .pointer("/name/simpleText")
            .and_then(Value::as_str)
            .or_else(|| t.pointer("/name/runs/0/text").and_then(Value::as_str))
            .unwrap_or(&lang_code)
            .trim()
            .to_owned();
        if label.is_empty() || !seen.insert(format!("{lang_code}:{label}")) {
            continue;
        }
        out.push(Caption {
            language: label,
            lang_code,
            auto: t["kind"].as_str() == Some("asr"),
            url: replace_query_param(base, "fmt", "vtt"),
        });
    }
    out
}

/// One playable stream of a clip, best first. Muxed (or HLS with its own audio group), so
/// `audio_url` is set only for a dual video + audio pair.
#[derive(Clone, PartialEq, Eq)]
pub struct Stream {
    pub url: String,
    pub audio_url: Option<String>,
    pub headers: Vec<(String, String)>,
    /// "1080p · HLS", "360p · H.264".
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

/// A caption track YouTube offers for the clip, as WebVTT.
#[derive(Clone, PartialEq, Eq)]
#[allow(dead_code)]
pub struct Caption {
    pub language: String,
    pub lang_code: String,
    /// Speech recognition rather than the uploader's own track.
    pub auto: bool,
    pub url: String,
}

impl std::fmt::Debug for Caption {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Caption")
            .field("language", &self.language)
            .field("auto", &self.auto)
            .finish_non_exhaustive()
    }
}

/// What [`resolve`] found for one clip.
#[derive(Clone, Debug, PartialEq, Eq)]
#[allow(dead_code)]
pub struct Resolved {
    pub id: String,
    pub title: String,
    pub author: String,
    pub duration_secs: u64,
    /// Best first: the trimmed HLS stream, then muxed MP4s from the highest height down.
    pub streams: Vec<Stream>,
    pub captions: Vec<Caption>,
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

/// The muxed (video + audio in one file) formats, highest first. Formats without a direct
/// https link (ciphered ones carry `signatureCipher` instead) are left out.
fn muxed_streams(body: &Value, ua: &str) -> Vec<Stream> {
    let muxed = body
        .pointer("/streamingData/formats")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    let mut rows: Vec<(u64, Stream)> = Vec::new();
    for f in muxed {
        let Some(url) = f["url"].as_str().filter(|u| u.starts_with("https://")) else {
            continue;
        };
        let h = f["height"].as_u64().unwrap_or(360);
        let mime = f["mimeType"].as_str().unwrap_or("");
        let bytes = f["contentLength"]
            .as_str()
            .and_then(|s| s.parse::<u64>().ok())
            .unwrap_or(0);
        let mut label = format!("{} · {}", quality_label(h), codec_label(mime));
        if let Some(size) = format_bytes(bytes) {
            label = format!("{label} · {size}");
        }
        rows.push((
            h,
            Stream {
                url: url.to_owned(),
                audio_url: None,
                headers: ua_headers(ua),
                label,
            },
        ));
    }
    rows.sort_by_key(|a| std::cmp::Reverse(a.0));
    rows.into_iter().map(|(_, s)| s).collect()
}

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
        return Err(anyhow!("YouTube returned {status}: {reason}"));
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

/// Folds the two clients' answers into one [`Resolved`]: VISIONOS's HLS first (`hls` is the
/// stream already made from it), then ANDROID's muxed files. VISIONOS's facts win.
fn merge(
    id: String,
    vision: Result<Value>,
    hls: Option<Stream>,
    android: Result<Value>,
) -> Result<Resolved> {
    let mut out = Resolved {
        id,
        title: String::new(),
        author: String::new(),
        duration_secs: 0,
        streams: Vec::new(),
        captions: Vec::new(),
    };
    let mut last_err = anyhow!("No playable YouTube stream found");
    // VISIONOS brings the HLS stream; ANDROID's muxed files play with its own user agent.
    for (body, android) in [(vision, false), (android, true)] {
        let body = match body {
            Ok(b) => b,
            Err(e) => {
                if out.streams.is_empty() {
                    last_err = e;
                }
                continue;
            }
        };
        match playable(&body) {
            Ok(d) => {
                if out.title.is_empty() {
                    out.title = d.title.unwrap_or_default();
                }
                if out.author.is_empty() {
                    out.author = d.author.unwrap_or_default();
                }
                if out.duration_secs == 0 {
                    out.duration_secs = d.duration_secs;
                }
                if out.captions.is_empty() {
                    out.captions = extract_captions(&body);
                }
                if android {
                    out.streams.extend(muxed_streams(&body, ANDROID_UA));
                } else {
                    out.streams.extend(hls.clone());
                }
            }
            Err(e) => {
                if out.streams.is_empty() {
                    last_err = e;
                }
            }
        }
    }
    if out.streams.is_empty() {
        return Err(last_err);
    }
    if out.title.is_empty() {
        out.title = "Trailer".to_owned();
    }
    Ok(out)
}

async fn json_body(resp: reqwest::Response) -> Result<Value> {
    let bytes = resp.bytes().await.map_err(net)?;
    Ok(serde_json::from_slice(&bytes)?)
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

async fn fetch_android(client: &reqwest::Client, id: &str) -> Result<Value> {
    let payload = json!({
        "context": {
            "client": {
                "clientName": "ANDROID",
                "clientVersion": ANDROID_VER,
                "androidSdkVersion": 30,
                "userAgent": ANDROID_UA,
                "osName": "Android",
                "osVersion": "11",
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
        .header("User-Agent", ANDROID_UA)
        .header("Content-Type", "application/json")
        .header("X-YouTube-Client-Name", "3")
        .header("X-YouTube-Client-Version", ANDROID_VER)
        .body(payload.to_string())
        .send()
        .await
        .map_err(net)?;
    ensure!(resp.status().is_success(), "YouTube HTTP {}", resp.status());
    json_body(resp).await
}

/// VISIONOS's HLS master as one stream: trimmed and served on loopback when it can be, else
/// the master itself.
async fn hls_from(client: &reqwest::Client, vision: &Result<Value>) -> Option<Stream> {
    let body = vision.as_ref().ok()?;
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
    let id = extract_id(id_or_url).ok_or_else(|| anyhow!("Invalid YouTube video id"))?;
    let client = client()?;
    let (vision, android) = tokio::join!(
        async {
            match visitor_data(client).await.as_deref() {
                Some(v) => fetch_visionos(client, &id, v).await,
                None => Err(anyhow!("No YouTube visitorData")),
            }
        },
        fetch_android(client, &id),
    );
    let hls = hls_from(client, &vision).await;
    merge(id, vision, hls, android)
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

    fn android_body() -> Value {
        json!({
            "playabilityStatus": { "status": "OK" },
            "videoDetails": { "title": "Official Trailer", "author": "Studio", "lengthSeconds": "151" },
            "streamingData": {
                "formats": [
                    { "url": "https://cdn.invalid/360.mp4", "height": 360, "mimeType": "video/mp4; codecs=\"avc1.42001E, mp4a.40.2\"", "contentLength": "9000000" },
                    { "url": "https://cdn.invalid/720.mp4", "height": 720, "mimeType": "video/mp4; codecs=\"avc1.64001F, mp4a.40.2\"" },
                    { "signatureCipher": "s=abc&url=https%3A%2F%2Fcdn.invalid%2Fx", "height": 1080 }
                ]
            },
            "captions": {
                "playerCaptionsTracklistRenderer": {
                    "captionTracks": [
                        { "baseUrl": "https://www.youtube.com/api/timedtext?v=test&lang=en", "languageCode": "en", "name": { "simpleText": "English" } },
                        { "baseUrl": "https://www.youtube.com/api/timedtext?v=test&lang=en&kind=asr", "languageCode": "en", "kind": "asr", "name": { "runs": [{ "text": "English (auto-generated)" }] } },
                        { "baseUrl": "http://insecure.invalid/t", "languageCode": "fr", "name": { "simpleText": "French" } }
                    ]
                }
            }
        })
    }

    #[test]
    fn ranks_muxed_streams_highest_first_and_reads_vtt_captions() {
        let streams = muxed_streams(&android_body(), "test-ua");
        assert_eq!(streams.len(), 2, "ciphered formats are left out");
        assert_eq!(streams[0].url, "https://cdn.invalid/720.mp4");
        assert_eq!(streams[0].label, "720p · H.264");
        assert_eq!(streams[1].label, "360p · H.264 · 8.6 MiB");
        assert_eq!(
            streams[1].headers,
            [("User-Agent".to_owned(), "test-ua".to_owned())]
        );
        let caps = extract_captions(&android_body());
        assert_eq!(caps.len(), 2);
        assert_eq!(
            caps[0].url,
            "https://www.youtube.com/api/timedtext?v=test&lang=en&fmt=vtt"
        );
        assert!(!caps[0].auto && caps[1].auto);
        assert_eq!(caps[1].language, "English (auto-generated)");
        // Debug output never carries a signed link.
        assert!(!format!("{:?} {:?}", streams[0], caps[0]).contains("https://"));
    }

    #[test]
    fn merge_puts_hls_first_and_keeps_visionos_facts() {
        let mut vision = android_body();
        vision["videoDetails"]["title"] = json!("Teaser");
        let hls = hls_stream(
            "http://127.0.0.1:1/yt/t.m3u8",
            Some("1080p".into()),
            None,
            "vision-ua",
        );
        let r = merge(
            "vKQi3bBA1y8".into(),
            Ok(vision),
            Some(hls),
            Ok(android_body()),
        )
        .unwrap();
        assert_eq!(r.title, "Teaser");
        assert_eq!(r.author, "Studio");
        assert_eq!(r.duration_secs, 151);
        assert_eq!(r.streams.len(), 3, "VISIONOS's own formats are not used");
        assert_eq!(r.streams[0].label, "1080p · HLS");
        assert_eq!(r.streams[1].url, "https://cdn.invalid/720.mp4");
    }

    #[test]
    fn merge_falls_back_to_android_and_reports_youtubes_reason() {
        let r = merge(
            "vKQi3bBA1y8".into(),
            Err(anyhow!("No YouTube visitorData")),
            None,
            Ok(android_body()),
        )
        .unwrap();
        assert_eq!(r.streams.len(), 2);
        assert_eq!(r.title, "Official Trailer");
        let blocked = json!({ "playabilityStatus": { "status": "LOGIN_REQUIRED", "reason": "Sign in to confirm your age" } });
        let e = merge("vKQi3bBA1y8".into(), Ok(blocked.clone()), None, Ok(blocked)).unwrap_err();
        assert_eq!(
            e.to_string(),
            "YouTube returned LOGIN_REQUIRED: Sign in to confirm your age"
        );
        let e = merge(
            "vKQi3bBA1y8".into(),
            Err(anyhow!("offline")),
            None,
            Err(anyhow!("offline")),
        )
        .unwrap_err();
        assert_eq!(e.to_string(), "offline");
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
        assert!(!r.streams.is_empty());
        eprintln!("{} · {}s · {:?}", r.title, r.duration_secs, r.streams);
    }
}
