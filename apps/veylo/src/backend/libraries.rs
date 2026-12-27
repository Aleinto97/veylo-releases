//! Whose the library on this device is. It stays when somebody signs out, and must not go into
//! the account of whoever signs in next, with their add-ons and the keys in the add-ons' links:
//! somebody else is asked first. Kept apart, each one's library, add-ons, taste and scenes wait
//! in a folder of their own (`libraries/<account>`) until that account is back.
use super::{account::uid_tag, read_json, write_private_file};
use anyhow::{Context, Result};
use serde_json::json;
use std::path::{Path, PathBuf};

const OWNER_FILE: &str = "library-owner.json";
const FOLDER: &str = "libraries";
/// What is somebody's own, and not the device's (whose settings and downloads stay).
const PERSONAL: [&str; 14] = [
    "core.sqlite3",
    "core.sqlite3-wal",
    "core.sqlite3-shm",
    "track-prefs.json",
    "set-aside.json",
    "trail",
    "search-history.json",
    "home-rows.json",
    "picks-brain-items.json",
    "picks-brain-events.jsonl",
    "picks-brain-space.json",
    "picks-taste.json",
    "picks-duel.json",
    "subtitles",
];

/// The account the library in `dir` was last synced with, if any.
pub(super) fn owner_in(dir: &Path) -> Option<String> {
    let v = read_json(&dir.join(OWNER_FILE)).ok()??;
    v["uid"].as_str().map(str::to_owned)
}
pub(super) fn set_owner_in(dir: &Path, uid: &str) {
    if owner_in(dir).as_deref() != Some(uid) {
        let text = json!({ "uid": uid }).to_string();
        let _ = write_private_file(&dir.join(OWNER_FILE), text.as_bytes());
    }
}

fn kept_for(dir: &Path, uid: &str) -> PathBuf {
    dir.join(FOLDER).join(uid_tag(uid))
}
/// Puts what is `from`'s away and brings back what waited for `to`, if anything did. Nothing in
/// `dir` may have the files open.
pub(super) fn swap_in(dir: &Path, from: &str, to: &str) -> Result<()> {
    let (away, back) = (kept_for(dir, from), kept_for(dir, to));
    std::fs::create_dir_all(&away).context("Couldn't put the library away")?;
    let shift = |from: &Path, to: &Path| -> std::io::Result<()> {
        for name in PERSONAL {
            let (old, new) = (from.join(name), to.join(name));
            if !old.exists() {
                continue;
            }
            if new.is_dir() {
                std::fs::remove_dir_all(&new)?;
            }
            std::fs::rename(old, new)?;
        }
        Ok(())
    };
    if let Err(e) = shift(dir, &away) {
        // Half a library put away is worse than none: back with it.
        let _ = shift(&away, dir);
        return Err(e).context("Couldn't put the library away");
    }
    if back.exists() {
        shift(&back, dir).context("Couldn't bring the library back")?;
        let _ = std::fs::remove_dir(&back);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_accounts_library_waits_for_it() {
        let dir = tempfile::tempdir().unwrap();
        let dir = dir.path();
        let put = |name: &str, text: &str| std::fs::write(dir.join(name), text).unwrap();
        let read = |name: &str| std::fs::read_to_string(dir.join(name)).ok();
        put("core.sqlite3", "anna");
        put("settings.json", "the device's");
        std::fs::create_dir(dir.join("trail")).unwrap();
        put("trail/trail.json", "anna's scenes");
        assert_eq!(owner_in(dir), None);
        set_owner_in(dir, "anna");
        assert_eq!(owner_in(dir).as_deref(), Some("anna"));

        swap_in(dir, "anna", "bruno").unwrap();
        assert_eq!(
            (read("core.sqlite3"), read("trail/trail.json")),
            (None, None)
        );
        assert_eq!(read("settings.json").as_deref(), Some("the device's"));
        put("core.sqlite3", "bruno");
        swap_in(dir, "bruno", "anna").unwrap();
        assert_eq!(read("core.sqlite3").as_deref(), Some("anna"));
        assert_eq!(read("trail/trail.json").as_deref(), Some("anna's scenes"));
        swap_in(dir, "anna", "bruno").unwrap();
        assert_eq!(read("core.sqlite3").as_deref(), Some("bruno"));
        // The folder's name does not say whose it is.
        assert!(!dir.join(FOLDER).join("anna").exists());
    }
}
