//! What the store holds: the rows of its tables, all in memory but for the long texts of titles and
//! answers, and how each is written.

use std::collections::BTreeMap;

use super::words::{check, Reader, Said, Words};

/// Where a long text stands in the file, and what proves that it is the right one.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Text {
    pub at: u64,
    pub long: u32,
    pub check: u64,
}
/// So much more is where a text of a change stands among the change's texts, before the change is written: it
/// has no place in the file yet.
pub(super) const NOT_YET: u64 = 1 << 63;
impl Text {
    /// The change it is of was written, and its texts begin there. (Others stay where they are.)
    pub(super) fn shift(&mut self, first: u64) {
        if self.at & NOT_YET != 0 {
            self.at = (self.at & !NOT_YET) + first;
        }
    }
}

/// What an add-on (or whoever else) says of a title. Its episodes and what else is large stand apart: lists
/// that only name titles never read those.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct Details {
    pub short: Option<Text>,
    pub rest: Option<Text>,
}
impl Details {
    pub(super) fn shift(&mut self, first: u64) {
        self.short.iter_mut().for_each(|text| text.shift(first));
        self.rest.iter_mut().for_each(|text| text.shift(first));
    }
}

/// A title some add-on knows, and what is yours of it. It is two things that change apart, on different
/// devices at once: its marks (saved, liked, watched) and the place in it (position, length, measured
/// time, which video). Each has a time of its own; `None` is from before that, or from a device that does
/// not tell them apart: `updated` stands for both.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Title {
    pub kind: String,
    pub id: String,
    pub addon: String,
    pub saved: bool,
    pub watched: bool,
    pub liked: i64,
    pub position: i64,
    pub duration: i64,
    pub watched_ms: i64,
    pub video: Option<String>,
    /// When something of it last changed; of one without anything of yours, when a catalogue last showed it.
    pub updated: i64,
    pub marks_at: Option<i64>,
    pub place_at: Option<i64>,
    /// When `watched` alone was last set or taken off, to tell a film watched again.
    pub watched_at: Option<i64>,
    /// The collections it is of, by the fields that name one ([`super::super::db::RELATIONSHIP_FIELDS`]).
    pub sagas: [Option<String>; 3],
    pub details: Details,
}
impl Title {
    /// It has something of yours: saved, watched, liked, started.
    pub fn is_yours(&self) -> bool {
        self.saved || self.watched || self.liked != 0 || self.is_begun()
    }
    pub fn is_begun(&self) -> bool {
        self.position > 0 || self.watched_ms > 0
    }
}

/// An episode of a title, or a film's own video. Its mark and the place in it have times of their own, as a
/// title's have.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Video {
    pub position: i64,
    pub duration: i64,
    pub watched_ms: i64,
    pub watched: bool,
    pub updated: i64,
    pub mark_at: Option<i64>,
    pub place_at: Option<i64>,
}
impl Video {
    pub fn is_viewed(&self) -> bool {
        self.watched || self.position > 0 || self.watched_ms > 0
    }
    pub fn mark_time(&self) -> i64 {
        self.mark_at.unwrap_or(self.updated)
    }
    pub fn place_time(&self) -> i64 {
        self.place_at.unwrap_or(self.updated)
    }
}

/// What an add-on answered, to be told again until it is too old.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Answer {
    pub body: Text,
    pub expires: i64,
    pub updated: i64,
}
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Installed {
    pub manifest: String,
    pub allow_http: bool,
    /// Another one with every change.
    pub generation: String,
    /// Its place among them: they stand in the order they came.
    pub order: i64,
}

/// All of it. (Titles by [`super::super::db::identity`], videos by that and their own id.)
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Tables {
    pub addons: BTreeMap<String, Installed>,
    pub answers: BTreeMap<String, Answer>,
    pub titles: BTreeMap<String, Title>,
    pub videos: BTreeMap<String, BTreeMap<String, Video>>,
    /// When a title was forgotten: older records of it that still arrive are refused.
    pub forgotten: BTreeMap<String, i64>,
    /// When a title lost its last mark while its row stayed. (`updated` cannot say it: without anything of
    /// yours that is when a catalogue last showed it.)
    pub cleared: BTreeMap<String, i64>,
    /// How the store that SQLite kept looked when this one was made from it.
    pub origin: Option<String>,
}
impl Tables {
    pub fn videos_of(&self, title: &str) -> impl Iterator<Item = (&String, &Video)> {
        self.videos.get(title).into_iter().flatten()
    }
    pub fn video(&self, title: &str, video: &str) -> Option<&Video> {
        self.videos.get(title)?.get(video)
    }
}

/// The numbers the tables are written with. None is ever used for another.
const ADDONS: u8 = 1;
const ANSWERS: u8 = 2;
const TITLES: u8 = 3;
const VIDEOS: u8 = 4;
const FORGOTTEN: u8 = 5;
const CLEARED: u8 = 6;
const ORIGIN: u8 = 7;
/// What becomes of a row: it is gone; it is this; it is this, but for its long texts, which stay.
const GONE: u8 = 0;
const IS: u8 = 1;
const CHANGED: u8 = 2;

/// Writes what an add-on is now.
pub(super) fn write_addon(words: &mut Words, url: &str, addon: Option<&Installed>) {
    words.row(ADDONS, if addon.is_some() { IS } else { GONE }, |row| {
        row.text(0, url);
        if let Some(addon) = addon {
            row.text(1, &addon.manifest);
            row.number(2, addon.allow_http.into());
            row.text(3, &addon.generation);
            row.number(4, addon.order);
        }
    });
}
pub(super) fn write_answer(words: &mut Words, key: &str, answer: Option<&Answer>) {
    words.row(ANSWERS, if answer.is_some() { IS } else { GONE }, |row| {
        row.text(0, key);
        if let Some(answer) = answer {
            row.number(1, answer.expires);
            row.number(2, answer.updated);
            row.piece(3, Some(&answer.body));
        }
    });
}
/// `texts`: its long ones are written with this change, and not only with an earlier one.
pub(super) fn write_title(words: &mut Words, key: &str, title: Option<&Title>, texts: bool) {
    let act = match (title, texts) {
        (None, _) => GONE,
        (_, true) => IS,
        (_, false) => CHANGED,
    };
    words.row(TITLES, act, |row| {
        row.text(0, key);
        let Some(title) = title else {
            return;
        };
        row.text(1, &title.kind);
        row.text(2, &title.id);
        row.text(3, &title.addon);
        row.number(4, title.saved.into());
        row.number(5, title.watched.into());
        row.number(6, title.liked);
        row.number(7, title.position);
        row.number(8, title.duration);
        row.number(9, title.watched_ms);
        row.maybe_text(10, title.video.as_deref());
        row.number(11, title.updated);
        row.maybe(12, title.marks_at);
        row.maybe(13, title.place_at);
        row.maybe(14, title.watched_at);
        for (place, saga) in (15..).zip(&title.sagas) {
            row.maybe_text(place, saga.as_deref());
        }
        if texts {
            row.piece(18, title.details.short.as_ref());
            row.piece(19, title.details.rest.as_ref());
        }
    });
}
pub(super) fn write_video(words: &mut Words, title: &str, id: &str, video: Option<&Video>) {
    words.row(VIDEOS, if video.is_some() { IS } else { GONE }, |row| {
        row.text(0, title);
        row.text(1, id);
        if let Some(video) = video {
            row.number(2, video.position);
            row.number(3, video.duration);
            row.number(4, video.watched_ms);
            row.number(5, video.watched.into());
            row.number(6, video.updated);
            row.maybe(7, video.mark_at);
            row.maybe(8, video.place_at);
        }
    });
}
pub(super) fn write_forgotten(words: &mut Words, key: &str, at: Option<i64>) {
    write_time(words, FORGOTTEN, key, at);
}
pub(super) fn write_cleared(words: &mut Words, key: &str, at: Option<i64>) {
    write_time(words, CLEARED, key, at);
}
fn write_time(words: &mut Words, table: u8, key: &str, at: Option<i64>) {
    words.row(table, if at.is_some() { IS } else { GONE }, |row| {
        row.text(0, key);
        row.maybe(1, at);
    });
}
pub(super) fn write_origin(words: &mut Words, origin: Option<&str>) {
    words.row(ORIGIN, if origin.is_some() { IS } else { GONE }, |row| {
        row.maybe_text(0, origin);
    });
}

/// The long texts of a change in the file: where they begin, and how many bytes they have.
pub(super) struct Texts<'a> {
    pub first: u64,
    pub long: u32,
    /// The texts themselves, where they are to be looked at as well.
    pub lately: Option<&'a [u8]>,
    /// One of those is not what was written.
    pub worn: bool,
}
impl Texts<'_> {
    /// One of them by where it stands in the file, and whether it is what was written.
    fn place(&mut self, said: Text) -> Option<(Text, bool)> {
        let from = u32::try_from(said.at).ok()?;
        let end = from
            .checked_add(said.long)
            .filter(|end| *end <= self.long)?;
        let right = match self.lately {
            Some(all) => check(0, all.get(from as usize..end as usize)?) == said.check,
            None => true,
        };
        self.worn |= !right;
        let at = self.first + said.at;
        Some((Text { at, ..said }, right))
    }
}
/// Makes the tables what a change says. Rows of tables this version does not know are passed over.
pub(super) fn apply(tables: &mut Tables, rows: &[u8], texts: &mut Texts) -> Option<()> {
    let mut reader = Reader(rows);
    while !reader.0.is_empty() {
        let (table, act, row) = reader.row()?;
        let row = Row { row };
        match table {
            ADDONS => row.addon(tables, act)?,
            ANSWERS => row.answer(tables, act, texts)?,
            TITLES => row.title(tables, act, texts)?,
            VIDEOS => row.video(tables, act)?,
            FORGOTTEN => row.time(&mut tables.forgotten, act)?,
            CLEARED => row.time(&mut tables.cleared, act)?,
            ORIGIN => tables.origin = row.text(0).map(str::to_owned),
            _ => {}
        }
    }
    Some(())
}
struct Row<'a> {
    row: Reader<'a>,
}
impl<'a> Row<'a> {
    fn find(&self, place: u8) -> Option<Said<'a>> {
        let mut places = Reader(self.row.0);
        places.find(|(at, _)| *at == place).map(|(_, said)| said)
    }
    fn text(&self, place: u8) -> Option<&'a str> {
        match self.find(place)? {
            Said::Text(text) => Some(text),
            _ => None,
        }
    }

    fn addon(self, tables: &mut Tables, act: u8) -> Option<()> {
        let url = self.text(0)?;
        if act == GONE {
            tables.addons.remove(url);
            return Some(());
        }
        let mut addon = Installed::default();
        for (place, said) in Reader(self.row.0) {
            match (place, said) {
                (1, Said::Text(v)) => addon.manifest = v.to_owned(),
                (2, Said::Number(v)) => addon.allow_http = v != 0,
                (3, Said::Text(v)) => addon.generation = v.to_owned(),
                (4, Said::Number(v)) => addon.order = v,
                _ => {}
            }
        }
        tables.addons.insert(url.to_owned(), addon);
        Some(())
    }
    fn answer(self, tables: &mut Tables, act: u8, texts: &mut Texts) -> Option<()> {
        let key = self.text(0)?;
        let (mut answer, mut there) = (Answer::default(), act != GONE);
        for (place, said) in Reader(self.row.0) {
            match (place, said) {
                (1, Said::Number(v)) => answer.expires = v,
                (2, Said::Number(v)) => answer.updated = v,
                (3, Said::Piece(v)) => (answer.body, there) = texts.place(v)?,
                _ => {}
            }
        }
        // (One whose text did not all come to the disk is asked for again.)
        match there {
            true => drop(tables.answers.insert(key.to_owned(), answer)),
            false => drop(tables.answers.remove(key)),
        }
        Some(())
    }
    fn title(self, tables: &mut Tables, act: u8, texts: &mut Texts) -> Option<()> {
        let key = self.text(0)?;
        if act == GONE {
            tables.titles.remove(key);
            return Some(());
        }
        let mut title = Title::default();
        let mut texts_too = act != CHANGED;
        for (place, said) in Reader(self.row.0) {
            match (place, said) {
                (1, Said::Text(v)) => title.kind = v.to_owned(),
                (2, Said::Text(v)) => title.id = v.to_owned(),
                (3, Said::Text(v)) => title.addon = v.to_owned(),
                (4, Said::Number(v)) => title.saved = v != 0,
                (5, Said::Number(v)) => title.watched = v != 0,
                (6, Said::Number(v)) => title.liked = v,
                (7, Said::Number(v)) => title.position = v,
                (8, Said::Number(v)) => title.duration = v,
                (9, Said::Number(v)) => title.watched_ms = v,
                (10, Said::Text(v)) => title.video = Some(v.to_owned()),
                (11, Said::Number(v)) => title.updated = v,
                (12, Said::Number(v)) => title.marks_at = Some(v),
                (13, Said::Number(v)) => title.place_at = Some(v),
                (14, Said::Number(v)) => title.watched_at = Some(v),
                (15..=17, Said::Text(v)) => title.sagas[usize::from(place) - 15] = Some(v.into()),
                (18 | 19, Said::Piece(v)) => {
                    let (text, right) = texts.place(v)?;
                    let Details { short, rest } = &mut title.details;
                    *(if place == 18 { short } else { rest }) = Some(text);
                    texts_too &= right;
                }
                _ => {}
            }
        }
        if !texts_too {
            // They stay as they were: nothing is said of them, or they did not all come to the disk.
            let before = tables.titles.get(key);
            title.details = before.map(|title| title.details).unwrap_or_default();
        }
        tables.titles.insert(key.to_owned(), title);
        Some(())
    }
    fn video(self, tables: &mut Tables, act: u8) -> Option<()> {
        let (title, id) = (self.text(0)?, self.text(1)?);
        if act == GONE {
            if let Some(videos) = tables.videos.get_mut(title) {
                videos.remove(id);
                if videos.is_empty() {
                    tables.videos.remove(title);
                }
            }
            return Some(());
        }
        let mut video = Video::default();
        for (place, said) in Reader(self.row.0) {
            let Said::Number(v) = said else {
                continue;
            };
            match place {
                2 => video.position = v,
                3 => video.duration = v,
                4 => video.watched_ms = v,
                5 => video.watched = v != 0,
                6 => video.updated = v,
                7 => video.mark_at = Some(v),
                8 => video.place_at = Some(v),
                _ => {}
            }
        }
        let videos = tables.videos.entry(title.to_owned()).or_default();
        videos.insert(id.to_owned(), video);
        Some(())
    }
    fn time(self, table: &mut BTreeMap<String, i64>, act: u8) -> Option<()> {
        let key = self.text(0)?;
        match (act, self.find(1)) {
            (GONE, _) => drop(table.remove(key)),
            (_, Some(Said::Number(at))) => drop(table.insert(key.to_owned(), at)),
            _ => return None,
        }
        Some(())
    }
}
