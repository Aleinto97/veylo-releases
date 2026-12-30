//! Whose the library on this device is. It stays when somebody signs out, and must not go into
//! the account of whoever signs in next, with their add-ons and the keys in the add-ons' links:
//! somebody else is asked first. Kept apart, each one's library, add-ons, taste and scenes wait
//! in a folder of their own (`libraries/<account>`) until that account is back.
use super::{account::uid_tag, read_json, write_private_file};
use std::path::{Path, PathBuf};
use veylo_base::error::{Context, Result};
use veylo_base::json;

const OWNER_FILE: &str = "library-owner.json";
/// The same, of the store alone: a version from before it does not know this file (see [`sort_out`]).
const STORE_OWNER_FILE: &str = "store-owner.json";
const STORE: &str = "core.store";
const FOLDER: &str = "libraries";
/// What is somebody's own, and not the device's (whose settings and downloads stay).
const PERSONAL: [&str; 15] = [
    STORE,
    // What the store was made of (0.35 and before kept it so), and what it is compared with.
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
    named_in(&dir.join(OWNER_FILE))
}
fn named_in(file: &Path) -> Option<String> {
    let v = read_json(file).ok()??;
    v["uid"].as_str().map(str::to_owned)
}
pub(super) fn set_owner_in(dir: &Path, uid: &str) {
    for file in [OWNER_FILE, STORE_OWNER_FILE].map(|name| dir.join(name)) {
        if named_in(&file).as_deref() != Some(uid) {
            let text = json!({ "uid": uid }).to_string();
            let _ = write_private_file(&file, text.as_bytes());
        }
    }
}
/// Before the store is opened: whoever went back to a version from before it, and gave the library to another
/// account there, had the old files change places and not the store, of which that version knows nothing. It
/// goes to its owner's folder, and the other's comes here, if there is one.
pub(super) fn sort_out(dir: &Path) {
    let of_store = named_in(&dir.join(STORE_OWNER_FILE));
    let Some((of_store, now)) = of_store.zip(owner_in(dir)) else {
        return;
    };
    if of_store == now {
        return;
    }
    let away = kept_for(dir, &of_store);
    let moved = std::fs::create_dir_all(&away)
        .and_then(|()| std::fs::rename(dir.join(STORE), away.join(STORE)));
    if moved.is_ok() || !dir.join(STORE).exists() {
        let _ = std::fs::rename(kept_for(dir, &now).join(STORE), dir.join(STORE));
        set_owner_in(dir, &now);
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
        let dir = veylo_base::temp::folder().unwrap();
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
    #[test]
    fn a_store_goes_with_its_owner_when_an_older_version_changed_them() {
        let dir = veylo_base::temp::folder().unwrap();
        let dir = dir.path();
        let put = |name: &str, text: &str| std::fs::write(dir.join(name), text).unwrap();
        let read = |name: &str| std::fs::read_to_string(dir.join(name)).ok();
        set_owner_in(dir, "anna");
        put("core.store", "anna's");
        put("core.sqlite3", "anna's old one");
        sort_out(dir);
        assert_eq!(read("core.store").as_deref(), Some("anna's"));
        // A version that knows of no store gives the library to Bruno, whose own file it brings back.
        let bruno = || {
            let away = kept_for(dir, "anna");
            std::fs::create_dir_all(&away).unwrap();
            std::fs::rename(dir.join("core.sqlite3"), away.join("core.sqlite3")).unwrap();
            put("core.sqlite3", "bruno's old one");
            put(OWNER_FILE, r#"{"uid":"bruno"}"#);
        };
        bruno();
        sort_out(dir);
        assert_eq!(read("core.store"), None, "it is made of what is there now");
        assert_eq!(read("core.sqlite3").as_deref(), Some("bruno's old one"));
        put("core.store", "bruno's");
        sort_out(dir);
        assert_eq!(read("core.store").as_deref(), Some("bruno's"));
        // Back to Anna: both of hers come back.
        swap_in(dir, "bruno", "anna").unwrap();
        set_owner_in(dir, "anna");
        sort_out(dir);
        assert_eq!(read("core.store").as_deref(), Some("anna's"));
        assert_eq!(read("core.sqlite3").as_deref(), Some("anna's old one"));
        // And once more to Bruno by the older version: his store waited for him.
        bruno();
        sort_out(dir);
        assert_eq!(read("core.store").as_deref(), Some("bruno's"));
    }
}
