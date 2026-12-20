//! A local file for an external subtitle given as a path, a `file://` URL or an `http(s)://` URL
//! (downloaded into the app's cache). Neither the link nor its headers ever reach a log or an
//! error message.

use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use anyhow::{anyhow, bail, Result};

use super::fallback::redact_message;

/// Largest subtitle file fetched over HTTP.
pub const MAX_SUBTITLE_BYTES: usize = 16 << 20;
/// Formats a downloaded subtitle keeps its extension for (the parser goes by it).
const KNOWN_EXTS: &[&str] = &["srt", "vtt", "ass", "ssa", "sup"];
const FETCH_TIMEOUT: Duration = Duration::from_secs(20);

static TEMP_SEQ: AtomicU64 = AtomicU64::new(0);

/// A subtitle ready for [`veylo_player::engine::EngineConfig::external_sub`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalSubtitle {
    pub path: PathBuf,
    /// The downloaded file to remove when the session ends (see
    /// [`super::lifecycle::TempSubCleanup`]); `None` for the user's own files.
    pub temp: Option<PathBuf>,
}

/// Resolves `source` to a local subtitle file, downloading `http(s)://` links with `headers`
/// (every value marked sensitive). Errors are short English sentences without the link.
pub async fn fetch_subtitle(source: &str, headers: &[(String, String)]) -> Result<LocalSubtitle> {
    let source = source.trim();
    let lower = source.get(..8).unwrap_or(source).to_ascii_lowercase();
    if lower.starts_with("http://") || lower.starts_with("https://") {
        let url =
            url::Url::parse(source).map_err(|_| anyhow!("The subtitle link is not valid."))?;
        let ext = subtitle_ext(&url);
        let bytes = download(url, headers).await?;
        let path = subtitle_temp_dir().join(format!(
            "veylo-native-sub-{}-{}.{ext}",
            std::process::id(),
            TEMP_SEQ.fetch_add(1, Ordering::Relaxed),
        ));
        std::fs::write(&path, &bytes).map_err(|_| anyhow!("The subtitle could not be saved."))?;
        return Ok(LocalSubtitle {
            path: path.clone(),
            temp: Some(path),
        });
    }
    if lower.starts_with("file://") {
        // Only a file on this machine: a host would be another computer's share on Windows
        // (opening it sends this account's sign-in to that computer) and is no path elsewhere.
        let path = url::Url::parse(source)
            .ok()
            .filter(|u| u.host_str().is_none_or(str::is_empty))
            .and_then(|u| u.to_file_path().ok())
            .ok_or_else(|| anyhow!("The subtitle path is not valid."))?;
        return Ok(LocalSubtitle { path, temp: None });
    }
    if source.is_empty() {
        bail!("No subtitle path was given.");
    }
    Ok(LocalSubtitle {
        path: PathBuf::from(source),
        temp: None,
    })
}

async fn download(url: url::Url, headers: &[(String, String)]) -> Result<Vec<u8>> {
    let failed = |e: reqwest::Error| {
        anyhow!(
            "The subtitle could not be downloaded ({}).",
            redact_message(&e.without_url().to_string())
        )
    };
    // One client for every download: its TLS roots load once and connections are reused.
    static CLIENT: std::sync::OnceLock<Option<reqwest::Client>> = std::sync::OnceLock::new();
    let client = CLIENT
        .get_or_init(|| {
            reqwest::Client::builder()
                .timeout(FETCH_TIMEOUT)
                .build()
                .ok()
        })
        .as_ref()
        .ok_or_else(|| anyhow!("The subtitle could not be downloaded."))?;
    let mut resp = client
        .get(url)
        .headers(header_map(headers))
        .send()
        .await
        .map_err(failed)?;
    if !resp.status().is_success() {
        bail!(
            "The subtitle could not be downloaded (HTTP {}).",
            resp.status().as_u16()
        );
    }
    if resp.content_length().is_some_and(|n| !within_cap(n)) {
        bail!("The subtitle file is too large.");
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = resp.chunk().await.map_err(failed)? {
        if !within_cap((bytes.len() + chunk.len()) as u64) {
            bail!("The subtitle file is too large.");
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
}

/// Whether a subtitle of `len` bytes is small enough to fetch.
pub(crate) fn within_cap(len: u64) -> bool {
    len <= MAX_SUBTITLE_BYTES as u64
}

/// Where downloaded subtitles go: `<cache root>/subtitles` (the app's own cache; on Android the
/// system temp dir is not writable by apps), else the system temp dir.
pub fn subtitle_temp_dir() -> PathBuf {
    veylo_player::io::cache_root()
        .map(|root| root.join("subtitles"))
        .filter(|dir| std::fs::create_dir_all(dir).is_ok())
        .unwrap_or_else(std::env::temp_dir)
}

/// The extension a downloaded subtitle keeps: the link's own when it is a known subtitle format
/// (PGS `.sup` included), `srt` otherwise. The query string is never looked at.
pub fn subtitle_ext(url: &url::Url) -> String {
    url.path_segments()
        .and_then(|mut s| s.next_back())
        .map(subtitle_ext_from_name)
        .unwrap_or_else(|| "srt".into())
}

/// [`subtitle_ext`] for a bare file name.
pub fn subtitle_ext_from_name(name: &str) -> String {
    name.rsplit_once('.')
        .map(|(_, e)| e.to_ascii_lowercase())
        .filter(|e| KNOWN_EXTS.contains(&e.as_str()))
        .unwrap_or_else(|| "srt".into())
}

/// Request headers for a subtitle download, every value marked sensitive; a malformed name or
/// value is left out silently (it may be a secret).
pub(crate) fn header_map(headers: &[(String, String)]) -> reqwest::header::HeaderMap {
    use reqwest::header::{HeaderMap, HeaderName, HeaderValue};
    let mut map = HeaderMap::new();
    for (name, value) in headers {
        let (Ok(name), Ok(mut value)) = (
            HeaderName::from_bytes(name.trim().as_bytes()),
            HeaderValue::from_str(value.trim()),
        ) else {
            continue;
        };
        value.set_sensitive(true);
        map.append(name, value);
    }
    map
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ext(u: &str) -> String {
        subtitle_ext(&url::Url::parse(u).unwrap())
    }

    #[test]
    fn keeps_known_extensions() {
        assert_eq!(ext("https://h.invalid/a/b.srt"), "srt");
        assert_eq!(ext("https://h.invalid/a/b.VTT"), "vtt");
        assert_eq!(ext("https://h.invalid/b.ass?x=1"), "ass");
        assert_eq!(ext("https://h.invalid/b.ssa#frag"), "ssa");
        assert_eq!(ext("https://h.invalid/movie.en.sup"), "sup");
    }

    #[test]
    fn unknown_or_missing_extensions_fall_back_to_srt() {
        assert_eq!(ext("https://h.invalid/download"), "srt");
        assert_eq!(ext("https://h.invalid/"), "srt");
        assert_eq!(ext("https://h.invalid/a.zip"), "srt");
        assert_eq!(ext("https://h.invalid/get?file=a.vtt"), "srt");
        assert_eq!(subtitle_ext_from_name("a.exe"), "srt");
        assert_eq!(subtitle_ext_from_name("A.ASS"), "ass");
    }

    #[test]
    fn cap_is_16_mib() {
        assert_eq!(MAX_SUBTITLE_BYTES, 16 * 1024 * 1024);
        assert!(within_cap(0));
        assert!(within_cap(16 * 1024 * 1024));
        assert!(!within_cap(16 * 1024 * 1024 + 1));
    }

    #[test]
    fn headers_are_sensitive_and_malformed_ones_dropped() {
        let map = header_map(&[
            ("Authorization".into(), " Bearer x ".into()),
            ("bad name".into(), "v".into()),
            ("X-Ok".into(), "line\nbreak".into()),
        ]);
        assert_eq!(map.len(), 1);
        let v = map.get("authorization").unwrap();
        assert!(v.is_sensitive());
        assert_eq!(v.to_str().unwrap(), "Bearer x");
        assert!(!format!("{map:?}").contains("Bearer x"));
    }

    fn block_on<F: std::future::Future>(f: F) -> F::Output {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(f)
    }

    #[test]
    fn local_paths_pass_through() {
        let got = block_on(fetch_subtitle("  /media/subs/a.srt ", &[])).unwrap();
        assert_eq!(
            got,
            LocalSubtitle {
                path: PathBuf::from("/media/subs/a.srt"),
                temp: None
            }
        );
        // A file link needs a drive letter on Windows.
        let (link, path) = if cfg!(windows) {
            ("file:///C:/media/subs/b%20c.vtt", r"C:\media\subs\b c.vtt")
        } else {
            ("file:///media/subs/b%20c.vtt", "/media/subs/b c.vtt")
        };
        let got = block_on(fetch_subtitle(link, &[])).unwrap();
        assert_eq!(got.path, PathBuf::from(path));
        assert!(got.temp.is_none());
    }

    #[test]
    fn bad_input_errors_never_echo_the_source() {
        let e = block_on(fetch_subtitle("   ", &[]))
            .unwrap_err()
            .to_string();
        assert_eq!(e, "No subtitle path was given.");
        let e = block_on(fetch_subtitle("file://host-only-not-a-path", &[]))
            .unwrap_err()
            .to_string();
        assert!(!e.contains("host-only"), "{e}");
        // Another computer's share is not a local subtitle, on any system.
        let e = block_on(fetch_subtitle("file://other-pc/share/a.srt", &[]))
            .unwrap_err()
            .to_string();
        assert_eq!(e, "The subtitle path is not valid.");
        let e = block_on(fetch_subtitle(
            "https://[bad-ipv6/secret.srt?token=abc",
            &[],
        ))
        .unwrap_err()
        .to_string();
        assert_eq!(e, "The subtitle link is not valid.");
    }

    #[test]
    fn download_failure_does_not_leak_link_or_headers() {
        // Port 9 on loopback: nothing listens, the connect is refused at once.
        let e = block_on(fetch_subtitle(
            "http://127.0.0.1:9/private/movie.srt?token=s3cr3t",
            &[("Authorization".into(), "Bearer hunter2".into())],
        ))
        .unwrap_err()
        .to_string();
        assert!(e.starts_with("The subtitle could not be downloaded"), "{e}");
        assert!(
            !e.contains("s3cr3t")
                && !e.contains("hunter2")
                && !e.contains("127.0.0.1")
                && !e.contains("movie"),
            "{e}"
        );
    }
}
