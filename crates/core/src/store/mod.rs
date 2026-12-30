//! Veylo's store: what is yours of titles and episodes, the add-ons, and the answers kept from them.
//!
//! It is one file, `core.store`, and only grows at its end. Every change is one piece there: what the rows it
//! touched are now, and the long texts among them. The rows are held in memory; the long texts (what an
//! add-on says of a title, its answers) stay in the file and are read when they are asked for. A change
//! counts when all of it is there, which a check tells: so whatever happens, what was written before stays as
//! it was, and a change cut off by a crash was never made. When half of the file is of no use any more, what
//! is left of it goes into a new one, which then takes its place.

mod log;
pub(crate) mod sqlite;
mod tables;
#[cfg(test)]
pub(crate) mod tests;
mod words;

use std::collections::BTreeMap;
use std::fs::{File, OpenOptions, TryLockError};
use std::io::{ErrorKind, Read};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};
use veylo_base::error::{bail, Context, Result};

use crate::files::rename;
use log::{Loaded, Log, Piece, Place};
use tables::NOT_YET;
pub(crate) use tables::{Answer, Details, Installed, Tables, Text, Title, Video};

/// Its name in the folder of the app's data.
pub(crate) const NAME: &str = "core.store";
/// Whoever has locked this one is the only one at the store.
const LOCK: &str = "core.lock";
/// How long somebody else may have it before that is an error.
const PATIENCE: Duration = Duration::from_secs(5);

pub(crate) struct Store {
    /// Another one for every store that is opened, and every file it is in.
    number: u64,
    path: PathBuf,
    log: Log,
    tables: Tables,
    /// How long the file was when it was last looked how much of it is of use.
    looked: u64,
    /// Held for as long as the store is.
    _alone: Option<File>,
}

static NUMBERS: AtomicU64 = AtomicU64::new(1);
fn next_number() -> u64 {
    NUMBERS.fetch_add(1, Ordering::Relaxed)
}
/// A store is not made anew before so much of it is of no use.
const WORTH_IT: u64 = 16 << 20;
/// About as much is written for a row without its long texts.
const A_ROW: u64 = 200;
/// Where much is written at once, each piece has long texts of about so many bytes.
pub(crate) const A_PIECE: usize = 4 << 20;

impl Store {
    /// Opens the store of a folder. One that is damaged keeps every change that can still be read, and stays
    /// beside it as it was (`core.damaged-<time>.store`). `begin`: there is none, or nothing of it can be
    /// read, and this is what it begins with; before it has all of that it is not there.
    pub fn open(folder: &Path, begin: impl FnOnce(&mut Self) -> Result<()>) -> Result<Self> {
        std::fs::create_dir_all(folder)?;
        let alone = alone(&folder.join(LOCK))?;
        let locked = |store: Self| Self {
            _alone: alone,
            ..store
        };
        // (Those that were being made when everything stopped.)
        for (name, path) in named(folder, "core.store.") {
            if name.starts_with("core.store.new") || name.starts_with("core.store.anew") {
                let _ = std::fs::remove_file(path);
            }
        }
        let path = folder.join(NAME);
        // (Where that cannot be told nothing is begun: it would take the place of one that is there.)
        if path.try_exists()? {
            if let Some(there) = Self::open_file(&path)? {
                return Ok(locked(there));
            }
            rename(&path, &aside(folder))?;
        }
        let new = folder.join("core.store.new");
        let mut first = Self::of(&new, Log::create(&new)?, Tables::default());
        if let Err(e) = begin(&mut first).and_then(|()| first.log.settle()) {
            drop(first);
            let _ = std::fs::remove_file(new);
            return Err(e);
        }
        drop(first);
        rename(&new, &path)?;
        log::settle_folder(folder);
        let there = Self::open_file(&path)?;
        Ok(locked(there.context("The new store cannot be read")?))
    }
    fn of(path: &Path, log: Log, tables: Tables) -> Self {
        Self {
            number: next_number(),
            path: path.to_owned(),
            log,
            tables,
            looked: 0,
            _alone: None,
        }
    }
    fn open_file(path: &Path) -> Result<Option<Self>> {
        let Some(loaded) = Log::open(path)? else {
            return Ok(None);
        };
        let Loaded {
            log,
            tables,
            damaged,
            worn,
        } = loaded;
        let mut there = Self::of(path, log, tables);
        if damaged {
            eprintln!("veylo-core: some of the store was damaged; what it was stays beside it");
            // What was lost may still be in the store before this one: it is looked at again.
            there.tables.origin = None;
        }
        if damaged || worn {
            // (Without room for a new file it goes on with this one.)
            let all = there.snapshot().map(|all| Snapshot {
                what_can_be: true,
                ..all
            });
            let taken = all.and_then(Snapshot::write).and_then(|new| {
                if damaged {
                    put_aside(path);
                }
                there.take(new)
            });
            if let Err(e) = taken {
                eprintln!("veylo-core: the store was not made anew: {e}");
                there.log.cut_rest();
            }
        }
        Ok(Some(there))
    }
    /// One that is in no file, for where a disk has no room: what it begins with is all it takes.
    pub fn in_memory(begin: impl FnOnce(&mut Self) -> Result<()>) -> Result<Self> {
        let mut store = Self::of(Path::new(""), Log::in_memory(), Tables::default());
        begin(&mut store)?;
        store.log.close();
        Ok(store)
    }

    pub fn tables(&self) -> &Tables {
        &self.tables
    }
    /// The tables read from the file again.
    pub fn as_written(&self) -> Result<Tables> {
        self.log.as_written()
    }
    /// A long text. One that is not what was written (a power cut can do that to the very last ones) is an
    /// error, and never something else.
    pub fn read(&self, text: &Text) -> Result<String> {
        self.log
            .read(text)?
            .context("A text of the store is damaged")
    }
    /// Begins a change. Nothing of it is made before [`Change::commit`].
    pub fn change(&mut self) -> Change<'_> {
        Change {
            store: self,
            texts: Piece::default(),
            was: Was::default(),
        }
    }

    /// Half of the file is of no use, and that is worth the work of making it anew.
    pub fn is_wasteful(&mut self) -> bool {
        // (Looked at now and then: every row is counted for it.)
        if self.log.long() < self.looked + WORTH_IT {
            return false;
        }
        self.looked = self.log.long();
        let texts = texts(&self.tables).map(|text| u64::from(text.long));
        let videos: usize = self.tables.videos.values().map(BTreeMap::len).sum();
        let rows = self.tables.titles.len() + self.tables.answers.len() + videos;
        let of_use = texts.sum::<u64>() + rows as u64 * A_ROW;
        self.log.long().saturating_sub(of_use) > of_use.max(WORTH_IT)
    }
    /// All there is now, to be written into a new file while this one goes on ([`Snapshot::write`]).
    pub fn snapshot(&self) -> Result<Snapshot> {
        let new = format!("{NAME}.anew-{}", next_number());
        Ok(Snapshot {
            of: self.number,
            path: self.path.with_file_name(new),
            texts: self.log.reader()?,
            tables: self.tables.clone(),
            what_can_be: false,
        })
    }
    /// The new file takes the place of this one, with what changed since it was begun.
    pub fn take(&mut self, new: Anew) -> Result<()> {
        let Anew { of, was, mut store } = new;
        let gone = |store: Self| {
            let path = store.path.clone();
            drop(store);
            let _ = std::fs::remove_file(path);
        };
        if of != self.number {
            // (Another one was opened meanwhile, of somebody else perhaps.)
            gone(store);
            return Ok(());
        }
        let read = |text: &Text| Ok(self.log.read(text)?);
        let brought = bring(&mut store, &was, &self.tables, &read);
        if let Err(e) = brought.and_then(|()| store.log.settle()) {
            gone(store);
            return Err(e);
        }
        // (Some systems give no name to a file while another one that has it is open.)
        self.log = Log::closed();
        if let Err(e) = rename(&store.path, &self.path) {
            gone(store);
            let there = Log::open(&self.path)?;
            self.log = there.context("The store is gone")?.log;
            return Err(e.into());
        }
        self.path.parent().into_iter().for_each(log::settle_folder);
        (self.log, self.tables) = (store.log, store.tables);
        (self.number, self.looked) = (next_number(), 0);
        Ok(())
    }
}
/// The files of a folder whose names begin so.
fn named(folder: &Path, begin: &str) -> Vec<(String, PathBuf)> {
    let all = std::fs::read_dir(folder).into_iter().flatten().flatten();
    let named = all.map(|file| (file.file_name().to_string_lossy().into_owned(), file.path()));
    named.filter(|(name, _)| name.starts_with(begin)).collect()
}
/// A name for a store that is damaged.
fn aside(folder: &Path) -> PathBuf {
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH);
    let stamp = now.map_or(0, |now| now.as_secs());
    folder.join(format!("core.damaged-{stamp}.store"))
}
/// The damaged file stays beside the one that takes its place. (No more than two of them: they are as large as
/// the store.)
fn put_aside(path: &Path) {
    let Some(folder) = path.parent() else {
        return;
    };
    let mut before = named(folder, "core.damaged-");
    before.retain(|(name, _)| name.ends_with(".store"));
    before.sort_unstable();
    before.pop();
    for (_, old) in before {
        let _ = std::fs::remove_file(old);
    }
    let aside = aside(folder);
    // (Another name for the same file costs nothing; not every file system has that.)
    let _ = std::fs::hard_link(path, &aside).or_else(|_| std::fs::copy(path, &aside).map(drop));
}
/// Waits until nobody else is at the store of a folder.
fn alone(path: &Path) -> Result<Option<File>> {
    let mut file = OpenOptions::new();
    let file = file.write(true).create(true).truncate(false).open(path);
    let file = match file.map_err(veylo_base::error::Error::from) {
        // (A disk without room for an empty file is no reason to be without the store.)
        Err(e) if is_no_room(&e) => return Ok(None),
        file => file?,
    };
    let began = Instant::now();
    loop {
        match file.try_lock() {
            Ok(()) => return Ok(Some(file)),
            Err(TryLockError::WouldBlock) if began.elapsed() < PATIENCE => {
                std::thread::sleep(Duration::from_millis(20));
            }
            Err(TryLockError::WouldBlock) => bail!("Another copy of Veylo has the store open"),
            // (There are file systems without locks.)
            Err(TryLockError::Error(_)) => return Ok(Some(file)),
        }
    }
}
/// What proves the first `most` bytes of a file, going on from `sum`.
pub(crate) fn check_file(path: &Path, mut sum: u64, most: u64) -> std::io::Result<u64> {
    let (mut file, mut some) = (File::open(path)?.take(most), Vec::new());
    loop {
        some.clear();
        (&mut file).take(1 << 20).read_to_end(&mut some)?;
        if some.is_empty() {
            return Ok(sum);
        }
        sum = words::check(sum, &some);
    }
}
/// The disk had no room for something.
pub(crate) fn is_no_room(e: &veylo_base::error::Error) -> bool {
    let e = e.downcast_ref::<std::io::Error>().map(std::io::Error::kind);
    matches!(e, Some(ErrorKind::StorageFull | ErrorKind::QuotaExceeded))
}

/// Every long text the tables speak of.
fn texts(tables: &Tables) -> impl Iterator<Item = &Text> {
    let of_titles = tables.titles.values().flat_map(|title| {
        let Details { short, rest } = &title.details;
        short.iter().chain(rest)
    });
    of_titles.chain(tables.answers.values().map(|answer| &answer.body))
}
/// What is otherwise in the second of two tables, or gone.
fn differences<'a, V: PartialEq>(
    was: &'a BTreeMap<String, V>,
    now: &'a BTreeMap<String, V>,
) -> impl Iterator<Item = (&'a String, Option<&'a V>)> {
    let gone = was.keys().filter(|key| !now.contains_key(*key));
    let other = now.iter().filter(|(key, v)| was.get(*key) != Some(v));
    gone.map(|key| (key, None))
        .chain(other.map(|(key, v)| (key, Some(v))))
}
/// Makes a store that has what was there once what is there now. The long texts of what is still as it `was`
/// are its own already; the others are read by `read`. (One that is damaged is left out: its add-on is asked
/// again.)
fn bring(
    store: &mut Store,
    was: &Tables,
    now: &Tables,
    read: &dyn Fn(&Text) -> Result<Option<String>>,
) -> Result<()> {
    let mut change = store.change();
    for (url, addon) in differences(&was.addons, &now.addons) {
        match addon {
            Some(addon) => change.put_addon(url, addon.clone()),
            None => drop(change.remove_addon(url)),
        }
    }
    for (key, at) in differences(&was.forgotten, &now.forgotten) {
        at.into_iter().for_each(|at| change.forget(key, *at));
    }
    for (key, at) in differences(&was.cleared, &now.cleared) {
        at.into_iter().for_each(|at| change.clear(key, *at));
    }
    if now.origin != was.origin {
        change.set_origin(now.origin.clone());
    }
    for (key, title) in differences(&was.titles, &now.titles) {
        let Some(title) = title else {
            change.remove_title(key);
            continue;
        };
        let before = was.titles.get(key);
        let same = before.is_some_and(|before| before.details == title.details);
        match change.title(key).filter(|_| same) {
            Some(there) => {
                *there = Title {
                    details: there.details,
                    ..title.clone()
                }
            }
            None => {
                let text = |text: Option<Text>| text.map_or(Ok(None), |text| read(&text));
                let Details { short, rest } = title.details;
                let (short, rest) = (text(short)?, text(rest)?);
                change.put_title(key, title.clone(), short.as_deref(), rest.as_deref());
            }
        }
        if change.is_long() {
            change.commit()?;
            change = store.change();
        }
    }
    let titles = was.videos.keys().chain(now.videos.keys());
    for title in titles {
        let (was, now) = (was.videos.get(title), now.videos.get(title));
        if was == now {
            continue;
        }
        let none = BTreeMap::new();
        for (id, video) in differences(was.unwrap_or(&none), now.unwrap_or(&none)) {
            match video {
                Some(video) => change.put_video(title, id, video.clone()),
                None => change.remove_video(title, id),
            }
        }
    }
    for (key, answer) in differences(&was.answers, &now.answers) {
        let body = answer.map_or(Ok(None), |answer| read(&answer.body))?;
        match answer.zip(body) {
            Some((answer, body)) => {
                change.put_answer(key, &body, answer.expires, answer.updated);
            }
            None => drop(change.remove_answer(key)),
        }
        if change.is_long() {
            change.commit()?;
            change = store.change();
        }
    }
    change.commit()
}

/// All there was at one moment.
pub(crate) struct Snapshot {
    /// Of which store ([`Store::number`]).
    of: u64,
    /// The new file it is to have.
    path: PathBuf,
    texts: Place,
    tables: Tables,
    what_can_be: bool,
}
/// A new file with all of it.
pub(crate) struct Anew {
    of: u64,
    was: Tables,
    store: Store,
}
impl Snapshot {
    /// Writes a new file beside the old one, which nobody need stop using for it.
    pub fn write(self) -> Result<Anew> {
        let log = Log::create(&self.path)?;
        let mut store = Store::of(&self.path, log, Tables::default());
        let read = |text: &Text| match self.texts.read(text) {
            // (Of a damaged one everything comes along that the disk still gives.)
            Err(_) if self.what_can_be => Ok(None),
            read => Ok(read?),
        };
        let written = bring(&mut store, &Tables::default(), &self.tables, &read);
        if let Err(e) = written.and_then(|()| store.log.settle()) {
            drop(store);
            let _ = std::fs::remove_file(self.path);
            return Err(e);
        }
        Ok(Anew {
            of: self.of,
            was: self.tables,
            store,
        })
    }
}

/// Any bytes, read as a store and brought into another one.
#[cfg(fuzzing)]
pub fn fuzzed(bytes: &[u8]) {
    let texts = Place::Memory(bytes.to_vec());
    let Ok((tables, _)) = log::read_any(&texts) else {
        return;
    };
    let mut store = Store::of(Path::new(""), Log::in_memory(), Tables::default());
    let read = |text: &Text| Ok(texts.read(text)?);
    bring(&mut store, &Tables::default(), &tables, &read).expect("memory takes it");
    let again = store.as_written().expect("it was written");
    assert!(
        again == *store.tables(),
        "what was written is not what is read"
    );
}

/// What rows were before a change, of those it touched.
#[derive(Default)]
struct Was {
    addons: BTreeMap<String, Option<Installed>>,
    answers: BTreeMap<String, Option<Answer>>,
    /// And whether their long texts are other ones now.
    titles: BTreeMap<String, (Option<Title>, bool)>,
    videos: BTreeMap<(String, String), Option<Video>>,
    forgotten: BTreeMap<String, Option<i64>>,
    cleared: BTreeMap<String, Option<i64>>,
    origin: Option<Option<String>>,
}
/// A change of some rows, all of which is made or nothing: what is not committed when this goes was never made.
pub(crate) struct Change<'s> {
    store: &'s mut Store,
    texts: Piece,
    was: Was,
}
impl Change<'_> {
    /// The rows as they are by this change so far.
    pub fn tables(&self) -> &Tables {
        &self.store.tables
    }
    pub fn read(&self, text: &Text) -> Result<String> {
        if text.at & NOT_YET == 0 {
            return self.store.read(text);
        }
        let from = (text.at & !NOT_YET) as usize;
        let bytes = self.texts.texts[from..from + text.long as usize].to_vec();
        Ok(String::from_utf8(bytes)?)
    }
    /// It is as much as belongs into one piece of the file, where that makes no difference.
    pub fn is_long(&self) -> bool {
        self.texts.texts.len() >= A_PIECE
    }

    pub fn put_addon(&mut self, url: &str, addon: Installed) {
        self.remember_addon(url);
        self.store.tables.addons.insert(url.to_owned(), addon);
    }
    pub fn remove_addon(&mut self, url: &str) -> bool {
        self.remember_addon(url);
        self.store.tables.addons.remove(url).is_some()
    }
    fn remember_addon(&mut self, url: &str) {
        let was = || self.store.tables.addons.get(url).cloned();
        self.was.addons.entry(url.to_owned()).or_insert_with(was);
    }

    pub fn put_answer(&mut self, key: &str, body: &str, expires: i64, updated: i64) {
        self.remember_answer(key);
        let answer = Answer {
            body: self.texts.text(body),
            expires,
            updated,
        };
        self.store.tables.answers.insert(key.to_owned(), answer);
    }
    pub fn remove_answer(&mut self, key: &str) -> bool {
        self.remember_answer(key);
        self.store.tables.answers.remove(key).is_some()
    }
    fn remember_answer(&mut self, key: &str) {
        let was = || self.store.tables.answers.get(key).cloned();
        self.was.answers.entry(key.to_owned()).or_insert_with(was);
    }

    /// A title that is there, to be changed.
    pub fn title(&mut self, key: &str) -> Option<&mut Title> {
        self.remember_title(key, false);
        self.store.tables.titles.get_mut(key)
    }
    /// A title and all that is said of it: `short`, and `rest`, which is not wanted where many are listed.
    pub fn put_title(
        &mut self,
        key: &str,
        mut title: Title,
        short: Option<&str>,
        rest: Option<&str>,
    ) {
        self.remember_title(key, true);
        title.details = Details {
            short: short.map(|short| self.texts.text(short)),
            rest: rest.map(|rest| self.texts.text(rest)),
        };
        self.store.tables.titles.insert(key.to_owned(), title);
    }
    /// A title goes, and its videos with it.
    pub fn remove_title(&mut self, key: &str) {
        self.remember_title(key, false);
        self.store.tables.titles.remove(key);
        self.remove_videos(key, |_| true);
    }
    fn remember_title(&mut self, key: &str, texts: bool) {
        let was = || (self.store.tables.titles.get(key).cloned(), false);
        self.was.titles.entry(key.to_owned()).or_insert_with(was).1 |= texts;
    }

    /// A video that is there, to be changed.
    pub fn video(&mut self, title: &str, id: &str) -> Option<&mut Video> {
        self.remember_video(title, id);
        self.store.tables.videos.get_mut(title)?.get_mut(id)
    }
    pub fn put_video(&mut self, title: &str, id: &str, video: Video) {
        self.remember_video(title, id);
        self.set_video(title, id, Some(video));
    }
    pub fn remove_video(&mut self, title: &str, id: &str) {
        self.remember_video(title, id);
        self.set_video(title, id, None);
    }
    /// Those of a title's videos go that are so.
    pub fn remove_videos(&mut self, title: &str, so: impl Fn(&Video) -> bool) {
        let of_title = self.store.tables.videos_of(title);
        let gone = of_title.filter(|(_, v)| so(v)).map(|(id, _)| id.clone());
        for id in gone.collect::<Vec<_>>() {
            self.remove_video(title, &id);
        }
    }
    fn set_video(&mut self, title: &str, id: &str, video: Option<Video>) {
        let all = &mut self.store.tables.videos;
        match video {
            Some(video) => {
                let videos = all.entry(title.to_owned()).or_default();
                videos.insert(id.to_owned(), video);
            }
            None => {
                let videos = all.get_mut(title);
                let left = videos.map_or(1, |videos| {
                    videos.remove(id);
                    videos.len()
                });
                if left == 0 {
                    all.remove(title);
                }
            }
        }
    }
    fn remember_video(&mut self, title: &str, id: &str) {
        let was = || self.store.tables.video(title, id).cloned();
        let key = (title.to_owned(), id.to_owned());
        self.was.videos.entry(key).or_insert_with(was);
    }

    pub fn forget(&mut self, key: &str, at: i64) {
        let was = || self.store.tables.forgotten.get(key).copied();
        self.was.forgotten.entry(key.to_owned()).or_insert_with(was);
        self.store.tables.forgotten.insert(key.to_owned(), at);
    }
    pub fn clear(&mut self, key: &str, at: i64) {
        let was = || self.store.tables.cleared.get(key).copied();
        self.was.cleared.entry(key.to_owned()).or_insert_with(was);
        self.store.tables.cleared.insert(key.to_owned(), at);
    }
    pub fn set_origin(&mut self, origin: Option<String>) {
        let was = std::mem::replace(&mut self.store.tables.origin, origin);
        self.was.origin.get_or_insert(was);
    }

    /// Makes the change: it is written as one piece. (Rows that are as they were are none of it.)
    pub fn commit(mut self) -> Result<()> {
        let tables = &self.store.tables;
        let mut piece = std::mem::take(&mut self.texts);
        let rows = &mut piece.rows;
        for (url, was) in &self.was.addons {
            let now = tables.addons.get(url);
            if now != was.as_ref() {
                tables::write_addon(rows, url, now);
            }
        }
        for (key, was) in &self.was.answers {
            let now = tables.answers.get(key);
            if now != was.as_ref() {
                tables::write_answer(rows, key, now);
            }
        }
        for (key, (was, texts)) in &self.was.titles {
            let now = tables.titles.get(key);
            if now != was.as_ref() {
                tables::write_title(rows, key, now, *texts);
            }
        }
        for ((title, id), was) in &self.was.videos {
            let now = tables.video(title, id);
            if now != was.as_ref() {
                tables::write_video(rows, title, id, now);
            }
        }
        for (key, was) in &self.was.forgotten {
            let now = tables.forgotten.get(key);
            if now != was.as_ref() {
                tables::write_forgotten(rows, key, now.copied());
            }
        }
        for (key, was) in &self.was.cleared {
            let now = tables.cleared.get(key);
            if now != was.as_ref() {
                tables::write_cleared(rows, key, now.copied());
            }
        }
        if self
            .was
            .origin
            .as_ref()
            .is_some_and(|was| *was != tables.origin)
        {
            tables::write_origin(rows, tables.origin.as_deref());
        }
        if !rows.0.is_empty() {
            // (Where it cannot be written, all is as it was: see `drop`.)
            let first = self.store.log.append(&piece)?;
            let tables = &mut self.store.tables;
            for key in self.was.titles.keys() {
                if let Some(title) = tables.titles.get_mut(key) {
                    title.details.shift(first);
                }
            }
            for key in self.was.answers.keys() {
                if let Some(answer) = tables.answers.get_mut(key) {
                    answer.body.shift(first);
                }
            }
        }
        self.was = Was::default();
        Ok(())
    }
}
impl Drop for Change<'_> {
    fn drop(&mut self) {
        /// Puts rows back as they were.
        fn back<V>(table: &mut BTreeMap<String, V>, was: BTreeMap<String, Option<V>>) {
            for (key, was) in was {
                match was {
                    Some(was) => drop(table.insert(key, was)),
                    None => drop(table.remove(&key)),
                }
            }
        }
        let was = std::mem::take(&mut self.was);
        for ((title, id), video) in was.videos {
            self.set_video(&title, &id, video);
        }
        let tables = &mut self.store.tables;
        back(&mut tables.addons, was.addons);
        back(&mut tables.answers, was.answers);
        let titles = was.titles.into_iter().map(|(key, (was, _))| (key, was));
        back(&mut tables.titles, titles.collect());
        back(&mut tables.forgotten, was.forgotten);
        back(&mut tables.cleared, was.cleared);
        if let Some(origin) = was.origin {
            tables.origin = origin;
        }
    }
}
