//! Files the viewer takes out of Veylo or brings in: what it keeps for itself lies in a folder of
//! its own, on a phone out of anybody's reach.
use anyhow::{Context, Result};
use std::path::{Path, PathBuf};

/// The most of a file that is read in: a history of tens of thousands of episodes is a few MB.
const MOST: u64 = 64 * 1024 * 1024;

/// Writes `data` as a file the viewer can find: into their Downloads folder. Where it is.
pub fn save_for_viewer(name: &str, kind: &str, data: &[u8]) -> Result<String> {
    #[cfg(target_os = "android")]
    return crate::android::save_to_downloads(name, kind, data);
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
    all.find(|p| !p.exists()).unwrap_or_else(|| folder.join(name))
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
    let line = dirs.lines().find_map(|l| l.trim().strip_prefix("XDG_DOWNLOAD_DIR="))?;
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
/// A text file the viewer chose. Blocking.
pub fn read_text(path: &Path) -> Result<String> {
    let long = std::fs::metadata(path).context(tr!("Couldn't read the file"))?.len();
    anyhow::ensure!(long <= MOST, tr!("That file is too large."));
    let bytes = std::fs::read(path).context(tr!("Couldn't read the file"))?;
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_downloads_folder_goes_by_the_desktops_own_name() {
        let home = Path::new("/home/ada");
        let dirs = "# written by xdg\nXDG_DESKTOP_DIR=\"$HOME/Scrivania\"\nXDG_DOWNLOAD_DIR=\"$HOME/Scaricati\"\n";
        assert_eq!(xdg_downloads(dirs, home), Some("/home/ada/Scaricati".into()));
        let elsewhere = "XDG_DOWNLOAD_DIR=\"/mnt/big/dl\"";
        assert_eq!(xdg_downloads(elsewhere, home), Some("/mnt/big/dl".into()));
        assert_eq!(xdg_downloads("", home), None);
    }
    #[test]
    fn a_file_is_never_written_over() {
        let dir = tempfile::tempdir().unwrap();
        let name = |n: &str| dir.path().join(n);
        assert_eq!(free_name(dir.path(), "a.json"), name("a.json"));
        std::fs::write(name("a.json"), "1").unwrap();
        assert_eq!(free_name(dir.path(), "a.json"), name("a (2).json"));
        assert!(is_history(Path::new("x/Trakt.JSON")) && !is_history(Path::new("film.mkv")));
    }
}
