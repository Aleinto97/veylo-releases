//! What the viewer took off Continue watching though there is more of it: a series stays off it
//! until another of its episodes is watched. On this device alone.
use super::{backend, write_soon, Media};
use std::{collections::BTreeMap, sync::Mutex};

const FILE: &str = "set-aside.json";
/// The titles kept; more were set aside long ago.
const MOST: usize = 200;

/// By title, the video it was last watched at.
static ASIDE: Mutex<Option<BTreeMap<String, String>>> = Mutex::new(None);

fn with<T>(f: impl FnOnce(&mut BTreeMap<String, String>) -> T) -> T {
    let mut aside = ASIDE.lock().unwrap_or_else(|e| e.into_inner());
    f(aside.get_or_insert_with(|| {
        let text = std::fs::read_to_string(backend().data_dir.join(FILE)).unwrap_or_default();
        serde_json::from_str(&text).unwrap_or_default()
    }))
}
fn name(m: &Media) -> String {
    format!("{}|{}", m.kind, m.id)
}
fn last(m: &Media) -> &str {
    m.last_video_id.as_deref().unwrap_or(&m.id)
}
/// Off Continue watching, until more of it is watched.
pub fn set_aside(m: &Media) {
    let text = with(|all| {
        while all.len() >= MOST {
            all.pop_first();
        }
        all.insert(name(m), last(m).to_owned());
        serde_json::to_string(all).unwrap_or_default()
    });
    write_soon(backend().data_dir.join(FILE), text);
}
pub fn is_aside(m: &Media) -> bool {
    with(|all| all.get(&name(m)).is_some_and(|video| video == last(m)))
}
