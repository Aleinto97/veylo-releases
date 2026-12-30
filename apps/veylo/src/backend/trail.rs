//! What a film leaves behind it while it plays, on this device alone: small pictures of it, a
//! couple of minutes apart, where it was left, and since when nobody had touched anything. From
//! them come the viewer's own frame on Continue watching, and what the dark room tells who comes
//! back after some days or fell asleep (`app/view/prints.rs`).
//!
//! The pictures are JPEG files in a folder of the store, named by a hash of their title; one text
//! beside them says what they are. The titles seen longest ago go first.
use super::{store::write_private_file, try_data_dir, write_soon, Media};
use std::{
    collections::HashMap,
    path::PathBuf,
    sync::{Mutex, MutexGuard, OnceLock},
};
use veylo_base::json;
use veylo_base::json::Value;

const FOLDER: &str = "trail";
const FILE: &str = "trail.json";
const VERSION: u64 = 1;
/// Titles kept.
const TITLES: usize = 40;
/// The pictures of a title that always stay, the last ones, and those kept of the stretch before
/// them that nobody touched anything in.
const LAST: usize = 5;
const STRETCH: usize = 12;
/// Two pictures nearer than this (ms) are of the same moment.
const APART: i64 = 10_000;
/// How a picture's address begins, for whoever loads pictures.
const SCHEME: &str = "trail:";

/// One picture of a film.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Print {
    /// The film or the episode, and when in it (ms of how many).
    pub video: String,
    pub at: i64,
    pub of: i64,
    /// Nobody had touched anything for this long (ms of film) when it was shown.
    pub alone: i64,
    /// The black the film has above and below its picture, each a share of the height: the file
    /// is without it.
    pub bars: f32,
    /// Its file's number.
    pub file: u32,
}
/// What one title left behind.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Trail {
    /// The film or the episode it was left in, and where (ms).
    pub video: String,
    pub at: i64,
    /// When that was (unix seconds).
    pub seen: i64,
    /// Nobody had touched anything for this long (ms of film), episodes before this one included.
    pub alone: i64,
    /// It stopped by itself, with nobody there.
    pub asleep: bool,
    /// The first watched first.
    pub prints: Vec<Print>,
    /// The number of the next file.
    pub next: u32,
}
/// Where a film stands, as its player reports it.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Place {
    pub video: String,
    pub at: i64,
    pub of: i64,
    pub alone: i64,
}

#[derive(Default)]
struct Trails {
    dir: PathBuf,
    all: HashMap<String, Trail>,
}

/// A title's name here: whichever add-on it came from.
fn name(m: &Media) -> String {
    let hash = crate::secrets::sha256(format!("{}|{}", m.kind, m.id).as_bytes());
    hash.iter().take(12).map(|b| format!("{b:02x}")).collect()
}
fn file_name(name: &str, file: u32) -> String {
    format!("{name}-{file}.jpg")
}

impl Trails {
    /// (Blocking, but for a few files at most.)
    fn load(dir: PathBuf) -> Self {
        let text = std::fs::read_to_string(dir.join(FILE)).unwrap_or_default();
        let v: Value = json::from_str(&text).unwrap_or_default();
        let mut all = HashMap::new();
        if v["version"].as_u64() == Some(VERSION) {
            for (name, t) in v["titles"].as_object().into_iter().flatten() {
                all.insert(name.clone(), read(t));
            }
        }
        let trails = Self { dir, all };
        trails.drop_strays();
        trails
    }
    /// Pictures the list does not name: the app ended between a picture and its entry, or the
    /// list was lost. Nothing would ever take them away again.
    fn drop_strays(&self) {
        let ours: std::collections::HashSet<String> = (self.all.iter())
            .flat_map(|(name, t)| t.prints.iter().map(|p| file_name(name, p.file)))
            .collect();
        for entry in std::fs::read_dir(&self.dir).into_iter().flatten().flatten() {
            let file = entry.file_name().to_string_lossy().into_owned();
            if file.ends_with(".jpg") && !ours.contains(&file) {
                let _ = std::fs::remove_file(entry.path());
            }
        }
    }
    fn save(&self) {
        let titles: json::Map<String, Value> =
            (self.all.iter().map(|(name, t)| (name.clone(), written(t)))).collect();
        let text = json!({"version": VERSION, "titles": titles}).to_string();
        write_soon(self.dir.join(FILE), text);
    }
    fn drop_files(&self, name: &str, files: &[u32]) {
        for file in files {
            let _ = std::fs::remove_file(self.dir.join(file_name(name, *file)));
        }
    }
    /// The film stands there now.
    fn left(&mut self, name: &str, place: &Place, asleep: bool, now: i64) {
        let t = self.all.entry(name.to_owned()).or_default();
        t.video.clone_from(&place.video);
        (t.at, t.alone, t.seen, t.asleep) = (place.at, place.alone, now, asleep);
        while self.all.len() > TITLES {
            let oldest = self.all.iter().min_by_key(|(_, t)| t.seen);
            let Some(oldest) = oldest.map(|(name, _)| name.clone()) else {
                break;
            };
            self.forget(&oldest);
        }
    }
    /// The number of a title's next file, if the title is here. No number comes twice, not even for
    /// one that was forgotten: its last pictures may still be on screen.
    fn next(&mut self, name: &str) -> Option<u32> {
        let t = self.all.get_mut(name)?;
        if t.next == 0 {
            t.next = u32::try_from(now()).unwrap_or(1);
        }
        t.next += 1;
        Some(t.next - 1)
    }
    /// The picture in `file` joins the title's; returns those that go for it. A title that was
    /// forgotten meanwhile stays so.
    fn add(&mut self, name: &str, place: &Place, bars: f32, file: u32) -> Vec<u32> {
        // (One that came back since counts on from another number.)
        let Some(t) = self.all.get_mut(name).filter(|t| file < t.next) else {
            return vec![file];
        };
        t.take(Print {
            video: place.video.clone(),
            at: place.at,
            of: place.of,
            alone: place.alone,
            bars,
            file,
        })
    }
    fn forget(&mut self, name: &str) {
        if let Some(t) = self.all.remove(name) {
            let files: Vec<u32> = t.prints.iter().map(|p| p.file).collect();
            self.drop_files(name, &files);
        }
    }
}
impl Trail {
    /// Takes one more picture in and lets those go that it makes superfluous; returns their files.
    fn take(&mut self, print: Print) -> Vec<u32> {
        // The viewer went back: what came after this will be seen again.
        let again = |p: &Print| p.video == print.video && p.at > print.at - APART;
        let (again, mut prints): (Vec<_>, Vec<_>) = self.prints.drain(..).partition(again);
        let mut gone: Vec<u32> = again.iter().map(|p| p.file).collect();
        prints.push(print);
        // Of the older ones those of the stretch nobody touched anything in stay, back to the one
        // somebody was still there for.
        let mut start = prints.len() - 1;
        while start > 0 && prints[start - 1].alone < prints[start].alone {
            start -= 1;
        }
        let from = start.min(prints.len().saturating_sub(LAST));
        gone.extend(prints.drain(..from).map(|p| p.file));
        // Too many of them: the one goes whose neighbours are closest together.
        while prints.len() > LAST + STRETCH {
            let gap = |i: &usize| prints[i + 1].alone - prints[i - 1].alone;
            let Some(i) = (1..prints.len() - LAST).min_by_key(gap) else {
                break;
            };
            gone.push(prints.remove(i).file);
        }
        self.prints = prints;
        gone
    }
    /// The picture of where the film stands at `at` (ms), if it left one there.
    pub fn frame(&self, video: &str, at: i64) -> Option<&Print> {
        // A little before it, as far as a set switched off in the middle of a film leaves it.
        let near = |p: &&Print| p.video == video && (-20_000..=300_000).contains(&(at - p.at));
        self.prints.iter().filter(near).max_by_key(|p| p.at)
    }
}

fn written(t: &Trail) -> Value {
    let print = |p: &Print| json!([p.video, p.at, p.of, p.alone, p.file, p.bars]);
    json!({
        "video": t.video, "at": t.at, "seen": t.seen, "alone": t.alone, "asleep": t.asleep,
        "next": t.next, "prints": t.prints.iter().map(print).collect::<Vec<_>>(),
    })
}
fn read(v: &Value) -> Trail {
    let number = |v: &Value| v.as_i64().unwrap_or(0);
    let print = |p: &Value| {
        Some(Print {
            video: p[0].as_str()?.to_owned(),
            at: p[1].as_i64()?,
            of: number(&p[2]),
            alone: number(&p[3]),
            file: u32::try_from(p[4].as_u64()?).ok()?,
            bars: p[5].as_f64().map_or(0., |b| b.clamp(0., 0.4) as f32),
        })
    };
    let prints: Vec<Print> = (v["prints"].as_array().into_iter().flatten())
        .filter_map(print)
        .collect();
    let last = prints.iter().map(|p| p.file + 1).max().unwrap_or(0);
    Trail {
        video: v["video"].as_str().unwrap_or_default().to_owned(),
        at: number(&v["at"]),
        seen: number(&v["seen"]),
        alone: number(&v["alone"]),
        asleep: v["asleep"] == true,
        next: last.max(v["next"].as_u64().map_or(0, |n| n as u32)),
        prints,
    }
}

/// `None` before the backend has started (as in unit tests).
fn trails() -> Option<MutexGuard<'static, Trails>> {
    static TRAILS: OnceLock<Mutex<Trails>> = OnceLock::new();
    let dir = try_data_dir()?.join(FOLDER);
    let trails = TRAILS.get_or_init(|| Mutex::new(Trails::load(dir)));
    Some(trails.lock().unwrap_or_else(|e| e.into_inner()))
}
fn now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64)
}

/// The film stands at `place` now; `asleep`: it stopped there by itself, with nobody there.
pub fn trail_left(m: &Media, place: &Place, asleep: bool) {
    if let Some(mut t) = trails() {
        t.left(&name(m), place, asleep, now());
        t.save();
    }
}
/// The number of the film's next picture, asked for when that is ordered: it takes a moment until
/// it is made, and a title that is removed meanwhile keeps none. `None`: it left nothing.
pub fn trail_order(m: &Media) -> Option<u32> {
    trails()?.next(&name(m))
}
/// The picture ordered as number `file`, of the film as it was at `place`. Blocking: call off the
/// UI thread, which is not held up by the writing.
pub fn trail_print(m: &Media, place: &Place, bars: f32, jpeg: &[u8], file: u32) {
    let name = name(m);
    let known = trails().map(|t| (t.dir.clone(), t.all.contains_key(&name)));
    let Some((dir, true)) = known else {
        return;
    };
    let path = |file| dir.join(file_name(&name, file));
    if write_private_file(&path(file), jpeg).is_err() {
        return;
    }
    let gone = trails().map(|mut t| {
        let gone = t.add(&name, place, bars, file);
        t.save();
        gone
    });
    for file in gone.into_iter().flatten() {
        let _ = std::fs::remove_file(path(file));
    }
}
/// What a title left behind.
pub fn trail_of(m: &Media) -> Option<Trail> {
    trails()?.all.get(&name(m)).cloned()
}
pub fn trail_forget(m: &Media) {
    if let Some(mut t) = trails() {
        t.forget(&name(m));
        t.save();
    }
}
/// Nothing is left of any.
pub fn trail_clear() {
    if let Some(mut t) = trails() {
        for name in t.all.keys().cloned().collect::<Vec<_>>() {
            t.forget(&name);
        }
        t.drop_strays();
        t.save();
    }
}
/// The folder holds another viewer's now.
pub(super) fn trail_reload() {
    if let Some(mut t) = trails() {
        *t = Trails::load(t.dir.clone());
    }
}
/// The address of a title's picture, for whoever loads pictures.
pub fn trail_url(m: &Media, print: &Print) -> String {
    format!("{SCHEME}{}", file_name(&name(m), print.file))
}
/// The picture where the viewer left the film they are in the middle of, as an address.
pub fn trail_frame(m: &Media) -> Option<String> {
    let video = m.last_video_id.as_deref().unwrap_or(&m.id);
    let trails = trails()?;
    let name = name(m);
    let print = trails.all.get(&name)?.frame(video, m.position_ms)?;
    Some(format!("{SCHEME}{}", file_name(&name, print.file)))
}
/// The last picture there is of a title.
pub fn trail_last(m: &Media) -> Option<String> {
    let trail = trail_of(m)?;
    Some(trail_url(m, trail.prints.last()?))
}
/// The file such an address stands for.
pub fn trail_file(url: &str) -> Option<PathBuf> {
    let file = url.strip_prefix(SCHEME)?;
    let plain = file
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'.');
    let dir = try_data_dir()?.join(FOLDER);
    (plain && !file.contains("..")).then(|| dir.join(file))
}

#[cfg(test)]
mod tests {
    use super::*;

    const MINUTE: i64 = 60_000;
    fn place(video: &str, minute: i64, alone: i64) -> Place {
        Place {
            video: video.into(),
            at: minute * MINUTE,
            of: 100 * MINUTE,
            alone: alone * MINUTE,
        }
    }
    fn trails(dir: &std::path::Path) -> Trails {
        Trails::load(dir.join(FOLDER))
    }
    impl Trails {
        /// As [`trail_print`] does it.
        fn print(&mut self, name: &str, place: Place, bars: f32) {
            self.all.entry(name.to_owned()).or_default();
            let file = self.next(name).unwrap();
            write_private_file(&self.dir.join(file_name(name, file)), b"jpeg").unwrap();
            let gone = self.add(name, &place, bars, file);
            self.drop_files(name, &gone);
        }
    }
    fn minutes(t: &Trail) -> Vec<i64> {
        t.prints.iter().map(|p| p.at / MINUTE).collect()
    }

    #[test]
    fn a_film_leaves_its_last_moments_behind() {
        let store = veylo_base::temp::folder().unwrap();
        let mut t = trails(store.path());
        for minute in (2..=20).step_by(2) {
            // Somebody is there: each time a key was pressed.
            t.print("a", place("tt1", minute, 0), 0.13);
        }
        assert_eq!(minutes(&t.all["a"]), [12, 14, 16, 18, 20]);
        let files = || std::fs::read_dir(&t.dir).unwrap().count();
        assert_eq!(files(), LAST);
        // Back to an earlier place: what came after it goes.
        t.print("a", place("tt1", 15, 0), 0.);
        assert_eq!(minutes(&t.all["a"]), [12, 14, 15]);
        t.left("a", &place("tt1", 16, 1), false, 1000);
        // It is all there after the next start.
        t.save();
        super::super::flush_writes();
        let again = trails(store.path());
        assert_eq!(again.all, t.all);
        assert_eq!(again.all["a"].prints[0].bars, 0.13);
        let print = again.all["a"].frame("tt1", 16 * MINUTE).unwrap();
        assert_eq!(print.at, 15 * MINUTE);
        assert_eq!(again.all["a"].frame("tt1", 40 * MINUTE), None);
        assert_eq!(again.all["a"].frame("tt2", 15 * MINUTE), None);
        // Forgotten while one more was being written: it stays forgotten.
        let late = t.next("a").unwrap();
        t.forget("a");
        assert_eq!(t.add("a", &place("tt1", 17, 0), 0., late), [late]);
        // (Its number was asked for when it was still there; now there is none.)
        assert_eq!(t.next("a"), None);
        assert!(t.all.is_empty());
        let left: Vec<_> = std::fs::read_dir(&t.dir).unwrap().flatten().collect();
        assert_eq!(left.len(), 1, "{left:?}");
    }

    #[test]
    fn a_stretch_nobody_touched_anything_in_stays_whole_in_fewer_pictures() {
        let store = veylo_base::temp::folder().unwrap();
        let mut t = trails(store.path());
        for minute in [2, 4, 6] {
            t.print("s", place("e1", minute, 0), 0.);
        }
        // From the sixth minute on nobody was there: two more episodes went by.
        for alone in (2..=130).step_by(2) {
            let minute = 6 + alone;
            let (video, minute) = match minute {
                0..=50 => ("e1", minute),
                51..=100 => ("e2", minute - 50),
                _ => ("e3", minute - 100),
            };
            t.print("s", place(video, minute, alone), 0.);
        }
        let s = &t.all["s"];
        assert_eq!(s.prints.len(), LAST + STRETCH);
        assert_eq!((s.prints[0].at, s.prints[0].alone), (6 * MINUTE, 0));
        let alone: Vec<i64> = s.prints.iter().map(|p| p.alone / MINUTE).collect();
        assert_eq!(alone[alone.len() - LAST..], [122, 124, 126, 128, 130]);
        assert!(
            alone.windows(2).all(|w| (1..=20).contains(&(w[1] - w[0]))),
            "{alone:?}"
        );
        for video in ["e1", "e2", "e3"] {
            assert!(s.prints.iter().any(|p| p.video == video));
        }
        assert_eq!(std::fs::read_dir(&t.dir).unwrap().count(), LAST + STRETCH);
        // Somebody is back: only the last moments count from now on.
        t.print("s", place("e3", 38, 0), 0.);
        assert_eq!(t.all["s"].prints.len(), LAST);
    }

    #[test]
    fn the_titles_seen_longest_ago_go_first() {
        let store = veylo_base::temp::folder().unwrap();
        let mut t = trails(store.path());
        for i in 0..TITLES as i64 + 3 {
            let name = format!("t{i}");
            t.print(&name, place("v", 5, 0), 0.);
            t.left(&name, &place("v", 5, 0), false, 1000 + i);
        }
        assert_eq!(t.all.len(), TITLES);
        assert!(!t.all.contains_key("t2") && t.all.contains_key("t3"));
        assert_eq!(std::fs::read_dir(&t.dir).unwrap().count(), TITLES);
    }

    #[test]
    fn a_broken_or_strange_file_leaves_nothing() {
        let store = veylo_base::temp::folder().unwrap();
        let dir = store.path().join(FOLDER);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(FILE), "{ not json").unwrap();
        assert!(trails(store.path()).all.is_empty());
        let text =
            r#"{"version":1,"titles":{"a":{"video":"v","prints":[["v",5,9,0,7,9.0],["v"],3]}}}"#;
        std::fs::write(dir.join(FILE), text).unwrap();
        let t = &trails(store.path()).all["a"];
        assert_eq!((t.prints.len(), t.prints[0].bars, t.next), (1, 0.4, 8));
        // Only names of ours are files here.
        assert_eq!(trail_file("https://x"), None);
    }
}
