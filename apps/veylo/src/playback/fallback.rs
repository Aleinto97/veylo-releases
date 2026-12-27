//! Why a native open or playback failed, whether trying the next source can help, and the
//! error text made safe to show or log (no links, query strings, tokens or keys).

use std::sync::OnceLock;

use regex::Regex;

/// What went wrong, coarsely, for the fallback decision and the message shown.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ErrorKind {
    /// The stream could not be reached or stopped arriving (DNS, connect, timeout, HTTP error).
    Network,
    /// A container, video or audio codec the player cannot decode.
    UnsupportedCodec,
    /// No usable audio output (device missing, busy or refused).
    AudioUnavailable,
    /// The hardware decoder failed and software could not take over.
    HardwareDecoder,
    /// The source opened but could not be read as media (demux, bitstream, I/O).
    OpenFailed,
    /// The file has less than the length it says: the rest of it is missing.
    BreaksOff,
    Other,
}

impl ErrorKind {
    /// A short English line for the player's error view.
    pub fn message(self) -> &'static str {
        match self {
            Self::Network => tr!("The stream could not be reached."),
            Self::UnsupportedCodec => tr!("This video uses a format the player cannot decode."),
            Self::AudioUnavailable => tr!("No audio output is available."),
            Self::HardwareDecoder => tr!("The hardware video decoder failed."),
            Self::OpenFailed => tr!("The stream could not be opened."),
            Self::BreaksOff => tr!("This file stops here: the rest of it is missing."),
            Self::Other => tr!("Playback stopped because of an error."),
        }
    }

    /// A stable lowercase code (diagnostics, tests).
    pub fn code(self) -> &'static str {
        match self {
            Self::Network => "network",
            Self::UnsupportedCodec => "unsupported_codec",
            Self::AudioUnavailable => "audio",
            Self::HardwareDecoder => "hwdec",
            Self::OpenFailed => "open_failed",
            Self::BreaksOff => "breaks_off",
            Self::Other => "other",
        }
    }
}

/// The kind of an error given as text (an `EngineState::error`, a `PlayerError` display, an
/// `audio_error`). The player's own prefixes win; then common network and codec wording.
pub fn classify_error(msg: &str) -> ErrorKind {
    let m = msg.trim().to_ascii_lowercase();
    // `PlayerError`'s Display prefixes.
    if m.starts_with("network error") {
        return ErrorKind::Network;
    }
    if m.starts_with("unsupported codec") {
        return ErrorKind::UnsupportedCodec;
    }
    if m.starts_with("audio error") {
        return ErrorKind::AudioUnavailable;
    }
    if m.starts_with("hardware decode error") {
        return ErrorKind::HardwareDecoder;
    }
    if m.starts_with("demux error")
        || m.starts_with("bitstream error")
        || m.starts_with("i/o error")
    {
        return ErrorKind::OpenFailed;
    }
    if m.starts_with("the file breaks off") {
        return ErrorKind::BreaksOff;
    }
    const NETWORK: &[&str] = &[
        "timed out",
        "timeout",
        "connection",
        "connect",
        "dns",
        "resolve",
        "unreachable",
        "http 4",
        "http 5",
        "status 4",
        "status 5",
        "tls",
        "certificate",
        "network",
        "reset by peer",
    ];
    const CODEC: &[&str] = &[
        "unsupported codec",
        "codec not supported",
        "unsupported format",
        "no decoder",
        "not supported",
    ];
    const AUDIO: &[&str] = &[
        "audio device",
        "audio output",
        "no output device",
        "aaudio",
        "pulseaudio",
        "alsa",
    ];
    const HWDEC: &[&str] = &[
        "vaapi",
        "va-api",
        "mediacodec",
        "videotoolbox",
        "hardware decod",
        "hwdec",
    ];
    const OPEN: &[&str] = &[
        "demux",
        "could not open",
        "cannot open",
        "failed to open",
        "invalid data",
        "no video track",
        "no streams",
        "i/o",
        "bitstream",
        "not found",
    ];
    let has = |words: &[&str]| words.iter().any(|w| m.contains(w));
    if has(CODEC) {
        ErrorKind::UnsupportedCodec
    } else if has(HWDEC) {
        ErrorKind::HardwareDecoder
    } else if has(AUDIO) {
        ErrorKind::AudioUnavailable
    } else if has(NETWORK) {
        ErrorKind::Network
    } else if has(OPEN) {
        ErrorKind::OpenFailed
    } else {
        ErrorKind::Other
    }
}

/// Whether another source of the same title may play where this one failed. A dead link, a
/// release in a codec this device cannot decode or a file that does not open says nothing about
/// the next source; a missing audio device or an unknown error would fail the same way again.
pub fn should_try_next_source(kind: ErrorKind) -> bool {
    matches!(
        kind,
        ErrorKind::Network
            | ErrorKind::UnsupportedCodec
            | ErrorKind::HardwareDecoder
            | ErrorKind::OpenFailed
            | ErrorKind::BreaksOff
    )
}

/// Whether a source that played has nothing more to give, though the film goes on: the server
/// turned its link away, or the file breaks off. Another source takes over at that place.
pub fn source_is_spent(error: Option<&str>) -> bool {
    link_refused(error) || error.is_some_and(|e| classify_error(e) == ErrorKind::BreaksOff)
}

/// Whether the server itself turned the link away (401, 403, 404, 410): trying it again will not
/// help, unlike with a network that is down.
fn link_refused(error: Option<&str>) -> bool {
    error.is_some_and(|e| {
        ["HTTP 401", "HTTP 403", "HTTP 404", "HTTP 410"]
            .iter()
            .any(|status| e.contains(status))
    })
}

/// `msg` without anything that could identify a stream or account: links (any scheme with
/// `://`), query strings, `Bearer` / `Basic` credentials, `key=value` secrets and long
/// token-like runs. Every link becomes `<link>`.
pub fn redact_message(msg: &str) -> String {
    static RULES: OnceLock<Vec<(Regex, &'static str)>> = OnceLock::new();
    let rules = RULES.get_or_init(|| {
        [
            // Links, with any scheme, up to whitespace or a closing quote/bracket.
            (r#"(?i)\b[a-z][a-z0-9+.\-]*://[^\s"'<>()\[\]{}]+"#, "<link>"),
            // Authorization schemes.
            (r"(?i)\b(bearer|basic)\s+[A-Za-z0-9._~+/=\-]+", "$1 <redacted>"),
            // Header-style secrets: `Authorization: ...`, `X-Api-Key: ...`, `Cookie: ...`.
            (r"(?i)\b(authorization|proxy-authorization|cookie|set-cookie|x-api-key|api-key)\s*:\s*[^\s,;]+", "$1: <redacted>"),
            // `key=value` secrets in any text, including a bare query string.
            (
                r"(?i)\b(api[_-]?key|apikey|access[_-]?token|refresh[_-]?token|token|key|secret|password|passwd|pass|sig|signature|auth|session|sid)=([^\s&]+)",
                "$1=<redacted>",
            ),
            // A query string left behind a path (`/file.mkv?x=1&y=2`).
            (r"\?[^\s?#]*=[^\s#]*", ""),
            // Long opaque runs (API keys, JWTs, hashes).
            (r"\b[A-Za-z0-9_\-]{32,}(\.[A-Za-z0-9_\-]{8,}){0,2}\b", "<redacted>"),
        ]
        .into_iter()
        .map(|(re, with)| (Regex::new(re).expect("redaction pattern"), with))
        .collect()
    });
    let mut out = msg.to_owned();
    for (re, with) in rules {
        out = re.replace_all(&out, *with).into_owned();
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use veylo_player::PlayerError;

    #[test]
    fn a_link_turned_away_is_told_from_a_network_that_is_down() {
        let lost = "connection lost; 3 reconnect attempts failed: network error: a GET: ";
        assert!(link_refused(Some(&format!("{lost}HTTP 403 Forbidden"))));
        assert!(link_refused(Some(&format!("{lost}HTTP 410 Gone"))));
        assert!(!link_refused(Some(&format!("{lost}HTTP 503 Busy"))));
        assert!(!link_refused(Some(&format!("{lost}timed out"))));
        assert!(!link_refused(None));
        assert!(source_is_spent(Some(&format!("{lost}HTTP 403 Forbidden"))));
        assert!(!source_is_spent(Some(&format!("{lost}timed out"))));
        assert!(!source_is_spent(None));
    }

    #[test]
    fn a_file_that_breaks_off_leaves_its_place_to_another_source() {
        let said = "the file breaks off at 2400 s of 6600";
        assert_eq!(classify_error(said), ErrorKind::BreaksOff);
        assert!(should_try_next_source(ErrorKind::BreaksOff));
        assert!(source_is_spent(Some(said)));
    }

    #[test]
    fn classifies_player_error_prefixes() {
        assert_eq!(
            classify_error("network error: connection refused"),
            ErrorKind::Network
        );
        assert_eq!(
            classify_error("unsupported codec: VC-1"),
            ErrorKind::UnsupportedCodec
        );
        assert_eq!(
            classify_error("audio error: device busy"),
            ErrorKind::AudioUnavailable
        );
        assert_eq!(
            classify_error("hardware decode error: vaEndPicture failed"),
            ErrorKind::HardwareDecoder
        );
        assert_eq!(
            classify_error("demux error: bad EBML header"),
            ErrorKind::OpenFailed
        );
        assert_eq!(
            classify_error("I/O error: unexpected end of file"),
            ErrorKind::OpenFailed
        );
        assert_eq!(
            classify_error("bitstream error: bad NAL"),
            ErrorKind::OpenFailed
        );
    }

    #[test]
    fn classifies_free_text() {
        assert_eq!(classify_error("request timed out"), ErrorKind::Network);
        assert_eq!(classify_error("HTTP 403 Forbidden"), ErrorKind::Network);
        assert_eq!(
            classify_error("codec not supported on this device"),
            ErrorKind::UnsupportedCodec
        );
        assert_eq!(
            classify_error("MediaCodec configure failed"),
            ErrorKind::HardwareDecoder
        );
        assert_eq!(
            classify_error("no audio output device"),
            ErrorKind::AudioUnavailable
        );
        assert_eq!(
            classify_error("could not open the file"),
            ErrorKind::OpenFailed
        );
        assert_eq!(classify_error("something odd"), ErrorKind::Other);
        assert_eq!(classify_error(""), ErrorKind::Other);
    }

    #[test]
    fn the_players_own_errors_are_recognised() {
        for (e, kind) in [
            (PlayerError::Network("a".into()), ErrorKind::Network),
            (
                PlayerError::UnsupportedCodec("a".into()),
                ErrorKind::UnsupportedCodec,
            ),
            (PlayerError::Audio("a".into()), ErrorKind::AudioUnavailable),
            (PlayerError::HwDec("a".into()), ErrorKind::HardwareDecoder),
            (PlayerError::Demux("a".into()), ErrorKind::OpenFailed),
            (PlayerError::Bitstream("a".into()), ErrorKind::OpenFailed),
        ] {
            assert_eq!(classify_error(&e.to_string()), kind, "{e}");
        }
    }

    #[test]
    fn next_source_rules() {
        assert!(should_try_next_source(ErrorKind::Network));
        assert!(should_try_next_source(ErrorKind::UnsupportedCodec));
        assert!(should_try_next_source(ErrorKind::HardwareDecoder));
        assert!(should_try_next_source(ErrorKind::OpenFailed));
        assert!(!should_try_next_source(ErrorKind::AudioUnavailable));
        assert!(!should_try_next_source(ErrorKind::Other));
    }

    #[test]
    fn kinds_have_english_messages_and_codes() {
        for k in [
            ErrorKind::Network,
            ErrorKind::UnsupportedCodec,
            ErrorKind::AudioUnavailable,
            ErrorKind::HardwareDecoder,
            ErrorKind::OpenFailed,
            ErrorKind::BreaksOff,
            ErrorKind::Other,
        ] {
            assert!(k.message().ends_with('.'));
            assert!(!k.code().is_empty());
        }
    }

    #[test]
    fn redacts_links_and_queries() {
        let out = redact_message(
            "network error: GET https://cdn.example.invalid/path/movie.mkv?token=abc&exp=1 failed",
        );
        assert!(!out.contains("cdn.example"), "{out}");
        assert!(!out.contains("abc"), "{out}");
        assert!(!out.contains("movie.mkv"), "{out}");
        assert!(out.contains("<link>"), "{out}");
        assert!(out.starts_with("network error: GET "));
        let out = redact_message("could not open (http://10.0.0.2:8080/x)");
        assert_eq!(out, "could not open (<link>)");
        let out = redact_message("bad stream /files/a.mkv?sig=deadbeef&e=5");
        assert!(!out.contains("deadbeef") && !out.contains('?'), "{out}");
    }

    #[test]
    fn redacts_tokens_and_keys() {
        let out = redact_message("Authorization: Bearer eyJhbGciOiJIUzI1NiJ9.payload.sig rejected");
        assert!(!out.contains("eyJ"), "{out}");
        let out = redact_message("refused: Bearer sk_live_123");
        assert!(!out.contains("sk_live_123"), "{out}");
        let out = redact_message("tmdb api_key=0123456789abcdef refused");
        assert!(!out.contains("0123456789abcdef"), "{out}");
        assert!(out.contains("api_key=<redacted>"), "{out}");
        let out = redact_message("X-Api-Key: hunter2 was rejected");
        assert!(!out.contains("hunter2"), "{out}");
        let out = redact_message("debrid id 0a1b2c3d4e5f60718293a4b5c6d7e8f90a1b2c3d rejected");
        assert!(!out.contains("0a1b2c3d4e5f"), "{out}");
    }

    #[test]
    fn leaves_plain_text_alone() {
        let msg = "demux error: unexpected EBML element at 1234";
        assert_eq!(redact_message(msg), msg);
        assert_eq!(redact_message(""), "");
    }
}
