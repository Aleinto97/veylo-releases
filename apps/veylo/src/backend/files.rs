//! Files the viewer takes out of Veylo or brings in: what it keeps for itself lies in a folder of
//! its own, on a phone out of anybody's reach.
use std::path::{Path, PathBuf};
use veylo_base::error::{Context, Result};

/// The most of a file that is read in: a history of tens of thousands of episodes is a few MB.
const MOST: u64 = 64 * 1024 * 1024;

/// Writes `data` as a file the viewer can find: into their Downloads folder. Where it is.
pub fn save_for_viewer(name: &str, kind: &str, data: &[u8]) -> Result<String> {
    #[cfg(target_os = "android")]
    return crate::android::files::save_to_downloads(name, kind, data);
    #[cfg(not(target_os = "android"))]
    {
        let _ = kind;
        let folder = downloads().unwrap_or_else(super::backend_data_dir);
        let path = free_name(&folder, name);
        std::fs::write(&path, data).context(tr!("Couldn't write the file"))?;
        Ok(path.display().to_string())
    }
}
/// The first of "name.json", "name (2).json"... that is not there: nothing is written over.
#[cfg_attr(target_os = "android", allow(dead_code))]
fn free_name(folder: &Path, name: &str) -> PathBuf {
    let (stem, ending) = name.rsplit_once('.').unwrap_or((name, ""));
    let numbered = (2..1000).map(|n| folder.join(format!("{stem} ({n}).{ending}")));
    let mut all = std::iter::once(folder.join(name)).chain(numbered);
    all.find(|p| !p.exists())
        .unwrap_or_else(|| folder.join(name))
}
#[cfg(not(target_os = "android"))]
fn downloads() -> Option<PathBuf> {
    let home = std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" })?;
    let home = PathBuf::from(home);
    #[cfg(target_os = "linux")]
    {
        // Where the desktop has it, by the name it goes by there ("Scaricati").
        let config = std::env::var_os("XDG_CONFIG_HOME").map(PathBuf::from);
        let config = config.unwrap_or_else(|| home.join(".config"));
        let dirs = std::fs::read_to_string(config.join("user-dirs.dirs")).unwrap_or_default();
        if let Some(own) = xdg_downloads(&dirs, &home).filter(|d| d.is_dir()) {
            return Some(own);
        }
    }
    Some(home.join("Downloads")).filter(|d| d.is_dir())
}
#[cfg(any(target_os = "linux", test))]
fn xdg_downloads(dirs: &str, home: &Path) -> Option<PathBuf> {
    let line = dirs
        .lines()
        .find_map(|l| l.trim().strip_prefix("XDG_DOWNLOAD_DIR="))?;
    let path = line.trim().trim_matches('"');
    Some(match path.strip_prefix("$HOME") {
        Some(rest) => home.join(rest.trim_start_matches('/')),
        None => PathBuf::from(path),
    })
}

/// Whether a file can only be a history to read in: no video goes by these names.
pub fn is_history(path: &Path) -> bool {
    let ending = path.extension().map(|e| e.to_ascii_lowercase());
    ending.is_some_and(|e| e == "json" || e == "csv")
}
/// What the player reads as subtitles, the best kinds first.
const SUBTITLES: [&str; 8] = ["srt", "ass", "ssa", "vtt", "ttml", "dfxp", "sup", "idx"];
/// Whether a file is subtitles, by its name.
pub fn is_subtitles(path: &Path) -> bool {
    let ending = path
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase);
    ending.is_some_and(|e| SUBTITLES.contains(&e.as_str()))
}
/// The subtitles that lie beside a film on the disk: a file of its name, and of several ("Film.srt",
/// "Film.it.srt", "Film.eng.srt") the one in the language subtitles are read in, then the one that
/// says nothing of its language.
pub fn subtitles_beside(film: &Path) -> Option<PathBuf> {
    let settings = super::shared_settings();
    let reads = settings.subtitle_language.clone();
    beside(
        film,
        reads
            .or_else(|| settings.stream_language.clone())
            .as_deref(),
    )
}
fn beside(film: &Path, language: Option<&str>) -> Option<PathBuf> {
    let stem = film.file_stem()?.to_str()?.to_lowercase();
    let rank = |path: &PathBuf| -> Option<(bool, bool, usize)> {
        let name = path.file_name()?.to_str()?.to_lowercase();
        let rest = name.strip_prefix(stem.as_str())?;
        let (between, kind) = rest.rsplit_once('.')?;
        // ("Film 2.srt" is another film's.)
        if !(between.is_empty() || between.starts_with(['.', '-', '_'])) {
            return None;
        }
        let kind = SUBTITLES.iter().position(|k| *k == kind)?;
        let words = between.split(|c: char| !c.is_alphanumeric());
        let ours = |w: &str| {
            let l = language.and_then(crate::addons::language);
            l.is_some_and(|l| l.codes.contains(&w) || l.key == w || l.matches(w))
        };
        let ours = words.filter(|w| !w.is_empty()).any(ours);
        Some((!ours, !between.is_empty(), kind))
    };
    let files = std::fs::read_dir(film.parent()?).ok()?;
    let files = files.flatten().map(|f| f.path());
    let ranked = files.filter_map(|p| Some((rank(&p)?, p)));
    ranked.min().map(|(_, path)| path)
}

/// A text file the viewer chose. Blocking.
pub fn read_text(path: &Path) -> Result<String> {
    let long = std::fs::metadata(path)
        .context(tr!("Couldn't read the file"))?
        .len();
    veylo_base::ensure!(long <= MOST, tr!("That file is too large."));
    let bytes = std::fs::read(path).context(tr!("Couldn't read the file"))?;
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_downloads_folder_goes_by_the_desktops_own_name() {
        let home = Path::new("/home/alice");
        let dirs = "# written by xdg\nXDG_DESKTOP_DIR=\"$HOME/Scrivania\"\nXDG_DOWNLOAD_DIR=\"$HOME/Scaricati\"\n";
        assert_eq!(
            xdg_downloads(dirs, home),
            Some("/home/alice/Scaricati".into())
        );
        let elsewhere = "XDG_DOWNLOAD_DIR=\"/mnt/big/dl\"";
        assert_eq!(xdg_downloads(elsewhere, home), Some("/mnt/big/dl".into()));
        assert_eq!(xdg_downloads("", home), None);
    }
    #[test]
    fn a_file_is_never_written_over() {
        let dir = veylo_base::temp::folder().unwrap();
        let name = |n: &str| dir.path().join(n);
        assert_eq!(free_name(dir.path(), "a.json"), name("a.json"));
        std::fs::write(name("a.json"), "1").unwrap();
        assert_eq!(free_name(dir.path(), "a.json"), name("a (2).json"));
        assert!(is_history(Path::new("x/Trakt.JSON")) && !is_history(Path::new("film.mkv")));
    }

    /// Regression: a subtitle file beside a film was never looked at.
    #[test]
    fn the_subtitles_beside_a_film_are_found() {
        let dir = veylo_base::temp::folder().unwrap();
        let put = |name: &str| std::fs::write(dir.path().join(name), b"x").unwrap();
        for name in ["Film.mkv", "Film 2.srt", "Another.it.srt", "Film.nfo"] {
            put(name);
        }
        let found = |language: Option<&str>| {
            let path = beside(&dir.path().join("Film.mkv"), language)?;
            Some(path.file_name()?.to_str()?.to_owned())
        };
        assert_eq!(found(Some("italian")), None);
        put("Film.eng.srt");
        assert_eq!(found(Some("italian")).as_deref(), Some("Film.eng.srt"));
        put("film.srt");
        assert_eq!(found(Some("italian")).as_deref(), Some("film.srt"));
        put("Film.it.ass");
        put("Film.ita.srt");
        assert_eq!(found(Some("italian")).as_deref(), Some("Film.ita.srt"));
        assert_eq!(found(Some("english")).as_deref(), Some("Film.eng.srt"));
        assert_eq!(found(None).as_deref(), Some("film.srt"));
        assert!(is_subtitles(Path::new("a/B.SRT")) && !is_subtitles(Path::new("a/b.mkv")));
    }
}
