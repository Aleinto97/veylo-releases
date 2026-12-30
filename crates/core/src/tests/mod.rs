//! The core as the app uses it: requests, and what they answer. Each test has a store of its own, never the
//! owner's (AGENTS.md, rule 1).
mod addon_scope;
mod marks_and_places;
mod old_stores;
mod performance;
mod requests;
mod subtitle_fetch;
mod sync;

use crate::store::{Change, Installed, Tables, Title, Video};
use crate::Core;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use veylo_base::json::Value;

/// A new folder for the data of a test, gone with it.
pub(crate) struct Data(pub PathBuf);
impl Data {
    pub fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let next = NEXT.fetch_add(1, Ordering::SeqCst);
        let path = Self::all().join(format!("{}-{next}", std::process::id()));
        std::fs::create_dir_all(&path).unwrap();
        Self(path)
    }
    fn all() -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("target/test-data")
    }
    pub fn core(&self) -> Core {
        Core::open(&self.0).unwrap()
    }
}
impl Drop for Data {
    fn drop(&mut self) {
        assert!(self.0.is_absolute() && self.0.starts_with(Self::all()));
        std::fs::remove_dir_all(&self.0).unwrap();
    }
}

/// What the store of a core has.
fn rows<T>(core: &Core, of: impl FnOnce(&Tables) -> T) -> T {
    core.with_db(|db| Ok(of(db.tables()))).unwrap()
}
/// Changes the store by hand, past all rules.
fn change(core: &Core, with: impl FnOnce(&mut Change)) {
    core.with_db(|db| {
        let mut change = db.change();
        with(&mut change);
        change.commit()
    })
    .unwrap();
}
/// Changes every title and every video so.
fn each(core: &Core, title: impl Fn(&mut Title), video: impl Fn(&mut Video)) {
    change(core, |change| {
        let titles: Vec<String> = change.tables().titles.keys().cloned().collect();
        for key in &titles {
            title(change.title(key).unwrap());
            let videos = change.tables().videos_of(key).map(|(id, _)| id.clone());
            for id in videos.collect::<Vec<_>>() {
                video(change.video(key, &id).unwrap());
            }
        }
    });
}
/// Everything in a store as if it had been done `secs` later.
fn shift(core: &Core, secs: i64) {
    let later = |at: Option<i64>| at.map(|at| at + secs);
    each(
        core,
        |title| {
            title.updated += secs;
            title.marks_at = later(title.marks_at);
            title.place_at = later(title.place_at);
            title.watched_at = later(title.watched_at);
        },
        |video| {
            video.updated += secs;
            video.mark_at = later(video.mark_at);
            video.place_at = later(video.place_at);
        },
    );
}
/// Puts an add-on among the installed ones, without asking for its manifest.
fn put_addon(core: &Core, url: &str, manifest: &Value) {
    change(core, |change| {
        let addon = Installed {
            manifest: manifest.to_string(),
            generation: "test".into(),
            order: change.tables().addons.len() as i64 + 1,
            ..Installed::default()
        };
        change.put_addon(url, addon);
    });
    core.addons_changed();
}
