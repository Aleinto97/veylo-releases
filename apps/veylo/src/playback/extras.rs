//! Warming the next stream's head.

use std::thread::JoinHandle;

use veylo_player::io::HttpConfig;

use super::fallback::redact_message;

/// Bytes of the next stream fetched ahead (its head: container header, index, first frames).
pub const PREWARM_BYTES: u64 = 16 << 20;

/// Fetches up to [`PREWARM_BYTES`] of `url`'s head on a background thread so the next open
/// starts fast. Fire-and-forget: failures are ignored, and nothing about the link or headers is
/// logged. `None` when no thread could be started (then nothing is fetched).
/// `start_at`: where the link led when it was checked.
pub fn prewarm_next(
    url: String,
    start_at: Option<String>,
    headers: Vec<(String, String)>,
) -> Option<JoinHandle<()>> {
    if url.trim().is_empty() {
        return None;
    }
    std::thread::Builder::new()
        .name("veylo-prewarm".into())
        .spawn(move || {
            let _ = prewarm_blocking(&url, start_at, headers, PREWARM_BYTES);
        })
        .ok()
}

/// Fetches up to `bytes` (at most [`PREWARM_BYTES`]) of `url`'s head on this thread. The bytes
/// fetched, or a redacted English error.
pub fn prewarm_blocking(
    url: &str,
    start_at: Option<String>,
    headers: Vec<(String, String)>,
    bytes: u64,
) -> Result<usize, String> {
    let url = url.trim();
    if url.is_empty() {
        return Err("No stream was given to prewarm.".into());
    }
    let config = HttpConfig {
        headers,
        start_at,
        ..HttpConfig::default()
    };
    veylo_player::io::prewarm_head(url, &config, bytes.min(PREWARM_BYTES))
        .map(|data| data.len())
        .map_err(|e| redact_message(&e.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prewarm_cap_is_16_mib() {
        assert_eq!(PREWARM_BYTES, 16 * 1024 * 1024);
    }

    #[test]
    fn empty_url_does_nothing() {
        assert!(prewarm_next("   ".into(), None, Vec::new()).is_none());
        assert_eq!(
            prewarm_blocking(" ", None, Vec::new(), 1).unwrap_err(),
            "No stream was given to prewarm."
        );
    }

    #[test]
    fn failed_prewarm_never_echoes_secrets() {
        let err = prewarm_blocking(
            "http://127.0.0.1:9/private/movie.mkv?token=s3cr3t",
            None,
            vec![("Authorization".into(), "Bearer hunter2".into())],
            1024,
        )
        .unwrap_err();
        assert!(
            !err.contains("s3cr3t") && !err.contains("hunter2") && !err.contains("movie.mkv"),
            "{err}"
        );
    }

    #[test]
    fn prewarm_next_runs_in_the_background() {
        let link = "http://127.0.0.1:9/x.mkv".into();
        let handle = prewarm_next(link, None, Vec::new()).expect("thread");
        handle.join().expect("prewarm thread must not panic");
    }
}
