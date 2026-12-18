//! Small extras around playback: warming the next stream's head and listing audio outputs.

use std::thread::JoinHandle;

use veylo_player::audio::AudioDeviceInfo;
use veylo_player::io::HttpConfig;

use super::fallback::redact_message;

/// Bytes of the next stream fetched ahead (its head: container header, index, first frames).
pub const PREWARM_BYTES: u64 = 16 << 20;

/// Fetches up to [`PREWARM_BYTES`] of `url`'s head on a background thread so the next open
/// starts fast. Fire-and-forget: failures are ignored, and nothing about the link or headers is
/// logged. `None` when no thread could be started (then nothing is fetched).
pub fn prewarm_next(url: String, headers: Vec<(String, String)>) -> Option<JoinHandle<()>> {
    if url.trim().is_empty() {
        return None;
    }
    std::thread::Builder::new()
        .name("veylo-prewarm".into())
        .spawn(move || {
            let _ = prewarm_blocking(&url, headers, PREWARM_BYTES);
        })
        .ok()
}

/// Fetches up to `bytes` (at most [`PREWARM_BYTES`]) of `url`'s head on this thread. The bytes
/// fetched, or a redacted English error.
pub fn prewarm_blocking(
    url: &str,
    headers: Vec<(String, String)>,
    bytes: u64,
) -> Result<usize, String> {
    let url = url.trim();
    if url.is_empty() {
        return Err("No stream was given to prewarm.".into());
    }
    let config = HttpConfig {
        headers,
        ..HttpConfig::default()
    };
    veylo_player::io::prewarm_head(url, &config, bytes.min(PREWARM_BYTES))
        .map(|data| data.len())
        .map_err(|e| redact_message(&e.to_string()))
}

/// The audio outputs for the device picker (`id` goes into
/// [`super::config::PlaybackConfig::audio_device`]). Device names are not personal.
pub fn list_audio_devices() -> Vec<AudioDeviceInfo> {
    veylo_player::audio::list_output_devices()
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
        assert!(prewarm_next("   ".into(), Vec::new()).is_none());
        assert_eq!(
            prewarm_blocking(" ", Vec::new(), 1).unwrap_err(),
            "No stream was given to prewarm."
        );
    }

    #[test]
    fn failed_prewarm_never_echoes_secrets() {
        let err = prewarm_blocking(
            "http://127.0.0.1:9/private/movie.mkv?token=s3cr3t",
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
        let handle = prewarm_next("http://127.0.0.1:9/x.mkv".into(), Vec::new()).expect("thread");
        handle.join().expect("prewarm thread must not panic");
    }

    #[test]
    fn listing_devices_does_not_panic() {
        // CI hosts may have no audio at all; the list is then just empty.
        for d in list_audio_devices() {
            assert!(!d.id.is_empty() || !d.name.is_empty());
        }
    }
}
