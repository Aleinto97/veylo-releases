//! YouTube trailers and clips open in YouTube itself (the official app or the browser), never
//! inside Veylo's player: this only turns a video id into its public watch page.

use anyhow::{ensure, Result};

/// `https://www.youtube.com/watch?v=<id>` for a well-formed YouTube video id (11 characters of
/// `A-Z a-z 0-9 - _`), so nothing else can be smuggled into the URL that gets opened.
pub fn watch_url(id: &str) -> Result<String> {
    let id = id.trim();
    ensure!(
        id.len() == 11 && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_'),
        "not a YouTube video id"
    );
    Ok(format!("https://www.youtube.com/watch?v={id}"))
}

#[cfg(test)]
mod tests {
    use super::watch_url;

    #[test]
    fn watch_url_accepts_only_video_ids() {
        assert_eq!(watch_url("dQw4w9WgXcQ").unwrap(), "https://www.youtube.com/watch?v=dQw4w9WgXcQ");
        assert_eq!(watch_url(" a_b-c1234XY ").unwrap(), "https://www.youtube.com/watch?v=a_b-c1234XY");
        for bad in ["", "short", "dQw4w9WgXcQ&list=x", "dQw4w9WgXc/", "https://x.y", "dQw4w9WgXcQQ"] {
            assert!(watch_url(bad).is_err(), "{bad}");
        }
    }
}
