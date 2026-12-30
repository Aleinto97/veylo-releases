//! What the viewer took off Continue watching though there is more of it: a series stays off it
//! until another of its episodes is watched. On this device alone.
use super::{backend, write_soon, Media};
use std::{collections::BTreeMap, sync::Mutex};

const FILE: &str = "set-aside.json";
/// The titles kept; more were set aside long ago.
const MOST: usize = 200;

/// By title, the video it was last watched at and when it was set aside (unix seconds).
type Aside = BTreeMap<String, (String, i64)>;
static ASIDE: Mutex<Option<Aside>> = Mutex::new(None);

/// Versions before 0.26 kept the video alone: those were set aside before any with a time.
fn read(text: &str) -> Aside {
    let v: veylo_base::json::Value = veylo_base::json::from_str(text).unwrap_or_default();
    let entry = |v: &veylo_base::json::Value| {
        let video = v.as_str().or(v[0].as_str())?;
        Some((video.to_owned(), v[1].as_i64().unwrap_or(0)))
    };
    let all = v.as_object().into_iter().flatten();
    all.filter_map(|(name, v)| Some((name.clone(), entry(v)?)))
        .collect()
}
fn with<T>(f: impl FnOnce(&mut Aside) -> T) -> T {
    let mut aside = ASIDE.lock().unwrap_or_else(|e| e.into_inner());
    f(aside.get_or_insert_with(|| {
        let text = std::fs::read_to_string(backend().data_dir.join(FILE)).unwrap_or_default();
        read(&text)
    }))
}
/// The file is another one now.
pub(super) fn forget_aside() {
    *ASIDE.lock().unwrap_or_else(|e| e.into_inner()) = None;
}
/// Room for one more: the ones set aside first go.
fn make_room(all: &mut Aside) {
    while all.len() >= MOST {
        let Some(first) = all
            .iter()
            .min_by_key(|(_, (_, at))| *at)
            .map(|(k, _)| k.clone())
        else {
            return;
        };
        all.remove(&first);
    }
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
        make_room(all);
        all.insert(name(m), (last(m).to_owned(), super::now_secs()));
        veylo_base::json::to_string(all)
    });
    write_soon(backend().data_dir.join(FILE), text);
}
pub fn is_aside(m: &Media) -> bool {
    with(|all| all.get(&name(m)).is_some_and(|(video, _)| video == last(m)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_one_set_aside_first_makes_room() {
        let mut all = read(r#"{"series|tt9": "tt9:1:1", "series|tt0": ["tt0:1:2", 50]}"#);
        assert_eq!(all["series|tt9"], ("tt9:1:1".to_owned(), 0));
        for n in 1..MOST - 1 {
            all.insert(format!("series|tt00{n}"), ("v".into(), 100 + n as i64));
        }
        make_room(&mut all);
        assert!(
            !all.contains_key("series|tt9"),
            "set aside before all the others"
        );
        make_room(&mut all);
        assert!(all.len() == MOST - 1 && all.contains_key("series|tt0"));
    }
}
